package server

import (
	"bytes"
	"context"
	"encoding/json"
	"net"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"wavemap/internal/model"
)

func TestServerAPIsAndSSE(t *testing.T) {
	tmpDir := t.TempDir()
	srv, err := New(Config{
		DataDir:     tmpDir,
		InitialMode: model.SourceSimulator,
		BroadcastHz: 10,
	})
	if err != nil {
		t.Fatalf("failed to create server: %v", err)
	}

	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	srv.StartBackground(ctx)

	// Allow simulator to emit a few frames.
	time.Sleep(350 * time.Millisecond)

	// 1. GET / serves embedded index.html
	req := httptest.NewRequest("GET", "http://127.0.0.1:8080/", nil)
	rr := httptest.NewRecorder()
	srv.Handler().ServeHTTP(rr, req)
	if rr.Code != http.StatusOK || !strings.Contains(rr.Body.String(), "WaveMap") {
		t.Fatalf("expected embedded HTML on /, got status=%d", rr.Code)
	}

	// 2. GET /api/state returns floorplan and live telemetry
	req = httptest.NewRequest("GET", "http://127.0.0.1:8080/api/state", nil)
	rr = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rr, req)
	if rr.Code != http.StatusOK {
		t.Fatalf("GET /api/state failed: %d %s", rr.Code, rr.Body.String())
	}
	var stateResp struct {
		Floorplan model.Floorplan         `json:"floorplan"`
		Telemetry model.TelemetrySnapshot `json:"telemetry"`
	}
	if err := json.Unmarshal(rr.Body.Bytes(), &stateResp); err != nil {
		t.Fatalf("unmarshal state: %v", err)
	}
	if len(stateResp.Floorplan.Rooms) == 0 || len(stateResp.Telemetry.Signals) == 0 {
		t.Fatalf("expected rooms and live simulator signals, got rooms=%d signals=%d",
			len(stateResp.Floorplan.Rooms), len(stateResp.Telemetry.Signals))
	}

	// 3. POST /api/fingerprints records a survey point
	fpBody := bytes.NewBufferString(`{"x":3.5,"y":2.5,"label":"Sofa"}`)
	req = httptest.NewRequest("POST", "http://127.0.0.1:8080/api/fingerprints", fpBody)
	rr = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rr, req)
	if rr.Code != http.StatusOK {
		t.Fatalf("POST /api/fingerprints failed: %d %s", rr.Code, rr.Body.String())
	}

	// 4. POST /api/ingest accepts external CSI/RSSI JSON
	ingestBody := bytes.NewBufferString(`{"source_node":"node-west","bssid":"aa:bb:cc:11:22:01","rssi":-58.5,"csi":[20,21,22,23]}`)
	req = httptest.NewRequest("POST", "http://127.0.0.1:8080/api/ingest", ingestBody)
	rr = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rr, req)
	if rr.Code != http.StatusAccepted {
		t.Fatalf("POST /api/ingest failed: %d %s", rr.Code, rr.Body.String())
	}

	// 5. GET /api/stream emits an initial SSE data event
	streamCtx, streamCancel := context.WithTimeout(context.Background(), 200*time.Millisecond)
	defer streamCancel()
	req = httptest.NewRequest("GET", "http://127.0.0.1:8080/api/stream", nil).WithContext(streamCtx)
	rr = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rr, req)
	if !strings.HasPrefix(rr.Body.String(), "data: {") {
		t.Fatalf("expected SSE data payload, got: %q", rr.Body.String())
	}
}

