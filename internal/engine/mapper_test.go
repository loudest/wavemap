package engine

import (
	"encoding/json"
	"fmt"
	"math"
	"strings"
	"testing"
	"time"

	"wavemap/internal/model"
	"wavemap/internal/rfmath"
)

func sampleFloorplan() model.Floorplan {
	return model.Floorplan{
		Name:    "Test Floorplan",
		WidthM:  10,
		HeightM: 8,
		Rooms: []model.Room{
			{ID: "r1", Name: "Living Room", X: 0, Y: 0, W: 5, H: 8},
			{ID: "r2", Name: "Office", X: 5, Y: 0, W: 5, H: 8},
		},
		Walls: []model.Wall{
			{ID: "w1", X1: 5, Y1: 0, X2: 5, Y2: 8, Material: "concrete", AttenuationDB: 10.0},
		},
		Anchors: []model.Anchor{
			{ID: "ap1", Label: "AP-West", Role: "ap", BSSID: "aa:bb:cc:00:00:01", X: 1, Y: 1, TxPower1m: -38},
			{ID: "ap2", Label: "AP-East", Role: "ap", BSSID: "aa:bb:cc:00:00:02", X: 9, Y: 1, TxPower1m: -38},
			{ID: "rx1", Label: "Node-South", Role: "sensor", NodeID: "node-1", X: 5, Y: 7},
			{ID: "rx2", Label: "Node-West", Role: "sensor", NodeID: "node-2", X: 1, Y: 7},
		},
		Calibration: model.CalibrationConfig{
			PathLossExponent: 2.6,
			DefaultTxPower1m: -38,
			MotionThreshold:  0.25,
			BaselineAlpha:    0.01,
			GridResolutionM:  0.5,
		},
	}
}

func TestWallAttenuationAndPathLoss(t *testing.T) {
	fp := sampleFloorplan()
	loss := rfmath.WallAttenuationAlongRay(1, 4, 9, 4, fp.Walls)
	if loss != 10.0 {
		t.Fatalf("expected 10 dB wall loss crossing x=5, got %v", loss)
	}
	noLoss := rfmath.WallAttenuationAlongRay(1, 2, 4, 6, fp.Walls)
	if noLoss != 0 {
		t.Fatalf("expected 0 dB loss within same room, got %v", noLoss)
	}
	d := rfmath.EstimateDistanceM(-38, -38, 2.6)
	if d < 0.99 || d > 1.01 {
		t.Fatalf("expected ~1m at reference TxPower, got %v", d)
	}
}

func TestRTIMotionDetectionAndRoomOccupancy(t *testing.T) {
	m := NewMapper(sampleFloorplan())
	t0 := time.Now()

	// Feed calm baseline frames first.
	for i := 0; i < 10; i++ {
		m.ProcessFrame(model.SignalFrame{
			Timestamp:  t0.Add(time.Duration(i*100) * time.Millisecond),
			SourceMode: model.SourceSimulator,
			Samples: []model.SignalSample{
				{SourceNode: "node-1", BSSID: "aa:bb:cc:00:00:01", SSID: "AP-West", RSSI: -54, CSI: []float64{20, 22, 21, 20}},
				{SourceNode: "node-2", BSSID: "aa:bb:cc:00:00:01", SSID: "AP-West", RSSI: -52, CSI: []float64{24, 25, 24, 23}},
				{SourceNode: "node-1", BSSID: "aa:bb:cc:00:00:02", SSID: "AP-East", RSSI: -55, CSI: []float64{19, 20, 20, 21}},
			},
		})
	}
	calmSnap := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	if calmSnap.MotionState != "calm" {
		t.Fatalf("expected calm baseline state, got %q (index=%.3f)", calmSnap.MotionState, calmSnap.MotionIndex)
	}

	// Inject body perturbation on the two Living Room links (node-1 & node-2 to AP-West).
	for i := 10; i < 20; i++ {
		delta := -7.5
		if i%2 == 0 {
			delta = -4.0
		}
		m.ProcessFrame(model.SignalFrame{
			Timestamp:  t0.Add(time.Duration(i*100) * time.Millisecond),
			SourceMode: model.SourceSimulator,
			Samples: []model.SignalSample{
				{SourceNode: "node-1", BSSID: "aa:bb:cc:00:00:01", SSID: "AP-West", RSSI: -54 + delta, CSI: []float64{11, 29, 13, 27}},
				{SourceNode: "node-2", BSSID: "aa:bb:cc:00:00:01", SSID: "AP-West", RSSI: -52 + delta, CSI: []float64{14, 32, 12, 31}},
				{SourceNode: "node-1", BSSID: "aa:bb:cc:00:00:02", SSID: "AP-East", RSSI: -55, CSI: []float64{19, 20, 20, 21}},
			},
		})
	}
	activeSnap := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	if activeSnap.MotionState != "active" {
		t.Fatalf("expected active motion state, got %q (index=%.3f)", activeSnap.MotionState, activeSnap.MotionIndex)
	}
	if len(activeSnap.Targets) == 0 {
		t.Fatalf("expected at least 1 tracked RTI target")
	}
	if activeSnap.Targets[0].RoomName != "Living Room" {
		t.Fatalf("expected target in Living Room, got %q at (%.2f, %.2f)", activeSnap.Targets[0].RoomName, activeSnap.Targets[0].X, activeSnap.Targets[0].Y)
	}
}

func TestFingerprintKNNLocalization(t *testing.T) {
	fp := sampleFloorplan()
	// Remove sensors so only single-node active localization applies.
	fp.Anchors = fp.Anchors[:2]
	fp.Fingerprints = []model.Fingerprint{
		{ID: "f1", X: 2, Y: 4, MeanRSSI: -52, Signals: map[string]float64{"aa:bb:cc:00:00:01": -44, "aa:bb:cc:00:00:02": -68}},
		{ID: "f2", X: 8, Y: 4, MeanRSSI: -52, Signals: map[string]float64{"aa:bb:cc:00:00:01": -69, "aa:bb:cc:00:00:02": -43}},
	}
	m := NewMapper(fp)
	m.ProcessFrame(model.SignalFrame{
		Timestamp: time.Now(),
		Samples: []model.SignalSample{
			{SourceNode: "local", BSSID: "aa:bb:cc:00:00:01", RSSI: -68},
			{SourceNode: "local", BSSID: "aa:bb:cc:00:00:02", RSSI: -44},
		},
	})
	snap := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	if len(snap.Targets) != 1 || snap.Targets[0].Method != "knn" {
		t.Fatalf("expected 1 knn target, got %+v", snap.Targets)
	}
	if snap.Targets[0].RoomName != "Office" {
		t.Fatalf("expected k-NN target in Office (near x=8), got %+v", snap.Targets[0])
	}
}

func TestMeshOffKeepsPrimaryRouterAnd10mTrailRetention(t *testing.T) {
	m := NewMapper(sampleFloorplan())
	t0 := time.Now()

	m.ProcessFrame(model.SignalFrame{
		Timestamp:  t0,
		SourceMode: model.SourceMacOSWifi,
		Samples: []model.SignalSample{
			{SourceNode: "local", BSSID: "mac:en0:connected", SSID: "HomeWiFi (connected)", Channel: 36, FreqMHz: 5180, RSSI: -46},
			{SourceNode: "local", BSSID: "mac:en0:ch44:01", SSID: "AP-Ch44", Channel: 44, FreqMHz: 5220, RSSI: -58},
			{SourceNode: "local", BSSID: "mac:en0:ch1:02", SSID: "AP-Ch1", Channel: 1, FreqMHz: 2412, RSSI: -72},
		},
	})
	snapOn := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	if !snapOn.AutoMesh {
		t.Fatalf("expected AutoMesh=true by default")
	}
	if len(snapOn.MeshNodes) < 2 {
		t.Fatalf("expected multiple mesh nodes when auto_mesh=true, got %d", len(snapOn.MeshNodes))
	}

	// Turning Mesh Auto-Mapper OFF should still keep the single primary connected router mapped.
	off := false
	m.UpdateMeshConfig(&off, nil, nil, "", "")
	snapOff := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	if snapOff.AutoMesh {
		t.Fatalf("expected AutoMesh=false after toggle")
	}
	if len(snapOff.MeshNodes) != 1 || !snapOff.MeshNodes[0].IsPrimary {
		t.Fatalf("expected exactly 1 primary router when auto_mesh=false, got %+v", snapOff.MeshNodes)
	}

	// Archived departed target trail should persist for up to 10 minutes, then expire past 10 minutes.
	m.mu.Lock()
	m.fadedTrails = append(m.fadedTrails, fadedTrail{
		id:    "target-1",
		label: "Target 1",
		x:     4.0,
		y:     3.5,
		z:     1.2,
		layer: "room",
		trail: []model.Point2D{
			{X: 2.0, Y: 2.0, TS: t0.Add(-5 * time.Minute).UnixMilli()},
			{X: 4.0, Y: 3.5, TS: t0.Add(-4 * time.Minute).UnixMilli()},
		},
	})
	m.mu.Unlock()

	snapKeep := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	foundArchived := false
	for _, tg := range snapKeep.Targets {
		if tg.ID == "target-1" && !tg.Active && len(tg.Trail) == 2 {
			foundArchived = true
		}
	}
	if !foundArchived {
		t.Fatalf("expected archived trail within 10m to remain visible, got %+v", snapKeep.Targets)
	}

	// Expire the archived trail past 10 minutes.
	m.mu.Lock()
	m.fadedTrails[0].trail[0].TS = t0.Add(-12 * time.Minute).UnixMilli()
	m.fadedTrails[0].trail[1].TS = t0.Add(-11 * time.Minute).UnixMilli()
	m.mu.Unlock()

	snapExpired := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	for _, tg := range snapExpired.Targets {
		if tg.ID == "target-1" {
			t.Fatalf("expected trail older than 10m to disappear, got %+v", tg)
		}
	}
}

