package capture

import (
	"context"
	"fmt"
	"math"
	"math/rand"
	"sync"
	"time"

	"wavemap/internal/model"
	"wavemap/internal/rfmath"
)

type simWalker struct {
	id          string
	name        string
	x           float64
	y           float64
	vx          float64
	vy          float64
	bodyGain    float64
	gaitRate    float64
	partWeights [6]float64 // [head, torso, left_arm, right_arm, left_leg, right_leg]
	waypoints   []model.Point2D
	wpIdx       int
	pauseUntil  time.Time
	manualGoal  *model.Point2D
}

// SimulatorSource synthesizes realistic multi-wall RSSI and 52-subcarrier OFDM CSI frames
// driven by virtual people walking through the active floorplan.
type SimulatorSource struct {
	getFloorplan func() model.Floorplan
	tickInterval time.Duration

	mu         sync.RWMutex
	paused     bool
	autoWalk   bool
	speedScale float64
	walkers    []*simWalker
	rng        *rand.Rand
	phase      float64
}

// NewSimulatorSource creates a physics-based RF propagation and movement simulator.
func NewSimulatorSource(getFloorplan func() model.Floorplan, tickInterval time.Duration) *SimulatorSource {
	if tickInterval <= 0 {
		tickInterval = 120 * time.Millisecond
	}
	s := &SimulatorSource{
		getFloorplan: getFloorplan,
		tickInterval: tickInterval,
		autoWalk:     true,
		speedScale:   1.0,
		rng:          rand.New(rand.NewSource(42)),
	}
	s.setPersonCountLocked(1)
	return s
}

func (s *SimulatorSource) Mode() model.SourceMode { return model.SourceSimulator }
func (s *SimulatorSource) InterfaceName() string  { return "sim0 (virtual 5GHz/2.4GHz RF)" }

func (s *SimulatorSource) Status() (bool, string) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	state := "running"
	if s.paused {
		state = "paused"
	}
	return true, fmt.Sprintf("RF simulator %s (%d virtual walker(s), %.1fx speed)", state, len(s.walkers), s.speedScale)
}

// State returns the current simulator configuration and ground-truth person coordinates.
func (s *SimulatorSource) State(active bool) model.SimulatorState {
	s.mu.RLock()
	defer s.mu.RUnlock()
	people := make([]model.SimPerson, 0, len(s.walkers))
	for _, w := range s.walkers {
		people = append(people, model.SimPerson{
			ID:   w.id,
			Name: w.name,
			X:    math.Round(w.x*100) / 100,
			Y:    math.Round(w.y*100) / 100,
		})
	}
	return model.SimulatorState{
		Active:      active,
		Paused:      s.paused,
		AutoWalk:    s.autoWalk,
		SpeedScale:  s.speedScale,
		PersonCount: len(s.walkers),
		People:      people,
	}
}

// UpdateControls updates simulator playback parameters.
func (s *SimulatorSource) UpdateControls(paused *bool, autoWalk *bool, speedScale *float64, personCount *int) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if paused != nil {
		s.paused = *paused
	}
	if autoWalk != nil {
		s.autoWalk = *autoWalk
	}
	if speedScale != nil && !math.IsNaN(*speedScale) && !math.IsInf(*speedScale, 0) {
		s.speedScale = rfmath.Clamp(*speedScale, 0.2, 3.0)
	}
	if personCount != nil {
		s.setPersonCountLocked(*personCount)
	}
}

