package server

import (
	"context"
	"embed"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"log"
	"math"
	"net"
	"net/http"
	"net/url"
	"runtime"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"wavemap/internal/capture"
	"wavemap/internal/engine"
	"wavemap/internal/model"
	"wavemap/internal/store"
)

const (
	maxRequestBodyBytes = 1024 * 1024
	maxSSESubscribers   = 32
	cspHeaderValue      = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; font-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'"
	workerCSPBrowserLLM = "default-src 'none'; script-src https://cdn.jsdelivr.net/npm/ 'wasm-unsafe-eval'; worker-src 'none'; connect-src https://cdn.jsdelivr.net/npm/ https://raw.githubusercontent.com/mlc-ai/binary-mlc-llm-libs/ https://huggingface.co https://*.huggingface.co https://hf.co https://*.hf.co data: blob:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'"
)

//go:embed web/*
var webFS embed.FS

// Config configures the WaveMap HTTP server and initial Wi-Fi capture mode.
type Config struct {
	ListenAddr   string
	DataDir      string
	InitialMode  model.SourceMode
	Interface    string
	UDPAddr      string
	BroadcastHz  int
}

// Server orchestrates capture sources, signal mapping, persistence, HTTP APIs, and SSE clients.
type Server struct {
	cfg          Config
	boundMu      sync.RWMutex
	loopbackOnly bool
	boundIP      net.IP
	boundPort    int
	store        *store.Store
	mapper       *engine.Mapper
	sim          *capture.SimulatorSource
	frameCh      chan model.SignalFrame

	rootCtx      context.Context
	switchMu     sync.Mutex
	mu           sync.RWMutex
	activeMode   model.SourceMode
	activeIface  string
	activeUDP    string
	activeSource capture.Source
	sourceCancel context.CancelFunc
	replaying    bool
	replayID     uint64
	replayCancel context.CancelFunc

	subMu       sync.Mutex
	subscribers map[chan []byte]struct{}

	llmRefineInflight atomic.Bool
	replayLoading     atomic.Bool

	mux *http.ServeMux
}

// New creates and wires up the WaveMap Server.
func New(cfg Config) (*Server, error) {
	if cfg.ListenAddr == "" {
		cfg.ListenAddr = "127.0.0.1:8080"
	}
	if cfg.UDPAddr == "" {
		cfg.UDPAddr = "127.0.0.1:5500"
	}
	if cfg.BroadcastHz <= 0 {
		cfg.BroadcastHz = 8
	} else if cfg.BroadcastHz > 60 {
		cfg.BroadcastHz = 60
	}
	if cfg.InitialMode == "" {
		cfg.InitialMode = model.SourceSimulator
	}

	st, err := store.NewStore(cfg.DataDir)
	if err != nil {
		return nil, err
	}
	fp, err := st.LoadFloorplan()
	if err != nil {
		return nil, err
	}

	mapper := engine.NewMapper(fp)
	sim := capture.NewSimulatorSource(mapper.GetFloorplan, 125*time.Millisecond)

	initBoundIP, initBoundPort := parseListenIPPort(cfg.ListenAddr)
	s := &Server{
		cfg:          cfg,
		loopbackOnly: IsLoopbackListenAddr(cfg.ListenAddr),
		boundIP:      initBoundIP,
		boundPort:    initBoundPort,
		store:        st,
		mapper:       mapper,
		sim:          sim,
		frameCh:      make(chan model.SignalFrame, 128),
		activeMode:   cfg.InitialMode,
		activeIface:  cfg.Interface,
		activeUDP:    cfg.UDPAddr,
		rootCtx:      context.Background(),
		subscribers:  make(map[chan []byte]struct{}),
		mux:          http.NewServeMux(),
	}

	s.registerRoutes()
	return s, nil
}

// SetBoundAddr updates the server's active listen address from an OS-bound net.Listener.
func (s *Server) SetBoundAddr(addr net.Addr) {
	tcpAddr, ok := addr.(*net.TCPAddr)
	if !ok || tcpAddr == nil {
		return
	}
	s.boundMu.Lock()
	s.boundIP = tcpAddr.IP
	s.boundPort = tcpAddr.Port
	if tcpAddr.IP != nil {
		s.loopbackOnly = tcpAddr.IP.IsLoopback()
	}
	s.boundMu.Unlock()
}

func (s *Server) boundState() (bool, net.IP, int) {
	s.boundMu.RLock()
	defer s.boundMu.RUnlock()
	return s.loopbackOnly, s.boundIP, s.boundPort
}

func parseListenIPPort(addr string) (net.IP, int) {
	host, portStr, err := net.SplitHostPort(strings.TrimSpace(addr))
	if err != nil {
		return nil, 0
	}
	port := 0
	if isValidPortStrOpts(portStr, false) {
		for i := 0; i < len(portStr); i++ {
			port = port*10 + int(portStr[i]-'0')
		}
	}
	var ip net.IP
	if host != "" {
		ip = net.ParseIP(strings.TrimSuffix(strings.TrimPrefix(host, "["), "]"))
	}
	return ip, port
}

// Handler returns the HTTP handler wrapped with security headers, CSRF origin guards, and body size caps.
func (s *Server) Handler() http.Handler {
	return s.securityMiddleware(s.mux)
}

func setSecurityHeaders(w http.ResponseWriter) {
	h := w.Header()
	h.Set("Content-Security-Policy", cspHeaderValue)
	h.Set("X-Content-Type-Options", "nosniff")
	h.Set("X-Frame-Options", "DENY")
	h.Set("Referrer-Policy", "no-referrer")
	h.Set("Cross-Origin-Resource-Policy", "same-origin")
	h.Set("Cross-Origin-Opener-Policy", "same-origin")
	h.Set("Permissions-Policy", "camera=(), microphone=(), geolocation=(), payment=(), usb=()")
}