func TestRSSIOnlySingleLinkAndMeshMovementCreatesTarget(t *testing.T) {
	fp := model.Floorplan{
		Name:    "Single Room",
		WidthM:  10,
		HeightM: 8,
		Rooms:   []model.Room{{ID: "rm-main", Name: "Current Room", X: 0.4, Y: 0.4, W: 9.2, H: 7.2}},
		Calibration: model.CalibrationConfig{
			PathLossExponent: 2.65,
			DefaultTxPower1m: -38,
			MotionThreshold:  0.26,
			BaselineAlpha:    0.008,
			GridResolutionM:  0.4,
		},
	}
	m := NewMapper(fp)
	t0 := time.Now()

	for i := 0; i < 8; i++ {
		jitter := 0.0
		if i%2 == 1 {
			jitter = -0.5
		}
		m.ProcessFrame(model.SignalFrame{
			Timestamp:  t0.Add(time.Duration(i*250) * time.Millisecond),
			SourceMode: model.SourceLinuxIW,
			Interface:  "wlp0s20f3",
			Samples: []model.SignalSample{
				{SourceNode: "local", BSSID: "5a:04:4f:23:ff:4d", SSID: "loudest (connected)", Channel: 161, FreqMHz: 5805, RSSI: -44.0 + jitter},
				{SourceNode: "local", BSSID: "5a:04:4f:53:ff:4c", SSID: "applicant", Channel: 2, FreqMHz: 2417, RSSI: -41.0},
				{SourceNode: "local", BSSID: "2a:64:1f:10:bb:2d", SSID: "Soundbar", Channel: 161, FreqMHz: 5805, RSSI: -55.0},
			},
		})
	}
	calm := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	if calm.MotionState != "calm" || len(calm.Targets) != 0 {
		t.Fatalf("expected calm with 0 targets, got state=%q targets=%+v", calm.MotionState, calm.Targets)
	}

	for i := 8; i < 16; i++ {
		drop := -3.5
		if i%2 == 1 {
			drop = -6.0
		}
		m.ProcessFrame(model.SignalFrame{
			Timestamp:  t0.Add(time.Duration(i*250) * time.Millisecond),
			SourceMode: model.SourceLinuxIW,
			Interface:  "wlp0s20f3",
			Samples: []model.SignalSample{
				{SourceNode: "local", BSSID: "5a:04:4f:23:ff:4d", SSID: "loudest (connected)", Channel: 161, FreqMHz: 5805, RSSI: -44.0 + drop},
			},
		})
	}
	activeMesh := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	if activeMesh.MotionState != "active" || len(activeMesh.Targets) == 0 {
		t.Fatalf("expected active target with auto_mesh=true, got state=%q targets=%+v", activeMesh.MotionState, activeMesh.Targets)
	}

	off := false
	m.UpdateMeshConfig(&off, nil, nil, "", "")
	for i := 16; i < 24; i++ {
		drop := -4.0
		if i%2 == 1 {
			drop = -6.5
		}
		m.ProcessFrame(model.SignalFrame{
			Timestamp:  t0.Add(time.Duration(i*250) * time.Millisecond),
			SourceMode: model.SourceLinuxIW,
			Interface:  "wlp0s20f3",
			Samples: []model.SignalSample{
				{SourceNode: "local", BSSID: "5a:04:4f:23:ff:4d", SSID: "loudest (connected)", Channel: 161, FreqMHz: 5805, RSSI: -44.0 + drop},
			},
		})
	}
	activeSingle := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	if len(activeSingle.Links) != 1 || activeSingle.MotionState != "active" || len(activeSingle.Targets) == 0 {
		t.Fatalf("expected active target with auto_mesh=false (1 link), got links=%d state=%q targets=%+v", len(activeSingle.Links), activeSingle.MotionState, activeSingle.Targets)
	}
}

func TestUnmappedNeighborSpikeDoesNotTriggerFalseActiveOrBlockMacOSTracking(t *testing.T) {
	m := NewMapper(sampleFloorplan())
	// Cap mapped mesh nodes to 7 so distant AP #8 remains unmapped for this test.
	cap7 := 7
	m.UpdateMeshConfig(nil, &cap7, nil, "", "")
	t0 := time.Now()

	base := []model.SignalSample{
		{SourceNode: "local", BSSID: "mac:en0:connected:ch161", SSID: "loudest (connected)", Channel: 161, FreqMHz: 5805, RSSI: -36},
		{SourceNode: "local", BSSID: "mac:ch10:1", SSID: "AP Ch10", Channel: 10, FreqMHz: 2457, RSSI: -45},
		{SourceNode: "local", BSSID: "mac:ch100:1", SSID: "AP Ch100", Channel: 100, FreqMHz: 5500, RSSI: -49},
		{SourceNode: "local", BSSID: "mac:ch7:1", SSID: "AP Ch7", Channel: 7, FreqMHz: 2442, RSSI: -52},
		{SourceNode: "local", BSSID: "mac:ch64:1", SSID: "AP Ch64", Channel: 64, FreqMHz: 5320, RSSI: -55},
		{SourceNode: "local", BSSID: "mac:ch153:1", SSID: "AP Ch153", Channel: 153, FreqMHz: 5765, RSSI: -58},
		{SourceNode: "local", BSSID: "mac:ch36:1", SSID: "AP Ch36", Channel: 36, FreqMHz: 5180, RSSI: -60},
		{SourceNode: "local", BSSID: "mac:distant:99", SSID: "AP Ch1 #9", Channel: 1, FreqMHz: 2412, RSSI: -84},
	}
	for i := 0; i < 6; i++ {
		m.ProcessFrame(model.SignalFrame{
			Timestamp:  t0.Add(time.Duration(i*250) * time.Millisecond),
			SourceMode: model.SourceMacOSWifi,
			Interface:  "en0",
			Samples:    append([]model.SignalSample(nil), base...),
		})
	}

	// Spike only the unmapped distant street AP (#8) by 22 dB; room must stay calm.
	spiked := base[7]
	spiked.RSSI = -62
	m.ProcessFrame(model.SignalFrame{
		Timestamp:  t0.Add(1750 * time.Millisecond),
		SourceMode: model.SourceMacOSWifi,
		Interface:  "en0",
		Samples:    []model.SignalSample{base[0], spiked},
	})
	calm := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	if calm.MotionState != "calm" || len(calm.Targets) != 0 {
		t.Fatalf("unmapped distant AP should not trigger active state, got state=%q targets=%+v", calm.MotionState, calm.Targets)
	}

	// Walk across the connected macOS link at 4 Hz -> active target must spawn.
	for i := 0; i < 8; i++ {
		dip := -4.0
		if i%2 == 1 {
			dip = -6.0
		}
		conn := base[0]
		conn.RSSI = -36 + dip
		m.ProcessFrame(model.SignalFrame{
			Timestamp:  t0.Add(time.Duration(2000+i*250) * time.Millisecond),
			SourceMode: model.SourceMacOSWifi,
			Interface:  "en0",
			Samples:    []model.SignalSample{conn},
		})
	}
	walking := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	if walking.MotionState != "active" || len(walking.Targets) == 0 {
		t.Fatalf("expected active tracked target during macOS 4 Hz walking, got state=%q targets=%+v", walking.MotionState, walking.Targets)
	}
}

func Test24GHzWiFi4AndWiFi7MLOTrackingAndDistance(t *testing.T) {
	m := NewMapper(sampleFloorplan())
	t0 := time.Now()

	for i := 0; i < 8; i++ {
		jitter := 0.0
		if i%2 == 1 {
			jitter = -0.5
		}
		m.ProcessFrame(model.SignalFrame{
			Timestamp:  t0.Add(time.Duration(i*250) * time.Millisecond),
			SourceMode: model.SourceMacOSWifi,
			Interface:  "en0",
			Samples: []model.SignalSample{
				{SourceNode: "local", BSSID: "mac:en0:connected:2g:ch6", SSID: "Home24 (connected)", Channel: 6, FreqMHz: 2437, WiFiGen: "Wi-Fi 4", RSSI: -37.5 + jitter},
				{SourceNode: "local", BSSID: "24:a4:3c:10:22:02", SSID: "Home24", Channel: 36, FreqMHz: 5180, WiFiGen: "Wi-Fi 7", RSSI: -44.0},
			},
		})
	}
	calm := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	if calm.MotionState != "calm" || len(calm.Targets) != 0 {
		t.Fatalf("expected calm with 0 targets on 2.4GHz idle jitter, got state=%q targets=%+v", calm.MotionState, calm.Targets)
	}
	if len(calm.MeshNodes) != 2 || calm.MeshNodes[0].Band != "2.4GHz" || calm.MeshNodes[0].WiFiGen != "Wi-Fi 4" || calm.MeshNodes[1].WiFiGen != "Wi-Fi 7" {
		t.Fatalf("unexpected dual-band Wi-Fi 4/7 mesh nodes: %+v", calm.MeshNodes)
	}
	diff := calm.MeshNodes[0].EstDistanceM - calm.MeshNodes[1].EstDistanceM
	if diff < -0.2 || diff > 0.2 {
		t.Fatalf("expected Friis-calibrated 2.4GHz and 5GHz distances to match: %.1f vs %.1f", calm.MeshNodes[0].EstDistanceM, calm.MeshNodes[1].EstDistanceM)
	}

	for i := 8; i < 16; i++ {
		dip := -2.5
		if i%2 == 1 {
			dip = -3.5
		}
		m.ProcessFrame(model.SignalFrame{
			Timestamp:  t0.Add(time.Duration(i*250) * time.Millisecond),
			SourceMode: model.SourceMacOSWifi,
			Interface:  "en0",
			Samples: []model.SignalSample{
				{SourceNode: "local", BSSID: "mac:en0:connected:2g:ch6", SSID: "Home24 (connected)", Channel: 6, FreqMHz: 2437, WiFiGen: "Wi-Fi 4", RSSI: -37.5 + dip},
			},
		})
	}
	walk := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	if walk.MotionState != "active" || len(walk.Targets) == 0 {
		t.Fatalf("expected active target on 2.4 GHz Wi-Fi 4 walking dip, got state=%q targets=%+v", walk.MotionState, walk.Targets)
	}
}

