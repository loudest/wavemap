package engine

import "math"

// Kalman1D is a lightweight scalar Kalman filter for smoothing noisy RSSI measurements.
type Kalman1D struct {
	initialized bool
	x           float64 // state estimate
	p           float64 // estimate covariance
	q           float64 // process noise
	r           float64 // measurement noise
}

// NewKalman1D creates a 1D Kalman filter tuned for indoor Wi-Fi RSSI (dBm).
func NewKalman1D(q, r float64) *Kalman1D {
	return &Kalman1D{
		q: q,
		r: r,
		p: 1.0,
	}
}

// Update incorporates a new measurement z and returns the filtered estimate.
func (k *Kalman1D) Update(z float64) float64 {
	if !k.initialized {
		k.x = z
		k.p = 1.0
		k.initialized = true
		return k.x
	}
	// Predict
	k.p += k.q
	denom := k.p + k.r
	if denom <= 0 || math.IsNaN(denom) || math.IsInf(denom, 0) {
		k.x = z
		return k.x
	}
	// Update
	gain := k.p / denom
	k.x += gain * (z - k.x)
	k.p *= (1.0 - gain)
	return k.x
}

// Value returns the current filtered state.
func (k *Kalman1D) Value() float64 {
	return k.x
}

// Tracker2D is an alpha-beta kinematic filter for smooth 2D target position & velocity tracking.
type Tracker2D struct {
	X, Y   float64
	VX, VY float64
	Alpha  float64
	Beta   float64
	init   bool
}

// NewTracker2D creates a 2D alpha-beta tracker.
func NewTracker2D(x, y float64) *Tracker2D {
	return &Tracker2D{
		X:     x,
		Y:     y,
		Alpha: 0.42,
		Beta:  0.14,
		init:  true,
	}
}

// Update advances the tracker with a new observed position (mx, my) after dt seconds.
func (t *Tracker2D) Update(mx, my, dt float64) {
	if dt < 0.05 {
		dt = 0.05
	} else if dt > 1.0 {
		dt = 1.0
	}
	if !t.init {
		t.X = mx
		t.Y = my
		t.init = true
		return
	}
	// Predict
	px := t.X + t.VX*dt
	py := t.Y + t.VY*dt
	// Residual
	rx := mx - px
	ry := my - py
	// Correct
	t.X = px + t.Alpha*rx
	t.Y = py + t.Alpha*ry
	t.VX = t.VX + (t.Beta/dt)*rx
	t.VY = t.VY + (t.Beta/dt)*ry

	// Frame-rate-independent velocity damping so stopped targets settle cleanly across varying Hz.
	damp := math.Exp(-dt / 0.95)
	t.VX *= damp
	t.VY *= damp
}