func isLoopbackHost(host string) bool {
	h := strings.ToLower(strings.TrimSpace(host))
	if h == "localhost" || h == "127.0.0.1" || h == "::1" || h == "[::1]" {
		return true
	}
	bare := strings.TrimSuffix(strings.TrimPrefix(h, "["), "]")
	if ip := net.ParseIP(bare); ip != nil && ip.IsLoopback() {
		// Reject IPv4-mapped IPv6 addresses (e.g. [::ffff:127.0.0.1]) for parity with Rust IpAddr::is_loopback.
		if strings.Contains(bare, ":") && ip.To4() != nil {
			return false
		}
		return true
	}
	return false
}

func isValidPortStrOpts(p string, allowZero bool) bool {
	if p == "" || len(p) > 5 {
		return false
	}
	n := 0
	for i := 0; i < len(p); i++ {
		if p[i] < '0' || p[i] > '9' {
			return false
		}
		n = n*10 + int(p[i]-'0')
	}
	if allowZero {
		return n >= 0 && n <= 65535
	}
	return n >= 1 && n <= 65535
}

// IsLoopbackListenAddr reports whether addr targets only loopback interfaces.
func IsLoopbackListenAddr(addr string) bool {
	a := strings.TrimSpace(addr)
	if a == "" || strings.HasPrefix(a, ":") {
		return false
	}
	host, _, ok := splitHostPortDefaultOpts(a, "80", true)
	if !ok {
		return false
	}
	return isLoopbackHost(host)
}

func splitHostPortDefault(authority, defaultPort string) (string, string, bool) {
	return splitHostPortDefaultOpts(authority, defaultPort, false)
}

func splitHostPortDefaultOpts(authority, defaultPort string, allowZeroPort bool) (string, string, bool) {
	a := strings.TrimSpace(authority)
	if a == "" {
		return "", "", false
	}
	for i := 0; i < len(a); i++ {
		b := a[i]
		if b <= 0x20 || b >= 0x7f || b == '/' || b == '@' || b == '?' || b == '#' || b == '\\' {
			return "", "", false
		}
	}
	if strings.HasPrefix(a, "[") {
		rb := strings.IndexByte(a, ']')
		if rb <= 1 {
			return "", "", false
		}
		inner := a[1:rb]
		ip := net.ParseIP(inner)
		if ip == nil || ip.To4() != nil || !strings.Contains(inner, ":") {
			return "", "", false
		}
		after := a[rb+1:]
		port := defaultPort
		if after != "" {
			if !strings.HasPrefix(after, ":") {
				return "", "", false
			}
			port = after[1:]
			if !isValidPortStrOpts(port, allowZeroPort) {
				return "", "", false
			}
		}
		return strings.ToLower(inner), port, true
	}
	if strings.ContainsAny(a, "[]") {
		return "", "", false
	}
	if host, port, err := net.SplitHostPort(a); err == nil {
		if host == "" || strings.Contains(host, ":") || !isValidPortStrOpts(port, allowZeroPort) {
			return "", "", false
		}
		return strings.ToLower(host), port, true
	}
	if strings.Contains(a, ":") {
		return "", "", false
	}
	return strings.ToLower(a), defaultPort, true
}

func checkHostHeader(r *http.Request, loopbackOnly bool, boundIP net.IP) error {
	if strings.TrimSpace(r.Host) == "" {
		if loopbackOnly || (boundIP != nil && !boundIP.IsUnspecified()) {
			return errors.New("missing Host header")
		}
		return nil
	}
	hHost, _, ok := splitHostPortDefault(r.Host, "80")
	if !ok {
		return errors.New("invalid Host header")
	}
	if loopbackOnly {
		if !isLoopbackHost(hHost) {
			return errors.New("host header not allowed on loopback listener")
		}
	} else if boundIP != nil && !boundIP.IsUnspecified() {
		parsed := net.ParseIP(hHost)
		if (parsed == nil || !parsed.Equal(boundIP)) && !isLoopbackHost(hHost) {
			return errors.New("host header does not match bound address")
		}
	}
	return nil
}

func checkSameOrigin(r *http.Request) error {
	sfsVals := r.Header.Values("Sec-Fetch-Site")
	if len(sfsVals) > 1 {
		return errors.New("duplicate Sec-Fetch-Site header")
	}
	if len(sfsVals) == 1 {
		sfs := strings.ToLower(strings.TrimSpace(sfsVals[0]))
		if sfs != "same-origin" && sfs != "none" {
			return errors.New("cross-origin request blocked")
		}
	}
	originVals := r.Header.Values("Origin")
	if len(originVals) > 1 {
		return errors.New("duplicate Origin header")
	}
	if len(originVals) == 1 {
		origin := strings.TrimSpace(originVals[0])
		if origin == "" || strings.ContainsAny(origin, "?#\\@") {
			return errors.New("invalid Origin header")
		}
		u, err := url.Parse(origin)
		if err != nil || u.User != nil {
			return errors.New("invalid Origin header")
		}
		scheme := strings.ToLower(u.Scheme)
		if (scheme != "http" && scheme != "https") || u.Host == "" || u.Path != "" || u.RawQuery != "" || u.Fragment != "" {
			return errors.New("invalid Origin header")
		}
		defOriginPort := "80"
		if scheme == "https" {
			defOriginPort = "443"
		}
		defHostPort := "80"
		if r.TLS != nil {
			defHostPort = "443"
		}
		oHost, oPort, ok1 := splitHostPortDefault(u.Host, defOriginPort)
		hHost, hPort, ok2 := splitHostPortDefault(r.Host, defHostPort)
		if !ok1 || !ok2 {
			return errors.New("invalid Origin or Host header")
		}
		sameHost := oHost == hHost || (isLoopbackHost(oHost) && isLoopbackHost(hHost))
		if !sameHost || oPort != hPort {
			return errors.New("cross-origin request blocked")
		}
	}
	return nil
}