func synthTwoRoomFrame(ts time.Time, fp model.Floorplan, walkers [][3]float64, phase float64) model.SignalFrame {
	var aps, sensors []model.Anchor
	for _, a := range fp.Anchors {
		if a.Role == "sensor" {
			sensors = append(sensors, a)
		} else {
			aps = append(aps, a)
		}
	}
	var samples []model.SignalSample
	for ai, ap := range aps {
		for si, rx := range sensors {
			d := rfmath.Dist(ap.X, ap.Y, rx.X, rx.Y)
			wloss := rfmath.WallAttenuationAlongRay(ap.X, ap.Y, rx.X, rx.Y, fp.Walls)
			rssi := rfmath.PredictRSSI(ap.TxPower1m, fp.Calibration.PathLossExponent, d, wloss)
			bodyDrop := 0.0
			doppler := 0.0
			for _, w := range walkers {
				ex := rfmath.FresnelExcessPath(ap.X, ap.Y, rx.X, rx.Y, w[0], w[1])
				inf := math.Exp(-ex / 0.30)
				if inf > 0.05 && w[2] > 0.05 {
					bodyDrop += inf * (5.5 + 2.0*math.Abs(math.Sin(phase+float64(ai+si))))
					doppler += inf * w[2]
				}
			}
			rssi = rfmath.Clamp(rssi-bodyDrop, -98, -20)
			csi := make([]float64, 8)
			for k := 0; k < 8; k++ {
				base := 22.0 + float64(k)*0.4
				dynMod := doppler * 6.5 * math.Sin(float64(k)*1.1+phase)
				v := base + dynMod
				if v < 1.0 {
					v = 1.0
				}
				csi[k] = math.Round(v*100) / 100
			}
			samples = append(samples, model.SignalSample{
				SourceNode:  rx.NodeID,
				BSSID:       ap.BSSID,
				SSID:        ap.Label,
				Channel:     36 + ai*8,
				FreqMHz:     5180 + ai*40,
				WiFiGen:     "Wi-Fi 6",
				RSSI:        math.Round(rssi*10) / 10,
				Noise:       -95,
				LinkQuality: 0.8,
				CSI:         csi,
			})
		}
	}
	return model.SignalFrame{
		Timestamp:  ts,
		SourceMode: model.SourceSimulator,
		Interface:  "sim0",
		Samples:    samples,
	}
}

func TestMovementWallInferenceCalmActiveAndReset(t *testing.T) {
	fp := sampleFloorplan()
	fp.Anchors = append(fp.Anchors,
		model.Anchor{ID: "rx3", Label: "Node-East", Role: "sensor", NodeID: "node-3", X: 9, Y: 7},
		model.Anchor{ID: "ap3", Label: "AP-Center", Role: "ap", BSSID: "aa:bb:cc:00:00:03", X: 5, Y: 1, TxPower1m: -38},
	)

	m := NewMapper(fp)
	t0 := time.Now()

	// 1. Calm idle frames must produce 0 inferred_walls (and marshal as [] not null).
	for i := 0; i < 12; i++ {
		m.ProcessFrame(synthTwoRoomFrame(t0.Add(time.Duration(i*150)*time.Millisecond), fp, nil, 0))
	}
	calm := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	if calm.MotionState != "calm" {
		t.Fatalf("expected calm baseline state, got %q", calm.MotionState)
	}
	if len(calm.InferredWalls) != 0 {
		t.Fatalf("expected 0 inferred_walls during calm idle, got %+v", calm.InferredWalls)
	}
	rawCalm, err := json.Marshal(calm)
	if err != nil {
		t.Fatalf("marshal calm snapshot: %v", err)
	}
	if !strings.Contains(string(rawCalm), `"inferred_walls":[]`) {
		t.Fatalf("expected JSON empty array for calm inferred_walls, got %s", string(rawCalm))
	}

	// 2. Multi-frame target movement inside both rooms separated by x=5 divider.
	pathWest := [][2]float64{
		{2.0, 2.2}, {3.6, 2.2}, {4.0, 3.8}, {3.8, 5.6}, {2.0, 5.6}, {1.8, 3.8},
	}
	pathEast := [][2]float64{
		{6.2, 2.2}, {8.0, 2.2}, {8.2, 4.0}, {8.0, 5.8}, {6.2, 5.6}, {6.0, 3.8},
	}
	for i := 0; i < 36; i++ {
		p1 := pathWest[i%len(pathWest)]
		p2 := pathEast[i%len(pathEast)]
		walkers := [][3]float64{{p1[0], p1[1], 1.2}, {p2[0], p2[1], 1.2}}
		m.ProcessFrame(synthTwoRoomFrame(t0.Add(time.Duration((12+i)*150)*time.Millisecond), fp, walkers, float64(i)*0.9))
	}

	moved := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	t.Logf("inferred %d walls: %+v", len(moved.InferredWalls), moved.InferredWalls)
	if len(moved.InferredWalls) == 0 {
		t.Fatalf("expected non-empty inferred_walls after sustained movement")
	}
	if len(moved.InferredWalls) > 12 {
		t.Fatalf("expected inferred_walls capped at 12, got %d", len(moved.InferredWalls))
	}
	for _, w := range moved.InferredWalls {
		if w.ID == "" {
			t.Fatalf("expected non-empty wall id: %+v", w)
		}
		if w.X1 < 0 || w.X1 > fp.WidthM || w.X2 < 0 || w.X2 > fp.WidthM ||
			w.Y1 < 0 || w.Y1 > fp.HeightM || w.Y2 < 0 || w.Y2 > fp.HeightM {
			t.Fatalf("wall coordinates out of bounds: %+v", w)
		}
		axisAligned := math.Abs(w.X1-w.X2) < 1e-6 || math.Abs(w.Y1-w.Y2) < 1e-6
		if !axisAligned {
			t.Fatalf("wall must be axis-aligned: %+v", w)
		}
		if rfmath.Dist(w.X1, w.Y1, w.X2, w.Y2) < 0.60 {
			t.Fatalf("wall too short: %+v", w)
		}
		if w.Confidence < 0.25 || w.Confidence > 1.0 {
			t.Fatalf("wall confidence out of [0.25, 1.0]: %+v", w)
		}
		if w.Kind != "boundary" && w.Kind != "partition" && w.Kind != "attenuation" {
			t.Fatalf("unexpected wall kind: %+v", w)
		}
		if w.Samples < 1 {
			t.Fatalf("wall samples must be >= 1: %+v", w)
		}
	}

	rawMoved, err := json.Marshal(moved)
	if err != nil {
		t.Fatalf("marshal moved snapshot: %v", err)
	}
	for _, key := range []string{`"inferred_walls"`, `"x1"`, `"y1"`, `"x2"`, `"y2"`, `"confidence"`, `"kind"`, `"samples"`} {
		if !strings.Contains(string(rawMoved), key) {
			t.Fatalf("missing key %s in snapshot JSON", key)
		}
	}

	// 3. Walls remain present and stable for several calm frames after movement pauses.
	for i := 0; i < 5; i++ {
		m.ProcessFrame(synthTwoRoomFrame(t0.Add(time.Duration((48+i)*150)*time.Millisecond), fp, nil, 0))
	}
	settled := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	if len(settled.InferredWalls) == 0 {
		t.Fatalf("inferred_walls should persist stably after movement pauses")
	}

	// 4. StartCalibration clears inferred_walls immediately.
	m.StartCalibration(3 * time.Second)
	calSnap := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	if len(calSnap.InferredWalls) != 0 {
		t.Fatalf("StartCalibration must clear inferred_walls, got %+v", calSnap.InferredWalls)
	}

	// 5. ResetSignals clears inferred_walls immediately on a populated mapper.
	m2 := NewMapper(fp)
	for i := 0; i < 10; i++ {
		m2.ProcessFrame(synthTwoRoomFrame(t0.Add(time.Duration(i*150)*time.Millisecond), fp, nil, 0))
	}
	for i := 0; i < 30; i++ {
		p1 := pathWest[i%len(pathWest)]
		p2 := pathEast[i%len(pathEast)]
		walkers := [][3]float64{{p1[0], p1[1], 1.2}, {p2[0], p2[1], 1.2}}
		m2.ProcessFrame(synthTwoRoomFrame(t0.Add(time.Duration((10+i)*150)*time.Millisecond), fp, walkers, float64(i)*0.9))
	}
	beforeReset := m2.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	if len(beforeReset.InferredWalls) == 0 {
		t.Fatalf("expected non-empty inferred_walls before ResetSignals")
	}
	m2.ResetSignals()
	afterReset := m2.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	if len(afterReset.InferredWalls) != 0 {
		t.Fatalf("ResetSignals must clear inferred_walls, got %+v", afterReset.InferredWalls)
	}
}

func TestInferredInteriorPartitionAndRFAttenuationWall(t *testing.T) {
	fp := model.Floorplan{
		Name:    "Two Separated Rooms",
		WidthM:  12,
		HeightM: 8,
		Rooms: []model.Room{
			{ID: "r1", Name: "West Room", X: 0, Y: 0, W: 6, H: 8},
			{ID: "r2", Name: "East Room", X: 6, Y: 0, W: 6, H: 8},
		},
		Walls: []model.Wall{
			{ID: "w-div", X1: 6, Y1: 0, X2: 6, Y2: 8, Material: "concrete", AttenuationDB: 12.0},
		},
		Anchors: []model.Anchor{
			{ID: "ap-w", Label: "AP-West", Role: "ap", BSSID: "aa:bb:cc:10:00:01", X: 1.2, Y: 1.2, TxPower1m: -38},
			{ID: "ap-e", Label: "AP-East", Role: "ap", BSSID: "aa:bb:cc:10:00:02", X: 10.8, Y: 1.2, TxPower1m: -38},
			{ID: "rx-w1", Label: "RX-W1", Role: "sensor", NodeID: "rx-w1", X: 1.2, Y: 6.8},
			{ID: "rx-w2", Label: "RX-W2", Role: "sensor", NodeID: "rx-w2", X: 4.0, Y: 6.8},
			{ID: "rx-e1", Label: "RX-E1", Role: "sensor", NodeID: "rx-e1", X: 10.8, Y: 6.8},
			{ID: "rx-e2", Label: "RX-E2", Role: "sensor", NodeID: "rx-e2", X: 8.0, Y: 6.8},
		},
		Calibration: model.CalibrationConfig{
			PathLossExponent: 2.6,
			DefaultTxPower1m: -38,
			MotionThreshold:  0.25,
			BaselineAlpha:    0.01,
			GridResolutionM:  0.5,
		},
	}

	m := NewMapper(fp)
	t0 := time.Now()

	for i := 0; i < 10; i++ {
		m.ProcessFrame(synthTwoRoomFrame(t0.Add(time.Duration(i*150)*time.Millisecond), fp, nil, 0))
	}
	if got := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{}).InferredWalls; len(got) != 0 {
		t.Fatalf("expected 0 inferred_walls during calm idle, got %+v", got)
	}

	westPts := [][2]float64{{2.0, 2.0}, {3.4, 2.6}, {3.6, 5.2}, {2.2, 5.8}, {1.8, 3.8}}
	eastPts := [][2]float64{{8.6, 2.0}, {10.0, 2.6}, {10.2, 5.2}, {8.8, 5.8}, {8.4, 3.8}}
	for i := 0; i < 24; i++ {
		pw := westPts[i%len(westPts)]
		walkers := [][3]float64{{pw[0], pw[1], 1.2}}
		m.ProcessFrame(synthTwoRoomFrame(t0.Add(time.Duration((10+i)*150)*time.Millisecond), fp, walkers, float64(i)*0.85))
	}
	for i := 0; i < 24; i++ {
		pe := eastPts[i%len(eastPts)]
		walkers := [][3]float64{{pe[0], pe[1], 1.2}}
		m.ProcessFrame(synthTwoRoomFrame(t0.Add(time.Duration((34+i)*150)*time.Millisecond), fp, walkers, float64(i)*0.85))
	}

	snap := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	t.Logf("divider test inferred %d walls: %+v", len(snap.InferredWalls), snap.InferredWalls)
	if len(snap.InferredWalls) == 0 {
		t.Fatalf("expected non-empty inferred_walls")
	}
	hasDivider := false
	for _, w := range snap.InferredWalls {
		if (w.Kind == "partition" || w.Kind == "attenuation") && math.Abs(w.X1-w.X2) < 1e-6 && w.X1 >= 3.5 && w.X1 <= 8.5 {
			hasDivider = true
			break
		}
	}
	if !hasDivider {
		t.Fatalf("expected an inferred vertical partition/attenuation wall near x=6 divider, got %+v", snap.InferredWalls)
	}
}

