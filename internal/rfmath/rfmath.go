package rfmath

import (
	"math"

	"wavemap/internal/model"
)

// Clamp restricts v to [lo, hi], returning lo if v is NaN or infinite.
func Clamp(v, lo, hi float64) float64 {
	if math.IsNaN(v) || math.IsInf(v, 0) {
		return lo
	}
	if v < lo {
		return lo
	}
	if v > hi {
		return hi
	}
	return v
}

// Dist computes Euclidean distance between two 2D points.
func Dist(x1, y1, x2, y2 float64) float64 {
	return math.Hypot(x2-x1, y2-y1)
}

// SegmentsIntersect checks if segment (p1->p2) intersects segment (q1->q2).
func SegmentsIntersect(x1, y1, x2, y2, x3, y3, x4, y4 float64) bool {
	ccw := func(ax, ay, bx, by, cx, cy float64) float64 {
		return (bx-ax)*(cy-ay) - (by-ay)*(cx-ax)
	}
	d1 := ccw(x1, y1, x2, y2, x3, y3)
	d2 := ccw(x1, y1, x2, y2, x4, y4)
	d3 := ccw(x3, y3, x4, y4, x1, y1)
	d4 := ccw(x3, y3, x4, y4, x2, y2)

	if ((d1 > 0 && d2 < 0) || (d1 < 0 && d2 > 0)) &&
		((d3 > 0 && d4 < 0) || (d3 < 0 && d4 > 0)) {
		return true
	}
	return false
}

// WallAttenuationAlongRay computes total dB attenuation from walls intersecting (x1,y1)->(x2,y2).
func WallAttenuationAlongRay(x1, y1, x2, y2 float64, walls []model.Wall) float64 {
	total := 0.0
	for _, w := range walls {
		if SegmentsIntersect(x1, y1, x2, y2, w.X1, w.Y1, w.X2, w.Y2) {
			total += w.AttenuationDB
		}
	}
	return total
}

// FresnelExcessPath returns (dist(A, P) + dist(P, B) - dist(A, B)) in meters.
// Points with small excess path length lie inside the primary RF Fresnel ellipse between A and B.
func FresnelExcessPath(ax, ay, bx, by, px, py float64) float64 {
	dAB := Dist(ax, ay, bx, by)
	if dAB < 1e-6 {
		return Dist(ax, ay, px, py)
	}
	return Dist(ax, ay, px, py) + Dist(px, py, bx, by) - dAB
}

// PointInRoom reports whether (x, y) is inside room bounds.
func PointInRoom(x, y float64, r model.Room) bool {
	return x >= r.X && x <= r.X+r.W && y >= r.Y && y <= r.Y+r.H
}

// FindRoom returns the first room containing (x, y), if any.
func FindRoom(x, y float64, rooms []model.Room) (model.Room, bool) {
	for _, r := range rooms {
		if PointInRoom(x, y, r) {
			return r, true
		}
	}
	return model.Room{}, false
}

// PredictRSSI computes expected RSSI in dBm using the Log-Distance Multi-Wall Path Loss Model.
func PredictRSSI(txPower1m, pathLossExp, distanceM, wallLossDB float64) float64 {
	if distanceM < 0.35 {
		distanceM = 0.35
	}
	if pathLossExp <= 0 {
		pathLossExp = 2.6
	}
	rssi := txPower1m - 10.0*pathLossExp*math.Log10(distanceM) - wallLossDB
	return Clamp(rssi, -100, -15)
}

// EstimateDistanceM estimates distance in meters from measured RSSI using Log-Distance inversion.
func EstimateDistanceM(rssi, txPower1m, pathLossExp float64) float64 {
	if pathLossExp <= 0 {
		pathLossExp = 2.6
	}
	exp := (txPower1m - rssi) / (10.0 * pathLossExp)
	d := math.Pow(10.0, exp)
	return Clamp(d, 0.3, 45.0)
}

// RSSIToQuality converts dBm RSSI (-95..-35) to a normalized 0..1 link quality metric.
func RSSIToQuality(rssi float64) float64 {
	return Clamp((rssi+95.0)/60.0, 0.0, 1.0)
}

// FreqMHzToChannel converts a 2.4 GHz, 5 GHz, or 6 GHz Wi-Fi frequency in MHz to its channel number.
func FreqMHzToChannel(freq int) int {
	switch {
	case freq == 2484:
		return 14
	case freq >= 2412 && freq <= 2472:
		return (freq - 2407) / 5
	case freq >= 5005 && freq <= 5895:
		return (freq - 5000) / 5
	case freq == 5935:
		return 2
	case freq >= 5955 && freq <= 7115:
		return (freq - 5950) / 5
	default:
		return 0
	}
}

// BandFromFreqChannel returns "2.4GHz", "5GHz", or "6GHz".
func BandFromFreqChannel(freqMHz, channel int) string {
	switch {
	case freqMHz >= 5925:
		return "6GHz"
	case freqMHz >= 5000:
		return "5GHz"
	case freqMHz >= 2400 && freqMHz < 3000:
		return "2.4GHz"
	case channel > 14:
		return "5GHz"
	case channel > 0:
		return "2.4GHz"
	default:
		return "5GHz"
	}
}

// Is24GHzBand reports whether the given frequency/channel is explicitly in the 2.4 GHz band.
func Is24GHzBand(freqMHz, channel int) bool {
	return (freqMHz >= 2400 && freqMHz < 3000) || (freqMHz == 0 && channel >= 1 && channel <= 14)
}

// BandTxPower1m applies a Friis 1m reference offset so 2.4 GHz, 5 GHz, and 6 GHz
// distance estimates stay calibrated across Wi-Fi 1 through Wi-Fi 8.
func BandTxPower1m(defaultTx float64, freqMHz, channel int) float64 {
	if freqMHz >= 5925 {
		return defaultTx - 2.0
	}
	if Is24GHzBand(freqMHz, channel) {
		return defaultTx + 5.0
	}
	return defaultTx
}