func (s *Server) securityMiddleware(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		rc := http.NewResponseController(w)
		_ = rc.SetReadDeadline(time.Now().Add(15 * time.Second))
		if r.URL.Path != "/api/stream" {
			writeDur := 10 * time.Second
			if r.URL.Path == "/api/walls/llm/refine" {
				writeDur = 60 * time.Second
			}
			_ = rc.SetWriteDeadline(time.Now().Add(writeDur))
		}

		setSecurityHeaders(w)
		loopbackOnly, boundIP, _ := s.boundState()
		if err := checkHostHeader(r, loopbackOnly, boundIP); err != nil {
			writeJSON(w, http.StatusForbidden, map[string]string{"error": err.Error()})
			return
		}
		if r.Method == http.MethodOptions {
			w.WriteHeader(http.StatusNoContent)
			return
		}
		isMutating := r.Method == http.MethodPost || r.Method == http.MethodPut || r.Method == http.MethodDelete || r.Method == http.MethodPatch
		isAPIRead := (r.Method == http.MethodGet || r.Method == http.MethodHead) && strings.HasPrefix(r.URL.Path, "/api/")
		if isMutating || isAPIRead {
			if err := checkSameOrigin(r); err != nil {
				writeJSON(w, http.StatusForbidden, map[string]string{"error": err.Error()})
				return
			}
		}
		if isMutating {
			r.Body = http.MaxBytesReader(w, r.Body, maxRequestBodyBytes)
		}
		next.ServeHTTP(w, r)
	})
}

func decodeJSONBody(w http.ResponseWriter, r *http.Request, dst any) bool {
	dec := json.NewDecoder(r.Body)
	if err := dec.Decode(dst); err != nil {
		var maxErr *http.MaxBytesError
		if errors.As(err, &maxErr) {
			writeJSON(w, http.StatusRequestEntityTooLarge, map[string]string{"error": "request body too large"})
		} else {
			writeJSON(w, http.StatusBadRequest, map[string]string{"error": "invalid JSON"})
		}
		return false
	}
	var extra any
	if err := dec.Decode(&extra); err != nil {
		if errors.Is(err, io.EOF) {
			return true
		}
		var maxErr *http.MaxBytesError
		if errors.As(err, &maxErr) {
			writeJSON(w, http.StatusRequestEntityTooLarge, map[string]string{"error": "request body too large"})
		} else {
			writeJSON(w, http.StatusBadRequest, map[string]string{"error": "invalid JSON"})
		}
		return false
	}
	writeJSON(w, http.StatusBadRequest, map[string]string{"error": "invalid JSON"})
	return false
}

func isValidSourceMode(m model.SourceMode) bool {
	switch m {
	case model.SourceSimulator, model.SourceLinuxIW, model.SourceLinuxProc, model.SourceMacOSWifi, model.SourceUDPCSI:
		return true
	default:
		return false
	}
}

// StartBackground loops frame ingestion, capture source execution, and SSE broadcasting.
func (s *Server) StartBackground(ctx context.Context) {
	s.mu.Lock()
	s.rootCtx = ctx
	s.mu.Unlock()
	// Frame processing worker.
	go func() {
		for {
			select {
			case <-ctx.Done():
				return
			case frame := <-s.frameCh:
				s.mu.RLock()
				activeMode := s.activeMode
				replaying := s.replaying
				s.mu.RUnlock()
				if !replaying && frame.SourceMode != "" && frame.SourceMode != activeMode && frame.SourceMode != model.SourceUDPCSI {
					continue
				}
				s.store.AppendFrame(frame)
				s.mapper.ProcessFrame(frame)
			}
		}
	}()

	// Start initial capture source.
	_ = s.SwitchSource(ctx, s.cfg.InitialMode, s.cfg.Interface, s.cfg.UDPAddr)

	// Periodic SSE broadcaster.
	interval := time.Second / time.Duration(s.cfg.BroadcastHz)
	go func() {
		ticker := time.NewTicker(interval)
		defer ticker.Stop()
		for {
			select {
			case <-ctx.Done():
				return
			case <-ticker.C:
				s.broadcastSnapshot()
			}
		}
	}()
}

// SwitchSource cleanly stops the previous source and starts the requested capture source.
func (s *Server) SwitchSource(parentCtx context.Context, mode model.SourceMode, iface, udpAddr string) error {
	s.switchMu.Lock()
	defer s.switchMu.Unlock()

	s.mu.Lock()
	if s.sourceCancel != nil {
		s.sourceCancel()
		s.sourceCancel = nil
	}
	if s.replayCancel != nil {
		s.replayCancel()
		s.replayCancel = nil
		s.replaying = false
	}

	trimmedIface := strings.TrimSpace(iface)
	if trimmedIface == "" || strings.EqualFold(trimmedIface, "auto") {
		s.activeIface = ""
	} else {
		s.activeIface = trimmedIface
	}
	if udpAddr != "" {
		s.activeUDP = udpAddr
	}
	s.activeMode = mode

	var src capture.Source
	switch mode {
	case model.SourceLinuxIW:
		src = capture.NewLinuxIWSource(s.activeIface, 250*time.Millisecond)
	case model.SourceLinuxProc:
		src = capture.NewLinuxProcSource(s.activeIface, 120*time.Millisecond)
	case model.SourceMacOSWifi:
		src = capture.NewMacOSWifiSource(s.activeIface, 3*time.Second)
	case model.SourceUDPCSI:
		src = capture.NewUDPCSISource(s.activeUDP)
	default:
		s.activeMode = model.SourceSimulator
		src = s.sim
	}

	srcCtx, cancel := context.WithCancel(parentCtx)
	s.activeSource = src
	s.sourceCancel = cancel
	s.mu.Unlock()

	s.mapper.ResetSignals()

	go func() {
		if err := src.Start(srcCtx, s.frameCh); err != nil {
			log.Printf("capture source %s stopped: %v", src.Mode(), err)
		}
	}()
	return nil
}