func TestTargetReacquiresOriginalIdentityAfterLongPause(t *testing.T) {
	fp := model.Floorplan{
		Name:    "Single Room",
		WidthM:  10,
		HeightM: 8,
		Rooms:   []model.Room{{ID: "rm-main", Name: "Current Room", X: 0.4, Y: 0.4, W: 9.2, H: 7.2}},
		Anchors: []model.Anchor{{ID: "rx-local", Label: "YOU", Role: "sensor", NodeID: "local", X: 5.0, Y: 4.0}},
		Calibration: model.CalibrationConfig{
			PathLossExponent: 2.65,
			DefaultTxPower1m: -38,
			MotionThreshold:  0.26,
			BaselineAlpha:    0.008,
			GridResolutionM:  0.4,
		},
	}

	m := NewMapper(fp)
	t0 := time.Now()

	makeFrame := func(ts time.Time, rssiDelta float64) model.SignalFrame {
		return model.SignalFrame{
			Timestamp:  ts,
			SourceMode: model.SourceMacOSWifi,
			Interface:  "en0",
			Samples: []model.SignalSample{
				{SourceNode: "local", BSSID: "5a:04:4f:23:ff:4d", SSID: "HomeMesh (connected)", Channel: 161, FreqMHz: 5805, RSSI: -44.0 + rssiDelta, Noise: -95, LinkQuality: 0.9},
				{SourceNode: "local", BSSID: "5a:04:4f:23:ff:4e", SSID: "HomeMesh", Channel: 36, FreqMHz: 5180, RSSI: -52.0 + rssiDelta*0.65, Noise: -95, LinkQuality: 0.75},
			},
		}
	}

	// 1. Calm baseline -> 0 targets.
	for i := 0; i < 8; i++ {
		jitter := 0.0
		if i%2 == 1 {
			jitter = -0.4
		}
		m.ProcessFrame(makeFrame(t0.Add(time.Duration(i*250)*time.Millisecond), jitter))
	}
	if got := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{}).Targets; len(got) != 0 {
		t.Fatalf("expected 0 targets when calm, got %+v", got)
	}

	// 2. Movement begins -> spawns target-1.
	for i := 0; i < 10; i++ {
		drop := -4.5
		if i%2 == 1 {
			drop = -7.0
		}
		m.ProcessFrame(makeFrame(t0.Add(time.Duration((8+i)*250)*time.Millisecond), drop))
	}
	s1 := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	var active1 []model.TrackedTarget
	for _, tg := range s1.Targets {
		if tg.Active {
			active1 = append(active1, tg)
		}
	}
	if len(active1) != 1 || active1[0].ID != "target-1" {
		t.Fatalf("expected 1 active target-1 initially, got %+v", s1.Targets)
	}
	origID := active1[0].ID
	origLabel := active1[0].Label

	// 3. Target stops moving for ~7s -> archives cleanly (0 active, archived trail retained).
	tPause := t0.Add(18 * 250 * time.Millisecond)
	for i := 0; i < 30; i++ {
		m.ProcessFrame(makeFrame(tPause.Add(time.Duration(i*250)*time.Millisecond), 0))
	}
	sPaused := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	activePaused := 0
	hasArchived := false
	for _, tg := range sPaused.Targets {
		if tg.Active {
			activePaused++
		} else if tg.ID == origID {
			hasArchived = true
		}
	}
	if activePaused != 0 || !hasArchived {
		t.Fatalf("expected 0 active and archived %s while paused, got %+v", origID, sPaused.Targets)
	}

	// 4. Target starts moving again after short pause -> keeps original target-1 without duplicate.
	tResume1 := tPause.Add(30 * 250 * time.Millisecond)
	for i := 0; i < 10; i++ {
		drop := -4.5
		if i%2 == 1 {
			drop = -7.5
		}
		m.ProcessFrame(makeFrame(tResume1.Add(time.Duration(i*250)*time.Millisecond), drop))
	}
	sRes1 := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	var activeRes1 []model.TrackedTarget
	sameIDCount := 0
	for _, tg := range sRes1.Targets {
		if tg.ID == origID {
			sameIDCount++
		}
		if tg.Active {
			activeRes1 = append(activeRes1, tg)
		}
	}
	if len(activeRes1) != 1 || activeRes1[0].ID != origID || activeRes1[0].Label != origLabel || sameIDCount != 1 {
		t.Fatalf("expected single reactivated %s (%s), got %+v", origID, origLabel, sRes1.Targets)
	}

	// 5. Target stops for 30 minutes (past 10m trail fade) and starts moving again -> MUST still keep target-1.
	tPause2 := tResume1.Add(10 * 250 * time.Millisecond)
	for i := 0; i < 30; i++ {
		m.ProcessFrame(makeFrame(tPause2.Add(time.Duration(i*250)*time.Millisecond), 0))
	}
	tLongLater := tPause2.Add(30 * time.Minute)
	m.ProcessFrame(makeFrame(tLongLater, 0))
	m.mu.RLock()
	if len(m.fadedTrails) == 0 || len(m.fadedTrails[0].trail) != 0 {
		m.mu.RUnlock()
		t.Fatalf("expected resting identity retained with pruned >10m trail, got %+v", m.fadedTrails)
	}
	m.mu.RUnlock()

	for i := 1; i <= 10; i++ {
		drop := -5.0
		if i%2 == 1 {
			drop = -7.8
		}
		m.ProcessFrame(makeFrame(tLongLater.Add(time.Duration(i*250)*time.Millisecond), drop))
	}
	sLong := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	var activeLong []model.TrackedTarget
	for _, tg := range sLong.Targets {
		if tg.Active {
			activeLong = append(activeLong, tg)
		}
	}
	if len(activeLong) != 1 || activeLong[0].ID != origID {
		t.Fatalf("target restarting after 30m pause must keep original %s, got %+v", origID, sLong.Targets)
	}
	m.mu.RLock()
	seq := m.nextTargetSeq
	m.mu.RUnlock()
	if seq != 1 {
		t.Fatalf("expected nextTargetSeq == 1 (never minting target-2), got %d", seq)
	}
}

func TestCustomTrailRetentionTimeframeDefault10mMax60m(t *testing.T) {
	m := NewMapper(model.Floorplan{
		Name:   "Single Room",
		WidthM: 10,
		HeightM: 8,
		Calibration: model.CalibrationConfig{
			PathLossExponent: 2.65,
			DefaultTxPower1m: -38,
			MotionThreshold:  0.26,
			BaselineAlpha:    0.008,
			GridResolutionM:  0.4,
		},
	})

	// Default is 10 minutes.
	if got := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{}).TrailRetentionMin; got != 10 {
		t.Fatalf("expected default trail_retention_min=10, got %d", got)
	}

	t0 := time.Now()
	m.mu.Lock()
	m.fadedTrails = append(m.fadedTrails, fadedTrail{
		id:       "target-7",
		label:    "Target 7",
		x:        4.0,
		y:        4.0,
		z:        1.2,
		layer:    "room",
		method:   "rti",
		lastSeen: t0.Add(-25 * time.Minute),
		trail: []model.Point2D{
			{X: 3.0, Y: 3.0, TS: t0.Add(-26 * time.Minute).UnixMilli()},
			{X: 4.0, Y: 4.0, TS: t0.Add(-25 * time.Minute).UnixMilli()},
		},
	})
	m.mu.Unlock()

	// Hidden at default 10m window.
	for _, tg := range m.Snapshot(model.CaptureStatus{}, model.SimulatorState{}).Targets {
		if tg.ID == "target-7" {
			t.Fatalf("25m trail should be hidden at 10m default")
		}
	}

	// Raise to 35m -> 25m trail becomes visible.
	v35 := 35
	m.UpdateCalibration(nil, nil, &v35)
	snap35 := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	if snap35.TrailRetentionMin != 35 {
		t.Fatalf("expected trail_retention_min=35, got %d", snap35.TrailRetentionMin)
	}
	found := false
	for _, tg := range snap35.Targets {
		if tg.ID == "target-7" && !tg.Active && len(tg.Trail) == 2 {
			found = true
		}
	}
	if !found {
		t.Fatalf("expected 25m trail visible when trail_retention_min=35, got %+v", snap35.Targets)
	}

	// Above 60m clamps to 60m max; below 1m clamps to 1m.
	v120 := 120
	m.UpdateCalibration(nil, nil, &v120)
	if got := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{}).TrailRetentionMin; got != 60 {
		t.Fatalf("expected max clamp to 60, got %d", got)
	}
	v0 := 0
	m.UpdateCalibration(nil, nil, &v0)
	if got := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{}).TrailRetentionMin; got != 1 {
		t.Fatalf("expected min clamp to 1, got %d", got)
	}
}