// MovePrimaryWalker guides the first simulated person toward (x, y) on the floorplan.
func (s *SimulatorSource) MovePrimaryWalker(x, y float64, immediate bool) {
	if math.IsNaN(x) || math.IsInf(x, 0) || math.IsNaN(y) || math.IsInf(y, 0) {
		return
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	if len(s.walkers) == 0 {
		s.setPersonCountLocked(1)
	}
	fp := s.getFloorplan()
	cx := rfmath.Clamp(x, 0.4, math.Max(1.0, fp.WidthM-0.4))
	cy := rfmath.Clamp(y, 0.4, math.Max(1.0, fp.HeightM-0.4))
	w := s.walkers[0]
	if immediate {
		w.x = cx
		w.y = cy
		w.vx = 0.8
		w.vy = 0.2
		w.manualGoal = nil
	} else {
		pt := model.Point2D{X: cx, Y: cy}
		w.manualGoal = &pt
	}
}

func (s *SimulatorSource) setPersonCountLocked(n int) {
	if n < 0 {
		n = 0
	}
	if n > 3 {
		n = 3
	}
	presets := []*simWalker{
		{
			id:          "sim-1",
			name:        "Walker A",
			x:           2.8,
			y:           3.2,
			bodyGain:    1.28,
			gaitRate:    0.95,
			partWeights: [6]float64{0.24, 0.38, 0.11, 0.11, 0.08, 0.08},
			waypoints: []model.Point2D{
				{X: 3.0, Y: 3.0},
				{X: 5.8, Y: 3.2},
				{X: 6.8, Y: 5.0},
				{X: 9.8, Y: 3.4},
				{X: 11.4, Y: 6.8},
				{X: 7.2, Y: 7.4},
				{X: 3.2, Y: 7.2},
			},
		},
		{
			id:          "sim-2",
			name:        "Walker B",
			x:           10.5,
			y:           2.8,
			bodyGain:    0.76,
			gaitRate:    1.58,
			partWeights: [6]float64{0.10, 0.18, 0.24, 0.24, 0.12, 0.12},
			waypoints: []model.Point2D{
				{X: 11.2, Y: 2.5},
				{X: 11.4, Y: 7.6},
				{X: 7.4, Y: 5.1},
				{X: 9.5, Y: 2.6},
			},
		},
		{
			id:          "sim-3",
			name:        "Walker C",
			x:           3.5,
			y:           7.8,
			bodyGain:    1.02,
			gaitRate:    1.26,
			partWeights: [6]float64{0.10, 0.20, 0.10, 0.10, 0.25, 0.25},
			waypoints: []model.Point2D{
				{X: 2.4, Y: 7.6},
				{X: 6.5, Y: 7.6},
				{X: 6.8, Y: 2.6},
				{X: 2.6, Y: 2.8},
			},
		},
	}

	if n == 0 {
		s.walkers = nil
		return
	}
	for len(s.walkers) < n {
		idx := len(s.walkers)
		cp := *presets[idx]
		s.walkers = append(s.walkers, &cp)
	}
	if len(s.walkers) > n {
		s.walkers = s.walkers[:n]
	}
}

func (s *SimulatorSource) Start(ctx context.Context, out chan<- model.SignalFrame) error {
	ticker := time.NewTicker(s.tickInterval)
	defer ticker.Stop()

	lastTick := time.Now()
	for {
		select {
		case <-ctx.Done():
			return nil
		case now := <-ticker.C:
			dt := now.Sub(lastTick).Seconds()
			if dt <= 0 || dt > 1.0 {
				dt = s.tickInterval.Seconds()
			}
			lastTick = now

			fp := s.getFloorplan()
			frame := s.stepAndSynthesize(now, dt, fp)

			select {
			case out <- frame:
			case <-ctx.Done():
				return nil
			}
		}
	}
}

func (s *SimulatorSource) stepAndSynthesize(now time.Time, dt float64, fp model.Floorplan) model.SignalFrame {
	s.mu.Lock()
	defer s.mu.Unlock()

	// 1. Advance virtual walkers (freeze phase & effective velocity when paused).
	if !s.paused {
		s.phase += dt * 4.5
		baseSpeed := 1.25 * s.speedScale // meters per second (typical indoor walk)
		for _, w := range s.walkers {
			var target model.Point2D
			hasTarget := false
			if w.manualGoal != nil {
				target = *w.manualGoal
				hasTarget = true
			} else if s.autoWalk && len(w.waypoints) > 0 {
				if now.Before(w.pauseUntil) {
					w.vx *= 0.6
					w.vy *= 0.6
					continue
				}
				wp := w.waypoints[w.wpIdx%len(w.waypoints)]
				// Scale waypoints proportionally if floorplan size changed.
				target = model.Point2D{
					X: rfmath.Clamp(wp.X*(fp.WidthM/14.0), 0.6, math.Max(1.0, fp.WidthM-0.6)),
					Y: rfmath.Clamp(wp.Y*(fp.HeightM/10.0), 0.6, math.Max(1.0, fp.HeightM-0.6)),
				}
				hasTarget = true
			}

			if !hasTarget {
				w.vx *= 0.5
				w.vy *= 0.5
				continue
			}

			dx := target.X - w.x
			dy := target.Y - w.y
			dist := math.Hypot(dx, dy)
			if dist < 0.25 {
				if w.manualGoal != nil {
					w.manualGoal = nil
					w.vx = 0
					w.vy = 0
				} else {
					w.wpIdx = (w.wpIdx + 1) % len(w.waypoints)
					w.pauseUntil = now.Add(time.Duration(600+s.rng.Intn(900)) * time.Millisecond)
					w.vx = 0
					w.vy = 0
				}
				continue
			}

			step := math.Min(dist, baseSpeed*dt)
			w.vx = (dx / dist) * baseSpeed
			w.vy = (dy / dist) * baseSpeed
			w.x = rfmath.Clamp(w.x+(dx/dist)*step, 0.3, math.Max(1.0, fp.WidthM-0.3))
			w.y = rfmath.Clamp(w.y+(dy/dist)*step, 0.3, math.Max(1.0, fp.HeightM-0.3))
		}
	}

	// 2. Collect APs and Sensor Nodes from the active floorplan.
	var aps []model.Anchor
	var sensors []model.Anchor
	for _, a := range fp.Anchors {
		if a.Role == "sensor" {
			sensors = append(sensors, a)
		} else {
			aps = append(aps, a)
		}
	}

	// Fallback anchors if the user cleared the floorplan.
	if len(aps) == 0 {
		aps = []model.Anchor{
			{ID: "sim-mesh-main", Label: "HomeMesh-5G (connected)", Role: "ap", BSSID: "aa:bb:cc:11:22:01", X: fp.WidthM * 0.72, Y: fp.HeightM * 0.28, TxPower1m: -38},
			{ID: "sim-mesh-up1", Label: "HomeMesh-5G", Role: "ap", BSSID: "aa:bb:cc:11:22:02", X: fp.WidthM * 0.24, Y: fp.HeightM * 0.22, TxPower1m: -46},
			{ID: "sim-mesh-down1", Label: "HomeMesh-5G", Role: "ap", BSSID: "aa:bb:cc:11:22:03", X: fp.WidthM * 0.26, Y: fp.HeightM * 0.78, TxPower1m: -50},
			{ID: "sim-mesh-room2", Label: "HomeMesh-5G", Role: "ap", BSSID: "aa:bb:cc:11:22:04", X: fp.WidthM * 0.80, Y: fp.HeightM * 0.74, TxPower1m: -41},
			{ID: "sim-mesh-up2", Label: "HomeMesh-5G", Role: "ap", BSSID: "aa:bb:cc:11:22:05", X: fp.WidthM * 0.52, Y: fp.HeightM * 0.14, TxPower1m: -49},
		}
	}
	if len(sensors) == 0 {
		sensors = []model.Anchor{
			{ID: "sim-rx-1", Label: "Ubuntu-Host", Role: "sensor", NodeID: "local", X: fp.WidthM * 0.5, Y: fp.HeightM * 0.5},
		}
	}

	pathLoss := fp.Calibration.PathLossExponent
	if pathLoss <= 0 {
		pathLoss = 2.65
	}

	channels := []int{36, 44, 149, 6, 11, 1}
	freqs := []int{5180, 5220, 5745, 2437, 2462, 2412}
	// Wi-Fi 5 (802.11ac) is strictly 5 GHz-only; pair 2.4 GHz channels with Wi-Fi 4 / Wi-Fi 3.
	gens := []string{"Wi-Fi 7", "Wi-Fi 6", "Wi-Fi 5", "Wi-Fi 4", "Wi-Fi 4", "Wi-Fi 3"}

	prealloc := len(aps) * len(sensors)
	if prealloc > maxSamplesPerFrame {
		prealloc = maxSamplesPerFrame
	}
	samples := make([]model.SignalSample, 0, prealloc)
simOuter:
	for ai, ap := range aps {
		bssid := ap.BSSID
		if bssid == "" {
			bssid = fmt.Sprintf("aa:bb:cc:11:22:%02x", ai+1)
		}
		txPwr := ap.TxPower1m
		if txPwr == 0 {
			txPwr = fp.Calibration.DefaultTxPower1m
			if txPwr == 0 {
				txPwr = -38.0
			}
		}
		ch := channels[ai%len(channels)]
		freq := freqs[ai%len(freqs)]
		gen := gens[ai%len(gens)]

		for si, sensor := range sensors {
			if len(samples) >= maxSamplesPerFrame {
				break simOuter
			}
			nodeID := sensor.NodeID
			if nodeID == "" {
				nodeID = sensor.ID
			}

			dist := rfmath.Dist(ap.X, ap.Y, sensor.X, sensor.Y)
			wallLoss := rfmath.WallAttenuationAlongRay(ap.X, ap.Y, sensor.X, sensor.Y, fp.Walls)
			rssi := rfmath.PredictRSSI(txPwr, pathLoss, dist, wallLoss)

			// Thermal receiver noise (low baseline jitter).
			rssi += s.rng.NormFloat64() * 0.35

			// Compute human-body Fresnel shadowing and DensePose band-selective CSI scattering.
			totalBodyLoss := 0.0
			totalDoppler := 0.0
			var bandMod [6]float64
			walkerGaitNum := 0.0
			walkerGaitDen := 0.0
			for _, w := range s.walkers {
				excess := rfmath.FresnelExcessPath(ap.X, ap.Y, sensor.X, sensor.Y, w.x, w.y)
				speed := 0.0
				if !s.paused {
					speed = math.Hypot(w.vx, w.vy)
				}
				// Tight Fresnel ellipse sensitivity so only links the walker crosses react strongly.
				spatialWeight := math.Exp(-excess / 0.26)
				nearEnd := math.Exp(-math.Min(rfmath.Dist(ap.X, ap.Y, w.x, w.y), rfmath.Dist(sensor.X, sensor.Y, w.x, w.y)) / 0.85)
				influence := math.Max(spatialWeight, nearEnd*0.35)

				if influence > 0.05 {
					// Body attenuation (dB) + dynamic step modulation.
					osc := 0.55 + 0.45*math.Sin(s.phase*w.gaitRate+float64(ai*3+si))
					bodyDrop := influence * w.bodyGain * (4.0 + 3.2*osc)
					if speed < 0.05 {
						bodyDrop *= 0.35
					}
					wDoppler := influence * (0.15 + speed*0.65) * (0.82 + 0.18*w.bodyGain)
					totalBodyLoss += bodyDrop
					totalDoppler += wDoppler
					walkerGaitNum += wDoppler * w.gaitRate
					walkerGaitDen += wDoppler
					for b := 0; b < 6; b++ {
						bandMod[b] += wDoppler * (1.2 + 24.0*w.partWeights[b])
					}
				}
			}
			effGait := 1.2
			if walkerGaitDen > 1e-6 {
				effGait = walkerGaitNum / walkerGaitDen
			}

			rssi = rfmath.Clamp(rssi-totalBodyLoss+s.rng.NormFloat64()*(0.22+totalDoppler*0.95), -98, -18)

			// Synthesize 52 OFDM subcarrier CSI amplitudes.
			csi := make([]float64, 52)
			baseAmp := 18.0 + (rssi+95.0)*0.45
			for k := 0; k < 52; k++ {
				kf := float64(k) / 52.0
				band := (k * 6) / 52
				// Static room multipath frequency-selective envelope.
				staticEnv := baseAmp * (0.85 + 0.25*math.Sin(kf*math.Pi*3.0+float64(ai+si)))
				// Per-band RF DensePose scattering shift with constructive/destructive polarity.
				polarity := -1.0
				if (k+ai)%2 == 0 {
					polarity = 1.0
				}
				envMod := 0.58 + 0.42*math.Sin(kf*math.Pi*7.0+s.phase*effGait+float64(ai*2+si))
				dyn := polarity * bandMod[band] * envMod
				noise := s.rng.NormFloat64() * (0.28 + totalDoppler*0.95)
				csi[k] = math.Max(1.0, math.Round((staticEnv+dyn+noise)*100)/100)
			}

			samples = append(samples, model.SignalSample{
				BSSID:       bssid,
				SSID:        ap.Label,
				Channel:     ch,
				FreqMHz:     freq,
				WiFiGen:     gen,
				RSSI:        math.Round(rssi*10) / 10,
				Noise:       -95,
				LinkQuality: rfmath.RSSIToQuality(rssi),
				CSI:         csi,
				SourceNode:  nodeID,
			})
		}
	}

	return model.SignalFrame{
		Timestamp:  now,
		SourceMode: model.SourceSimulator,
		Interface:  s.InterfaceName(),
		Samples:    samples,
	}
}