func (s *Server) captureStatus() model.CaptureStatus {
	s.mu.RLock()
	src := s.activeSource
	mode := s.activeMode
	udpAddr := s.activeUDP
	replaying := s.replaying
	s.mu.RUnlock()

	healthy := false
	msg := "idle"
	iface := ""
	if src != nil {
		healthy, msg = src.Status()
		iface = src.InterfaceName()
	}
	if replaying {
		healthy = true
		msg = "replaying recorded session"
	}

	rec, recName := s.store.RecordingStatus()

	var (
		connectedSSID string
		knownSSIDs    []string
		ssidRedacted  bool
	)
	if macSrc, ok := src.(*capture.MacOSWifiSource); ok {
		connectedSSID, knownSSIDs, ssidRedacted = macSrc.SSIDMetadata()
	}

	return model.CaptureStatus{
		Backend:         "go",
		Mode:            mode,
		Interface:       iface,
		UDPAddr:         udpAddr,
		Healthy:         healthy,
		StatusMessage:   msg,
		AvailableIfaces: capture.DetectWirelessInterfaces(),
		OS:              runtime.GOOS,
		ConnectedSSID:   connectedSSID,
		KnownSSIDs:      knownSSIDs,
		SSIDRedacted:    ssidRedacted,
		Recording:       rec,
		RecordingName:   recName,
		Replaying:       replaying,
	}
}

func (s *Server) currentSnapshot() model.TelemetrySnapshot {
	cs := s.captureStatus()
	simState := s.sim.State(cs.Mode == model.SourceSimulator && !cs.Replaying)
	return s.mapper.Snapshot(cs, simState)
}

func (s *Server) broadcastSnapshot() {
	s.subMu.Lock()
	count := len(s.subscribers)
	s.subMu.Unlock()
	if count == 0 {
		return
	}

	snap := s.currentSnapshot()
	payload, err := json.Marshal(snap)
	if err != nil {
		return
	}

	s.subMu.Lock()
	for ch := range s.subscribers {
		select {
		case ch <- payload:
		default:
			// Drop stale frame for slow clients so real-time latency stays crisp.
		}
	}
	s.subMu.Unlock()
}

func (s *Server) registerRoutes() {
	sub, err := fs.Sub(webFS, "web")
	if err != nil {
		panic(err)
	}
	fileServer := http.FileServer(http.FS(sub))

	s.mux.HandleFunc("GET /api/health", s.handleHealth)
	s.mux.HandleFunc("GET /api/state", s.handleGetState)
	s.mux.HandleFunc("GET /api/stream", s.handleStream)

	s.mux.HandleFunc("PUT /api/floorplan", s.handleSaveFloorplan)
	s.mux.HandleFunc("POST /api/floorplan/preset", s.handleLoadPreset)

	s.mux.HandleFunc("POST /api/fingerprints", s.handleAddFingerprint)
	s.mux.HandleFunc("DELETE /api/fingerprints", s.handleClearFingerprints)

	s.mux.HandleFunc("POST /api/source", s.handleSwitchSource)
	s.mux.HandleFunc("POST /api/mesh/config", s.handleMeshConfig)
	s.mux.HandleFunc("POST /api/calibration/baseline", s.handleCalibrateBaseline)
	s.mux.HandleFunc("POST /api/simulator/control", s.handleSimulatorControl)
	s.mux.HandleFunc("POST /api/ingest", s.handleHTTPIngest)

	s.mux.HandleFunc("GET /api/recordings", s.handleListRecordings)
	s.mux.HandleFunc("POST /api/recordings/start", s.handleStartRecording)
	s.mux.HandleFunc("POST /api/recordings/stop", s.handleStopRecording)
	s.mux.HandleFunc("POST /api/recordings/replay", s.handleReplayRecording)

	s.mux.HandleFunc("GET /api/walls/config", s.handleGetWallConfig)
	s.mux.HandleFunc("POST /api/walls/config", s.handleSetWallConfig)
	s.mux.HandleFunc("GET /api/walls/context", s.handleGetWallContext)
	s.mux.HandleFunc("POST /api/walls/clear", s.handleClearLLMWalls)
	s.mux.HandleFunc("POST /api/walls/refined", s.handleApplyRefinedWalls)
	s.mux.HandleFunc("POST /api/walls/llm/test", s.handleTestLocalLLM)
	s.mux.HandleFunc("POST /api/walls/llm/refine", s.handleRefineLocalLLM)
	s.mux.HandleFunc("GET /llm-worker.js", func(w http.ResponseWriter, r *http.Request) {
		cfg := s.mapper.GetWallInferenceConfig()
		if cfg.Mode != "browser_llm" {
			writeJSON(w, http.StatusForbidden, map[string]string{"error": "browser LLM mode is disabled"})
			return
		}
		w.Header().Set("Content-Security-Policy", workerCSPBrowserLLM)
		w.Header().Set("Cache-Control", "no-store")
		fileServer.ServeHTTP(w, r)
	})

	s.mux.Handle("/", http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Cache-Control", "no-store")
		fileServer.ServeHTTP(w, r)
	}))
}

func writeJSON(w http.ResponseWriter, status int, v any) {
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Cache-Control", "no-store")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(v)
}

func (s *Server) handleHealth(w http.ResponseWriter, _ *http.Request) {
	writeJSON(w, http.StatusOK, map[string]any{
		"status":  "ok",
		"backend": "go",
		"os":      runtime.GOOS,
		"arch":    runtime.GOARCH,
	})
}

func (s *Server) handleGetState(w http.ResponseWriter, _ *http.Request) {
	recs, _ := s.store.ListRecordings()
	writeJSON(w, http.StatusOK, map[string]any{
		"floorplan":  s.mapper.GetFloorplan(),
		"telemetry":  s.currentSnapshot(),
		"recordings": recs,
	})
}