func TestFloorplanSanitizationAndTrailThinning(t *testing.T) {
	fp := model.Floorplan{
		Name:    "My\x00Room\n<script>",
		WidthM:  10.0,
		HeightM: 8.0,
		Rooms: []model.Room{
			{ID: "bad-nan", Name: "Bad", X: math.NaN(), Y: 1, W: 2, H: 2, Color: "#ffffff"},
			{ID: "xss-col", Name: "Ctrl\x07Name", X: 1, Y: 1, W: 3, H: 3, Color: "red;background:url(evil)"},
		},
		Walls: []model.Wall{
			{ID: "w-evil", X1: 0, Y1: 0, X2: 5, Y2: 5, Material: "unobtainium<script>", AttenuationDB: 999},
		},
	}

	m := NewMapper(fp)
	out := m.GetFloorplan()
	if strings.ContainsAny(out.Name, "\x00\n") {
		t.Fatalf("floorplan name retained control chars: %q", out.Name)
	}
	for _, r := range out.Rooms {
		if r.ID == "bad-nan" {
			t.Fatalf("NaN room should have been dropped")
		}
		if r.ID == "xss-col" {
			if r.Name != "CtrlName" {
				t.Fatalf("expected sanitized room name CtrlName, got %q", r.Name)
			}
			if r.Color != "#06b6d4" {
				t.Fatalf("non-hex color must fall back to #06b6d4, got %q", r.Color)
			}
		}
	}
	if len(out.Walls) != 1 || out.Walls[0].Material != "drywall" || out.Walls[0].AttenuationDB != 40 {
		t.Fatalf("unexpected sanitized wall: %+v", out.Walls)
	}

	pts := make([]model.Point2D, 0, 1500)
	for i := 0; i < 1500; i++ {
		pts = append(pts, model.Point2D{X: float64(i) * 0.01, Y: 2.0, TS: 1_000_000 + int64(i)*1000})
	}
	thinned := thinTrail(pts, maxTrailPoints)
	if len(thinned) > maxTrailPoints {
		t.Fatalf("thinned trail len %d exceeded cap %d", len(thinned), maxTrailPoints)
	}
	if thinned[0].TS != 1_000_000 || thinned[len(thinned)-1].TS != 1_000_000+1499*1000 {
		t.Fatalf("thinTrail must preserve start and newest point timestamps")
	}
}

func TestMacOSM1QuantizedRSSIMovementAndLowThreshold(t *testing.T) {
	roomFP := model.Floorplan{
		Name:    "Single Room",
		WidthM:  10,
		HeightM: 8,
		Rooms:   []model.Room{{ID: "rm-main", Name: "Current Room", X: 0.4, Y: 0.4, W: 9.2, H: 7.2}},
		Anchors: []model.Anchor{{ID: "rx-local", Label: "YOU", Role: "sensor", NodeID: "local", X: 5.0, Y: 4.0}},
		Calibration: model.CalibrationConfig{
			PathLossExponent: 2.65,
			DefaultTxPower1m: -38.0,
			MotionThreshold:  0.26,
			BaselineAlpha:    0.008,
			GridResolutionM:  0.4,
		},
	}
	m := NewMapper(roomFP)
	t0 := time.Now()

	// 1. Calm MacBook Pro M1 CoreWLAN 5 GHz (Ch161, -37 dBm) with occasional +/-1 dB flicker.
	calmSeq := []float64{-37, -37, -37, -38, -37, -37, -37, -37}
	for i, rssi := range calmSeq {
		m.ProcessFrame(model.SignalFrame{
			Timestamp:  t0.Add(time.Duration(i*250) * time.Millisecond),
			SourceMode: model.SourceMacOSWifi,
			Interface:  "en0",
			Samples: []model.SignalSample{
				{SourceNode: "local", BSSID: "mac:en0:connected:5g:ch161", SSID: "loudest (connected)", Channel: 161, FreqMHz: 5805, WiFiGen: "Wi-Fi 6", RSSI: rssi, Noise: -90, LinkQuality: 0.95},
				{SourceNode: "local", BSSID: "mac:5g:ch161:1", SSID: "loudest (Mesh Ch161)", Channel: 161, FreqMHz: 5805, WiFiGen: "Wi-Fi 6", RSSI: -46, Noise: -90, LinkQuality: 0.85},
			},
		})
	}
	calm := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	if calm.MotionState != "calm" || len(calm.Targets) != 0 {
		t.Fatalf("expected calm room on idle M1 +/-1 dB flicker, got state=%q index=%.3f targets=%d", calm.MotionState, calm.MotionIndex, len(calm.Targets))
	}

	// 2. Realistic M1 2 dBm human shift (-37 -> -39) must trigger active movement + target at default 0.26 threshold.
	walkSeq := []float64{-38, -39, -39, -38, -39, -39}
	for i, rssi := range walkSeq {
		m.ProcessFrame(model.SignalFrame{
			Timestamp:  t0.Add(time.Duration(2000+i*250) * time.Millisecond),
			SourceMode: model.SourceMacOSWifi,
			Interface:  "en0",
			Samples: []model.SignalSample{
				{SourceNode: "local", BSSID: "mac:en0:connected:5g:ch161", SSID: "loudest (connected)", Channel: 161, FreqMHz: 5805, WiFiGen: "Wi-Fi 6", RSSI: rssi, Noise: -90, LinkQuality: 0.92},
			},
		})
	}
	walk := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	if walk.MotionState != "active" || len(walk.Targets) == 0 || !walk.Targets[0].Active {
		t.Fatalf("expected active target on M1 2 dBm shift, got state=%q index=%.3f targets=%+v", walk.MotionState, walk.MotionIndex, walk.Targets)
	}

	// 3. Ultra-subtle 1 dBm sustained shift at 0.06 threshold (below legacy 0.10 floor) must also trigger active + target.
	m2 := NewMapper(roomFP)
	lowT := 0.06
	m2.UpdateCalibration(&lowT, nil, nil)
	for i := 0; i < 6; i++ {
		m2.ProcessFrame(model.SignalFrame{
			Timestamp:  t0.Add(time.Duration(i*250) * time.Millisecond),
			SourceMode: model.SourceMacOSWifi,
			Interface:  "en0",
			Samples:    []model.SignalSample{{SourceNode: "local", BSSID: "mac:en0:connected:5g:ch161", SSID: "loudest (connected)", Channel: 161, FreqMHz: 5805, WiFiGen: "Wi-Fi 6", RSSI: -37, Noise: -90, LinkQuality: 0.95}},
		})
	}
	for i := 6; i < 12; i++ {
		m2.ProcessFrame(model.SignalFrame{
			Timestamp:  t0.Add(time.Duration(i*250) * time.Millisecond),
			SourceMode: model.SourceMacOSWifi,
			Interface:  "en0",
			Samples:    []model.SignalSample{{SourceNode: "local", BSSID: "mac:en0:connected:5g:ch161", SSID: "loudest (connected)", Channel: 161, FreqMHz: 5805, WiFiGen: "Wi-Fi 6", RSSI: -38, Noise: -90, LinkQuality: 0.94}},
		})
	}
	subtle := m2.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	if subtle.MotionState != "active" || len(subtle.Targets) == 0 || !subtle.Targets[0].Active {
		t.Fatalf("expected active target at 0.06 threshold on 1 dBm shift, got state=%q index=%.3f targets=%+v", subtle.MotionState, subtle.MotionIndex, subtle.Targets)
	}
}

func TestWallInferenceModesAndLLMGuardrails(t *testing.T) {
	roomFP := model.Floorplan{
		Name:    "Current Room",
		WidthM:  10.0,
		HeightM: 8.0,
		Rooms:   []model.Room{{ID: "r1", Name: "Current Room", X: 0, Y: 0, W: 10, H: 8}},
		Anchors: []model.Anchor{{ID: "you", Label: "YOU", Role: "sensor", NodeID: "local", X: 5, Y: 4}},
		Calibration: model.CalibrationConfig{
			PathLossExponent: 2.65, DefaultTxPower1m: -38, MotionThreshold: 0.26, BaselineAlpha: 0.008, GridResolutionM: 0.4,
		},
	}
	m := NewMapper(roomFP)

	// 1. Default mode must be edge detection without LLM.
	initSnap := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	if initSnap.WallInference.Mode != "edge" || initSnap.WallInference.ActiveSource != "edge" {
		t.Fatalf("expected default wall inference mode=edge, got %+v", initSnap.WallInference)
	}

	// Mark a heavily walked corridor along y=4.0m (x in 2..8m).
	m.mu.Lock()
	cols, rows := m.walkGrid.Cols, m.walkGrid.Rows
	for c := 0; c < cols; c++ {
		cx := (float64(c) + 0.5) * (m.floorplan.WidthM / float64(cols))
		for r := 0; r < rows; r++ {
			cy := (float64(r) + 0.5) * (m.floorplan.HeightM / float64(rows))
			if cx >= 2.0 && cx <= 8.0 && math.Abs(cy-4.0) <= 0.7 {
				m.walkGrid.Values[r*cols+c] = 0.85
			}
		}
	}
	m.walkSamples = 40
	m.mu.Unlock()

	// 2. Switch to browser_llm and apply walls through anti-hallucination guardrails.
	mode := "browser_llm"
	autoSec := 30
	st, err := m.UpdateWallInferenceConfig(&mode, nil, nil, nil, &autoSec)
	if err != nil {
		t.Fatalf("update wall config: %v", err)
	}
	if st.Mode != "browser_llm" || st.AutoRefineSec != 30 {
		t.Fatalf("unexpected wall config status: %+v", st)
	}

	proposed := []model.ProposedWall{
		{X1: 1.0, Y1: 1.0, X2: 9.0, Y2: 1.0, Kind: "boundary", Material: "concrete", Confidence: 0.91},
		{X1: 2.0, Y1: 4.0, X2: 8.0, Y2: 4.0, Kind: "partition", Material: "drywall", Confidence: 0.88},
		{X1: 1.0, Y1: 7.0, X2: 1.2, Y2: 7.0, Kind: "partition", Material: "wood", Confidence: 0.70},
	}
	accepted, rejected, after := m.ApplyLLMRefinedWalls("browser_llm", proposed, "Qwen2.5-3B-Instruct")
	if len(accepted) != 1 || rejected != 2 {
		t.Fatalf("expected 1 accepted & 2 rejected walls, got accepted=%d rejected=%d (%+v)", len(accepted), rejected, accepted)
	}
	if accepted[0].Source != "browser_llm" || accepted[0].Material != "concrete" || after.ActiveSource != "browser_llm" {
		t.Fatalf("unexpected refined wall metadata: wall=%+v status=%+v", accepted[0], after)
	}

	// 3. Switching back to edge mode clears LLM walls cleanly.
	edgeMode := "edge"
	back, err := m.UpdateWallInferenceConfig(&edgeMode, nil, nil, nil, nil)
	if err != nil {
		t.Fatalf("switch back to edge: %v", err)
	}
	if back.Mode != "edge" || back.ActiveSource != "edge" || back.LLMWallCount != 0 {
		t.Fatalf("expected clean reset to edge mode, got %+v", back)
	}

	// 4. Context builder produces compact ASCII grid & prompts.
	ctx, sysP, usrP := m.BuildWallLLMContext()
	if ctx["walk_samples"] == nil || !strings.Contains(sysP, "ONLY valid JSON") || !strings.Contains(usrP, "Legend: W=walked floor") {
		t.Fatalf("unexpected LLM context output")
	}
}