func TestServerSecurityHardening(t *testing.T) {
	tmpDir := t.TempDir()
	srv, err := New(Config{
		DataDir:     tmpDir,
		InitialMode: model.SourceSimulator,
		BroadcastHz: 10,
	})
	if err != nil {
		t.Fatalf("failed to create server: %v", err)
	}

	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	srv.StartBackground(ctx)

	// 1. Security headers present on HTML and JSON responses.
	req := httptest.NewRequest("GET", "http://127.0.0.1:8080/api/health", nil)
	rr := httptest.NewRecorder()
	srv.Handler().ServeHTTP(rr, req)
	if rr.Code != http.StatusOK {
		t.Fatalf("health status = %d", rr.Code)
	}
	if !strings.Contains(rr.Header().Get("Content-Security-Policy"), "script-src 'self'") {
		t.Fatalf("missing strict CSP header: %q", rr.Header().Get("Content-Security-Policy"))
	}
	if rr.Header().Get("X-Content-Type-Options") != "nosniff" {
		t.Fatalf("missing X-Content-Type-Options nosniff")
	}
	if rr.Header().Get("X-Frame-Options") != "DENY" {
		t.Fatalf("missing X-Frame-Options DENY")
	}
	if rr.Header().Get("Referrer-Policy") != "no-referrer" {
		t.Fatalf("missing Referrer-Policy")
	}
	if rr.Header().Get("Cross-Origin-Resource-Policy") != "same-origin" {
		t.Fatalf("missing Cross-Origin-Resource-Policy same-origin")
	}
	if rr.Header().Get("Cross-Origin-Opener-Policy") != "same-origin" {
		t.Fatalf("missing Cross-Origin-Opener-Policy same-origin")
	}

	// 2. Cross-origin CSRF blocked with 403; same-origin loopback allowed.
	req = httptest.NewRequest("POST", "http://127.0.0.1:8080/api/source", strings.NewReader(`{"mode":"simulator"}`))
	req.Header.Set("Origin", "https://evil.example")
	rr = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rr, req)
	if rr.Code != http.StatusForbidden {
		t.Fatalf("expected 403 for cross-origin Origin, got %d", rr.Code)
	}

	req = httptest.NewRequest("POST", "http://127.0.0.1:8080/api/source", strings.NewReader(`{"mode":"simulator"}`))
	req.Header.Set("Sec-Fetch-Site", "cross-site")
	rr = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rr, req)
	if rr.Code != http.StatusForbidden {
		t.Fatalf("expected 403 for cross-site Sec-Fetch-Site, got %d", rr.Code)
	}

	// Duplicate Origin header must be blocked.
	req = httptest.NewRequest("POST", "http://127.0.0.1:8080/api/source", strings.NewReader(`{"mode":"simulator"}`))
	req.Header.Add("Origin", "https://evil.example")
	req.Header.Add("Origin", "http://127.0.0.1:8080")
	rr = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rr, req)
	if rr.Code != http.StatusForbidden {
		t.Fatalf("expected 403 for duplicate Origin headers, got %d", rr.Code)
	}

	req = httptest.NewRequest("POST", "http://127.0.0.1:8080/api/calibration/baseline", strings.NewReader(`{"duration_sec":1}`))
	req.Header.Set("Origin", "http://localhost:8080")
	req.Header.Set("Sec-Fetch-Site", "same-origin")
	rr = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rr, req)
	if rr.Code != http.StatusOK {
		t.Fatalf("expected 200 for same-origin loopback request, got %d (%s)", rr.Code, rr.Body.String())
	}

	// 2b. DNS rebinding protection on loopback listener (GET, SSE, and POST with matching foreign Origin).
	for _, tc := range []struct {
		method string
		path   string
	}{
		{"GET", "/api/state"},
		{"GET", "/api/stream"},
		{"POST", "/api/source"},
	} {
		req = httptest.NewRequest(tc.method, "http://attacker.example:8080"+tc.path, strings.NewReader(`{"mode":"simulator"}`))
		req.Header.Set("Origin", "http://attacker.example:8080")
		rr = httptest.NewRecorder()
		srv.Handler().ServeHTTP(rr, req)
		if rr.Code != http.StatusForbidden {
			t.Fatalf("expected 403 for DNS rebinding %s %s, got %d", tc.method, tc.path, rr.Code)
		}
	}

	// 2c. Cross-site sensitive read probing blocked on /api/state, /api/stream, /api/recordings.
	for _, p := range []string{"/api/state", "/api/stream", "/api/recordings"} {
		req = httptest.NewRequest("GET", "http://127.0.0.1:8080"+p, nil)
		req.Header.Set("Sec-Fetch-Site", "cross-site")
		rr = httptest.NewRecorder()
		srv.Handler().ServeHTTP(rr, req)
		if rr.Code != http.StatusForbidden {
			t.Fatalf("expected 403 for cross-site GET %s, got %d", p, rr.Code)
		}
	}

	// 2d. Non-loopback LAN listener permits LAN Host headers.
	lanSrv, err := New(Config{
		ListenAddr:  "0.0.0.0:8080",
		DataDir:     t.TempDir(),
		InitialMode: model.SourceSimulator,
		BroadcastHz: 10,
	})
	if err != nil {
		t.Fatalf("failed to create LAN server: %v", err)
	}
	req = httptest.NewRequest("GET", "http://192.168.1.50:8080/api/health", nil)
	rr = httptest.NewRecorder()
	lanSrv.Handler().ServeHTTP(rr, req)
	if rr.Code != http.StatusOK {
		t.Fatalf("expected 200 on LAN listener for LAN Host, got %d", rr.Code)
	}

	// 3. Oversized request body (> 1 MiB) rejected with 413.
	huge := `{"label":"` + strings.Repeat("A", maxRequestBodyBytes+2048) + `"}`
	req = httptest.NewRequest("POST", "http://127.0.0.1:8080/api/recordings/start", strings.NewReader(huge))
	rr = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rr, req)
	if rr.Code != http.StatusRequestEntityTooLarge {
		t.Fatalf("expected 413 for oversized body, got %d", rr.Code)
	}

	// 4. Malicious interface names and invalid UDP addr rejected with 400.
	for _, bad := range []string{"../etc/passwd", "-help", "en0;id", "wlan0/../../etc", "too_long_interface_name"} {
		req = httptest.NewRequest("POST", "http://127.0.0.1:8080/api/source", strings.NewReader(`{"mode":"linux_iw","interface":"`+bad+`"}`))
		rr = httptest.NewRecorder()
		srv.Handler().ServeHTTP(rr, req)
		if rr.Code != http.StatusBadRequest {
			t.Fatalf("expected 400 for malicious interface %q, got %d", bad, rr.Code)
		}
	}
	req = httptest.NewRequest("POST", "http://127.0.0.1:8080/api/source", strings.NewReader(`{"mode":"udp_csi","udp_addr":"bad host:99999"}`))
	rr = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rr, req)
	if rr.Code != http.StatusBadRequest {
		t.Fatalf("expected 400 for invalid udp_addr, got %d", rr.Code)
	}

	// 5. Path traversal on recording replay blocked without leaking filesystem path.
	req = httptest.NewRequest("POST", "http://127.0.0.1:8080/api/recordings/replay", strings.NewReader(`{"name":"../floorplan.json"}`))
	rr = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rr, req)
	if rr.Code != http.StatusNotFound {
		t.Fatalf("expected 404 for recording traversal, got %d", rr.Code)
	}
	if strings.Contains(rr.Body.String(), tmpDir) {
		t.Fatalf("error leaked internal temp path: %s", rr.Body.String())
	}

	// 6. Out-of-range RSSI rejected on /api/ingest.
	req = httptest.NewRequest("POST", "http://127.0.0.1:8080/api/ingest", strings.NewReader(`{"bssid":"aa:bb:cc:11:22:33","rssi":-9999}`))
	rr = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rr, req)
	if rr.Code != http.StatusBadRequest {
		t.Fatalf("expected 400 for out-of-range RSSI, got %d", rr.Code)
	}

	// 7. Wall inference modes: default edge, SSRF protection, scoped worker CSP, and loopback mock LLM refine.
	req = httptest.NewRequest("GET", "http://127.0.0.1:8080/api/walls/config", nil)
	rr = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rr, req)
	if rr.Code != http.StatusOK || !strings.Contains(rr.Body.String(), `"mode":"edge"`) {
		t.Fatalf("expected default wall inference mode=edge, got %d %s", rr.Code, rr.Body.String())
	}

	// Reject non-loopback SSRF endpoints.
	for _, badEP := range []string{
		"http://169.254.169.254:80",
		"http://evil.example:1234",
		"https://127.0.0.1:1234",
		"http://127.0.0.1:8080/api/floorplan",
	} {
		req = httptest.NewRequest("POST", "http://127.0.0.1:8080/api/walls/config", strings.NewReader(`{"mode":"local_llm","local_endpoint":"`+badEP+`"}`))
		rr = httptest.NewRecorder()
		srv.Handler().ServeHTTP(rr, req)
		if rr.Code != http.StatusBadRequest {
			t.Fatalf("expected 400 for non-loopback/invalid endpoint %q, got %d", badEP, rr.Code)
		}
	}

	// Cross-site GET probes on /api/walls/* blocked with 403.
	for _, p := range []string{"/api/walls/config", "/api/walls/context"} {
		req = httptest.NewRequest("GET", "http://127.0.0.1:8080"+p, nil)
		req.Header.Set("Sec-Fetch-Site", "cross-site")
		rr = httptest.NewRecorder()
		srv.Handler().ServeHTTP(rr, req)
		if rr.Code != http.StatusForbidden {
			t.Fatalf("expected 403 for cross-site GET %s, got %d", p, rr.Code)
		}
	}

	// Worker script is blocked (403) with strict CSP in edge mode and served with scoped CSP in browser_llm mode while / stays strict.
	req = httptest.NewRequest("GET", "http://127.0.0.1:8080/llm-worker.js", nil)
	rr = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rr, req)
	if rr.Code != http.StatusForbidden || strings.Contains(rr.Header().Get("Content-Security-Policy"), "huggingface") {
		t.Fatalf("expected 403 and strict CSP for /llm-worker.js in edge mode, got %d %q", rr.Code, rr.Header().Get("Content-Security-Policy"))
	}

	req = httptest.NewRequest("POST", "http://127.0.0.1:8080/api/walls/config", strings.NewReader(`{"mode":"browser_llm"}`))
	rr = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rr, req)
	if rr.Code != http.StatusOK {
		t.Fatalf("failed enabling browser_llm mode: %d %s", rr.Code, rr.Body.String())
	}

	req = httptest.NewRequest("GET", "http://127.0.0.1:8080/llm-worker.js", nil)
	rr = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rr, req)
	if !strings.Contains(rr.Header().Get("Content-Security-Policy"), "huggingface.co") {
		t.Fatalf("expected scoped CDN worker CSP, got %q", rr.Header().Get("Content-Security-Policy"))
	}

	// Main HTML page MUST remain strictly script-src 'self'; connect-src 'self'.
	req = httptest.NewRequest("GET", "http://127.0.0.1:8080/", nil)
	rr = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rr, req)
	if strings.Contains(rr.Header().Get("Content-Security-Policy"), "huggingface") {
		t.Fatalf("main page CSP must never allow external hosts: %q", rr.Header().Get("Content-Security-Policy"))
	}

	// Unsupported browser_model rejected with 400.
	req = httptest.NewRequest("POST", "http://127.0.0.1:8080/api/walls/config", strings.NewReader(`{"mode":"browser_llm","browser_model":"evil-untrusted-model"}`))
	rr = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rr, req)
	if rr.Code != http.StatusBadRequest {
		t.Fatalf("expected 400 for unsupported browser_model, got %d", rr.Code)
	}

	// Malformed JSON, trailing JSON smuggling, and oversized (>1 MiB) bodies rejected with 400 / 413.
	if IsLoopbackListenAddr("192.168.1.50:8080") || !IsLoopbackListenAddr("127.0.0.1:8080") || !IsLoopbackListenAddr("[::1]:8080") {
		t.Fatalf("IsLoopbackListenAddr classification error")
	}
	req = httptest.NewRequest("POST", "http://127.0.0.1:8080/api/source", strings.NewReader(`{"mode":"simulator"}{"evil":1}`))
	rr = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rr, req)
	if rr.Code != http.StatusBadRequest {
		t.Fatalf("expected 400 for trailing JSON object smuggling, got %d", rr.Code)
	}
	for _, optPath := range []string{"/api/calibration/baseline", "/api/recordings/start"} {
		req = httptest.NewRequest("POST", "http://127.0.0.1:8080"+optPath, strings.NewReader(`{bad json`))
		rr = httptest.NewRecorder()
		srv.Handler().ServeHTTP(rr, req)
		if rr.Code != http.StatusBadRequest {
			t.Fatalf("expected 400 for malformed JSON on %s, got %d", optPath, rr.Code)
		}
	}
	req = httptest.NewRequest("POST", "http://127.0.0.1:8080/api/calibration/baseline", nil)
	rr = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rr, req)
	if rr.Code != http.StatusOK {
		t.Fatalf("expected 200 for empty body on /api/calibration/baseline, got %d", rr.Code)
	}
	for _, path := range []string{"/api/walls/llm/test", "/api/walls/llm/refine"} {
		req = httptest.NewRequest("POST", "http://127.0.0.1:8080"+path, strings.NewReader(`{bad json`))
		rr = httptest.NewRecorder()
		srv.Handler().ServeHTTP(rr, req)
		if rr.Code != http.StatusBadRequest {
			t.Fatalf("expected 400 for malformed JSON on %s, got %d", path, rr.Code)
		}
		hugeBody := `{"local_endpoint":"` + strings.Repeat("a", maxRequestBodyBytes+1024) + `"}`
		req = httptest.NewRequest("POST", "http://127.0.0.1:8080"+path, strings.NewReader(hugeBody))
		rr = httptest.NewRecorder()
		srv.Handler().ServeHTTP(rr, req)
		if rr.Code != http.StatusRequestEntityTooLarge {
			t.Fatalf("expected 413 for oversized body on %s, got %d", path, rr.Code)
		}
	}

	// Single-flight concurrency guard returns 429 when a refinement is already active.
	srv.llmRefineInflight.Store(true)
	req = httptest.NewRequest("POST", "http://127.0.0.1:8080/api/walls/llm/refine", strings.NewReader(`{}`))
	rr = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rr, req)
	srv.llmRefineInflight.Store(false)
	if rr.Code != http.StatusTooManyRequests {
		t.Fatalf("expected 429 for concurrent llm/refine, got %d", rr.Code)
	}

	// Browser LLM refined walls endpoint applies guardrails cleanly.
	req = httptest.NewRequest("POST", "http://127.0.0.1:8080/api/walls/refined", strings.NewReader(`{"source":"browser_llm","model":"Qwen2.5-3B","walls":[{"x1":1.0,"y1":1.0,"x2":5.0,"y2":1.0,"kind":"boundary","material":"drywall","confidence":0.86}]}`))
	rr = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rr, req)
	if rr.Code != http.StatusOK || !strings.Contains(rr.Body.String(), `"accepted":1`) {
		t.Fatalf("POST /api/walls/refined failed: %d %s", rr.Code, rr.Body.String())
	}

	// Mock local loopback OpenAI-compatible server test for /api/walls/llm/test and /api/walls/llm/refine
	// (skipped only when the execution sandbox blocks loopback TCP connect).
	if ln, lnErr := net.Listen("tcp", "127.0.0.1:0"); lnErr == nil {
		mockLLM := httptest.NewUnstartedServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			w.Header().Set("Content-Type", "application/json")
			if r.URL.Path == "/v1/models" {
				_, _ = w.Write([]byte(`{"data":[{"id":"qwen2.5-3b-instruct"}]}`))
				return
			}
			_, _ = w.Write([]byte(`{"model":"qwen2.5-3b-instruct","choices":[{"message":{"content":"{\"walls\":[{\"x1\":2.0,\"y1\":1.5,\"x2\":7.0,\"y2\":1.5,\"kind\":\"boundary\",\"material\":\"concrete\",\"confidence\":0.9}]}"}}]}`))
		}))
		mockLLM.Listener = ln
		mockLLM.Start()
		defer mockLLM.Close()

		if conn, dialErr := net.DialTimeout("tcp", ln.Addr().String(), 300*time.Millisecond); dialErr == nil {
			_ = conn.Close()
			req = httptest.NewRequest("POST", "http://127.0.0.1:8080/api/walls/config", strings.NewReader(`{"mode":"local_llm","local_endpoint":"`+mockLLM.URL+`","local_model":"qwen2.5-3b-instruct"}`))
			rr = httptest.NewRecorder()
			srv.Handler().ServeHTTP(rr, req)
			if rr.Code != http.StatusOK {
				t.Fatalf("set local_llm config failed: %d %s", rr.Code, rr.Body.String())
			}

			req = httptest.NewRequest("POST", "http://127.0.0.1:8080/api/walls/llm/test", strings.NewReader(`{"local_endpoint":"`+mockLLM.URL+`"}`))
			rr = httptest.NewRecorder()
			srv.Handler().ServeHTTP(rr, req)
			if rr.Code != http.StatusOK || !strings.Contains(rr.Body.String(), "qwen2.5-3b-instruct") {
				t.Fatalf("llm test failed: %d %s", rr.Code, rr.Body.String())
			}

			req = httptest.NewRequest("POST", "http://127.0.0.1:8080/api/walls/llm/refine", strings.NewReader(`{"local_endpoint":"`+mockLLM.URL+`","local_model":"qwen2.5-3b-instruct"}`))
			rr = httptest.NewRecorder()
			srv.Handler().ServeHTTP(rr, req)
			if rr.Code != http.StatusOK || !strings.Contains(rr.Body.String(), `"accepted":1`) || !strings.Contains(rr.Body.String(), "concrete") {
				t.Fatalf("llm refine failed: %d %s", rr.Code, rr.Body.String())
			}
		}
	}
}