func (s *Server) handleStream(w http.ResponseWriter, r *http.Request) {
	flusher, ok := w.(http.Flusher)
	if !ok {
		http.Error(w, "streaming unsupported", http.StatusInternalServerError)
		return
	}
	ch := make(chan []byte, 4)
	s.subMu.Lock()
	if len(s.subscribers) >= maxSSESubscribers {
		s.subMu.Unlock()
		writeJSON(w, http.StatusServiceUnavailable, map[string]string{"error": "too many active telemetry streams"})
		return
	}
	s.subscribers[ch] = struct{}{}
	s.subMu.Unlock()

	defer func() {
		s.subMu.Lock()
		delete(s.subscribers, ch)
		s.subMu.Unlock()
	}()

	rc := http.NewResponseController(w)
	_ = rc.SetReadDeadline(time.Time{})

	w.Header().Set("Content-Type", "text/event-stream")
	w.Header().Set("Cache-Control", "no-cache")
	w.Header().Set("Connection", "keep-alive")
	w.Header().Set("X-Accel-Buffering", "no")

	// Send initial snapshot immediately.
	if initData, err := json.Marshal(s.currentSnapshot()); err == nil {
		_ = rc.SetWriteDeadline(time.Now().Add(5 * time.Second))
		if _, err := fmt.Fprintf(w, "data: %s\n\n", initData); err != nil {
			return
		}
		flusher.Flush()
	}

	s.mu.RLock()
	rootCtx := s.rootCtx
	s.mu.RUnlock()

	keepalive := time.NewTicker(15 * time.Second)
	defer keepalive.Stop()

	for {
		select {
		case <-r.Context().Done():
			return
		case <-rootCtx.Done():
			return
		case payload := <-ch:
			_ = rc.SetWriteDeadline(time.Now().Add(5 * time.Second))
			if _, err := fmt.Fprintf(w, "data: %s\n\n", payload); err != nil {
				return
			}
			flusher.Flush()
		case <-keepalive.C:
			_ = rc.SetWriteDeadline(time.Now().Add(5 * time.Second))
			if _, err := fmt.Fprint(w, ": keepalive\n\n"); err != nil {
				return
			}
			flusher.Flush()
		}
	}
}

func (s *Server) handleSaveFloorplan(w http.ResponseWriter, r *http.Request) {
	var fp model.Floorplan
	if !decodeJSONBody(w, r, &fp) {
		return
	}
	s.mapper.SetFloorplan(fp)
	saved := s.mapper.GetFloorplan()
	if err := s.store.SaveFloorplan(saved); err != nil {
		writeJSON(w, http.StatusInternalServerError, map[string]string{"error": "failed to save floorplan"})
		return
	}
	writeJSON(w, http.StatusOK, saved)
}

func (s *Server) handleLoadPreset(w http.ResponseWriter, r *http.Request) {
	var req struct {
		Preset string `json:"preset"`
	}
	if !decodeJSONBody(w, r, &req) {
		return
	}
	fp := store.PresetFloorplan(req.Preset)
	s.mapper.SetFloorplan(fp)
	saved := s.mapper.GetFloorplan()
	_ = s.store.SaveFloorplan(saved)
	writeJSON(w, http.StatusOK, saved)
}

func (s *Server) handleAddFingerprint(w http.ResponseWriter, r *http.Request) {
	var req struct {
		X     float64 `json:"x"`
		Y     float64 `json:"y"`
		Label string  `json:"label"`
	}
	if !decodeJSONBody(w, r, &req) {
		return
	}
	if math.IsNaN(req.X) || math.IsInf(req.X, 0) || math.IsNaN(req.Y) || math.IsInf(req.Y, 0) {
		writeJSON(w, http.StatusBadRequest, map[string]string{"error": "invalid fingerprint coordinates"})
		return
	}

	s.mu.RLock()
	mode := s.activeMode
	s.mu.RUnlock()

	var (
		fp  model.Fingerprint
		err error
	)
	if mode == model.SourceSimulator {
		fp = s.mapper.CaptureSimulatedFingerprintAt(req.X, req.Y, req.Label)
	} else {
		fp, err = s.mapper.CaptureFingerprint(req.X, req.Y, req.Label)
		if err != nil {
			writeJSON(w, http.StatusBadRequest, map[string]string{"error": err.Error()})
			return
		}
	}
	_ = s.store.SaveFloorplan(s.mapper.GetFloorplan())
	writeJSON(w, http.StatusOK, map[string]any{
		"fingerprint": fp,
		"floorplan":   s.mapper.GetFloorplan(),
	})
}

func (s *Server) handleClearFingerprints(w http.ResponseWriter, r *http.Request) {
	id := r.URL.Query().Get("id")
	s.mapper.ClearFingerprints(id)
	saved := s.mapper.GetFloorplan()
	_ = s.store.SaveFloorplan(saved)
	writeJSON(w, http.StatusOK, saved)
}

