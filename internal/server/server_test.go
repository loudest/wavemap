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
	req := httptest.NewRequest("GET", "/", nil)
	rr := httptest.NewRecorder()
	srv.Handler().ServeHTTP(rr, req)
	if rr.Code != http.StatusOK || !strings.Contains(rr.Body.String(), "WaveMap") {
		t.Fatalf("expected embedded HTML on /, got status=%d", rr.Code)
	}

	// 2. GET /api/state returns floorplan and live telemetry
	req = httptest.NewRequest("GET", "/api/state", nil)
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
	req = httptest.NewRequest("POST", "/api/fingerprints", fpBody)
	rr = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rr, req)
	if rr.Code != http.StatusOK {
		t.Fatalf("POST /api/fingerprints failed: %d %s", rr.Code, rr.Body.String())
	}

	// 4. POST /api/ingest accepts external CSI/RSSI JSON
	ingestBody := bytes.NewBufferString(`{"source_node":"node-west","bssid":"aa:bb:cc:11:22:01","rssi":-58.5,"csi":[20,21,22,23]}`)
	req = httptest.NewRequest("POST", "/api/ingest", ingestBody)
	rr = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rr, req)
	if rr.Code != http.StatusAccepted {
		t.Fatalf("POST /api/ingest failed: %d %s", rr.Code, rr.Body.String())
	}

	// 5. GET /api/stream emits an initial SSE data event
	streamCtx, streamCancel := context.WithTimeout(context.Background(), 200*time.Millisecond)
	defer streamCancel()
	req = httptest.NewRequest("GET", "/api/stream", nil).WithContext(streamCtx)
	rr = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rr, req)
	if !strings.HasPrefix(rr.Body.String(), "data: {") {
		t.Fatalf("expected SSE data payload, got: %q", rr.Body.String())
	}
}
