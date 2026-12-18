package server

import (
	"bytes"
	"context"
	"encoding/json"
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
}
