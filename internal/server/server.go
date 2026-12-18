package server

import (
	"context"
	"embed"
	"encoding/json"
	"fmt"
	"io/fs"
	"log"
	"net/http"
	"runtime"
	"strings"
	"sync"
	"time"

	"wavemap/internal/capture"
	"wavemap/internal/engine"
	"wavemap/internal/model"
	"wavemap/internal/store"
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
	cfg     Config
	store   *store.Store
	mapper  *engine.Mapper
	sim     *capture.SimulatorSource
	frameCh chan model.SignalFrame

	mu           sync.RWMutex
	activeMode   model.SourceMode
	activeIface  string
	activeUDP    string
	activeSource capture.Source
	sourceCancel context.CancelFunc
	replaying    bool
	replayCancel context.CancelFunc

	subMu       sync.Mutex
	subscribers map[chan []byte]struct{}

	mux *http.ServeMux
}

// New creates and wires up the WaveMap Server.
func New(cfg Config) (*Server, error) {
	if cfg.ListenAddr == "" {
		cfg.ListenAddr = ":8080"
	}
	if cfg.UDPAddr == "" {
		cfg.UDPAddr = ":5500"
	}
	if cfg.BroadcastHz <= 0 {
		cfg.BroadcastHz = 8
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

	s := &Server{
		cfg:         cfg,
		store:       st,
		mapper:      mapper,
		sim:         sim,
		frameCh:     make(chan model.SignalFrame, 128),
		activeMode:  cfg.InitialMode,
		activeIface: cfg.Interface,
		activeUDP:   cfg.UDPAddr,
		subscribers: make(map[chan []byte]struct{}),
		mux:         http.NewServeMux(),
	}

	s.registerRoutes()
	return s, nil
}

// Handler returns the HTTP handler (useful for tests and http.Server).
func (s *Server) Handler() http.Handler {
	return s.mux
}

// StartBackground loops frame ingestion, capture source execution, and SSE broadcasting.
func (s *Server) StartBackground(ctx context.Context) {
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

	s.mux.Handle("/", http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Cache-Control", "no-store")
		fileServer.ServeHTTP(w, r)
	}))
}

func writeJSON(w http.ResponseWriter, status int, v any) {
	w.Header().Set("Content-Type", "application/json")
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
	w.Header().Set("Content-Type", "text/event-stream")
	w.Header().Set("Cache-Control", "no-cache")
	w.Header().Set("Connection", "keep-alive")
	w.Header().Set("X-Accel-Buffering", "no")

	ch := make(chan []byte, 4)
	s.subMu.Lock()
	s.subscribers[ch] = struct{}{}
	s.subMu.Unlock()

	defer func() {
		s.subMu.Lock()
		delete(s.subscribers, ch)
		s.subMu.Unlock()
	}()

	// Send initial snapshot immediately.
	if initData, err := json.Marshal(s.currentSnapshot()); err == nil {
		_, _ = fmt.Fprintf(w, "data: %s\n\n", initData)
		flusher.Flush()
	}

	keepalive := time.NewTicker(15 * time.Second)
	defer keepalive.Stop()

	for {
		select {
		case <-r.Context().Done():
			return
		case payload := <-ch:
			_, _ = fmt.Fprintf(w, "data: %s\n\n", payload)
			flusher.Flush()
		case <-keepalive.C:
			_, _ = fmt.Fprint(w, ": keepalive\n\n")
			flusher.Flush()
		}
	}
}

func (s *Server) handleSaveFloorplan(w http.ResponseWriter, r *http.Request) {
	var fp model.Floorplan
	if err := json.NewDecoder(r.Body).Decode(&fp); err != nil {
		writeJSON(w, http.StatusBadRequest, map[string]string{"error": "invalid floorplan JSON"})
		return
	}
	s.mapper.SetFloorplan(fp)
	saved := s.mapper.GetFloorplan()
	if err := s.store.SaveFloorplan(saved); err != nil {
		writeJSON(w, http.StatusInternalServerError, map[string]string{"error": err.Error()})
		return
	}
	writeJSON(w, http.StatusOK, saved)
}