func TestServerPass6SecurityRegressions(t *testing.T) {
	srv, err := New(Config{
		ListenAddr:  "127.0.0.1:8080",
		DataDir:     t.TempDir(),
		InitialMode: model.SourceSimulator,
		BroadcastHz: 10,
	})
	if err != nil {
		t.Fatalf("New server failed: %v", err)
	}
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	srv.StartBackground(ctx)

	// 1. Cross-site GET /api/health and HEAD /api/state must be blocked with 403.
	for _, tc := range []struct{ method, path string }{
		{"GET", "/api/health"},
		{"HEAD", "/api/state"},
		{"HEAD", "/api/health"},
	} {
		req := httptest.NewRequest(tc.method, "http://127.0.0.1:8080"+tc.path, nil)
		req.Header.Set("Sec-Fetch-Site", "cross-site")
		rr := httptest.NewRecorder()
		srv.Handler().ServeHTTP(rr, req)
		if rr.Code != http.StatusForbidden {
			t.Fatalf("expected 403 for cross-site %s %s, got %d", tc.method, tc.path, rr.Code)
		}
	}

	// 2. Empty Sec-Fetch-Site fails closed; bracketed non-IPv6 Host rejected.
	req := httptest.NewRequest("GET", "http://127.0.0.1:8080/api/state", nil)
	req.Header.Set("Sec-Fetch-Site", "")
	rr := httptest.NewRecorder()
	srv.Handler().ServeHTTP(rr, req)
	if rr.Code != http.StatusForbidden {
		t.Fatalf("expected 403 for empty Sec-Fetch-Site, got %d", rr.Code)
	}

	req = httptest.NewRequest("GET", "http://127.0.0.1:8080/api/state", nil)
	req.Host = "[127.0.0.1]:8080"
	rr = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rr, req)
	if rr.Code != http.StatusForbidden {
		t.Fatalf("expected 403 for bracketed non-IPv6 Host, got %d", rr.Code)
	}

	// 3. Mode gates (409 Conflict), self-port SSRF loop block (400), shared single-flight (429).
	req = httptest.NewRequest("POST", "http://127.0.0.1:8080/api/walls/refined", strings.NewReader(`{"source":"browser_llm","walls":[]}`))
	rr = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rr, req)
	if rr.Code != http.StatusConflict {
		t.Fatalf("expected 409 for /api/walls/refined in edge mode, got %d", rr.Code)
	}

	req = httptest.NewRequest("POST", "http://127.0.0.1:8080/api/walls/llm/test", strings.NewReader(`{"local_endpoint":"http://127.0.0.1:8080"}`))
	rr = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rr, req)
	if rr.Code != http.StatusBadRequest {
		t.Fatalf("expected 400 for LLM probe targeting WaveMap own port, got %d", rr.Code)
	}

	req = httptest.NewRequest("POST", "http://127.0.0.1:8080/api/walls/llm/test", strings.NewReader(`{"local_endpoint":"http://127.0.0.1:1234"}`))
	rr = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rr, req)
	if rr.Code != http.StatusConflict {
		t.Fatalf("expected 409 for /api/walls/llm/test in edge mode, got %d", rr.Code)
	}

	srv.llmRefineInflight.Store(true)
	req = httptest.NewRequest("POST", "http://127.0.0.1:8080/api/walls/llm/test", strings.NewReader(`{"local_endpoint":"http://127.0.0.1:1234"}`))
	rr = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rr, req)
	srv.llmRefineInflight.Store(false)
	if rr.Code != http.StatusTooManyRequests {
		t.Fatalf("expected 429 for concurrent llm/test, got %d", rr.Code)
	}

	// 4. Ephemeral loopback listen address detection (:0) and explicit LAN IP Host enforcement.
	if !IsLoopbackListenAddr("127.0.0.1:0") || !IsLoopbackListenAddr("[::1]:0") || !IsLoopbackListenAddr("localhost:0") {
		t.Fatalf("IsLoopbackListenAddr must accept ephemeral :0 loopback addresses")
	}
	lanSrv, err := New(Config{
		ListenAddr:  "192.168.1.50:8080",
		DataDir:     t.TempDir(),
		InitialMode: model.SourceSimulator,
		BroadcastHz: 10,
	})
	if err != nil {
		t.Fatalf("explicit LAN server failed: %v", err)
	}
	req = httptest.NewRequest("GET", "http://192.168.1.50:8080/api/health", nil)
	rr = httptest.NewRecorder()
	lanSrv.Handler().ServeHTTP(rr, req)
	if rr.Code != http.StatusOK {
		t.Fatalf("expected 200 on explicit LAN listener for matching IP Host, got %d", rr.Code)
	}
	req = httptest.NewRequest("GET", "http://attacker.example:8080/api/health", nil)
	rr = httptest.NewRecorder()
	lanSrv.Handler().ServeHTTP(rr, req)
	if rr.Code != http.StatusForbidden {
		t.Fatalf("expected 403 on explicit LAN listener for foreign Host, got %d", rr.Code)
	}

	// 5. parseProposedWallsBytes must drop entries missing explicit coordinates (no silent 0.0 default)
	// and stripThinkBlocks must scale linearly on repeated tags.
	walls, parseErr := parseProposedWallsBytes([]byte(`{"walls":[{"x1":1.0,"y1":1.0,"x2":5.0},{"x1":1.0,"y1":1.0,"x2":5.0,"y2":1.0}]}`))
	if parseErr != nil || len(walls) != 1 {
		t.Fatalf("expected exactly 1 wall with all 4 coordinates, got err=%v len=%d", parseErr, len(walls))
	}
	repeated := strings.Repeat("<think>x</think>", 10000) + `{"walls":[]}`
	if got := stripThinkBlocks(repeated); got != `{"walls":[]}` {
		t.Fatalf("stripThinkBlocks mismatch: %q", got)
	}
}