func TestEngineSecurityMacOUICSIOverflowAndLocalEvictionProtection(t *testing.T) {
	evilBSSID := "aa:bb:x\u00e9xxxxxxxx"
	if len(evilBSSID) != 17 {
		t.Fatalf("expected 17-byte UTF-8 test vector, got %d", len(evilBSSID))
	}
	if got := goMacOUI(evilBSSID); got != "" {
		t.Fatalf("goMacOUI must reject non-ASCII MAC, got %q", got)
	}
	if got := goMacOUI("AA:BB:CC:11:22:33"); got != "aa:bb:cc" {
		t.Fatalf("goMacOUI expected aa:bb:cc, got %q", got)
	}

	m := NewMapper(sampleFloorplan())
	t0 := time.Now()
	m.ProcessFrame(model.SignalFrame{
		Timestamp:  t0,
		SourceMode: model.SourceMacOSWifi,
		Interface:  "en0",
		Samples: []model.SignalSample{{
			SourceNode:  "local",
			BSSID:       "aa:bb:cc:11:22:01",
			SSID:        "TrustedRouter (connected)",
			Channel:     36,
			FreqMHz:     5180,
			WiFiGen:     "Wi-Fi 6",
			RSSI:        -46,
			Noise:       -95,
			LinkQuality: 0.9,
		}},
	})

	m.ProcessFrame(model.SignalFrame{
		Timestamp:  t0.Add(100 * time.Millisecond),
		SourceMode: model.SourceUDPCSI,
		Interface:  "udp",
		Samples: []model.SignalSample{{
			SourceNode:  "ext-attacker",
			BSSID:       evilBSSID,
			SSID:        "Evil",
			Channel:     6,
			FreqMHz:     2437,
			WiFiGen:     "Wi-Fi 99",
			RSSI:        -52,
			Noise:       -95,
			LinkQuality: 0.8,
			CSI:         []float64{1e200, 1e308, 25.0},
		}},
	})

	snap := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	if math.IsNaN(snap.MotionIndex) || math.IsInf(snap.MotionIndex, 0) {
		t.Fatalf("motion_index must stay finite after extreme CSI, got %v", snap.MotionIndex)
	}
	for _, s := range snap.Signals {
		if math.IsNaN(s.MotionScore) || math.IsInf(s.MotionScore, 0) {
			t.Fatalf("signal motion_score must stay finite, got %+v", s)
		}
	}

	// Flood 600 untrusted external BSSIDs; trusted local AP must not be evicted.
	for batch := 0; batch < 3; batch++ {
		flood := make([]model.SignalSample, 0, 200)
		for i := 0; i < 200; i++ {
			id := batch*200 + i
			flood = append(flood, model.SignalSample{
				SourceNode:  "ext-flood",
				BSSID:       fmt.Sprintf("de:ad:%02x:%02x:%02x:01", (id>>16)&0xff, (id>>8)&0xff, id&0xff),
				SSID:        "FloodAP",
				Channel:     6,
				FreqMHz:     2437,
				RSSI:        -60,
				Noise:       -95,
				LinkQuality: 0.6,
			})
		}
		m.ProcessFrame(model.SignalFrame{
			Timestamp:  t0.Add(time.Duration(200+batch*50) * time.Millisecond),
			SourceMode: model.SourceUDPCSI,
			Interface:  "udp",
			Samples:    flood,
		})
	}
	afterFlood := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	foundLocal := false
	for _, s := range afterFlood.Signals {
		if s.SourceNode == "local" && s.BSSID == "aa:bb:cc:11:22:01" {
			foundLocal = true
			break
		}
	}
	if !foundLocal {
		t.Fatalf("trusted local Wi-Fi AP must be protected from external UDP/HTTP flood eviction")
	}
}

type testBiometricWalker struct {
	x, y     float64
	speed    float64
	bodyGain float64
	gaitRate float64
	parts    [6]float64
}

func synthDensePoseFrame(ts time.Time, fp model.Floorplan, walkers []testBiometricWalker, phase float64) model.SignalFrame {
	var aps, sensors []model.Anchor
	for _, a := range fp.Anchors {
		if a.Role == "sensor" {
			sensors = append(sensors, a)
		} else {
			aps = append(aps, a)
		}
	}
	var samples []model.SignalSample
	for ai, ap := range aps {
		for si, rx := range sensors {
			d := rfmath.Dist(ap.X, ap.Y, rx.X, rx.Y)
			wloss := rfmath.WallAttenuationAlongRay(ap.X, ap.Y, rx.X, rx.Y, fp.Walls)
			baseRSSI := rfmath.PredictRSSI(ap.TxPower1m, fp.Calibration.PathLossExponent, d, wloss)
			totalLoss := 0.0
			var bandMod [6]float64
			gaitNum := 0.0
			gaitDen := 0.0
			for _, w := range walkers {
				ex := rfmath.FresnelExcessPath(ap.X, ap.Y, rx.X, rx.Y, w.x, w.y)
				inf := math.Exp(-ex / 0.28)
				if inf > 0.05 && w.speed > 0.05 {
					osc := 0.55 + 0.45*math.Sin(phase*w.gaitRate+float64(ai*3+si))
					totalLoss += inf * w.bodyGain * (4.2 + 3.0*osc)
					wd := inf * (0.25 + w.speed*0.65) * (0.82 + 0.18*w.bodyGain)
					gaitNum += wd * w.gaitRate
					gaitDen += wd
					for b := 0; b < 6; b++ {
						bandMod[b] += wd * (1.2 + 24.0*w.parts[b])
					}
				}
			}
			effGait := 1.2
			if gaitDen > 1e-6 {
				effGait = gaitNum / gaitDen
			}
			rssi := rfmath.Clamp(baseRSSI-totalLoss, -98, -20)
			baseAmp := 22.0 + (baseRSSI+95.0)*0.35
			csi := make([]float64, 52)
			for k := 0; k < 52; k++ {
				kf := float64(k) / 52.0
				band := (k * 6) / 52
				staticEnv := baseAmp * (0.88 + 0.2*math.Sin(kf*math.Pi*3.0+float64(ai+si)))
				pol := -1.0
				if (k+ai)%2 == 0 {
					pol = 1.0
				}
				envMod := 0.62 + 0.38*math.Sin(kf*math.Pi*7.0+phase*effGait+float64(ai*2+si))
				csi[k] = math.Max(1.0, math.Round((staticEnv+pol*bandMod[band]*envMod)*100)/100)
			}
			samples = append(samples, model.SignalSample{
				SourceNode:  rx.NodeID,
				BSSID:       ap.BSSID,
				SSID:        ap.Label,
				Channel:     36 + ai*8,
				FreqMHz:     5180 + ai*40,
				WiFiGen:     "Wi-Fi 6",
				RSSI:        math.Round(rssi*10) / 10,
				Noise:       -95,
				LinkQuality: 0.8,
				CSI:         csi,
			})
		}
	}
	return model.SignalFrame{
		Timestamp:  ts,
		SourceMode: model.SourceSimulator,
		Interface:  "sim0",
		Samples:    samples,
	}
}

func densePoseTestFloorplan() model.Floorplan {
	fp := sampleFloorplan()
	fp.Walls = nil
	fp.Anchors = []model.Anchor{
		{ID: "ap-nw", Label: "AP-NW", Role: "ap", BSSID: "aa:bb:cc:00:00:01", X: 1.0, Y: 1.0, TxPower1m: -38},
		{ID: "ap-ne", Label: "AP-NE", Role: "ap", BSSID: "aa:bb:cc:00:00:02", X: 9.0, Y: 1.0, TxPower1m: -38},
		{ID: "ap-sw", Label: "AP-SW", Role: "ap", BSSID: "aa:bb:cc:00:00:03", X: 1.0, Y: 7.0, TxPower1m: -38},
		{ID: "ap-se", Label: "AP-SE", Role: "ap", BSSID: "aa:bb:cc:00:00:04", X: 9.0, Y: 7.0, TxPower1m: -38},
		{ID: "rx-w", Label: "RX-W", Role: "sensor", NodeID: "node-w", X: 2.2, Y: 4.0},
		{ID: "rx-c", Label: "RX-C", Role: "sensor", NodeID: "node-c", X: 5.0, Y: 4.0},
		{ID: "rx-e", Label: "RX-E", Role: "sensor", NodeID: "node-e", X: 7.8, Y: 4.0},
	}
	return fp
}