func (s *Server) handleLoadPreset(w http.ResponseWriter, r *http.Request) {
	var req struct {
		Preset string `json:"preset"`
	}
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeJSON(w, http.StatusBadRequest, map[string]string{"error": "invalid JSON"})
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
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeJSON(w, http.StatusBadRequest, map[string]string{"error": "invalid JSON"})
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
		Mode            model.SourceMode `json:"mode"`
		Interface       string           `json:"interface"`
		UDPAddr         string           `json:"udp_addr"`
		MotionThreshold *float64         `json:"motion_threshold,omitempty"`
		PathLossExp     *float64         `json:"path_loss_exponent,omitempty"`
	}
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeJSON(w, http.StatusBadRequest, map[string]string{"error": "invalid JSON"})
		return
	}

	if req.MotionThreshold != nil || req.PathLossExp != nil {
		fp := s.mapper.GetFloorplan()
		if req.MotionThreshold != nil {
			fp.Calibration.MotionThreshold = *req.MotionThreshold
		}
		if req.PathLossExp != nil {
			fp.Calibration.PathLossExponent = *req.PathLossExp
		}
		s.mapper.SetFloorplan(fp)
		_ = s.store.SaveFloorplan(s.mapper.GetFloorplan())
	}

	if req.Mode != "" {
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
		_ = s.SwitchSource(context.Background(), req.Mode, resolvedIface, req.UDPAddr)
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
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeJSON(w, http.StatusBadRequest, map[string]string{"error": "invalid JSON"})
		return
	}
	s.mapper.UpdateMeshConfig(req.AutoMesh, req.MaxNodes, req.BaseSSID, req.OverrideBSSID, req.OverrideLayer)
	snap := s.currentSnapshot()
	writeJSON(w, http.StatusOK, map[string]any{
		"mesh_nodes": snap.MeshNodes,
		"layers":     snap.Layers,
	})
}

func (s *Server) handleCalibrateBaseline(w http.ResponseWriter, r *http.Request) {
	var req struct {
		DurationSec float64 `json:"duration_sec"`
	}
	_ = json.NewDecoder(r.Body).Decode(&req)
	if req.DurationSec <= 0 || req.DurationSec > 15 {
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
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeJSON(w, http.StatusBadRequest, map[string]string{"error": "invalid JSON"})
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
	if err := json.NewDecoder(r.Body).Decode(&raw); err != nil {
		writeJSON(w, http.StatusBadRequest, map[string]string{"error": "invalid JSON"})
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
		writeJSON(w, http.StatusInternalServerError, map[string]string{"error": err.Error()})
		return
	}
	writeJSON(w, http.StatusOK, recs)
}

func (s *Server) handleStartRecording(w http.ResponseWriter, r *http.Request) {
	var req struct {
		Label string `json:"label"`
	}
	_ = json.NewDecoder(r.Body).Decode(&req)
	name, err := s.store.StartRecording(req.Label)
	if err != nil {
		writeJSON(w, http.StatusInternalServerError, map[string]string{"error": err.Error()})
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
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeJSON(w, http.StatusBadRequest, map[string]string{"error": "invalid JSON"})
		return
	}
	frames, err := s.store.LoadRecording(req.Name)
	if err != nil {
		writeJSON(w, http.StatusNotFound, map[string]string{"error": err.Error()})
		return
	}
	if len(frames) == 0 {
		writeJSON(w, http.StatusBadRequest, map[string]string{"error": "recording has no frames"})
		return
	}

	s.mu.Lock()
	if s.sourceCancel != nil {
		s.sourceCancel()
		s.sourceCancel = nil
	}
	if s.replayCancel != nil {
		s.replayCancel()
	}
	replayCtx, cancel := context.WithCancel(context.Background())
	s.replayCancel = cancel
	s.replaying = true
	s.mu.Unlock()

	s.mapper.ResetSignals()

	go func() {
		defer func() {
			s.mu.Lock()
			s.replaying = false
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
