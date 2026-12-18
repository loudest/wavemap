package engine

import (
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
				{SourceNode: "local", BSSID: "mac:en0:connected:2g:ch6", SSID: "Home24 (connected)", Channel: 6, FreqMHz: 2437, WiFiGen: "Wi-Fi 4", RSSI: -39.0 + jitter},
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
				{SourceNode: "local", BSSID: "mac:en0:connected:2g:ch6", SSID: "Home24 (connected)", Channel: 6, FreqMHz: 2437, WiFiGen: "Wi-Fi 4", RSSI: -39.0 + dip},
			},
		})
	}
	walk := m.Snapshot(model.CaptureStatus{}, model.SimulatorState{})
	if walk.MotionState != "active" || len(walk.Targets) == 0 {
		t.Fatalf("expected active target on 2.4 GHz Wi-Fi 4 walking dip, got state=%q targets=%+v", walk.MotionState, walk.Targets)
	}
}