func (s *Server) handleSwitchSource(w http.ResponseWriter, r *http.Request) {
	var req struct {
		Mode              model.SourceMode `json:"mode"`
		Interface         string           `json:"interface"`
		UDPAddr           string           `json:"udp_addr"`
		MotionThreshold   *float64         `json:"motion_threshold,omitempty"`
		PathLossExp       *float64         `json:"path_loss_exponent,omitempty"`
		TrailRetentionMin *float64         `json:"trail_retention_min,omitempty"`
	}
	if !decodeJSONBody(w, r, &req) {
		return
	}

	if req.MotionThreshold != nil && (math.IsNaN(*req.MotionThreshold) || math.IsInf(*req.MotionThreshold, 0)) {
		writeJSON(w, http.StatusBadRequest, map[string]string{"error": "invalid motion_threshold"})
		return
	}
	if req.PathLossExp != nil && (math.IsNaN(*req.PathLossExp) || math.IsInf(*req.PathLossExp, 0)) {
		writeJSON(w, http.StatusBadRequest, map[string]string{"error": "invalid path_loss_exponent"})
		return
	}
	var trailMin *int
	if req.TrailRetentionMin != nil {
		v := *req.TrailRetentionMin
		if math.IsNaN(v) || math.IsInf(v, 0) || v < 1 || v > 60 {
			writeJSON(w, http.StatusBadRequest, map[string]string{"error": "trail_retention_min must be between 1 and 60"})
			return
		}
		rounded := int(math.Round(v))
		trailMin = &rounded
	}

	if req.MotionThreshold != nil || req.PathLossExp != nil || trailMin != nil {
		s.mapper.UpdateCalibration(req.MotionThreshold, req.PathLossExp, trailMin)
		_ = s.store.SaveFloorplan(s.mapper.GetFloorplan())
	}

	if req.Mode != "" {
		if !isValidSourceMode(req.Mode) {
			writeJSON(w, http.StatusBadRequest, map[string]string{"error": "invalid capture mode"})
			return
		}
		udpAddr := strings.TrimSpace(req.UDPAddr)
		if udpAddr != "" && !capture.IsValidUDPAddr(udpAddr) {
			writeJSON(w, http.StatusBadRequest, map[string]string{"error": "invalid udp_addr"})
			return
		}
		rawIface := strings.TrimSpace(req.Interface)
		resolvedIface := rawIface
		if rawIface != "" && !strings.EqualFold(rawIface, "auto") {
			valid, err := capture.ValidateSourceWiFiInterface(req.Mode, rawIface)
			if err != nil {
				writeJSON(w, http.StatusBadRequest, map[string]string{"error": err.Error()})
				return
			}
			resolvedIface = valid
		}
		s.mu.RLock()
		parentCtx := s.rootCtx
		s.mu.RUnlock()
		_ = s.SwitchSource(parentCtx, req.Mode, resolvedIface, udpAddr)
	}

	writeJSON(w, http.StatusOK, s.captureStatus())
}

func (s *Server) handleMeshConfig(w http.ResponseWriter, r *http.Request) {
	var req struct {
		AutoMesh      *bool   `json:"auto_mesh"`
		MaxNodes      *int    `json:"max_nodes"`
		BaseSSID      *string `json:"base_ssid"`
		OverrideBSSID string  `json:"override_bssid"`
		OverrideLayer string  `json:"override_layer"`
	}
	if !decodeJSONBody(w, r, &req) {
		return
	}
	s.mapper.UpdateMeshConfig(req.AutoMesh, req.MaxNodes, req.BaseSSID, req.OverrideBSSID, req.OverrideLayer)
	snap := s.currentSnapshot()
	writeJSON(w, http.StatusOK, map[string]any{
		"max_mesh_nodes": snap.MaxMeshNodes,
		"mesh_nodes":     snap.MeshNodes,
		"layers":         snap.Layers,
	})
}

func (s *Server) handleCalibrateBaseline(w http.ResponseWriter, r *http.Request) {
	var req struct {
		DurationSec float64 `json:"duration_sec"`
	}
	if !decodeOptionalJSONBody(w, r, &req) {
		return
	}
	if math.IsNaN(req.DurationSec) || math.IsInf(req.DurationSec, 0) || req.DurationSec <= 0 || req.DurationSec > 15 {
		req.DurationSec = 3.0
	}
	s.mapper.StartCalibration(time.Duration(req.DurationSec * float64(time.Second)))
	writeJSON(w, http.StatusOK, map[string]any{"calibrating": true, "duration_sec": req.DurationSec})
}

func (s *Server) handleSimulatorControl(w http.ResponseWriter, r *http.Request) {
	var req struct {
		Paused      *bool    `json:"paused"`
		AutoWalk    *bool    `json:"auto_walk"`
		SpeedScale  *float64 `json:"speed_scale"`
		PersonCount *int     `json:"person_count"`
		MoveToX     *float64 `json:"move_to_x"`
		MoveToY     *float64 `json:"move_to_y"`
		Immediate   bool     `json:"immediate"`
	}
	if !decodeJSONBody(w, r, &req) {
		return
	}
	s.sim.UpdateControls(req.Paused, req.AutoWalk, req.SpeedScale, req.PersonCount)
	if req.MoveToX != nil && req.MoveToY != nil {
		s.sim.MovePrimaryWalker(*req.MoveToX, *req.MoveToY, req.Immediate)
	}
	writeJSON(w, http.StatusOK, s.sim.State(true))
}

func (s *Server) handleHTTPIngest(w http.ResponseWriter, r *http.Request) {
	var raw json.RawMessage
	if !decodeJSONBody(w, r, &raw) {
		return
	}
	frame, ok := capture.ParseUDPPacket(raw, r.RemoteAddr)
	if !ok {
		writeJSON(w, http.StatusBadRequest, map[string]string{"error": "payload requires bssid+rssi or samples[]"})
		return
	}
	select {
	case s.frameCh <- frame:
	default:
	}
	writeJSON(w, http.StatusAccepted, map[string]any{"accepted_samples": len(frame.Samples)})
}

func (s *Server) handleListRecordings(w http.ResponseWriter, _ *http.Request) {
	recs, err := s.store.ListRecordings()
	if err != nil {
		writeJSON(w, http.StatusInternalServerError, map[string]string{"error": "failed to list recordings"})
		return
	}
	writeJSON(w, http.StatusOK, recs)
}

func (s *Server) handleStartRecording(w http.ResponseWriter, r *http.Request) {
	var req struct {
		Label string `json:"label"`
	}
	if !decodeOptionalJSONBody(w, r, &req) {
		return
	}
	name, err := s.store.StartRecording(req.Label)
	if err != nil {
		writeJSON(w, http.StatusInternalServerError, map[string]string{"error": "failed to start recording"})
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"recording": true, "name": name})
}