func TestDensePoseCSIBiometricReIDAcrossOppositeSides(t *testing.T) {
	fp := densePoseTestFloorplan()
	m := NewMapper(fp)
	t0 := time.Now()

	for i := 0; i < 8; i++ {
		m.ProcessFrame(synthDensePoseFrame(t0.Add(time.Duration(i*150)*time.Millisecond), fp, nil, 0))
	}

	personA := testBiometricWalker{
		x: 1.6, y: 2.5, speed: 1.2, bodyGain: 1.38, gaitRate: 0.92,
		parts: [6]float64{0.26, 0.40, 0.10, 0.10, 0.07, 0.07},
	}
	personB := testBiometricWalker{
		x: 8.4, y: 2.5, speed: 1.35, bodyGain: 0.92, gaitRate: 1.62,
		parts: [6]float64{0.08, 0.14, 0.12, 0.12, 0.27, 0.27},
	}

	for i := 0; i < 12; i++ {
		sway := (float64(i%3) - 1.0) * 0.22
		wa := personA
		wa.x = 1.6 + sway*0.5
		wa.y = 2.5 + sway
		wb := personB
		wb.x = 8.4 - sway*0.5
		wb.y = 2.5 - sway
		m.ProcessFrame(synthDensePoseFrame(
			t0.Add(time.Duration((8+i)*150)*time.Millisecond),
			fp,
			[]testBiometricWalker{wa, wb},
			float64(i)*0.7,
		))
	}

	snapBoth := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	var activeBoth []model.TrackedTarget
	for _, tg := range snapBoth.Targets {
		if tg.Active {
			activeBoth = append(activeBoth, tg)
		}
	}
	if len(activeBoth) != 2 {
		t.Fatalf("expected 2 active people, got %+v", activeBoth)
	}
	var westT, eastT *model.TrackedTarget
	for i := range activeBoth {
		if activeBoth[i].X < 5.0 {
			westT = &activeBoth[i]
		} else {
			eastT = &activeBoth[i]
		}
	}
	if westT == nil || eastT == nil || westT.DensePose == nil || eastT.DensePose == nil {
		t.Fatalf("expected both west and east people with DensePose profiles, got %+v", activeBoth)
	}
	if westT.DensePose.Mode != "csi_densepose" || eastT.DensePose.Mode != "csi_densepose" {
		t.Fatalf("expected csi_densepose mode, got %q / %q", westT.DensePose.Mode, eastT.DensePose.Mode)
	}
	if westT.DensePose.SignatureID == eastT.DensePose.SignatureID {
		t.Fatalf("expected distinct biometric signatures, both got %q", westT.DensePose.SignatureID)
	}
	if westT.DensePose.HeightEstM <= eastT.DensePose.HeightEstM {
		t.Fatalf("expected taller torso-dominant estimate for Person A: %.2f vs %.2f", westT.DensePose.HeightEstM, eastT.DensePose.HeightEstM)
	}
	idA := westT.ID
	sigA := westT.DensePose.SignatureID

	tCalm := t0.Add(24 * 150 * time.Millisecond)
	for i := 0; i < 24; i++ {
		m.ProcessFrame(synthDensePoseFrame(tCalm.Add(time.Duration(i*200)*time.Millisecond), fp, nil, 0))
	}
	snapRest := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	for _, tg := range snapRest.Targets {
		if tg.Active {
			t.Fatalf("expected all people resting after calm period, got %+v", tg)
		}
	}

	// Person A wakes up on East side (where Person B rested); DensePose must re-identify idA.
	tWake := tCalm.Add(26 * 200 * time.Millisecond)
	for i := 0; i < 8; i++ {
		sway := (float64(i%3) - 1.0) * 0.20
		waEast := personA
		waEast.x = 8.4 + sway*0.5
		waEast.y = 2.5 + sway
		m.ProcessFrame(synthDensePoseFrame(
			tWake.Add(time.Duration(i*150)*time.Millisecond),
			fp,
			[]testBiometricWalker{waEast},
			float64(i)*0.65,
		))
	}
	snapReID := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	var activeReID []model.TrackedTarget
	for _, tg := range snapReID.Targets {
		if tg.Active {
			activeReID = append(activeReID, tg)
		}
	}
	if len(activeReID) != 1 {
		t.Fatalf("expected 1 active re-identified person, got %+v", activeReID)
	}
	if activeReID[0].ID != idA {
		t.Fatalf("expected RF DensePose to re-identify Person A (%s) on opposite side, got %+v", idA, activeReID[0])
	}
	if activeReID[0].DensePose == nil || activeReID[0].DensePose.SignatureID != sigA || activeReID[0].DensePose.ReIDMatches < 1 {
		t.Fatalf("expected preserved signature %q and reid_matches >= 1, got %+v", sigA, activeReID[0].DensePose)
	}
}

func TestDensePoseOptimalAssignmentPreventsCrossingSwap(t *testing.T) {
	var embA, embB [densePoseDim]float64
	embA[0] = 0.55
	embA[1] = 0.72
	embA[6] = 0.42
	normalizeVec12(&embA)

	embB[4] = 0.64
	embB[5] = 0.64
	embB[8] = 0.42
	normalizeVec12(&embB)

	simAA := cosineSim12(&embA, &embA)
	simAB := cosineSim12(&embA, &embB)
	if simAA <= 0.99 || simAB >= 0.25 {
		t.Fatalf("unexpected cosine sims: self=%.3f cross=%.3f", simAA, simAB)
	}
	costs := [][]float64{
		{0.45/3.8 + 2.4*(1.0-simAA), 0.30/3.8 + 2.4*(1.0-simAB)},
		{0.30/3.8 + 2.4*(1.0-simAB), 0.45/3.8 + 2.4*(1.0-simAA)},
	}
	assigned := solveOptimalAssignment(costs)
	if len(assigned) != 2 || assigned[0] != 0 || assigned[1] != 1 {
		t.Fatalf("expected [0 1] crossing assignment without swap, got %v", assigned)
	}
}

func TestDensePoseRSSIOnlyFallbackModeAndBounds(t *testing.T) {
	m := NewMapper(sampleFloorplan())
	t0 := time.Now()
	for i := 0; i < 8; i++ {
		m.ProcessFrame(model.SignalFrame{
			Timestamp:  t0.Add(time.Duration(i*250) * time.Millisecond),
			SourceMode: model.SourceMacOSWifi,
			Interface:  "en0",
			Samples: []model.SignalSample{{
				SourceNode:  "local",
				BSSID:       "mac:en0:connected:ch161",
				SSID:        "OfficeWiFi (connected)",
				Channel:     161,
				FreqMHz:     5805,
				WiFiGen:     "Wi-Fi 6",
				RSSI:        -46,
				Noise:       -95,
				LinkQuality: 0.85,
			}},
		})
	}
	for i := 8; i < 16; i++ {
		dip := -2.5
		if i%2 == 1 {
			dip = -4.5
		}
		m.ProcessFrame(model.SignalFrame{
			Timestamp:  t0.Add(time.Duration(i*250) * time.Millisecond),
			SourceMode: model.SourceMacOSWifi,
			Interface:  "en0",
			Samples: []model.SignalSample{{
				SourceNode:  "local",
				BSSID:       "mac:en0:connected:ch161",
				SSID:        "OfficeWiFi (connected)",
				Channel:     161,
				FreqMHz:     5805,
				WiFiGen:     "Wi-Fi 6",
				RSSI:        -46 + dip,
				Noise:       -95,
				LinkQuality: 0.78,
			}},
		})
	}
	snap := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	var active *model.TrackedTarget
	for i := range snap.Targets {
		if snap.Targets[i].Active {
			active = &snap.Targets[i]
			break
		}
	}
	if active == nil || active.DensePose == nil {
		t.Fatalf("expected active RSSI-only target with DensePose fallback, got %+v", snap.Targets)
	}
	dp := active.DensePose
	if dp.Mode != "rssi_gait_profile" || !strings.HasPrefix(dp.SignatureID, "dp-") {
		t.Fatalf("unexpected RSSI fallback profile: %+v", dp)
	}
	if len(dp.BodyParts) != 6 || len(dp.Embedding) != 12 {
		t.Fatalf("unexpected DensePose dimensions: parts=%d emb=%d", len(dp.BodyParts), len(dp.Embedding))
	}
	sum := 0.0
	for _, v := range dp.BodyParts {
		sum += v
	}
	if math.Abs(sum-1.0) > 0.03 {
		t.Fatalf("expected body_parts sum ~1.0, got %.3f", sum)
	}
}

func TestMacOSM1MultiMeshStarTopologyNoDilutionAndIdleRejection(t *testing.T) {
	fp := sampleFloorplan()
	fp.Anchors = []model.Anchor{{ID: "rx-local", Label: "Center", Role: "sensor", NodeID: "local", X: 5.0, Y: 4.0}}
	fp.Calibration.MotionThreshold = 0.18
	m := NewMapper(fp)
	t0 := time.Now()

	makeSamples := func(connRSSI, mesh3RSSI float64) []model.SignalSample {
		return []model.SignalSample{
			{SourceNode: "local", BSSID: "mac:en0:connected:5g:ch161", SSID: "HomeWiFi (connected)", Channel: 161, FreqMHz: 5805, WiFiGen: "Wi-Fi 6", RSSI: connRSSI, Noise: -90, LinkQuality: 0.95},
			{SourceNode: "local", BSSID: "mac:ch161:1", SSID: "HomeWiFi", Channel: 161, FreqMHz: 5805, WiFiGen: "Wi-Fi 6", RSSI: -31, Noise: -90, LinkQuality: 0.95},
			{SourceNode: "local", BSSID: "mac:ch10:1", SSID: "HomeWiFi", Channel: 10, FreqMHz: 2457, WiFiGen: "Wi-Fi 6", RSSI: -35, Noise: -90, LinkQuality: 0.92},
			{SourceNode: "local", BSSID: "mac:ch100:1", SSID: "HomeWiFi", Channel: 100, FreqMHz: 5500, WiFiGen: "Wi-Fi 6", RSSI: mesh3RSSI, Noise: -90, LinkQuality: 0.85},
			{SourceNode: "local", BSSID: "mac:ch161:2", SSID: "HomeWiFi", Channel: 161, FreqMHz: 5805, WiFiGen: "Wi-Fi 6", RSSI: -42, Noise: -90, LinkQuality: 0.88},
			{SourceNode: "local", BSSID: "mac:ch161:3", SSID: "HomeWiFi", Channel: 161, FreqMHz: 5805, WiFiGen: "Wi-Fi 6", RSSI: -44, Noise: -90, LinkQuality: 0.86},
			{SourceNode: "local", BSSID: "mac:ch161:4", SSID: "HomeWiFi", Channel: 161, FreqMHz: 5805, WiFiGen: "Wi-Fi 6", RSSI: -46, Noise: -90, LinkQuality: 0.84},
		}
	}

	idleSeq := []float64{-34, -34, -33, -34, -34, -33, -34, -34, -33, -34, -34, -34}
	for i, r := range idleSeq {
		m.ProcessFrame(model.SignalFrame{
			Timestamp:  t0.Add(time.Duration(i*250) * time.Millisecond),
			SourceMode: model.SourceMacOSWifi,
			Interface:  "en0",
			Samples:    makeSamples(r, -46),
		})
	}
	idle := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	if idle.MotionState != "calm" || idle.MotionIndex >= 0.05 || len(idle.Targets) != 0 {
		t.Fatalf("expected calm M1 idle (<0.05, 0 targets), got state=%q idx=%.3f targets=%d", idle.MotionState, idle.MotionIndex, len(idle.Targets))
	}

	for i := 0; i < 8; i++ {
		conn := -35.0
		m3 := -48.0
		if i%2 == 1 {
			conn = -36.0
			m3 = -47.0
		}
		m.ProcessFrame(model.SignalFrame{
			Timestamp:  t0.Add(time.Duration(3000+i*250) * time.Millisecond),
			SourceMode: model.SourceMacOSWifi,
			Interface:  "en0",
			Samples:    makeSamples(conn, m3),
		})
	}
	walk := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	gridMax := 0.0
	for _, v := range walk.MotionGrid.Values {
		if v > gridMax {
			gridMax = v
		}
	}
	hasActive := false
	for _, tg := range walk.Targets {
		if tg.Active {
			hasActive = true
			break
		}
	}
	if walk.MotionState != "active" || walk.MotionIndex < 0.30 || gridMax < 0.26 || !hasActive {
		t.Fatalf("expected non-diluted active M1 star tracking (idx>=0.30, gridMax>=0.26), got state=%q idx=%.3f gridMax=%.3f active=%v", walk.MotionState, walk.MotionIndex, gridMax, hasActive)
	}
}