func (s *Server) handleStopRecording(w http.ResponseWriter, _ *http.Request) {
	name := s.store.StopRecording()
	recs, _ := s.store.ListRecordings()
	writeJSON(w, http.StatusOK, map[string]any{"recording": false, "stopped": name, "recordings": recs})
}

func (s *Server) handleReplayRecording(w http.ResponseWriter, r *http.Request) {
	var req struct {
		Name string `json:"name"`
	}
	if !decodeJSONBody(w, r, &req) {
		return
	}
	if !s.replayLoading.CompareAndSwap(false, true) {
		writeJSON(w, http.StatusTooManyRequests, map[string]string{"error": "recording replay load already in progress"})
		return
	}
	defer s.replayLoading.Store(false)

	frames, err := s.store.LoadRecording(req.Name)
	if err != nil {
		writeJSON(w, http.StatusNotFound, map[string]string{"error": "recording not found"})
		return
	}
	if len(frames) == 0 {
		writeJSON(w, http.StatusBadRequest, map[string]string{"error": "recording has no frames"})
		return
	}

	s.switchMu.Lock()
	s.mu.Lock()
	if s.sourceCancel != nil {
		s.sourceCancel()
		s.sourceCancel = nil
	}
	if s.replayCancel != nil {
		s.replayCancel()
	}
	replayCtx, cancel := context.WithCancel(s.rootCtx)
	s.replayCancel = cancel
	s.replayID++
	myReplayID := s.replayID
	s.replaying = true
	s.mu.Unlock()

	s.mapper.ResetSignals()
	s.switchMu.Unlock()

	go func() {
		defer func() {
			s.mu.Lock()
			if s.replayID == myReplayID {
				s.replaying = false
			}
			s.mu.Unlock()
		}()
		for i, fr := range frames {
			select {
			case <-replayCtx.Done():
				return
			default:
			}
			fr.Timestamp = time.Now()
			select {
			case s.frameCh <- fr:
			case <-replayCtx.Done():
				return
			}
			delay := 120 * time.Millisecond
			if i+1 < len(frames) {
				d := frames[i+1].Timestamp.Sub(frames[i].Timestamp)
				if d > 20*time.Millisecond && d < 1500*time.Millisecond {
					delay = d
				}
			}
			timer := time.NewTimer(delay)
			select {
			case <-replayCtx.Done():
				timer.Stop()
				return
			case <-timer.C:
			}
		}
	}()

	writeJSON(w, http.StatusOK, map[string]any{"replaying": true, "frames": len(frames)})
}

func (s *Server) handleGetWallConfig(w http.ResponseWriter, _ *http.Request) {
	writeJSON(w, http.StatusOK, s.currentSnapshot().WallInference)
}

func (s *Server) handleSetWallConfig(w http.ResponseWriter, r *http.Request) {
	var req struct {
		Mode          *string `json:"mode"`
		BrowserModel  *string `json:"browser_model"`
		LocalEndpoint *string `json:"local_endpoint"`
		LocalModel    *string `json:"local_model"`
		AutoRefineSec *int    `json:"auto_refine_sec"`
	}
	if !decodeJSONBody(w, r, &req) {
		return
	}
	var normalizedEP *string
	if req.LocalEndpoint != nil {
		ep, err := parseLoopbackEndpoint(*req.LocalEndpoint)
		if err != nil {
			writeJSON(w, http.StatusBadRequest, map[string]string{"error": err.Error()})
			return
		}
		normalizedEP = &ep.DisplayBase
	}
	status, err := s.mapper.UpdateWallInferenceConfig(
		req.Mode,
		req.BrowserModel,
		normalizedEP,
		req.LocalModel,
		req.AutoRefineSec,
	)
	if err != nil {
		writeJSON(w, http.StatusBadRequest, map[string]string{"error": err.Error()})
		return
	}
	_ = s.store.SaveFloorplan(s.mapper.GetFloorplan())
	writeJSON(w, http.StatusOK, status)
}

func (s *Server) handleGetWallContext(w http.ResponseWriter, _ *http.Request) {
	ctx, _, _ := s.mapper.BuildWallLLMContext()
	writeJSON(w, http.StatusOK, map[string]any{
		"context": ctx,
		"status":  s.currentSnapshot().WallInference,
	})
}

func (s *Server) handleClearLLMWalls(w http.ResponseWriter, _ *http.Request) {
	status := s.mapper.ClearLLMWalls()
	writeJSON(w, http.StatusOK, status)
}

func (s *Server) handleApplyRefinedWalls(w http.ResponseWriter, r *http.Request) {
	type rawWall struct {
		X1         *float64 `json:"x1"`
		Y1         *float64 `json:"y1"`
		X2         *float64 `json:"x2"`
		Y2         *float64 `json:"y2"`
		Kind       string   `json:"kind"`
		Material   string   `json:"material"`
		Confidence float64  `json:"confidence"`
	}
	var req struct {
		Source string    `json:"source"`
		Model  string    `json:"model"`
		Walls  []rawWall `json:"walls"`
	}
	if !decodeJSONBody(w, r, &req) {
		return
	}
	if req.Walls == nil {
		writeJSON(w, http.StatusBadRequest, map[string]string{"error": `expected JSON object with "walls" array`})
		return
	}
	source := strings.TrimSpace(req.Source)
	if source == "" {
		source = "browser_llm"
	} else if source != "browser_llm" && source != "local_llm" {
		writeJSON(w, http.StatusBadRequest, map[string]string{"error": "invalid refinement source"})
		return
	}
	cfg := s.mapper.GetWallInferenceConfig()
	if cfg.Mode != source {
		writeJSON(w, http.StatusConflict, map[string]string{"error": "wall inference mode does not match refinement source"})
		return
	}
	prealloc := len(req.Walls)
	if prealloc > 64 {
		prealloc = 64
	}
	walls := make([]model.ProposedWall, 0, prealloc)
	for i, rw := range req.Walls {
		if i >= 256 || len(walls) >= 64 {
			break
		}
		if rw.X1 == nil || rw.Y1 == nil || rw.X2 == nil || rw.Y2 == nil {
			continue
		}
		walls = append(walls, model.ProposedWall{
			X1:         *rw.X1,
			Y1:         *rw.Y1,
			X2:         *rw.X2,
			Y2:         *rw.Y2,
			Kind:       rw.Kind,
			Material:   rw.Material,
			Confidence: rw.Confidence,
		})
	}
	accepted, rejected, status := s.mapper.ApplyLLMRefinedWalls(source, walls, req.Model)
	writeJSON(w, http.StatusOK, map[string]any{
		"ok":       true,
		"source":   source,
		"accepted": len(accepted),
		"rejected": rejected,
		"walls":    accepted,
		"status":   status,
	})
}

func decodeOptionalJSONBody(w http.ResponseWriter, r *http.Request, dst any) bool {
	if r.Body == nil {
		return true
	}
	dec := json.NewDecoder(r.Body)
	err := dec.Decode(dst)
	if errors.Is(err, io.EOF) {
		return true
	}
	if err != nil {
		var maxErr *http.MaxBytesError
		if errors.As(err, &maxErr) {
			writeJSON(w, http.StatusRequestEntityTooLarge, map[string]string{"error": "request body too large"})
		} else {
			writeJSON(w, http.StatusBadRequest, map[string]string{"error": "invalid JSON"})
		}
		return false
	}
	var extra any
	if err := dec.Decode(&extra); err != nil {
		if errors.Is(err, io.EOF) {
			return true
		}
		var maxErr *http.MaxBytesError
		if errors.As(err, &maxErr) {
			writeJSON(w, http.StatusRequestEntityTooLarge, map[string]string{"error": "request body too large"})
		} else {
			writeJSON(w, http.StatusBadRequest, map[string]string{"error": "invalid JSON"})
		}
		return false
	}
	writeJSON(w, http.StatusBadRequest, map[string]string{"error": "invalid JSON"})
	return false
}

func (s *Server) handleTestLocalLLM(w http.ResponseWriter, r *http.Request) {
	var req struct {
		LocalEndpoint string `json:"local_endpoint"`
	}
	if !decodeOptionalJSONBody(w, r, &req) {
		return
	}
	cfg := s.mapper.GetWallInferenceConfig()
	epStr := strings.TrimSpace(req.LocalEndpoint)
	if epStr == "" {
		epStr = cfg.LocalEndpoint
	}
	ep, err := parseLoopbackEndpoint(epStr)
	if err != nil {
		writeJSON(w, http.StatusBadRequest, map[string]string{"error": err.Error()})
		return
	}
	if _, _, bp := s.boundState(); bp != 0 && ep.Port == bp {
		writeJSON(w, http.StatusBadRequest, map[string]string{"error": "local LLM endpoint cannot target WaveMap's own listen port"})
		return
	}
	if !s.llmRefineInflight.CompareAndSwap(false, true) {
		writeJSON(w, http.StatusTooManyRequests, map[string]string{"error": "local LLM request already in progress"})
		return
	}
	defer s.llmRefineInflight.Store(false)
	if cfg.Mode != "local_llm" {
		writeJSON(w, http.StatusConflict, map[string]string{"error": "local LLM mode is not enabled"})
		return
	}
	base, models, err := probeLocalLLMModels(r.Context(), epStr)
	if err != nil {
		log.Printf("local LLM probe failed: %v", err)
		writeJSON(w, http.StatusBadGateway, map[string]string{"error": "local LLM server unreachable or returned an invalid response"})
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"ok":       true,
		"endpoint": base,
		"models":   models,
	})
}

func (s *Server) handleRefineLocalLLM(w http.ResponseWriter, r *http.Request) {
	var req struct {
		LocalEndpoint string `json:"local_endpoint"`
		LocalModel    string `json:"local_model"`
	}
	if !decodeOptionalJSONBody(w, r, &req) {
		return
	}
	cfg := s.mapper.GetWallInferenceConfig()
	epStr := strings.TrimSpace(req.LocalEndpoint)
	if epStr == "" {
		epStr = cfg.LocalEndpoint
	}
	mdl := strings.TrimSpace(req.LocalModel)
	if mdl == "" {
		mdl = cfg.LocalModel
	}
	ep, err := parseLoopbackEndpoint(epStr)
	if err != nil {
		writeJSON(w, http.StatusBadRequest, map[string]string{"error": err.Error()})
		return
	}
	if _, _, bp := s.boundState(); bp != 0 && ep.Port == bp {
		writeJSON(w, http.StatusBadRequest, map[string]string{"error": "local LLM endpoint cannot target WaveMap's own listen port"})
		return
	}
	if !s.llmRefineInflight.CompareAndSwap(false, true) {
		writeJSON(w, http.StatusTooManyRequests, map[string]string{"error": "local LLM refinement already in progress"})
		return
	}
	defer s.llmRefineInflight.Store(false)
	if cfg.Mode != "local_llm" {
		writeJSON(w, http.StatusConflict, map[string]string{"error": "local LLM mode is not enabled"})
		return
	}
	_, sysPrompt, userPrompt := s.mapper.BuildWallLLMContext()
	usedModel, proposals, _, err := refineWallsViaLocalLLM(r.Context(), epStr, mdl, sysPrompt, userPrompt)
	if err != nil {
		log.Printf("local LLM refine failed: %v", err)
		writeJSON(w, http.StatusBadGateway, map[string]string{"error": "local LLM refinement failed or returned an invalid response"})
		return
	}
	accepted, rejected, status := s.mapper.ApplyLLMRefinedWalls("local_llm", proposals, usedModel)
	writeJSON(w, http.StatusOK, map[string]any{
		"ok":       true,
		"source":   "local_llm",
		"model":    usedModel,
		"accepted": len(accepted),
		"rejected": rejected,
		"walls":    accepted,
		"status":   status,
	})
}