func TestPersonStaysLockedToSameFloorAndDifferentFloorSpawnsSeparatePerson(t *testing.T) {
	fp := sampleFloorplan()
	fp.Anchors = []model.Anchor{{ID: "rx-local", Label: "Center", Role: "sensor", NodeID: "local", X: 5.0, Y: 4.0}}
	fp.Calibration.MotionThreshold = 0.18
	m := NewMapper(fp)
	t0 := time.Now()

	m.UpdateMeshConfig(nil, nil, nil, "mac:en0:connected:5g:ch161", "room")
	m.UpdateMeshConfig(nil, nil, nil, "mac:above:5g:ch100", "above")
	m.UpdateMeshConfig(nil, nil, nil, "mac:below:2g:ch6", "below")

	makeFrame := func(offsetMS int, roomRSSI, aboveRSSI, belowRSSI float64) model.SignalFrame {
		return model.SignalFrame{
			Timestamp:  t0.Add(time.Duration(offsetMS) * time.Millisecond),
			SourceMode: model.SourceMacOSWifi,
			Interface:  "en0",
			Samples: []model.SignalSample{
				{SourceNode: "local", BSSID: "mac:en0:connected:5g:ch161", SSID: "HomeMesh (connected)", Channel: 161, FreqMHz: 5805, WiFiGen: "Wi-Fi 6", RSSI: roomRSSI, Noise: -90, LinkQuality: 0.94},
				{SourceNode: "local", BSSID: "mac:above:5g:ch100", SSID: "HomeMesh", Channel: 100, FreqMHz: 5500, WiFiGen: "Wi-Fi 6", RSSI: aboveRSSI, Noise: -90, LinkQuality: 0.80},
				{SourceNode: "local", BSSID: "mac:below:2g:ch6", SSID: "HomeMesh", Channel: 6, FreqMHz: 2437, WiFiGen: "Wi-Fi 6", RSSI: belowRSSI, Noise: -90, LinkQuality: 0.78},
			},
		}
	}

	// 1. Calm baseline across all 3 floors.
	for i := 0; i < 10; i++ {
		m.ProcessFrame(makeFrame(i*250, -36, -52, -54))
	}

	// 2. Walk on SAME FLOOR (room) with mild ceiling bleed onto the above AP.
	for i := 0; i < 8; i++ {
		r, a := -39.0, -54.0
		if i%2 == 1 {
			r, a = -40.0, -55.0
		}
		m.ProcessFrame(makeFrame(2500+i*250, r, a, -54))
	}
	s1 := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	var active1 []model.TrackedTarget
	for _, tg := range s1.Targets {
		if tg.Active {
			active1 = append(active1, tg)
		}
	}
	if len(active1) != 1 || active1[0].Layer != "room" || math.Abs(active1[0].Z-1.2) > 1e-6 {
		t.Fatalf("expected 1 active person locked to room (z=1.2), got %+v", active1)
	}
	idRoom := active1[0].ID

	// 3. Settle room to resting, then trigger isolated upstairs motion -> must spawn a separate person on above.
	for i := 0; i < 26; i++ {
		m.ProcessFrame(makeFrame(4500+i*250, -36, -52, -54))
	}
	for i := 0; i < 8; i++ {
		a := -57.0
		if i%2 == 1 {
			a = -58.0
		}
		m.ProcessFrame(makeFrame(11000+i*250, -36, a, -54))
	}
	s2 := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	var active2 []model.TrackedTarget
	for _, tg := range s2.Targets {
		if tg.Active {
			active2 = append(active2, tg)
		}
	}
	if len(active2) != 1 || active2[0].Layer != "above" || math.Abs(active2[0].Z-4.55) > 1e-6 || active2[0].ID == idRoom {
		t.Fatalf("expected separate active person on above (z=4.55, id!=%s), got %+v", idRoom, active2)
	}
	idAbove := active2[0].ID

	// 4. Resume room motion while upstairs stays active -> both coexist on their own floors.
	for i := 0; i < 8; i++ {
		r, a := -39.0, -57.0
		if i%2 == 1 {
			r, a = -40.0, -58.0
		}
		m.ProcessFrame(makeFrame(13000+i*250, r, a, -54))
	}
	s3 := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	var foundRoom, foundAbove *model.TrackedTarget
	activeCnt3 := 0
	for i := range s3.Targets {
		tg := &s3.Targets[i]
		if !tg.Active {
			continue
		}
		activeCnt3++
		if tg.ID == idRoom {
			foundRoom = tg
		}
		if tg.ID == idAbove {
			foundAbove = tg
		}
	}
	if activeCnt3 != 2 || foundRoom == nil || foundAbove == nil || foundRoom.Layer != "room" || foundAbove.Layer != "above" {
		t.Fatalf("expected original room (%s) and above (%s) people coexisting, got %+v", idRoom, idAbove, s3.Targets)
	}

	// 5. Settle both floors, then trigger isolated below-floor motion -> spawns a 3rd separate person on below.
	for i := 0; i < 26; i++ {
		m.ProcessFrame(makeFrame(15000+i*250, -36, -52, -54))
	}
	for i := 0; i < 8; i++ {
		b := -59.0
		if i%2 == 1 {
			b = -60.0
		}
		m.ProcessFrame(makeFrame(21500+i*250, -36, -52, b))
	}
	s4 := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	var active4 []model.TrackedTarget
	for _, tg := range s4.Targets {
		if tg.Active {
			active4 = append(active4, tg)
		}
	}
	if len(active4) != 1 || active4[0].Layer != "below" || math.Abs(active4[0].Z-(-1.85)) > 1e-6 || active4[0].ID == idRoom || active4[0].ID == idAbove {
		t.Fatalf("expected 3rd separate active person on below (z=-1.85), got %+v", active4)
	}
}

func TestMaxMeshNodesScalesToAllDetectedWiFiSignals(t *testing.T) {
	m := NewMapper(sampleFloorplan())
	t0 := time.Now()

	samples := make([]model.SignalSample, 0, 20)
	for i := 0; i < 20; i++ {
		bssid := fmt.Sprintf("aa:bb:cc:dd:ee:%02x", i)
		ssid := fmt.Sprintf("MeshAP-%d", i)
		if i == 0 {
			bssid = "mac:en0:connected:5g:ch161"
			ssid = "HomeMesh (connected)"
		}
		ch, freq := 6, 2437
		if i%2 == 0 {
			ch, freq = 161, 5805
		}
		samples = append(samples, model.SignalSample{
			SourceNode:  "local",
			BSSID:       bssid,
			SSID:        ssid,
			Channel:     ch,
			FreqMHz:     freq,
			WiFiGen:     "Wi-Fi 6",
			RSSI:        -38.0 - float64(i)*2.9,
			Noise:       -96.0,
			LinkQuality: 0.7,
		})
	}
	m.ProcessFrame(model.SignalFrame{
		Timestamp:  t0,
		SourceMode: model.SourceMacOSWifi,
		Interface:  "en0",
		Samples:    samples,
	})

	snapAll := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	if snapAll.MaxMeshNodes != 0 || len(snapAll.MeshNodes) != 20 {
		t.Fatalf("expected default max_mesh_nodes=0 mapping all 20 signals, got max=%d nodes=%d", snapAll.MaxMeshNodes, len(snapAll.MeshNodes))
	}

	cap5 := 5
	m.UpdateMeshConfig(nil, &cap5, nil, "", "")
	snap5 := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	if snap5.MaxMeshNodes != 5 || len(snap5.MeshNodes) != 5 {
		t.Fatalf("expected max=5 nodes=5, got max=%d nodes=%d", snap5.MaxMeshNodes, len(snap5.MeshNodes))
	}

	cap1 := 1
	m.UpdateMeshConfig(nil, &cap1, nil, "", "")
	snap1 := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	if snap1.MaxMeshNodes != 1 || len(snap1.MeshNodes) != 1 || !snap1.MeshNodes[0].IsPrimary {
		t.Fatalf("expected max=1 primary router only, got max=%d nodes=%+v", snap1.MaxMeshNodes, snap1.MeshNodes)
	}

	cap0 := 0
	m.UpdateMeshConfig(nil, &cap0, nil, "", "")
	snapBack := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	if snapBack.MaxMeshNodes != 0 || len(snapBack.MeshNodes) != 20 {
		t.Fatalf("expected max=0 to restore all 20 nodes, got max=%d nodes=%d", snapBack.MaxMeshNodes, len(snapBack.MeshNodes))
	}
}
