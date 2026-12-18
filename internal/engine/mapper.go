package engine

import (
	"encoding/json"
	"fmt"
	"math"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"

	"wavemap/internal/model"
	"wavemap/internal/rfmath"
)

type signalTracker struct {
	key          string
	sourceNode   string
	bssid        string
	ssid         string
	channel      int
	freqMHz      int
	wifiGen      string
	kf           *Kalman1D
	window       []float64
	rawRSSI      float64
	filteredRSSI float64
	baselineRSSI float64
	baselineInit bool
	baselineCSI  []float64
	lastCSI      []float64
	csiEnergy    float64
	motionScore  float64
	stdDev       float64
	deltaDB      float64
	lastSeen     time.Time
}

func normalizeTargetLayer(layer string) string {
	switch layer {
	case "above":
		return "above"
	case "below":
		return "below"
	default:
		return "room"
	}
}

func targetZForLayer(layer string) float64 {
	switch layer {
	case "above":
		return 4.55
	case "below":
		return -1.85
	default:
		return 1.2
	}
}

type targetState struct {
	id         string
	label      string
	tracker    *Tracker2D
	z          float64
	layer      string
	prevVX     float64
	prevVY     float64
	confidence float64
	method     string
	trail      []model.Point2D
	lastUpdate time.Time
	missed     int
	densepose  densePoseState
}

// Mapper processes incoming SignalFrames into real-time room coverage maps,
// inferred RF obstructions, Radio Tomographic Imaging (RTI) motion heatmaps,
// tracked moving targets, and per-room occupancy states.
const (
	defaultTrailRetentionMin = 10
	minTrailRetentionMin     = 1
	maxTrailRetentionMin     = 60
	maxTrailPoints           = 900
	maxFadedTrails           = 8
	targetIdentityRetention  = 24 * time.Hour
	targetReacquireGateM     = 4.8
	maxTrackedSignals        = 512
	signalEvictAge           = 5 * time.Minute
	maxFloorplanRooms        = 128
	maxFloorplanWalls        = 256
	maxFloorplanAnchors      = 128
	maxFloorplanFingerprints = 512
	maxFingerprintSignals    = 64
	maxMeshOverrides         = maxTrackedSignals

	// RF DensePose-inspired person Re-ID parameters
	densePoseDim            = 12
	densePoseParts          = 6
	densePoseCSIStrongSim   = 0.86
	densePoseSpatialMinSim  = 0.60
	densePoseCrossingFreeze = 1.6
)

type densePoseObs struct {
	valid      bool
	hasCSI     bool
	embedding  [densePoseDim]float64
	bodyParts  [densePoseParts]float64
	shadowDB   float64
	gaitHz     float64
	heightEstM float64
}

func emptyDensePoseObs() densePoseObs {
	return densePoseObs{
		bodyParts:  [densePoseParts]float64{1.0 / 6.0, 1.0 / 6.0, 1.0 / 6.0, 1.0 / 6.0, 1.0 / 6.0, 1.0 / 6.0},
		heightEstM: 1.70,
	}
}

type densePoseState struct {
	signatureID     string
	hasCSI          bool
	obsCount        uint32
	emaEmbedding    [densePoseDim]float64
	emaParts        [densePoseParts]float64
	shadowDB        float64
	gaitHz          float64
	heightEstM      float64
	reidConfidence  float64
	reidMatches     uint32
	sigLocked       bool
	lastReIDEventAt time.Time
}

func defaultDensePoseState(targetID string) densePoseState {
	var zero [densePoseDim]float64
	return densePoseState{
		signatureID: computeDensePoseSignatureID(targetID, &zero, false),
		emaParts:    [densePoseParts]float64{1.0 / 6.0, 1.0 / 6.0, 1.0 / 6.0, 1.0 / 6.0, 1.0 / 6.0, 1.0 / 6.0},
		heightEstM:  1.70,
	}
}

func newDensePoseStateFromObs(targetID string, obs densePoseObs) densePoseState {
	if !obs.valid {
		return defaultDensePoseState(targetID)
	}
	conf := 0.72
	if obs.hasCSI {
		conf = 0.86
	}
	return densePoseState{
		signatureID:    computeDensePoseSignatureID(targetID, &obs.embedding, obs.hasCSI),
		hasCSI:         obs.hasCSI,
		obsCount:       1,
		emaEmbedding:   obs.embedding,
		emaParts:       obs.bodyParts,
		shadowDB:       obs.shadowDB,
		gaitHz:         obs.gaitHz,
		heightEstM:     obs.heightEstM,
		reidConfidence: conf,
	}
}

func (dp *densePoseState) update(targetID string, obs densePoseObs, similarity float64, frozen bool) {
	if !obs.valid {
		return
	}
	if dp.obsCount < math.MaxUint32 {
		dp.obsCount++
	}
	if obs.hasCSI && !dp.hasCSI {
		dp.hasCSI = true
		dp.emaEmbedding = obs.embedding
		dp.emaParts = obs.bodyParts
		dp.shadowDB = obs.shadowDB
		dp.gaitHz = obs.gaitHz
		dp.heightEstM = obs.heightEstM
		sim := similarity
		if sim < 0.84 {
			sim = 0.84
		}
		dp.reidConfidence = rfmath.Clamp(sim, 0, 1)
		dp.signatureID = computeDensePoseSignatureID(targetID, &dp.emaEmbedding, true)
		dp.sigLocked = false
		return
	}

	alpha := 0.18
	if frozen {
		alpha = 0.03
	} else if dp.obsCount <= 3 {
		alpha = 0.42
	}
	for i := 0; i < densePoseDim; i++ {
		dp.emaEmbedding[i] = (1.0-alpha)*dp.emaEmbedding[i] + alpha*obs.embedding[i]
	}
	normalizeVec12(&dp.emaEmbedding)

	partSum := 0.0
	for b := 0; b < densePoseParts; b++ {
		dp.emaParts[b] = (1.0-alpha)*dp.emaParts[b] + alpha*obs.bodyParts[b]
		partSum += dp.emaParts[b]
	}
	if partSum > 1e-6 {
		for b := 0; b < densePoseParts; b++ {
			dp.emaParts[b] /= partSum
		}
	}
	dp.shadowDB = (1.0-alpha)*dp.shadowDB + alpha*obs.shadowDB
	dp.gaitHz = (1.0-alpha)*dp.gaitHz + alpha*obs.gaitHz
	dp.heightEstM = rfmath.Clamp((1.0-alpha)*dp.heightEstM+alpha*obs.heightEstM, 1.48, 2.02)
	if isFinite(similarity) && similarity > 0 {
		dp.reidConfidence = rfmath.Clamp(0.55*dp.reidConfidence+0.45*similarity, 0, 1)
	}
	if !dp.sigLocked && dp.obsCount >= 3 {
		dp.signatureID = computeDensePoseSignatureID(targetID, &dp.emaEmbedding, dp.hasCSI)
		dp.sigLocked = true
	}
}

func (dp *densePoseState) toProfile(targetID string, active bool, speedMPS float64) *model.DensePoseProfile {
	sigID := dp.signatureID
	if sigID == "" {
		sigID = computeDensePoseSignatureID(targetID, &dp.emaEmbedding, dp.hasCSI)
	}
	mode := "rssi_gait_profile"
	if dp.hasCSI {
		mode = "csi_densepose"
	}
	posture := "standing"
	if !active {
		posture = "stationary"
	} else if speedMPS >= 1.95 {
		posture = "running"
	} else if speedMPS >= 0.28 {
		posture = "walking"
	} else if dp.hasCSI && dp.shadowDB > 1.2 && (dp.emaParts[0]+dp.emaParts[1]) < 0.34 {
		posture = "crouching"
	}

	parts := make([]float64, densePoseParts)
	partSum := 0.0
	for b := 0; b < densePoseParts; b++ {
		partSum += dp.emaParts[b]
	}
	for b := 0; b < densePoseParts; b++ {
		v := dp.emaParts[b]
		if partSum <= 1e-6 {
			v = 1.0 / 6.0
		}
		parts[b] = math.Round(rfmath.Clamp(v, 0, 1)*1000) / 1000
	}
	emb := make([]float64, densePoseDim)
	for i := 0; i < densePoseDim; i++ {
		emb[i] = math.Round(dp.emaEmbedding[i]*1000) / 1000
	}
	height := dp.heightEstM
	if height <= 0 {
		height = 1.70
	}
	return &model.DensePoseProfile{
		SignatureID:    sigID,
		Mode:           mode,
		Posture:        posture,
		ReIDConfidence: math.Round(rfmath.Clamp(dp.reidConfidence, 0, 1)*100) / 100,
		ReIDMatches:    dp.reidMatches,
		HeightEstM:     math.Round(rfmath.Clamp(height, 1.48, 2.02)*100) / 100,
		GaitHz:         math.Round(rfmath.Clamp(dp.gaitHz, 0, 3.5)*100) / 100,
		BodyParts:      parts,
		Embedding:      emb,
	}
}

func normalizeVec12(v *[densePoseDim]float64) {
	sq := 0.0
	for i := 0; i < densePoseDim; i++ {
		if isFinite(v[i]) {
			sq += v[i] * v[i]
		}
	}
	norm := math.Sqrt(sq)
	if norm > 1e-9 && isFinite(norm) {
		for i := 0; i < densePoseDim; i++ {
			if isFinite(v[i]) {
				v[i] /= norm
			} else {
				v[i] = 0
			}
		}
	} else {
		for i := 0; i < densePoseDim; i++ {
			v[i] = 0
		}
	}
}

func cosineSim12(a, b *[densePoseDim]float64) float64 {
	var dot, na, nb float64
	for i := 0; i < densePoseDim; i++ {
		dot += a[i] * b[i]
		na += a[i] * a[i]
		nb += b[i] * b[i]
	}
	denom := math.Sqrt(na * nb)
	if denom <= 1e-9 || !isFinite(denom) {
		return 0
	}
	return rfmath.Clamp(dot/denom, 0, 1)
}

func computeDensePoseSignatureID(seedID string, emb *[densePoseDim]float64, hasCSI bool) string {
	hasEnergy := false
	var h uint64 = 14695981039346656037
	modeByte := byte('R')
	if hasCSI {
		modeByte = byte('C')
	}
	h ^= uint64(modeByte)
	h *= 1099511628211
	for i := 0; i < densePoseDim; i++ {
		if math.Abs(emb[i]) > 1e-4 {
			hasEnergy = true
		}
		q := int32(math.Round(rfmath.Clamp(emb[i]*12.0, -16.0, 16.0)))
		h ^= uint64(uint32(q))
		h *= 1099511628211
	}
	if !hasEnergy {
		h = goStableHash(seedID)
	}
	return fmt.Sprintf("dp-%08x", uint32(h&0xffffffff))
}

func estimateRSSICadenceHz(window []float64, sampleRateHz float64) float64 {
	if len(window) < 4 {
		return 0
	}
	sum := 0.0
	for _, v := range window {
		sum += v
	}
	mean := sum / float64(len(window))
	state := 0
	transitions := 0
	for _, v := range window {
		diff := v - mean
		if diff >= 0.32 {
			if state == -1 {
				transitions++
			}
			state = 1
		} else if diff <= -0.32 {
			if state == 1 {
				transitions++
			}
			state = -1
		}
	}
	durS := float64(len(window)-1) / rfmath.Clamp(sampleRateHz, 1.0, 30.0)
	if durS <= 1e-4 {
		return 0
	}
	return rfmath.Clamp((float64(transitions)*0.5)/durS, 0, 3.5)
}

// solveOptimalAssignment solves exact maximum-cardinality, minimum-total-cost assignment
// for small bipartite graphs (active targets <= 3, resting gallery <= 8, candidate peaks <= 3).
// Entries in costs < 0 represent disallowed edges. Returns row -> col (-1 if unmatched).
func solveOptimalAssignment(costs [][]float64) []int {
	rows := len(costs)
	if rows == 0 {
		return nil
	}
	cols := len(costs[0])
	res := make([]int, rows)
	for i := range res {
		res[i] = -1
	}
	if cols == 0 {
		return res
	}
	if rows <= cols {
		bestCount := 0
		bestCost := math.Inf(1)
		cur := make([]int, rows)
		for i := range cur {
			cur[i] = -1
		}
		usedCol := make([]bool, cols)

		var dfs func(r, matched int, costSum float64)
		dfs = func(r, matched int, costSum float64) {
			if matched+(rows-r) < bestCount {
				return
			}
			if r == rows {
				if matched > bestCount || (matched == bestCount && costSum+1e-9 < bestCost) {
					bestCount = matched
					bestCost = costSum
					copy(res, cur)
				}
				return
			}
			for c := 0; c < cols; c++ {
				if !usedCol[c] && costs[r][c] >= 0 {
					usedCol[c] = true
					cur[r] = c
					dfs(r+1, matched+1, costSum+costs[r][c])
					cur[r] = -1
					usedCol[c] = false
				}
			}
			dfs(r+1, matched, costSum)
		}
		dfs(0, 0, 0)
		return res
	}

	// Transpose when rows > cols so recursion depth is min(rows, cols) <= 3.
	tCosts := make([][]float64, cols)
	for c := 0; c < cols; c++ {
		tCosts[c] = make([]float64, rows)
		for r := 0; r < rows; r++ {
			tCosts[c][r] = costs[r][c]
		}
	}
	colToRow := solveOptimalAssignment(tCosts)
	for c, r := range colToRow {
		if r >= 0 && r < rows {
			res[r] = c
		}
	}
	return res
}

func sanitizeHexColor(raw, fallback string) string {
	s := strings.TrimSpace(raw)
	if (len(s) != 4 && len(s) != 7) || s[0] != '#' {
		return fallback
	}
	for i := 1; i < len(s); i++ {
		b := s[i]
		isHex := (b >= '0' && b <= '9') || (b >= 'a' && b <= 'f') || (b >= 'A' && b <= 'F')
		if !isHex {
			return fallback
		}
	}
	return strings.ToLower(s)
}

func sanitizeWallMaterial(raw string) string {
	switch strings.ToLower(strings.TrimSpace(raw)) {
	case "drywall", "concrete", "glass", "wood", "brick", "metal", "exterior":
		return strings.ToLower(strings.TrimSpace(raw))
	default:
		return "drywall"
	}
}

func normalizeLoopbackHTTPURL(raw string) (string, bool) {
	s := strings.TrimSpace(raw)
	if s == "" || len(s) > 256 || strings.ContainsAny(s, " \t\r\n@?#\\") {
		return "", false
	}
	for i := 0; i < len(s); i++ {
		if s[i] <= 0x20 || s[i] == 0x7f {
			return "", false
		}
	}
	if !strings.HasPrefix(strings.ToLower(s), "http://") {
		return "", false
	}
	rest := s[len("http://"):]
	authority, path := rest, ""
	if idx := strings.IndexByte(rest, '/'); idx >= 0 {
		authority = rest[:idx]
		path = rest[idx:]
	}
	if authority == "" {
		return "", false
	}
	normPath := strings.TrimRight(path, "/")
	switch normPath {
	case "", "/v1", "/v1/chat/completions", "/v1/models":
	default:
		return "", false
	}
	var host, portStr string
	var isIPv6 bool
	if strings.HasPrefix(authority, "[") {
		rb := strings.IndexByte(authority, ']')
		if rb < 0 {
			return "", false
		}
		host = strings.ToLower(authority[1:rb])
		rem := authority[rb+1:]
		if rem == "" {
			portStr = "80"
		} else if strings.HasPrefix(rem, ":") {
			portStr = rem[1:]
		} else {
			return "", false
		}
		isIPv6 = true
	} else if colon := strings.LastIndexByte(authority, ':'); colon >= 0 {
		host = strings.ToLower(authority[:colon])
		portStr = authority[colon+1:]
		if strings.Contains(host, ":") {
			return "", false
		}
	} else {
		host = strings.ToLower(authority)
		portStr = "80"
	}
	if portStr == "" {
		return "", false
	}
	for i := 0; i < len(portStr); i++ {
		if portStr[i] < '0' || portStr[i] > '9' {
			return "", false
		}
	}
	port, err := strconv.Atoi(portStr)
	if err != nil || port < 1 || port > 65535 {
		return "", false
	}
	var hostDisplay string
	switch {
	case host == "127.0.0.1" && !isIPv6:
		hostDisplay = "127.0.0.1"
	case host == "localhost" && !isIPv6:
		hostDisplay = "localhost"
	case host == "::1" && isIPv6:
		hostDisplay = "[::1]"
	default:
		return "", false
	}
	return fmt.Sprintf("http://%s:%d", hostDisplay, port), true
}

func sanitizeWallInferenceConfig(cfg *model.WallInferenceConfig) {
	switch strings.TrimSpace(cfg.Mode) {
	case "browser_llm", "local_llm":
		cfg.Mode = strings.TrimSpace(cfg.Mode)
	default:
		cfg.Mode = "edge"
	}
	cleanBM := sanitizeMapperText(cfg.BrowserModel, 128)
	if !model.IsAllowedBrowserLLMModel(cleanBM) {
		cleanBM = model.DefaultBrowserLLMModel
	}
	cfg.BrowserModel = cleanBM
	if normEP, ok := normalizeLoopbackHTTPURL(cfg.LocalEndpoint); ok {
		cfg.LocalEndpoint = normEP
	} else {
		cfg.LocalEndpoint = model.DefaultLocalLLMEndpoint
	}
	cfg.LocalModel = sanitizeMapperText(cfg.LocalModel, 128)
	if cfg.AutoRefineSec <= 0 {
		cfg.AutoRefineSec = 0
	} else if cfg.AutoRefineSec < 15 {
		cfg.AutoRefineSec = 15
	} else if cfg.AutoRefineSec > 300 {
		cfg.AutoRefineSec = 300
	}
}

func sanitizeFloorplan(fp *model.Floorplan) {
	cleanName := sanitizeMapperText(fp.Name, 80)
	if cleanName == "" {
		cleanName = "WaveMap Floorplan"
	}
	fp.Name = cleanName
	if !isFinite(fp.WidthM) || fp.WidthM <= 0 {
		fp.WidthM = 14
	} else {
		fp.WidthM = rfmath.Clamp(fp.WidthM, 2.0, 200.0)
	}
	if !isFinite(fp.HeightM) || fp.HeightM <= 0 {
		fp.HeightM = 10
	} else {
		fp.HeightM = rfmath.Clamp(fp.HeightM, 2.0, 200.0)
	}
	if !isFinite(fp.Calibration.PathLossExponent) || fp.Calibration.PathLossExponent <= 0 {
		fp.Calibration.PathLossExponent = 2.65
	} else {
		fp.Calibration.PathLossExponent = rfmath.Clamp(fp.Calibration.PathLossExponent, 1.2, 6.0)
	}
	if !isFinite(fp.Calibration.DefaultTxPower1m) || fp.Calibration.DefaultTxPower1m == 0 {
		fp.Calibration.DefaultTxPower1m = -38.0
	} else {
		fp.Calibration.DefaultTxPower1m = rfmath.Clamp(fp.Calibration.DefaultTxPower1m, -90.0, 0.0)
	}
	if !isFinite(fp.Calibration.MotionThreshold) || fp.Calibration.MotionThreshold <= 0 {
		fp.Calibration.MotionThreshold = 0.26
	} else {
		fp.Calibration.MotionThreshold = rfmath.Clamp(fp.Calibration.MotionThreshold, 0.03, 0.95)
	}
	if !isFinite(fp.Calibration.BaselineAlpha) || fp.Calibration.BaselineAlpha <= 0 {
		fp.Calibration.BaselineAlpha = 0.008
	} else {
		fp.Calibration.BaselineAlpha = rfmath.Clamp(fp.Calibration.BaselineAlpha, 0.001, 0.25)
	}
	if !isFinite(fp.Calibration.GridResolutionM) || fp.Calibration.GridResolutionM < 0.2 {
		fp.Calibration.GridResolutionM = 0.4
	} else {
		fp.Calibration.GridResolutionM = rfmath.Clamp(fp.Calibration.GridResolutionM, 0.2, 2.0)
	}
	if fp.Calibration.TrailRetentionMin <= 0 {
		fp.Calibration.TrailRetentionMin = defaultTrailRetentionMin
	} else if fp.Calibration.TrailRetentionMin < minTrailRetentionMin {
		fp.Calibration.TrailRetentionMin = minTrailRetentionMin
	} else if fp.Calibration.TrailRetentionMin > maxTrailRetentionMin {
		fp.Calibration.TrailRetentionMin = maxTrailRetentionMin
	}
	sanitizeWallInferenceConfig(&fp.Calibration.WallInference)

	wLim, hLim := fp.WidthM, fp.HeightM

	if len(fp.Rooms) > maxFloorplanRooms {
		fp.Rooms = fp.Rooms[:maxFloorplanRooms]
	}
	cleanRooms := make([]model.Room, 0, len(fp.Rooms))
	for _, r := range fp.Rooms {
		if !isFinite(r.X) || !isFinite(r.Y) || !isFinite(r.W) || !isFinite(r.H) || r.W <= 0 || r.H <= 0 {
			continue
		}
		r.ID = sanitizeMapperText(r.ID, 64)
		if r.ID == "" {
			r.ID = "rm"
		}
		r.Name = sanitizeMapperText(r.Name, 64)
		if r.Name == "" {
			r.Name = "Room"
		}
		r.X = rfmath.Clamp(r.X, 0, math.Max(0, wLim-0.1))
		r.Y = rfmath.Clamp(r.Y, 0, math.Max(0, hLim-0.1))
		r.W = rfmath.Clamp(r.W, 0.1, math.Max(0.1, wLim-r.X))
		r.H = rfmath.Clamp(r.H, 0.1, math.Max(0.1, hLim-r.Y))
		r.Color = sanitizeHexColor(r.Color, "#06b6d4")
		cleanRooms = append(cleanRooms, r)
	}
	fp.Rooms = cleanRooms

	if len(fp.Walls) > maxFloorplanWalls {
		fp.Walls = fp.Walls[:maxFloorplanWalls]
	}
	cleanWalls := make([]model.Wall, 0, len(fp.Walls))
	for _, w := range fp.Walls {
		if !isFinite(w.X1) || !isFinite(w.Y1) || !isFinite(w.X2) || !isFinite(w.Y2) {
			continue
		}
		w.ID = sanitizeMapperText(w.ID, 64)
		if w.ID == "" {
			w.ID = "w"
		}
		w.X1 = rfmath.Clamp(w.X1, 0, wLim)
		w.Y1 = rfmath.Clamp(w.Y1, 0, hLim)
		w.X2 = rfmath.Clamp(w.X2, 0, wLim)
		w.Y2 = rfmath.Clamp(w.Y2, 0, hLim)
		w.Material = sanitizeWallMaterial(w.Material)
		if isFinite(w.AttenuationDB) {
			w.AttenuationDB = rfmath.Clamp(w.AttenuationDB, 0, 40)
		} else {
			w.AttenuationDB = 3.5
		}
		cleanWalls = append(cleanWalls, w)
	}
	fp.Walls = cleanWalls

	if len(fp.Anchors) > maxFloorplanAnchors {
		fp.Anchors = fp.Anchors[:maxFloorplanAnchors]
	}
	cleanAnchors := make([]model.Anchor, 0, len(fp.Anchors))
	for _, a := range fp.Anchors {
		if !isFinite(a.X) || !isFinite(a.Y) {
			continue
		}
		a.ID = sanitizeMapperText(a.ID, 64)
		if a.ID == "" {
			a.ID = "anchor"
		}
		a.Label = sanitizeMapperText(a.Label, 64)
		if strings.EqualFold(a.Role, "sensor") {
			a.Role = "sensor"
		} else {
			a.Role = "ap"
		}
		a.BSSID = strings.ToLower(sanitizeMapperText(a.BSSID, 64))
		a.NodeID = sanitizeMapperText(a.NodeID, 64)
		a.X = rfmath.Clamp(a.X, 0, wLim)
		a.Y = rfmath.Clamp(a.Y, 0, hLim)
		if isFinite(a.TxPower1m) && a.TxPower1m != 0 {
			a.TxPower1m = rfmath.Clamp(a.TxPower1m, -90, 0)
		} else {
			a.TxPower1m = 0
		}
		cleanAnchors = append(cleanAnchors, a)
	}
	fp.Anchors = cleanAnchors

	if len(fp.Fingerprints) > maxFloorplanFingerprints {
		fp.Fingerprints = fp.Fingerprints[:maxFloorplanFingerprints]
	}
	cleanFPs := make([]model.Fingerprint, 0, len(fp.Fingerprints))
	for _, f := range fp.Fingerprints {
		if !isFinite(f.X) || !isFinite(f.Y) {
			continue
		}
		f.ID = sanitizeMapperText(f.ID, 64)
		if f.ID == "" {
			f.ID = "fp"
		}
		f.Label = sanitizeMapperText(f.Label, 64)
		f.X = rfmath.Clamp(f.X, 0, wLim)
		f.Y = rfmath.Clamp(f.Y, 0, hLim)
		if isFinite(f.MeanRSSI) {
			f.MeanRSSI = rfmath.Clamp(f.MeanRSSI, -120, 0)
		} else {
			f.MeanRSSI = -70
		}
		cleanSigs := make(map[string]float64)
		for k, v := range f.Signals {
			if len(cleanSigs) >= maxFingerprintSignals {
				break
			}
			ck := strings.ToLower(sanitizeMapperText(k, 64))
			if ck != "" && isFinite(v) && v >= -120 && v <= 0 {
				cleanSigs[ck] = v
			}
		}
		f.Signals = cleanSigs
		f.SampleSize = len(cleanSigs)
		cleanFPs = append(cleanFPs, f)
	}
	fp.Fingerprints = cleanFPs
}

// thinTrail bounds a target trail to maxLen points by iteratively decimating the oldest half,
// preserving the start point, the full 60-minute path shape, and recent high-resolution points.
func thinTrail(trail []model.Point2D, maxLen int) []model.Point2D {
	if len(trail) <= maxLen || maxLen < 4 {
		return trail
	}
	cur := trail
	for len(cur) > maxLen {
		split := len(cur) / 2
		out := make([]model.Point2D, 0, len(cur)-split/2)
		for i, pt := range cur {
			if i < split {
				if i == 0 || i%2 == 0 {
					out = append(out, pt)
				}
			} else {
				out = append(out, pt)
			}
		}
		if len(out) >= len(cur) {
			break
		}
		cur = out
	}
	return cur
}

func sanitizeMapperText(raw string, maxRunes int) string {
	var b strings.Builder
	count := 0
	for _, r := range raw {
		if r < 0x20 || r == 0x7f {
			continue
		}
		if count >= maxRunes {
			break
		}
		b.WriteRune(r)
		count++
	}
	return strings.TrimSpace(b.String())
}

func isFinite(v float64) bool {
	return !math.IsNaN(v) && !math.IsInf(v, 0)
}

type fadedTrail struct {
	id        string
	label     string
	x, y      float64
	z         float64
	layer     string
	method    string
	lastSeen  time.Time
	trail     []model.Point2D
	densepose densePoseState
}

type lockedMeshPlacement struct {
	id         string
	bssid      string
	isPrimary  bool
	layer      string
	x, y, z    float64
	slotRank   int
	lastSeenAt time.Time
}

type Mapper struct {
	mu                 sync.RWMutex
	floorplan          model.Floorplan
	signals            map[string]*signalTracker
	meshNodes          []model.MeshNode
	lockedMesh         map[string]*lockedMeshPlacement
	nextMeshSlot       int
	autoMesh           bool
	maxMeshNodes       int
	meshBaseSSID       string
	meshLayerOverrides map[string]string
	targets            []*targetState
	fadedTrails        []fadedTrail
	nextTargetSeq      int
	motionGrid         model.HeatmapGrid
	coverageGrid       model.HeatmapGrid
	obstructionGrid    model.HeatmapGrid
	aboveGrid          model.HeatmapGrid
	belowGrid          model.HeatmapGrid
	walkGrid           model.HeatmapGrid
	stopGrid           model.HeatmapGrid
	rfAttenGrid        model.HeatmapGrid
	inferredWalls      []model.InferredWall
	llmWalls           []model.InferredWall
	llmWallsSource     string
	llmLastRefinedAt   time.Time
	llmLastStatus      string
	walkSamples        int
	wallExtractTicks   uint64
	nextWallSeq        uint64
	coverageDirty      bool
	meshCoverageSig    uint64
	roomStates      map[string]*model.RoomStatus
	history         []model.HistoryPoint
	events          []model.MotionEvent
	eventSeq        int
	latestCSI       []float64
	lastFrameAt     time.Time
	framesReceived  uint64
	frameTimestamps []time.Time

	// Calm baseline calibration window
	calibrating     bool
	calibrateStart  time.Time
	calibrateEnd    time.Time
	calSums         map[string]float64
	calCounts       map[string]int
	calCSISums      map[string][]float64
	calCSICounts    map[string]int
}

// NewMapper creates a signal processing and mapping engine initialized with a floorplan.
func NewMapper(fp model.Floorplan) *Mapper {
	sanitizeFloorplan(&fp)
	m := &Mapper{
		floorplan:          fp,
		signals:            make(map[string]*signalTracker),
		lockedMesh:         make(map[string]*lockedMeshPlacement),
		autoMesh:           true,
		maxMeshNodes:       0, // 0 = all detected Wi-Fi signals (up to maxTrackedSignals)
		meshLayerOverrides: make(map[string]string),
		roomStates:         make(map[string]*model.RoomStatus),
		coverageDirty:      true,
		calSums:            make(map[string]float64),
		calCounts:          make(map[string]int),
		calCSISums:         make(map[string][]float64),
		calCSICounts:       make(map[string]int),
	}
	m.initGridsLocked()
	m.rebuildStaticGridsLocked()
	return m
}

// SetFloorplan replaces the active floorplan and marks static maps for recomputation.
func (m *Mapper) SetFloorplan(fp model.Floorplan) {
	m.mu.Lock()
	defer m.mu.Unlock()
	sanitizeFloorplan(&fp)
	fp.UpdatedAt = time.Now()
	m.floorplan = fp
	m.lockedMesh = make(map[string]*lockedMeshPlacement)
	m.nextMeshSlot = 0
	m.initGridsLocked()
	m.coverageDirty = true
	m.rebuildStaticGridsLocked()
}

// UpdateCalibration updates motion, path-loss, and trail retention settings in-place
// without clearing inferred walls or locked mesh nodes.
func (m *Mapper) UpdateCalibration(motionThreshold, pathLossExp *float64, trailRetentionMin *int) {
	m.mu.Lock()
	defer m.mu.Unlock()
	rebuildStatic := false
	if motionThreshold != nil && isFinite(*motionThreshold) {
		m.floorplan.Calibration.MotionThreshold = rfmath.Clamp(*motionThreshold, 0.03, 0.95)
	}
	if pathLossExp != nil && isFinite(*pathLossExp) {
		m.floorplan.Calibration.PathLossExponent = rfmath.Clamp(*pathLossExp, 1.2, 6.0)
		rebuildStatic = true
	}
	if trailRetentionMin != nil {
		mins := *trailRetentionMin
		if mins < minTrailRetentionMin {
			mins = minTrailRetentionMin
		}
		if mins > maxTrailRetentionMin {
			mins = maxTrailRetentionMin
		}
		m.floorplan.Calibration.TrailRetentionMin = mins
	}
	m.floorplan.UpdatedAt = time.Now()
	if rebuildStatic {
		m.coverageDirty = true
		m.rebuildStaticGridsLocked()
	}
}

// GetWallInferenceConfig returns a copy of the active wall inference configuration.
func (m *Mapper) GetWallInferenceConfig() model.WallInferenceConfig {
	m.mu.RLock()
	defer m.mu.RUnlock()
	return m.floorplan.Calibration.WallInference
}

// UpdateWallInferenceConfig validates and persists wall inference mode and LLM settings.
func (m *Mapper) UpdateWallInferenceConfig(
	mode *string,
	browserModel *string,
	localEndpoint *string,
	localModel *string,
	autoRefineSec *int,
) (model.WallInferenceStatus, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	cfg := m.floorplan.Calibration.WallInference
	if mode != nil {
		v := strings.TrimSpace(*mode)
		if v != "edge" && v != "browser_llm" && v != "local_llm" {
			return model.WallInferenceStatus{}, fmt.Errorf("wall inference mode must be edge, browser_llm, or local_llm")
		}
		cfg.Mode = v
	}
	if browserModel != nil {
		clean := sanitizeMapperText(*browserModel, 128)
		if clean != "" {
			if !model.IsAllowedBrowserLLMModel(clean) {
				return model.WallInferenceStatus{}, fmt.Errorf("unsupported browser_model; choose a supported 3B/1.5B WebLLM model")
			}
			cfg.BrowserModel = clean
		}
	}
	if localEndpoint != nil {
		clean := strings.TrimSpace(*localEndpoint)
		normEP, ok := normalizeLoopbackHTTPURL(clean)
		if !ok {
			return model.WallInferenceStatus{}, fmt.Errorf("local LLM endpoint must strictly target loopback (127.0.0.1, localhost, or [::1])")
		}
		cfg.LocalEndpoint = normEP
	}
	if localModel != nil {
		cfg.LocalModel = sanitizeMapperText(*localModel, 128)
	}
	if autoRefineSec != nil {
		sec := *autoRefineSec
		if sec <= 0 {
			cfg.AutoRefineSec = 0
		} else {
			if sec < 15 {
				sec = 15
			}
			if sec > 300 {
				sec = 300
			}
			cfg.AutoRefineSec = sec
		}
	}
	sanitizeWallInferenceConfig(&cfg)
	prevMode := m.floorplan.Calibration.WallInference.Mode
	if cfg.Mode != prevMode {
		if cfg.Mode == "edge" || m.llmWallsSource != cfg.Mode {
			m.llmWalls = nil
			m.llmWallsSource = ""
			m.llmLastRefinedAt = time.Time{}
			m.llmLastStatus = ""
		}
	}
	m.floorplan.Calibration.WallInference = cfg
	m.floorplan.UpdatedAt = time.Now()
	return m.wallInferenceStatusLocked(), nil
}

// ClearLLMWalls drops any LLM-refined wall overlay and falls back immediately to edge detection.
func (m *Mapper) ClearLLMWalls() model.WallInferenceStatus {
	m.mu.Lock()
	defer m.mu.Unlock()
	m.llmWalls = nil
	m.llmWallsSource = ""
	m.llmLastRefinedAt = time.Time{}
	m.llmLastStatus = ""
	return m.wallInferenceStatusLocked()
}

// BuildWallLLMContext builds a compact ASCII + JSON room snapshot and 3B-friendly prompt for wall refinement.
func (m *Mapper) BuildWallLLMContext() (map[string]any, string, string) {
	m.mu.RLock()
	defer m.mu.RUnlock()

	cols := m.walkGrid.Cols
	rows := m.walkGrid.Rows
	width := m.floorplan.WidthM
	height := m.floorplan.HeightM
	walkedCells := 0
	asciiRows := make([]string, 0, rows)
	if cols > 0 && rows > 0 && len(m.walkGrid.Values) == cols*rows {
		for r := 0; r < rows; r++ {
			var sb strings.Builder
			sb.Grow(cols)
			for c := 0; c < cols; c++ {
				idx := r*cols + c
				w := m.walkGrid.Values[idx]
				s := m.stopGrid.Values[idx]
				a := m.rfAttenGrid.Values[idx]
				switch {
				case w >= 0.45:
					walkedCells++
					sb.WriteByte('W')
				case w >= 0.20:
					walkedCells++
					sb.WriteByte('w')
				case s >= 0.30:
					sb.WriteByte('S')
				case a >= 0.30:
					sb.WriteByte('A')
				default:
					sb.WriteByte('.')
				}
			}
			asciiRows = append(asciiRows, sb.String())
		}
	}

	anchors := []map[string]any{
		{
			"label": "Center (sensor)",
			"x":     math.Round(width*50) / 100,
			"y":     math.Round(height*50) / 100,
		},
	}
	for _, n := range m.meshNodes {
		if n.Layer != "room" {
			continue
		}
		anchors = append(anchors, map[string]any{
			"label": n.SSID,
			"x":     math.Round(n.X*100) / 100,
			"y":     math.Round(n.Y*100) / 100,
			"rssi":  math.Round(n.RSSI*10) / 10,
		})
		if len(anchors) >= 11 {
			break
		}
	}

	edgeWalls := make([]map[string]any, 0, len(m.inferredWalls))
	for i, w := range m.inferredWalls {
		if i >= 16 {
			break
		}
		edgeWalls = append(edgeWalls, map[string]any{
			"x1":         math.Round(w.X1*100) / 100,
			"y1":         math.Round(w.Y1*100) / 100,
			"x2":         math.Round(w.X2*100) / 100,
			"y2":         math.Round(w.Y2*100) / 100,
			"kind":       w.Kind,
			"confidence": math.Round(w.Confidence*100) / 100,
		})
	}

	systemPrompt := "You refine indoor room walls from Wi-Fi movement and RF attenuation maps. " +
		"Return ONLY valid JSON with no prose or markdown fences: " +
		`{"walls":[{"x1":0.0,"y1":0.0,"x2":4.0,"y2":0.0,"kind":"boundary|partition|attenuation","material":"drywall|wood|glass|concrete","confidence":0.8}]}. ` +
		"Rules: 1) Coordinates are in meters within [0,width_m]x[0,height_m]. " +
		"2) Snap walls cleanly to horizontal or vertical (Manhattan) lines where possible and merge fragmented collinear walls. " +
		"3) NEVER draw a wall through heavily walked cells ('W'); leave doorway gaps where walking crosses a wall. " +
		"4) Return an empty walls array if there is insufficient walking evidence."

	edgeCompactBytes, _ := json.Marshal(edgeWalls)
	userPrompt := fmt.Sprintf(
		"Room: %.1fm x %.1fm (grid %dx%d, walked_cells=%d, samples=%d).\n"+
			"Legend: W=walked floor, w=light walk, S=stop/turn barrier, A=RF attenuation, .=unknown.\n"+
			"Grid (row 0 = y:0m, last row = y:%.1fm; col 0 = x:0m, last col = x:%.1fm):\n"+
			"%s\n"+
			"Current edge-detected walls: %s\n"+
			`Output ONLY the refined JSON object {"walls":[...]}.`,
		width, height, cols, rows, walkedCells, m.walkSamples,
		height, width, strings.Join(asciiRows, "\n"), string(edgeCompactBytes),
	)

	ctx := map[string]any{
		"width_m":       width,
		"height_m":      height,
		"cols":          cols,
		"rows":          rows,
		"walked_cells":  walkedCells,
		"walk_samples":  m.walkSamples,
		"ascii_grid":    asciiRows,
		"anchors":       anchors,
		"edge_walls":    edgeWalls,
		"system_prompt": systemPrompt,
		"user_prompt":   userPrompt,
	}
	return ctx, systemPrompt, userPrompt
}

// ApplyLLMRefinedWalls validates proposed LLM walls with deterministic bounds and walked-space guardrails.
func (m *Mapper) ApplyLLMRefinedWalls(source string, proposed []model.ProposedWall, modelLabel string) ([]model.InferredWall, int, model.WallInferenceStatus) {
	m.mu.Lock()
	defer m.mu.Unlock()

	cleanSource := "local_llm"
	if source == "browser_llm" {
		cleanSource = "browser_llm"
	}
	width := m.floorplan.WidthM
	height := m.floorplan.HeightM
	cols := m.walkGrid.Cols
	rows := m.walkGrid.Rows
	maxLen := math.Max(width, height) + 0.5

	accepted := make([]model.InferredWall, 0, len(proposed))
	rejected := 0

	limit := len(proposed)
	if limit > 64 {
		limit = 64
	}
	for i := 0; i < limit; i++ {
		pw := proposed[i]
		if !isFinite(pw.X1) || !isFinite(pw.Y1) || !isFinite(pw.X2) || !isFinite(pw.Y2) {
			rejected++
			continue
		}
		x1 := math.Round(rfmath.Clamp(pw.X1, 0, width)*100) / 100
		y1 := math.Round(rfmath.Clamp(pw.Y1, 0, height)*100) / 100
		x2 := math.Round(rfmath.Clamp(pw.X2, 0, width)*100) / 100
		y2 := math.Round(rfmath.Clamp(pw.Y2, 0, height)*100) / 100
		segLen := rfmath.Dist(x1, y1, x2, y2)
		if segLen < 0.60 || segLen > maxLen {
			rejected++
			continue
		}

		// Anti-hallucination guardrail: reject segments slicing straight through walked space or doorways.
		if cols > 0 && rows > 0 && len(m.walkGrid.Values) == cols*rows {
			cellW := width / float64(cols)
			cellH := height / float64(rows)
			samples := int(math.Ceil((segLen * 0.90) / 0.25))
			if samples < 6 {
				samples = 6
			}
			walkedHits := 0
			consecWalked := 0
			maxConsecWalked := 0
			for s := 0; s <= samples; s++ {
				t := 0.05 + 0.90*(float64(s)/float64(samples))
				px := x1 + (x2-x1)*t
				py := y1 + (y2-y1)*t
				c := int(math.Floor(px / cellW))
				if c < 0 {
					c = 0
				} else if c >= cols {
					c = cols - 1
				}
				r := int(math.Floor(py / cellH))
				if r < 0 {
					r = 0
				} else if r >= rows {
					r = rows - 1
				}
				wv := m.walkGrid.Values[r*cols+c]
				if wv >= 0.45 {
					walkedHits++
				}
				if wv >= 0.35 {
					consecWalked++
					if consecWalked > maxConsecWalked {
						maxConsecWalked = consecWalked
					}
				} else {
					consecWalked = 0
				}
			}
			if float64(walkedHits)/float64(samples+1) >= 0.35 || maxConsecWalked >= 3 {
				rejected++
				continue
			}
		}

		kind := strings.ToLower(strings.TrimSpace(pw.Kind))
		if kind != "boundary" && kind != "partition" && kind != "attenuation" {
			kind = "partition"
		}
		material := sanitizeWallMaterial(pw.Material)
		conf := 0.78
		if isFinite(pw.Confidence) && pw.Confidence > 0 {
			conf = math.Round(rfmath.Clamp(pw.Confidence, 0.25, 0.98)*100) / 100
		}
		walkSmp := m.walkSamples
		if walkSmp < 1 {
			walkSmp = 1
		}
		cand := model.InferredWall{
			ID:         fmt.Sprintf("llm-%s-%d", cleanSource, len(accepted)+1),
			X1:         x1,
			Y1:         y1,
			X2:         x2,
			Y2:         y2,
			Confidence: conf,
			Kind:       kind,
			Samples:    walkSmp,
			Source:     cleanSource,
			Material:   material,
		}
		if wallOverlapsAny(cand, accepted, 0.45) {
			rejected++
			continue
		}
		accepted = append(accepted, cand)
		if len(accepted) >= 24 {
			break
		}
	}

	now := time.Now()
	cleanModel := sanitizeMapperText(modelLabel, 64)
	label := "Local LLM"
	if cleanSource == "browser_llm" {
		label = "Browser 3B LLM"
	}
	m.llmWalls = append([]model.InferredWall(nil), accepted...)
	m.llmWallsSource = cleanSource
	m.llmLastRefinedAt = now
	if len(accepted) == 0 {
		if rejected > 0 {
			m.llmLastStatus = fmt.Sprintf("%s: rejected %d invalid wall(s), keeping edge fallback", label, rejected)
		} else {
			m.llmLastStatus = fmt.Sprintf("%s: returned 0 walls, keeping edge fallback", label)
		}
	} else if cleanModel == "" {
		m.llmLastStatus = fmt.Sprintf("%s: %d walls (%d filtered)", label, len(accepted), rejected)
	} else {
		m.llmLastStatus = fmt.Sprintf("%s (%s): %d walls (%d filtered)", label, cleanModel, len(accepted), rejected)
	}
	m.pushEventLocked("info", "Wall AI", m.llmLastStatus, 0)
	return accepted, rejected, m.wallInferenceStatusLocked()
}

func (m *Mapper) trailRetentionMinLocked() int {
	mins := m.floorplan.Calibration.TrailRetentionMin
	if mins <= 0 {
		return defaultTrailRetentionMin
	}
	if mins < minTrailRetentionMin {
		return minTrailRetentionMin
	}
	if mins > maxTrailRetentionMin {
		return maxTrailRetentionMin
	}
	return mins
}

func (m *Mapper) trailRetentionLocked() time.Duration {
	return time.Duration(m.trailRetentionMinLocked()) * time.Minute
}

// GetFloorplan returns a deep-enough copy of the active floorplan.
func (m *Mapper) GetFloorplan() model.Floorplan {
	m.mu.RLock()
	defer m.mu.RUnlock()
	cp := m.floorplan
	cp.Rooms = append([]model.Room(nil), m.floorplan.Rooms...)
	cp.Walls = append([]model.Wall(nil), m.floorplan.Walls...)
	cp.Anchors = append([]model.Anchor(nil), m.floorplan.Anchors...)
	cp.Fingerprints = append([]model.Fingerprint(nil), m.floorplan.Fingerprints...)
	return cp
}

// ResetSignals clears live signal trackers when switching capture sources.
func (m *Mapper) ResetSignals() {
	m.mu.Lock()
	defer m.mu.Unlock()
	m.signals = make(map[string]*signalTracker)
	m.meshNodes = nil
	m.lockedMesh = make(map[string]*lockedMeshPlacement)
	m.nextMeshSlot = 0
	m.targets = nil
	m.fadedTrails = nil
	m.nextTargetSeq = 0
	m.latestCSI = nil
	for i := range m.motionGrid.Values {
		m.motionGrid.Values[i] = 0
	}
	for i := range m.aboveGrid.Values {
		m.aboveGrid.Values[i] = 0
	}
	for i := range m.belowGrid.Values {
		m.belowGrid.Values[i] = 0
	}
	m.meshCoverageSig = 0
	m.clearWallInferenceLocked()
}

// UpdateMeshConfig toggles auto mesh mapping, max node count, base SSID, or overrides a node's vertical layer.
func (m *Mapper) UpdateMeshConfig(autoMesh *bool, maxNodes *int, baseSSID *string, overrideBSSID, overrideLayer string) {
	m.mu.Lock()
	defer m.mu.Unlock()
	if autoMesh != nil {
		m.autoMesh = *autoMesh
	}
	if maxNodes != nil {
		n := *maxNodes
		if n <= 0 {
			n = 0
		} else if n > maxTrackedSignals {
			n = maxTrackedSignals
		}
		m.maxMeshNodes = n
	}
	if baseSSID != nil {
		m.meshBaseSSID = sanitizeMapperText(*baseSSID, 64)
	}
	if overrideBSSID != "" {
		k := strings.ToLower(sanitizeMapperText(overrideBSSID, 64))
		if k != "" {
			switch overrideLayer {
			case "above", "room", "below":
				if _, exists := m.meshLayerOverrides[k]; exists || len(m.meshLayerOverrides) < maxMeshOverrides {
					m.meshLayerOverrides[k] = overrideLayer
				}
				if lk, ok := m.lockedMesh[k]; ok {
					lk.layer = overrideLayer
					lk.z = goLayerElevationZ(overrideLayer, lk.isPrimary, k)
				}
			default:
				delete(m.meshLayerOverrides, k)
				delete(m.lockedMesh, k)
			}
		}
	}
	effectiveMax := m.maxMeshNodes
	if effectiveMax <= 0 {
		effectiveMax = maxTrackedSignals
	}
	for len(m.lockedMesh) > effectiveMax {
		dropKey := ""
		maxSlot := -1
		for k, lk := range m.lockedMesh {
			if !lk.isPrimary && lk.slotRank > maxSlot {
				maxSlot = lk.slotRank
				dropKey = k
			}
		}
		if dropKey == "" {
			break
		}
		delete(m.lockedMesh, dropKey)
	}
	m.inferMeshNodesLocked(time.Now())
	m.updateVerticalGridsLocked()
}

// StartCalibration starts a calm-room baseline capture over the given duration.
func (m *Mapper) StartCalibration(duration time.Duration) {
	if duration <= 0 {
		duration = 3 * time.Second
	}
	m.mu.Lock()
	defer m.mu.Unlock()
	now := time.Now()
	m.calibrating = true
	m.calibrateStart = now
	m.calibrateEnd = now.Add(duration)
	m.calSums = make(map[string]float64)
	m.calCounts = make(map[string]int)
	m.calCSISums = make(map[string][]float64)
	m.calCSICounts = make(map[string]int)
	m.clearWallInferenceLocked()
	m.pushEventLocked("info", "System", "Baseline calibration started (keep rooms still)", 0)
}

// CaptureFingerprint records an RF survey point at (x, y) using the currently tracked signals.
func (m *Mapper) CaptureFingerprint(x, y float64, label string) (model.Fingerprint, error) {
	m.mu.Lock()
	defer m.mu.Unlock()

	signalsByBSSID := make(map[string]float64)
	countsByBSSID := make(map[string]int)

	// Aggregate current live RSSI per BSSID.
	for _, st := range m.signals {
		if time.Since(st.lastSeen) > 15*time.Second {
			continue
		}
		signalsByBSSID[st.bssid] += st.filteredRSSI
		countsByBSSID[st.bssid]++
	}

	// If no live signal matched yet, synthesize theoretical reading from anchored APs at (x,y)
	// only when in empty state; otherwise return an error.
	if len(signalsByBSSID) == 0 {
		return model.Fingerprint{}, fmt.Errorf("no live Wi-Fi signals available yet to record a fingerprint")
	}

	type fpSig struct {
		bssid string
		rssi  float64
	}
	ranked := make([]fpSig, 0, len(signalsByBSSID))
	for bssid, sum := range signalsByBSSID {
		avg := math.Round((sum/float64(countsByBSSID[bssid]))*10) / 10
		ranked = append(ranked, fpSig{bssid: bssid, rssi: avg})
	}
	sort.Slice(ranked, func(i, j int) bool {
		if ranked[i].rssi != ranked[j].rssi {
			return ranked[i].rssi > ranked[j].rssi
		}
		return ranked[i].bssid < ranked[j].bssid
	})
	if len(ranked) > maxFingerprintSignals {
		ranked = ranked[:maxFingerprintSignals]
	}
	cappedSignals := make(map[string]float64, len(ranked))
	meanSum := 0.0
	for _, item := range ranked {
		cappedSignals[item.bssid] = item.rssi
		meanSum += item.rssi
	}
	signalsByBSSID = cappedSignals

	// If multiple simulator sensors exist, adjust simulated survey fingerprint to reflect physical (x, y)
	// so walk-through room mapping demonstrates accurate spatial signal decay & wall shadowing.
	x = rfmath.Clamp(x, 0, m.floorplan.WidthM)
	y = rfmath.Clamp(y, 0, m.floorplan.HeightM)
	fp := model.Fingerprint{
		ID:         fmt.Sprintf("fp-%d", time.Now().UnixNano()),
		Label:      sanitizeMapperText(label, 64),
		X:          math.Round(x*100) / 100,
		Y:          math.Round(y*100) / 100,
		MeanRSSI:   math.Round((meanSum/float64(len(signalsByBSSID)))*10) / 10,
		Signals:    signalsByBSSID,
		SampleSize: len(signalsByBSSID),
		RecordedAt: time.Now(),
	}

	if len(m.floorplan.Fingerprints) >= maxFloorplanFingerprints {
		m.floorplan.Fingerprints = m.floorplan.Fingerprints[1:]
	}
	m.floorplan.Fingerprints = append(m.floorplan.Fingerprints, fp)
	m.floorplan.UpdatedAt = time.Now()
	m.coverageDirty = true
	m.rebuildStaticGridsLocked()
	m.refineLockedMeshFromFingerprintsLocked()

	roomName := "Floorplan"
	if r, ok := rfmath.FindRoom(x, y, m.floorplan.Rooms); ok {
		roomName = r.Name
	}
	m.pushEventLocked("info", roomName, fmt.Sprintf("Recorded RF survey point at (%.1fm, %.1fm): %.1f dBm across %d APs", x, y, fp.MeanRSSI, len(signalsByBSSID)), 0)
	return fp, nil
}

// CaptureSimulatedFingerprintAt records a realistic spatial RF reading at (x, y) when in simulator mode
// so clicking anywhere on the floorplan in Survey mode samples the true RF field at that exact coordinate!
func (m *Mapper) CaptureSimulatedFingerprintAt(x, y float64, label string) model.Fingerprint {
	m.mu.Lock()
	defer m.mu.Unlock()

	x = rfmath.Clamp(x, 0, m.floorplan.WidthM)
	y = rfmath.Clamp(y, 0, m.floorplan.HeightM)
	signals := make(map[string]float64)
	sum := 0.0
	pathLoss := m.floorplan.Calibration.PathLossExponent
	if pathLoss < 1.5 {
		pathLoss = 1.5
	}
	for _, a := range m.floorplan.Anchors {
		if a.Role == "sensor" {
			continue
		}
		tx := a.TxPower1m
		if tx == 0 {
			tx = m.floorplan.Calibration.DefaultTxPower1m
		}
		dist := rfmath.Dist(a.X, a.Y, x, y)
		wallLoss := rfmath.WallAttenuationAlongRay(a.X, a.Y, x, y, m.floorplan.Walls)
		rssi := math.Round(rfmath.PredictRSSI(tx, pathLoss, dist, wallLoss)*10) / 10
		bssid := strings.ToLower(a.BSSID)
		if bssid == "" {
			bssid = a.ID
		}
		signals[bssid] = rssi
		sum += rssi
	}

	meanRSSI := -65.0
	if len(signals) > 0 {
		meanRSSI = math.Round((sum/float64(len(signals)))*10) / 10
	}

	fp := model.Fingerprint{
		ID:         fmt.Sprintf("fp-%d", time.Now().UnixNano()),
		Label:      sanitizeMapperText(label, 64),
		X:          math.Round(x*100) / 100,
		Y:          math.Round(y*100) / 100,
		MeanRSSI:   meanRSSI,
		Signals:    signals,
		SampleSize: len(signals),
		RecordedAt: time.Now(),
	}

	if len(m.floorplan.Fingerprints) >= maxFloorplanFingerprints {
		m.floorplan.Fingerprints = m.floorplan.Fingerprints[1:]
	}
	m.floorplan.Fingerprints = append(m.floorplan.Fingerprints, fp)
	m.floorplan.UpdatedAt = time.Now()
	m.coverageDirty = true
	m.rebuildStaticGridsLocked()
	m.refineLockedMeshFromFingerprintsLocked()

	roomName := "Floorplan"
	if r, ok := rfmath.FindRoom(x, y, m.floorplan.Rooms); ok {
		roomName = r.Name
	}
	m.pushEventLocked("info", roomName, fmt.Sprintf("Surveyed (%.1fm, %.1fm): mean %.1f dBm", x, y, meanRSSI), 0)
	return fp
}

// ClearFingerprints deletes all recorded RF fingerprints (or one by ID if id != "").
func (m *Mapper) ClearFingerprints(id string) {
	m.mu.Lock()
	defer m.mu.Unlock()
	if id == "" {
		m.floorplan.Fingerprints = nil
	} else {
		filtered := m.floorplan.Fingerprints[:0]
		for _, fp := range m.floorplan.Fingerprints {
			if fp.ID != id {
				filtered = append(filtered, fp)
			}
		}
		m.floorplan.Fingerprints = filtered
	}
	m.floorplan.UpdatedAt = time.Now()
	m.coverageDirty = true
	m.rebuildStaticGridsLocked()
}

// ProcessFrame ingests a new SignalFrame and updates filters, heatmaps, targets, and room statuses.
func (m *Mapper) ProcessFrame(frame model.SignalFrame) {
	m.mu.Lock()
	defer m.mu.Unlock()

	wallNow := time.Now()
	now := frame.Timestamp
	if now.IsZero() {
		now = wallNow
	}
	if frame.SourceMode == model.SourceUDPCSI && now.After(wallNow.Add(60*time.Second)) {
		now = wallNow
	}
	dt := now.Sub(m.lastFrameAt).Seconds()
	if dt <= 0 || dt > 2.0 {
		dt = 0.15
	}
	m.lastFrameAt = now
	m.framesReceived++

	// Maintain 5-second rolling frame rate timestamps (bounded to 2048 samples).
	m.frameTimestamps = append(m.frameTimestamps, now)
	cutoff := now.Add(-5 * time.Second)
	for len(m.frameTimestamps) > 0 && m.frameTimestamps[0].Before(cutoff) {
		m.frameTimestamps = m.frameTimestamps[1:]
	}
	if len(m.frameTimestamps) > 2048 {
		m.frameTimestamps = m.frameTimestamps[len(m.frameTimestamps)-2048:]
	}

	// Check calibration completion.
	if m.calibrating && now.After(m.calibrateEnd) {
		for key, sum := range m.calSums {
			if st, ok := m.signals[key]; ok && m.calCounts[key] > 0 {
				mean := sum / float64(m.calCounts[key])
				st.baselineRSSI = mean
				st.filteredRSSI = mean
				st.kf.x = mean
				st.kf.initialized = true
				st.deltaDB = 0
				st.motionScore = 0
				st.baselineInit = true
			}
		}
		for key, csiSum := range m.calCSISums {
			if st, ok := m.signals[key]; ok && m.calCSICounts[key] > 0 {
				n := float64(m.calCSICounts[key])
				base := make([]float64, len(csiSum))
				for i := range csiSum {
					base[i] = csiSum[i] / n
				}
				st.baselineCSI = base
			}
		}
		m.calibrating = false
		m.calSums = make(map[string]float64)
		m.calCounts = make(map[string]int)
		m.calCSISums = make(map[string][]float64)
		m.calCSICounts = make(map[string]int)
		m.lockedMesh = make(map[string]*lockedMeshPlacement)
		m.nextMeshSlot = 0
		m.pushEventLocked("info", "System", "Calm room baseline calibrated (Mesh anchors re-locked)", 0)
	}

	alpha := m.floorplan.Calibration.BaselineAlpha
	if alpha <= 0 {
		alpha = 0.008
	}
	motionThresh := m.floorplan.Calibration.MotionThreshold
	if motionThresh < 0.03 {
		motionThresh = 0.03
	}
	isMacOSWifi := frame.SourceMode == model.SourceMacOSWifi
	baselineFreeze := math.Min(motionThresh*0.60, 0.16)
	if isMacOSWifi {
		baselineFreeze = rfmath.Clamp(motionThresh*0.50, 0.04, 0.12)
	}

	var (
		bestCSIEnergy  float64
		bestCSISpectrum []float64
	)

	// 1. Update per-link Kalman filters, variance, CSI spectral energy, and motion score.
	seenInFrame := make(map[string]bool, len(frame.Samples))
	if len(m.signals) >= maxTrackedSignals {
		for k, v := range m.signals {
			if now.Sub(v.lastSeen) > signalEvictAge {
				delete(m.signals, k)
			}
		}
	}
	for _, sm := range frame.Samples {
		if !isFinite(sm.RSSI) || sm.RSSI < -120 || sm.RSSI > 0 {
			continue
		}
		node := sanitizeMapperText(sm.SourceNode, 64)
		if node == "" {
			node = "local"
		}
		bssid := strings.ToLower(sanitizeMapperText(sm.BSSID, 64))
		if bssid == "" {
			continue
		}
		key := node + "|" + bssid
		seenInFrame[key] = true

		st, ok := m.signals[key]
		if !ok {
			if len(m.signals) >= maxTrackedSignals {
				// Protect trusted local capture signals from eviction by untrusted non-local UDP/HTTP frames.
				oldestExtKey := ""
				var oldestExtTime time.Time
				for k, v := range m.signals {
					if v.sourceNode != "local" && (oldestExtKey == "" || v.lastSeen.Before(oldestExtTime)) {
						oldestExtKey = k
						oldestExtTime = v.lastSeen
					}
				}
				if oldestExtKey != "" {
					delete(m.signals, oldestExtKey)
				} else if node == "local" {
					oldestKey := ""
					var oldestTime time.Time
					for k, v := range m.signals {
						if oldestKey == "" || v.lastSeen.Before(oldestTime) {
							oldestKey = k
							oldestTime = v.lastSeen
						}
					}
					if oldestKey != "" {
						delete(m.signals, oldestKey)
					}
				} else {
					continue
				}
			}
			kf := NewKalman1D(0.22, 1.1)
			if isMacOSWifi {
				// CoreWLAN rssiValue on Apple Silicon (M1/M2/M3/M4) is already firmware-averaged
				// and 1 dB integer-quantized; use responsive Q/R so 1-2 dB human shifts are preserved.
				kf = NewKalman1D(0.45, 0.35)
			}
			st = &signalTracker{
				key:          key,
				sourceNode:   node,
				bssid:        bssid,
				kf:           kf,
				baselineRSSI: sm.RSSI,
				baselineInit: true,
			}
			m.signals[key] = st
		}

		if cleanSSID := sanitizeMapperText(sm.SSID, 64); cleanSSID != "" {
			st.ssid = cleanSSID
		}
		if sm.Channel > 0 {
			st.channel = sm.Channel
		}
		if sm.FreqMHz > 0 {
			st.freqMHz = sm.FreqMHz
		}
		if cleanGen := normalizeMapperWiFiGen(sm.WiFiGen); cleanGen != "" {
			st.wifiGen = cleanGen
		}
		prevRawRSSI := sm.RSSI
		if len(st.window) > 0 {
			prevRawRSSI = st.rawRSSI
		}
		st.rawRSSI = sm.RSSI
		st.filteredRSSI = st.kf.Update(sm.RSSI)
		st.lastSeen = now

		// Rolling window (up to 18 samples) for local variance / standard deviation.
		st.window = append(st.window, sm.RSSI)
		if len(st.window) > 18 {
			st.window = st.window[len(st.window)-18:]
		}
		st.stdDev = computeStdDev(st.window)

		// CSI subcarrier spectral energy calculation (filtering non-finite/negative/overflow values).
		const maxCSIAmplitude = 1_000_000.0
		csiLimit := len(sm.CSI)
		if csiLimit > 512 {
			csiLimit = 512
		}
		cleanCSI := make([]float64, 0, csiLimit)
		for _, amp := range sm.CSI[:csiLimit] {
			if isFinite(amp) && amp >= 0 && amp <= maxCSIAmplitude {
				cleanCSI = append(cleanCSI, amp)
			}
		}
		csiEnergy := 0.0
		if len(cleanCSI) > 0 {
			if len(st.baselineCSI) != len(cleanCSI) {
				st.baselineCSI = append([]float64(nil), cleanCSI...)
			}
			var sqDiff, baseSq, frameDiff float64
			for i, amp := range cleanCSI {
				d := amp - st.baselineCSI[i]
				sqDiff += d * d
				baseSq += st.baselineCSI[i]*st.baselineCSI[i] + 1.0
				if len(st.lastCSI) == len(cleanCSI) {
					fd := amp - st.lastCSI[i]
					frameDiff += fd * fd
				}
			}
			relDev := 0.0
			if isFinite(sqDiff) && baseSq > 0 && isFinite(baseSq) {
				relDev = math.Sqrt(sqDiff / baseSq)
			}
			relStep := 0.0
			if isFinite(frameDiff) && baseSq > 0 && isFinite(baseSq) {
				relStep = math.Sqrt(frameDiff / baseSq)
			}
			csiEnergy = rfmath.Clamp(math.Max(0, relDev-0.025)*2.1+math.Max(0, relStep-0.02)*1.8, 0, 1)
			st.lastCSI = append(st.lastCSI[:0], cleanCSI...)
			st.csiEnergy = 0.55*st.csiEnergy + 0.45*csiEnergy

			if m.calibrating {
				if _, exists := m.calCSISums[key]; exists || len(m.calCSISums) < maxTrackedSignals {
					if len(m.calCSISums[key]) != len(cleanCSI) {
						m.calCSISums[key] = make([]float64, len(cleanCSI))
						m.calCSICounts[key] = 0
					}
					for i, amp := range cleanCSI {
						m.calCSISums[key][i] += amp
					}
					m.calCSICounts[key]++
				}
			}

			if st.csiEnergy >= bestCSIEnergy {
				bestCSIEnergy = st.csiEnergy
				bestCSISpectrum = cleanCSI
			}
		} else {
			st.csiEnergy *= 0.85
		}

		// Accumulate calibration samples if calibrating (bounded to maxTrackedSignals).
		if m.calibrating {
			if _, exists := m.calSums[key]; exists || len(m.calSums) < maxTrackedSignals {
				m.calSums[key] += sm.RSSI
				m.calCounts[key]++
			}
		}

		st.deltaDB = math.Abs(st.filteredRSSI - st.baselineRSSI)

		// Combine body shadowing (deltaDB), multipath variance (stdDev), and CSI subcarrier energy.
		var rawMotion float64
		if len(cleanCSI) == 0 && st.csiEnergy < 0.01 {
			if isMacOSWifi {
				// MacOS CoreWLAN (Apple Silicon M1/M2/M3/M4 & Intel) reports firmware-smoothed
				// 1 dBm integer RSSI where walking often produces 1-3 dB shifts instead of
				// 4-6 dB raw packet swings. Reject +/-1 dB idle quantization toggle
				// (delta <= 0.48, stdDev <= 0.50, span <= 1.0) while amplifying real 1-3 dB motion.
				recentStart := len(st.window) - 8
				if recentStart < 0 {
					recentStart = 0
				}
				rMin := math.Inf(1)
				rMax := math.Inf(-1)
				for _, v := range st.window[recentStart:] {
					if v < rMin {
						rMin = v
					}
					if v > rMax {
						rMax = v
					}
				}
				recentSpan := 0.0
				if rMax >= rMin {
					recentSpan = rMax - rMin
				}
				lastStep := 0.0
				if len(st.window) >= 2 {
					lastStep = math.Abs(sm.RSSI - prevRawRSSI)
				}
				var deltaTerm, varTerm, spanTerm, stepTerm float64
				if rfmath.Is24GHzBand(st.freqMHz, st.channel) {
					deltaTerm = rfmath.Clamp((st.deltaDB-0.45)/1.25, 0, 1)
					varTerm = rfmath.Clamp((st.stdDev-0.48)/0.72, 0, 1)
					spanTerm = rfmath.Clamp((recentSpan-1.0)/1.6, 0, 1)
					stepTerm = rfmath.Clamp((lastStep-1.0)/1.5, 0, 1)
				} else {
					deltaTerm = rfmath.Clamp((st.deltaDB-0.48)/1.45, 0, 1)
					varTerm = rfmath.Clamp((st.stdDev-0.50)/0.80, 0, 1)
					spanTerm = rfmath.Clamp((recentSpan-1.0)/1.8, 0, 1)
					stepTerm = rfmath.Clamp((lastStep-1.0)/1.8, 0, 1)
				}
				rawMotion = rfmath.Clamp(deltaTerm*0.58+varTerm*0.24+spanTerm*0.28+stepTerm*0.20, 0, 1)
			} else {
				// RSSI-only capture (Linux iw/proc): band-aware scaling.
				// 2.4 GHz (12.5 cm wavelength) diffracts around the human body more readily
				// than 5/6 GHz, producing smaller (2-4 dB) dips while staying calm under idle jitter.
				var deltaTerm, varTerm float64
				if rfmath.Is24GHzBand(st.freqMHz, st.channel) {
					deltaTerm = rfmath.Clamp((st.deltaDB-0.75)/3.1, 0, 1)
					varTerm = rfmath.Clamp((st.stdDev-0.55)/1.45, 0, 1)
				} else {
					deltaTerm = rfmath.Clamp((st.deltaDB-0.9)/4.2, 0, 1)
					varTerm = rfmath.Clamp((st.stdDev-0.65)/1.85, 0, 1)
				}
				rawMotion = rfmath.Clamp(deltaTerm*0.62+varTerm*0.38, 0, 1)
			}
		} else {
			deltaTerm := rfmath.Clamp((st.deltaDB-0.85)/6.2, 0, 1)
			varTerm := rfmath.Clamp((st.stdDev-0.55)/2.4, 0, 1)
			rawMotion = rfmath.Clamp(deltaTerm*0.44+varTerm*0.26+st.csiEnergy*0.42, 0, 1)
		}
		st.motionScore = 0.45*st.motionScore + 0.55*rawMotion

		// Update calm baselines AFTER computing current frame's motionScore.
		// On macOS CoreWLAN, prevent baseline adaptation from erasing 1-2 dB human shifts
		// or constructive multipath walking spikes; only adapt when calm or long-term stationary.
		upwardOK := st.filteredRSSI > st.baselineRSSI+0.6 && st.stdDev < 1.3
		calmAdaptOK := st.motionScore < baselineFreeze && st.stdDev < 0.9
		if isMacOSWifi {
			upwardOK = st.filteredRSSI > st.baselineRSSI+0.6 && len(st.window) >= 12 && st.stdDev < 0.28
			calmAdaptOK = st.motionScore < baselineFreeze && st.deltaDB < 0.75 && st.stdDev < 0.60
		}
		if !m.calibrating {
			if upwardOK {
				st.baselineRSSI = 0.94*st.baselineRSSI + 0.06*st.filteredRSSI
			} else if calmAdaptOK {
				st.baselineRSSI = (1.0-alpha)*st.baselineRSSI + alpha*st.filteredRSSI
			} else if len(st.window) >= 16 && st.stdDev < 0.15 {
				slow := alpha * 0.5
				st.baselineRSSI = (1.0-slow)*st.baselineRSSI + slow*st.filteredRSSI
			}
			if len(cleanCSI) > 0 && st.motionScore < baselineFreeze && len(st.baselineCSI) == len(cleanCSI) {
				for i, amp := range cleanCSI {
					st.baselineCSI[i] = (1.0-alpha)*st.baselineCSI[i] + alpha*amp
				}
			}
		}
	}

	// Gently decay motionScore for signals not refreshed in this frame once > 1.5s old
	// so transient neighbor scan spikes settle back to calm instead of freezing for 15s.
	decay := math.Exp(-dt / 2.2)
	for key, st := range m.signals {
		if !seenInFrame[key] && now.Sub(st.lastSeen) > 1500*time.Millisecond && st.motionScore > 0 {
			st.motionScore *= decay
			if st.motionScore < 0.005 {
				st.motionScore = 0
			}
		}
	}

	if len(bestCSISpectrum) > 0 {
		m.latestCSI = append(m.latestCSI[:0], bestCSISpectrum...)
	}

	// 2. Auto-map Mesh Wi-Fi nodes -> build 3D links -> update Room, Above & Below grids.
	m.inferMeshNodesLocked(now)
	links := m.buildLinksLocked(now)
	globalMotion, meanRSSI, maxCSI := m.computeGlobalMetricsLocked(now, links)
	m.updateMotionGridLocked(links, globalMotion)
	m.updateVerticalGridsLocked()

	// 3. Localize targets via RTI peak tracking (device-free) or k-NN / Trilateration (active device).
	m.updateTargetsLocked(now, dt, links)

	// 3b. Infer likely wall/barrier segments from accumulated movement and static RF attenuation.
	m.updateWallInferenceLocked(dt, links, globalMotion)

	// 4. Update per-room occupancy & motion state and emit notable events.
	m.updateRoomsAndEventsLocked(now)

	// 5. Append live waveform history point.
	m.history = append(m.history, model.HistoryPoint{
		Timestamp:   now.UnixMilli(),
		MotionIndex: math.Round(globalMotion*1000) / 1000,
		MeanRSSI:    math.Round(meanRSSI*10) / 10,
		CSIEnergy:   math.Round(maxCSI*1000) / 1000,
	})
	if len(m.history) > 160 {
		m.history = m.history[len(m.history)-160:]
	}
}

// Snapshot returns the full real-time telemetry state for SSE streaming.
func (m *Mapper) Snapshot(capStatus model.CaptureStatus, simState model.SimulatorState) model.TelemetrySnapshot {
	m.mu.RLock()
	defer m.mu.RUnlock()

	now := time.Now()
	if len(m.frameTimestamps) >= 2 {
		span := m.frameTimestamps[len(m.frameTimestamps)-1].Sub(m.frameTimestamps[0]).Seconds()
		if span > 0.1 {
			capStatus.SampleRateHz = math.Round((float64(len(m.frameTimestamps)-1)/span)*10) / 10
		}
	}
	capStatus.FramesReceived = m.framesReceived
	capStatus.Calibrating = m.calibrating
	if m.calibrating {
		total := m.calibrateEnd.Sub(m.calibrateStart).Seconds()
		elapsed := now.Sub(m.calibrateStart).Seconds()
		if total > 0 {
			capStatus.CalibratePct = int(rfmath.Clamp(elapsed/total*100, 0, 100))
		}
	}

	apByBSSID := m.indexAPAnchorsLocked()
	pathLoss := m.floorplan.Calibration.PathLossExponent
	defaultTx := m.floorplan.Calibration.DefaultTxPower1m

	baseOverride := m.meshBaseSSID
	if baseOverride != "" {
		capStatus.ConnectedSSID = baseOverride
	} else if capStatus.ConnectedSSID == "" {
		for _, mn := range m.meshNodes {
			if mn.IsPrimary {
				capStatus.ConnectedSSID = mn.SSID
				break
			}
		}
	}

	signals := make([]model.TrackedSignal, 0, len(m.signals))
	for _, st := range m.signals {
		if now.Sub(st.lastSeen) > 25*time.Second {
			continue
		}
		tx := rfmath.BandTxPower1m(defaultTx, st.freqMHz, st.channel)
		anchorID := ""
		if ap, ok := apByBSSID[st.bssid]; ok {
			anchorID = ap.ID
			if ap.TxPower1m != 0 {
				tx = ap.TxPower1m
			}
		}
		displaySSID := st.ssid
		if baseOverride != "" && (strings.Contains(st.bssid, ":connected") || strings.Contains(strings.ToLower(st.ssid), "(connected)")) {
			displaySSID = baseOverride + " (connected)"
		}
		signals = append(signals, model.TrackedSignal{
			Key:          st.key,
			SourceNode:   st.sourceNode,
			BSSID:        st.bssid,
			SSID:         displaySSID,
			Channel:      st.channel,
			FreqMHz:      st.freqMHz,
			WiFiGen:      st.wifiGen,
			RawRSSI:      math.Round(st.rawRSSI*10) / 10,
			FilteredRSSI: math.Round(st.filteredRSSI*10) / 10,
			BaselineRSSI: math.Round(st.baselineRSSI*10) / 10,
			DeltaDB:      math.Round(st.deltaDB*10) / 10,
			StdDev:       math.Round(st.stdDev*100) / 100,
			CSIEnergy:    math.Round(st.csiEnergy*1000) / 1000,
			MotionScore:  math.Round(st.motionScore*1000) / 1000,
			EstDistanceM: math.Round(rfmath.EstimateDistanceM(st.filteredRSSI, tx, pathLoss)*10) / 10,
			AnchorID:     anchorID,
			LastSeen:     st.lastSeen,
		})
	}
	sort.Slice(signals, func(i, j int) bool {
		if signals[i].MotionScore != signals[j].MotionScore {
			return signals[i].MotionScore > signals[j].MotionScore
		}
		return signals[i].FilteredRSSI > signals[j].FilteredRSSI
	})

	links := m.buildLinksLocked(now)
	layers := m.computeLayerSummariesLocked()

	trailMin := m.trailRetentionMinLocked()
	cutoffMS := now.Add(-m.trailRetentionLocked()).UnixMilli()
	targets := make([]model.TrackedTarget, 0, len(m.targets)+len(m.fadedTrails))
	for _, tg := range m.targets {
		roomID, roomName := "", ""
		if r, ok := rfmath.FindRoom(tg.tracker.X, tg.tracker.Y, m.floorplan.Rooms); ok {
			roomID = r.ID
			roomName = r.Name
		}
		tlayer := normalizeTargetLayer(tg.layer)
		tz := tg.z
		if !isFinite(tz) {
			tz = targetZForLayer(tlayer)
		}
		trail := make([]model.Point2D, 0, len(tg.trail))
		for _, p := range tg.trail {
			if p.TS == 0 || p.TS >= cutoffMS {
				trail = append(trail, p)
			}
		}
		speedMPS := math.Round(math.Hypot(tg.tracker.VX, tg.tracker.VY)*100) / 100
		targets = append(targets, model.TrackedTarget{
			ID:         tg.id,
			Label:      tg.label,
			Active:     true,
			X:          math.Round(tg.tracker.X*100) / 100,
			Y:          math.Round(tg.tracker.Y*100) / 100,
			Z:          tz,
			Layer:      tlayer,
			VX:         math.Round(tg.tracker.VX*100) / 100,
			VY:         math.Round(tg.tracker.VY*100) / 100,
			SpeedMPS:   speedMPS,
			Confidence: math.Round(tg.confidence*100) / 100,
			RoomID:     roomID,
			RoomName:   roomName,
			Method:     tg.method,
			Trail:      trail,
			DensePose:  tg.densepose.toProfile(tg.id, true, speedMPS),
		})
	}
	for _, ft := range m.fadedTrails {
		valid := make([]model.Point2D, 0, len(ft.trail))
		for _, p := range ft.trail {
			if p.TS == 0 || p.TS >= cutoffMS {
				valid = append(valid, p)
			}
		}
		if len(valid) < 2 {
			continue
		}
		ftDP := ft.densepose
		ftLayer := normalizeTargetLayer(ft.layer)
		ftZ := ft.z
		if !isFinite(ftZ) {
			ftZ = targetZForLayer(ftLayer)
		}
		targets = append(targets, model.TrackedTarget{
			ID:        ft.id,
			Label:     ft.label,
			Active:    false,
			X:         ft.x,
			Y:         ft.y,
			Z:         ftZ,
			Layer:     ftLayer,
			Method:    ft.method,
			Trail:     valid,
			DensePose: ftDP.toProfile(ft.id, false, 0),
		})
	}

	rooms := make([]model.RoomStatus, 0, len(m.floorplan.Rooms))
	for _, r := range m.floorplan.Rooms {
		if rs, ok := m.roomStates[r.ID]; ok {
			rooms = append(rooms, *rs)
		} else {
			rooms = append(rooms, model.RoomStatus{
				RoomID:        r.ID,
				RoomName:      r.Name,
				State:         "calm",
				MeanSignalDBm: -70.0,
			})
		}
	}

	globalMotion, _, _ := m.computeGlobalMetricsLocked(now, links)
	motionState := m.classifyMotionLocked(globalMotion)
	wallStatus := m.wallInferenceStatusLocked()

	srcWalls := m.inferredWalls
	if wallStatus.ActiveSource != "edge" && len(m.llmWalls) > 0 {
		srcWalls = m.llmWalls
	}
	inferredWalls := make([]model.InferredWall, len(srcWalls))
	copy(inferredWalls, srcWalls)
	meshNodes := make([]model.MeshNode, len(m.meshNodes))
	copy(meshNodes, m.meshNodes)
	csiSpectrum := make([]float64, len(m.latestCSI))
	copy(csiSpectrum, m.latestCSI)
	history := make([]model.HistoryPoint, len(m.history))
	copy(history, m.history)
	events := make([]model.MotionEvent, len(m.events))
	copy(events, m.events)

	return model.TelemetrySnapshot{
		Timestamp:         now,
		Capture:           capStatus,
		Simulator:         simState,
		MotionIndex:       math.Round(globalMotion*1000) / 1000,
		MotionState:       motionState,
		AutoMesh:          m.autoMesh,
		MaxMeshNodes:      m.maxMeshNodes,
		TrailRetentionMin: trailMin,
		WallInference:     wallStatus,
		Signals:           signals,
		MeshNodes:         meshNodes,
		Layers:            layers,
		Links:             links,
		Targets:           targets,
		Rooms:             rooms,
		InferredWalls:     inferredWalls,
		MotionGrid:        cloneGrid(m.motionGrid),
		CoverageGrid:      cloneGrid(m.coverageGrid),
		ObstructionGrid:   cloneGrid(m.obstructionGrid),
		AboveGrid:         cloneGrid(m.aboveGrid),
		BelowGrid:         cloneGrid(m.belowGrid),
		CSISpectrum:       csiSpectrum,
		History:           history,
		Events:            events,
		FingerprintCount:  len(m.floorplan.Fingerprints),
	}
}

func (m *Mapper) initGridsLocked() {
	res := m.floorplan.Calibration.GridResolutionM
	if res < 0.2 {
		res = 0.4
	}
	cols := int(math.Ceil(m.floorplan.WidthM / res))
	rows := int(math.Ceil(m.floorplan.HeightM / res))
	if cols < 10 {
		cols = 10
	}
	if cols > 64 {
		cols = 64
	}
	if rows < 8 {
		rows = 8
	}
	if rows > 48 {
		rows = 48
	}
	size := cols * rows
	m.motionGrid = model.HeatmapGrid{Cols: cols, Rows: rows, Min: 0, Max: 1, Values: make([]float64, size)}
	m.coverageGrid = model.HeatmapGrid{Cols: cols, Rows: rows, Min: -90, Max: -35, Values: make([]float64, size)}
	m.obstructionGrid = model.HeatmapGrid{Cols: cols, Rows: rows, Min: 0, Max: 1, Values: make([]float64, size)}
	m.aboveGrid = model.HeatmapGrid{Cols: cols, Rows: rows, Min: 0, Max: 1, Values: make([]float64, size)}
	m.belowGrid = model.HeatmapGrid{Cols: cols, Rows: rows, Min: 0, Max: 1, Values: make([]float64, size)}
	m.walkGrid = model.HeatmapGrid{Cols: cols, Rows: rows, Min: 0, Max: 1, Values: make([]float64, size)}
	m.stopGrid = model.HeatmapGrid{Cols: cols, Rows: rows, Min: 0, Max: 1, Values: make([]float64, size)}
	m.rfAttenGrid = model.HeatmapGrid{Cols: cols, Rows: rows, Min: 0, Max: 1, Values: make([]float64, size)}
	m.clearWallInferenceLocked()
}

// rebuildStaticGridsLocked computes the RF Coverage Map (dBm) and Inferred Obstruction Map.
func (m *Mapper) rebuildStaticGridsLocked() {
	m.meshCoverageSig = 0
	cols := m.coverageGrid.Cols
	rows := m.coverageGrid.Rows
	if cols == 0 || rows == 0 {
		return
	}
	cellW := m.floorplan.WidthM / float64(cols)
	cellH := m.floorplan.HeightM / float64(rows)
	pathLoss := m.floorplan.Calibration.PathLossExponent
	defaultTx := m.floorplan.Calibration.DefaultTxPower1m

	var aps []model.Anchor
	for _, a := range m.floorplan.Anchors {
		if a.Role != "sensor" {
			aps = append(aps, a)
		}
	}

	fps := m.floorplan.Fingerprints

	// 1. Signal Coverage Grid: blend theoretical multi-wall coverage with IDW survey measurements.
	for r := 0; r < rows; r++ {
		cy := (float64(r) + 0.5) * cellH
		for c := 0; c < cols; c++ {
			cx := (float64(c) + 0.5) * cellW

			// Theoretical strongest AP signal at (cx, cy).
			modelBest := -92.0
			for _, ap := range aps {
				tx := ap.TxPower1m
				if tx == 0 {
					tx = defaultTx
				}
				d := rfmath.Dist(ap.X, ap.Y, cx, cy)
				wLoss := rfmath.WallAttenuationAlongRay(ap.X, ap.Y, cx, cy, m.floorplan.Walls)
				rssi := rfmath.PredictRSSI(tx, pathLoss, d, wLoss)
				if rssi > modelBest {
					modelBest = rssi
				}
			}

			finalRSSI := modelBest
			if len(fps) > 0 {
				var wSum, valSum, minDist float64
				minDist = 999
				for _, fp := range fps {
					d := rfmath.Dist(fp.X, fp.Y, cx, cy)
					if d < minDist {
						minDist = d
					}
					w := 1.0 / (d*d + 0.25)
					wSum += w
					valSum += w * fp.MeanRSSI
				}
				idwRSSI := valSum / wSum
				// Blend IDW smoothly with model based on proximity to survey points.
				if len(aps) == 0 {
					finalRSSI = idwRSSI
				} else {
					surveyWeight := math.Exp(-minDist / 3.5)
					finalRSSI = surveyWeight*idwRSSI + (1.0-surveyWeight)*modelBest
				}
			}
			m.coverageGrid.Values[r*cols+c] = math.Round(finalRSSI*10) / 10
		}
	}

	// 2. Obstruction Inference Grid: highlight regions where measured survey RSSI drops
	// significantly below free-space expectation from anchored APs.
	for i := range m.obstructionGrid.Values {
		m.obstructionGrid.Values[i] = 0
	}
	if len(fps) > 0 && len(aps) > 0 {
		for _, fp := range fps {
			for _, ap := range aps {
				bssid := strings.ToLower(ap.BSSID)
				measured, ok := fp.Signals[bssid]
				if !ok {
					measured, ok = fp.Signals[ap.ID]
				}
				if !ok {
					continue
				}
				tx := ap.TxPower1m
				if tx == 0 {
					tx = defaultTx
				}
				d := rfmath.Dist(ap.X, ap.Y, fp.X, fp.Y)
				freeSpace := rfmath.PredictRSSI(tx, 2.2, d, 0)
				excessLoss := freeSpace - measured
				if excessLoss <= 4.0 {
					continue
				}
				intensity := rfmath.Clamp((excessLoss-4.0)/14.0, 0, 1)
				// Project excess attenuation along the ray between AP and survey point.
				steps := int(math.Max(6, d/0.3))
				if steps > 64 {
					steps = 64
				}
				for s := 1; s < steps; s++ {
					t := float64(s) / float64(steps)
					px := ap.X + (fp.X-ap.X)*t
					py := ap.Y + (fp.Y-ap.Y)*t
					c := int(px / cellW)
					r := int(py / cellH)
					if c >= 0 && c < cols && r >= 0 && r < rows {
						idx := r*cols + c
						if intensity > m.obstructionGrid.Values[idx] {
							m.obstructionGrid.Values[idx] = math.Round(intensity*1000) / 1000
						}
					}
				}
			}
		}
	}

	m.coverageDirty = false
}

func (m *Mapper) indexAPAnchorsLocked() map[string]model.Anchor {
	out := make(map[string]model.Anchor)
	for _, a := range m.floorplan.Anchors {
		if a.Role != "sensor" && a.BSSID != "" {
			out[strings.ToLower(a.BSSID)] = a
		}
	}
	return out
}

func (m *Mapper) indexSensorAnchorsLocked() map[string]model.Anchor {
	out := make(map[string]model.Anchor)
	for _, a := range m.floorplan.Anchors {
		if a.Role == "sensor" {
			if a.NodeID != "" {
				out[a.NodeID] = a
			}
			out[a.ID] = a
		}
	}
	return out
}

func (m *Mapper) hostSensorPosLocked() (float64, float64, float64) {
	for _, a := range m.floorplan.Anchors {
		if a.Role == "sensor" && (a.NodeID == "local" || a.NodeID == "") {
			return a.X, a.Y, 1.1
		}
	}
	for _, a := range m.floorplan.Anchors {
		if a.Role == "sensor" {
			return a.X, a.Y, 1.1
		}
	}
	return m.floorplan.WidthM * 0.5, m.floorplan.HeightM * 0.5, 1.1
}

func (m *Mapper) inferMeshNodesLocked(now time.Time) {
	pathLoss := m.floorplan.Calibration.PathLossExponent
	if pathLoss < 1.8 {
		pathLoss = 1.8
	}
	defaultTx := m.floorplan.Calibration.DefaultTxPower1m
	hx, hy, _ := m.hostSensorPosLocked()
	apAnchors := m.indexAPAnchorsLocked()

	byBSSID := make(map[string]*signalTracker)
	for _, st := range m.signals {
		if now.Sub(st.lastSeen) > 45*time.Second || st.filteredRSSI < -98 {
			continue
		}
		if prev, ok := byBSSID[st.bssid]; !ok || st.filteredRSSI > prev.filteredRSSI {
			byBSSID[st.bssid] = st
		}
	}
	if len(byBSSID) == 0 {
		m.meshNodes = nil
		return
	}

	for bssid, lk := range m.lockedMesh {
		if _, ok := byBSSID[bssid]; !ok && now.Sub(lk.lastSeenAt) > 60*time.Second {
			delete(m.lockedMesh, bssid)
		}
	}

	all := make([]*signalTracker, 0, len(byBSSID))
	for _, st := range byBSSID {
		all = append(all, st)
	}
	sort.Slice(all, func(i, j int) bool { return all[i].baselineRSSI > all[j].baselineRSSI })

	primaryBSSID := ""
	for _, lk := range m.lockedMesh {
		if lk.isPrimary {
			if _, ok := byBSSID[lk.bssid]; ok {
				primaryBSSID = lk.bssid
			}
			break
		}
	}
	if primaryBSSID == "" {
		primaryBSSID = all[0].bssid
		for _, st := range all {
			if strings.Contains(st.bssid, ":connected") || strings.Contains(strings.ToLower(st.ssid), "(connected)") {
				primaryBSSID = st.bssid
				break
			}
		}
	}

	primary := byBSSID[primaryBSSID]
	primaryBase := strings.TrimSpace(strings.TrimSuffix(strings.TrimSpace(primary.ssid), "(connected)"))
	primaryHasSSID := primaryBase != "" && !strings.HasPrefix(primaryBase, "Connected AP") && !strings.HasPrefix(primaryBase, "AP Ch") && primaryBase != "<hidden>"
	primaryOUI := goMacOUI(primary.bssid)
	primaryBand := rfmath.BandFromFreqChannel(primary.freqMHz, primary.channel)
	primaryTx := rfmath.BandTxPower1m(defaultTx, primary.freqMHz, primary.channel)
	primaryPathLoss := primaryTx - primary.baselineRSSI

	maxRX := math.Max(1.8, m.floorplan.WidthM*0.44)
	maxRY := math.Max(1.6, m.floorplan.HeightM*0.44)

	if _, ok := m.lockedMesh[primaryBSSID]; !ok {
		d := rfmath.EstimateDistanceM(primary.baselineRSSI, primaryTx, pathLoss)
		layer := "room"
		if ov, has := m.meshLayerOverrides[primaryBSSID]; has {
			layer = ov
		}
		z := goLayerElevationZ(layer, true, primaryBSSID)
		var nx, ny float64
		if ap, has := apAnchors[primaryBSSID]; has {
			nx, ny = ap.X, ap.Y
		} else if fx, fy, has := m.estimateAPFromFingerprintsLocked(primaryBSSID); has {
			nx, ny = fx, fy
		} else {
			horiz := rfmath.Clamp(d*0.85, 1.9, maxRX*0.86)
			nx = rfmath.Clamp(hx+math.Cos(-0.38)*math.Min(horiz, maxRX), 0.7, m.floorplan.WidthM-0.7)
			ny = rfmath.Clamp(hy+math.Sin(-0.38)*math.Min(horiz, maxRY), 0.7, m.floorplan.HeightM-0.7)
		}
		m.lockedMesh[primaryBSSID] = &lockedMeshPlacement{
			id:         "mesh-0",
			bssid:      primaryBSSID,
			isPrimary:  true,
			layer:      layer,
			x:          math.Round(nx*100) / 100,
			y:          math.Round(ny*100) / 100,
			z:          z,
			slotRank:   0,
			lastSeenAt: now,
		}
		if m.nextMeshSlot == 0 {
			m.nextMeshSlot = 1
		}
	}

	effectiveMax := m.maxMeshNodes
	if effectiveMax <= 0 {
		effectiveMax = maxTrackedSignals
	}
	if m.autoMesh && len(m.lockedMesh) < effectiveMax {
		type cand struct {
			score float64
			st    *signalTracker
		}
		var cands []cand
		for _, st := range all {
			if _, already := m.lockedMesh[st.bssid]; already {
				continue
			}
			sc := (st.baselineRSSI + 95.0) * 0.72
			base := strings.TrimSpace(strings.TrimSuffix(strings.TrimSpace(st.ssid), "(connected)"))
			if primaryHasSSID && base != "" && base == primaryBase {
				sc += 65.0
			}
			if o := goMacOUI(st.bssid); primaryOUI != "" && o == primaryOUI {
				sc += 45.0
			}
			if rfmath.BandFromFreqChannel(st.freqMHz, st.channel) == primaryBand {
				sc += 4.0
			}
			if st.channel != primary.channel && st.channel > 0 {
				sc += 5.0
			}
			cands = append(cands, cand{score: sc, st: st})
		}
		sort.Slice(cands, func(i, j int) bool { return cands[i].score > cands[j].score })

		for _, c := range cands {
			if len(m.lockedMesh) >= effectiveMax {
				break
			}
			st := c.st
			slot := m.nextMeshSlot
			if slot < 1 {
				slot = 1
			}
			m.nextMeshSlot = slot + 1

			aboveCount, belowCount := 0, 0
			for _, v := range m.lockedMesh {
				if v.layer == "above" {
					aboveCount++
				} else if v.layer == "below" {
					belowCount++
				}
			}
			band := rfmath.BandFromFreqChannel(st.freqMHz, st.channel)
			stTx := rfmath.BandTxPower1m(defaultTx, st.freqMHz, st.channel)
			stPathLoss := stTx - st.baselineRSSI
			normRSSI := defaultTx - stPathLoss

			layer := "room"
			h := goStableHash(st.bssid)
			if ov, has := m.meshLayerOverrides[st.bssid]; has {
				layer = ov
			} else {
				relLoss := stPathLoss - primaryPathLoss
				if relLoss <= 9.0 && normRSSI >= -52.0 && slot <= 2 {
					layer = "room"
				} else if aboveCount == 0 && slot >= 1 {
					layer = "above"
				} else if belowCount == 0 && slot >= 2 {
					layer = "below"
				} else if relLoss <= 14.0 && normRSSI >= -57.0 && slot%3 == 0 {
					layer = "room"
				} else if ((band == "5GHz" || band == "6GHz") && h%3 != 0) || (aboveCount <= belowCount && h%2 == 0) {
					layer = "above"
				} else {
					layer = "below"
				}
			}

			z := goLayerElevationZ(layer, false, st.bssid)
			d := rfmath.EstimateDistanceM(st.baselineRSSI, stTx, pathLoss)
			var nx, ny float64
			if ap, has := apAnchors[st.bssid]; has {
				nx, ny = ap.X, ap.Y
			} else if fx, fy, has := m.estimateAPFromFingerprintsLocked(st.bssid); has {
				nx, ny = fx, fy
			} else {
				angle := 0.45 + float64(slot)*2.39996 + float64(h%17)*0.02
				dz := math.Abs(z - 1.1)
				rawH := math.Sqrt(math.Max(1.2, d*d-dz*dz*0.5))
				horiz := rfmath.Clamp(1.6+rawH*0.28, 1.8, math.Max(maxRX, maxRY))
				nx = rfmath.Clamp(hx+math.Cos(angle)*math.Min(horiz, maxRX), 0.7, m.floorplan.WidthM-0.7)
				ny = rfmath.Clamp(hy+math.Sin(angle)*math.Min(horiz, maxRY), 0.7, m.floorplan.HeightM-0.7)
			}

			m.lockedMesh[st.bssid] = &lockedMeshPlacement{
				id:         fmt.Sprintf("mesh-%d", slot),
				bssid:      st.bssid,
				isPrimary:  false,
				layer:      layer,
				x:          math.Round(nx*100) / 100,
				y:          math.Round(ny*100) / 100,
				z:          z,
				slotRank:   slot,
				lastSeenAt: now,
			}
		}
	}

	ordered := make([]*lockedMeshPlacement, 0, len(m.lockedMesh))
	for _, lk := range m.lockedMesh {
		if m.autoMesh || lk.isPrimary {
			ordered = append(ordered, lk)
		}
	}
	sort.Slice(ordered, func(i, j int) bool {
		if ordered[i].isPrimary != ordered[j].isPrimary {
			return ordered[i].isPrimary
		}
		return ordered[i].slotRank < ordered[j].slotRank
	})

	effectiveBase := m.meshBaseSSID
	if effectiveBase == "" && primaryHasSSID {
		effectiveBase = primaryBase
	}

	nodes := make([]model.MeshNode, 0, len(ordered))
	for _, lk := range ordered {
		st, ok := byBSSID[lk.bssid]
		if !ok {
			continue
		}
		lk.lastSeenAt = now
		if ap, has := apAnchors[lk.bssid]; has {
			lk.x = math.Round(ap.X*100) / 100
			lk.y = math.Round(ap.Y*100) / 100
		}
		band := rfmath.BandFromFreqChannel(st.freqMHz, st.channel)
		nodeTx := rfmath.BandTxPower1m(defaultTx, st.freqMHz, st.channel)
		if ap, has := apAnchors[st.bssid]; has && ap.TxPower1m != 0 {
			nodeTx = ap.TxPower1m
		}
		steadyD := rfmath.EstimateDistanceM(st.baselineRSSI, nodeTx, pathLoss)

		rawClean := strings.TrimSpace(strings.TrimSuffix(strings.TrimSpace(st.ssid), "(connected)"))
		isGeneric := rawClean == "" || strings.HasPrefix(rawClean, "AP Ch") || strings.HasPrefix(rawClean, "Connected AP") || rawClean == "<hidden>"
		label := rawClean
		if lk.isPrimary {
			if effectiveBase != "" {
				label = effectiveBase
			} else if label == "" {
				label = "Primary Base Station"
			}
		} else if isGeneric {
			if effectiveBase != "" {
				label = fmt.Sprintf("%s (Mesh Ch%d)", effectiveBase, st.channel)
			} else if st.ssid != "" {
				label = st.ssid
			} else {
				label = fmt.Sprintf("Mesh-%d", lk.slotRank)
			}
		}

		conf := 0.22
		if _, pinned := apAnchors[lk.bssid]; pinned {
			conf = 0.95
		} else if _, _, fpOK := m.estimateAPFromFingerprintsLocked(lk.bssid); fpOK {
			conf = 0.78
		} else if lk.isPrimary {
			conf = 0.28
		}
		nodes = append(nodes, model.MeshNode{
			ID:           lk.id,
			BSSID:        lk.bssid,
			SSID:         label,
			IsPrimary:    lk.isPrimary,
			Layer:        lk.layer,
			X:            lk.x,
			Y:            lk.y,
			Z:            lk.z,
			RSSI:         math.Round(st.filteredRSSI*10) / 10,
			DeltaDB:      math.Round(st.deltaDB*10) / 10,
			MotionScore:  math.Round(st.motionScore*1000) / 1000,
			EstDistanceM: math.Round(steadyD*10) / 10,
			Channel:      st.channel,
			Band:         band,
			WiFiGen:      st.wifiGen,
			Confidence:   conf,
		})
	}
	m.meshNodes = nodes
}

func (m *Mapper) refineLockedMeshFromFingerprintsLocked() {
	for bssid, lk := range m.lockedMesh {
		if fx, fy, ok := m.estimateAPFromFingerprintsLocked(bssid); ok {
			lk.x = math.Round(fx*100) / 100
			lk.y = math.Round(fy*100) / 100
		}
	}
}

func goLayerElevationZ(layer string, isPrimary bool, bssid string) float64 {
	h := goStableHash(bssid)
	switch layer {
	case "above":
		return math.Round((3.4+float64(h%6)*0.12)*100) / 100
	case "below":
		return math.Round((-2.9-float64(h%6)*0.12)*100) / 100
	default:
		if isPrimary {
			return 1.7
		}
		return math.Round((1.4+float64(h%5)*0.25)*100) / 100
	}
}

func (m *Mapper) estimateAPFromFingerprintsLocked(bssid string) (float64, float64, bool) {
	var wx, wy, wSum float64
	count := 0
	for _, fp := range m.floorplan.Fingerprints {
		if rssi, ok := fp.Signals[bssid]; ok {
			w := math.Pow(math.Max(0.1, (rssi+100.0)/10.0), 3)
			wx += fp.X * w
			wy += fp.Y * w
			wSum += w
			count++
		}
	}
	if count >= 3 && wSum > 0 {
		return wx / wSum, wy / wSum, true
	}
	return 0, 0, false
}

func (m *Mapper) computeMeshCoverageSigLocked() uint64 {
	var h uint64 = 14695981039346656037
	mix := func(v uint64) {
		h ^= v
		h *= 1099511628211
	}
	mix(uint64(m.coverageGrid.Cols))
	mix(uint64(m.coverageGrid.Rows))
	mix(math.Float64bits(m.floorplan.WidthM))
	mix(math.Float64bits(m.floorplan.HeightM))
	mix(math.Float64bits(m.floorplan.Calibration.PathLossExponent))
	mix(math.Float64bits(m.floorplan.Calibration.DefaultTxPower1m))
	mix(uint64(len(m.floorplan.Walls)))
	for _, w := range m.floorplan.Walls {
		mix(math.Float64bits(w.X1))
		mix(math.Float64bits(w.Y1))
		mix(math.Float64bits(w.X2))
		mix(math.Float64bits(w.Y2))
		mix(math.Float64bits(w.AttenuationDB))
	}
	mix(uint64(len(m.meshNodes)))
	for _, mn := range m.meshNodes {
		mix(math.Float64bits(mn.X))
		mix(math.Float64bits(mn.Y))
		mix(math.Float64bits(mn.Z))
		mix(goStableHash(mn.Layer))
		mix(goStableHash(mn.Band))
	}
	if h == 0 {
		return 1
	}
	return h
}

func (m *Mapper) updateVerticalGridsLocked() {
	cols := m.aboveGrid.Cols
	rows := m.aboveGrid.Rows
	if cols == 0 || rows == 0 {
		return
	}
	cellW := m.floorplan.WidthM / float64(cols)
	cellH := m.floorplan.HeightM / float64(rows)
	pathLoss := m.floorplan.Calibration.PathLossExponent
	defaultTx := m.floorplan.Calibration.DefaultTxPower1m

	hasManualAPs := false
	for _, a := range m.floorplan.Anchors {
		if a.Role != "sensor" {
			hasManualAPs = true
			break
		}
	}
	fpsEmpty := len(m.floorplan.Fingerprints) == 0
	wantRoomCov := !hasManualAPs && fpsEmpty && len(m.meshNodes) > 0
	var nextCovSig uint64
	if wantRoomCov {
		nextCovSig = m.computeMeshCoverageSigLocked()
	}
	recomputeRoomCov := wantRoomCov && nextCovSig != m.meshCoverageSig

	for r := 0; r < rows; r++ {
		cy := (float64(r) + 0.5) * cellH
		for c := 0; c < cols; c++ {
			cx := (float64(c) + 0.5) * cellW
			idx := r*cols + c

			aboveVal, belowVal := 0.0, 0.0
			roomBest := -88.0

			for _, mn := range m.meshNodes {
				d2 := rfmath.Dist(mn.X, mn.Y, cx, cy)
				sigNorm := rfmath.Clamp((mn.RSSI+92.0)/52.0, 0.12, 1.0)
				energy := rfmath.Clamp(sigNorm*0.62+mn.MotionScore*0.72, 0, 1) * math.Exp(-(d2*d2)/6.5)

				switch mn.Layer {
				case "above":
					if energy > aboveVal {
						aboveVal = energy
					}
					if recomputeRoomCov {
						mnTx := defaultTx
						if mn.Band == "2.4GHz" {
							mnTx = defaultTx + 5.0
						} else if mn.Band == "6GHz" {
							mnTx = defaultTx - 2.0
						}
						bleed := rfmath.PredictRSSI(mnTx, pathLoss, math.Hypot(d2, math.Abs(mn.Z-1.2)), 11.0)
						if bleed > roomBest {
							roomBest = bleed
						}
					}
				case "below":
					if energy > belowVal {
						belowVal = energy
					}
					if recomputeRoomCov {
						mnTx := defaultTx
						if mn.Band == "2.4GHz" {
							mnTx = defaultTx + 5.0
						} else if mn.Band == "6GHz" {
							mnTx = defaultTx - 2.0
						}
						bleed := rfmath.PredictRSSI(mnTx, pathLoss, math.Hypot(d2, math.Abs(mn.Z-1.2)), 12.0)
						if bleed > roomBest {
							roomBest = bleed
						}
					}
				default:
					if energy*0.24 > aboveVal {
						aboveVal = energy * 0.24
					}
					if energy*0.22 > belowVal {
						belowVal = energy * 0.22
					}
					if recomputeRoomCov {
						mnTx := defaultTx
						if mn.Band == "2.4GHz" {
							mnTx = defaultTx + 5.0
						} else if mn.Band == "6GHz" {
							mnTx = defaultTx - 2.0
						}
						wLoss := rfmath.WallAttenuationAlongRay(mn.X, mn.Y, cx, cy, m.floorplan.Walls)
						rssi := rfmath.PredictRSSI(mnTx, pathLoss, d2, wLoss)
						if rssi > roomBest {
							roomBest = rssi
						}
					}
				}
			}

			rmMot := m.motionGrid.Values[idx]
			aboveVal = rfmath.Clamp(math.Max(aboveVal, rmMot*0.28), 0, 1)
			belowVal = rfmath.Clamp(math.Max(belowVal, rmMot*0.25), 0, 1)

			m.aboveGrid.Values[idx] = math.Round((0.55*m.aboveGrid.Values[idx]+0.45*aboveVal)*1000) / 1000
			m.belowGrid.Values[idx] = math.Round((0.55*m.belowGrid.Values[idx]+0.45*belowVal)*1000) / 1000

			if recomputeRoomCov {
				m.coverageGrid.Values[idx] = math.Round(roomBest*10) / 10
			}
		}
	}
	if recomputeRoomCov {
		m.meshCoverageSig = nextCovSig
	}
}

func (m *Mapper) computeLayerSummariesLocked() []model.LayerSummary {
	type spec struct {
		layer string
		label string
		elev  float64
		grid  model.HeatmapGrid
	}
	specs := []spec{
		{"above", "Above (+3.4m Upper)", 3.4, m.aboveGrid},
		{"room", "Current Room (0.0m)", 0.0, m.motionGrid},
		{"below", "Below (-3.0m Lower)", -3.0, m.belowGrid},
	}
	out := make([]model.LayerSummary, 0, 3)
	for _, sp := range specs {
		var cnt int
		var rssiSum, maxNodeMot float64
		for _, n := range m.meshNodes {
			if n.Layer == sp.layer {
				cnt++
				rssiSum += n.RSSI
				if n.MotionScore > maxNodeMot {
					maxNodeMot = n.MotionScore
				}
			}
		}
		meanRSSI := -78.0
		if cnt > 0 {
			meanRSSI = math.Round((rssiSum/float64(cnt))*10) / 10
		}
		gridPeak := 0.0
		for _, v := range sp.grid.Values {
			if v > gridPeak {
				gridPeak = v
			}
		}
		mot := maxNodeMot
		if sp.layer == "room" && gridPeak > mot {
			mot = gridPeak
		}
		mot = math.Round(mot*1000) / 1000
		out = append(out, model.LayerSummary{
			Layer:       sp.layer,
			Label:       sp.label,
			ElevationM:  sp.elev,
			NodeCount:   cnt,
			MeanRSSI:    meanRSSI,
			MotionLevel: mot,
			State:       m.classifyMotionLocked(mot),
		})
	}
	return out
}

func (m *Mapper) buildLinksLocked(now time.Time) []model.LinkState {
	aps := m.indexAPAnchorsLocked()
	sensors := m.indexSensorAnchorsLocked()

	var fallbackSensor *model.Anchor
	for _, a := range m.floorplan.Anchors {
		if a.Role == "sensor" {
			cp := a
			fallbackSensor = &cp
			break
		}
	}

	links := make([]model.LinkState, 0)
	covered := make(map[string]bool)

	for _, st := range m.signals {
		if now.Sub(st.lastSeen) > 15*time.Second {
			continue
		}
		ap, hasAP := aps[st.bssid]
		if !hasAP {
			continue
		}
		sensor, hasSensor := sensors[st.sourceNode]
		if !hasSensor && fallbackSensor != nil && st.sourceNode == "local" {
			sensor = *fallbackSensor
			hasSensor = true
		}
		if !hasSensor {
			continue
		}
		covered[st.bssid] = true
		links = append(links, model.LinkState{
			Key:         st.key,
			FromID:      ap.ID,
			ToID:        sensor.ID,
			Kind:        "sensing",
			X1:          ap.X,
			Y1:          ap.Y,
			Z1:          1.8,
			X2:          sensor.X,
			Y2:          sensor.Y,
			Z2:          1.1,
			MotionScore: math.Round(st.motionScore*1000) / 1000,
			DeltaDB:     math.Round(st.deltaDB*10) / 10,
			RSSI:        math.Round(st.filteredRSSI*10) / 10,
		})
	}

	if len(m.meshNodes) > 0 {
		hx, hy, hz := m.hostSensorPosLocked()
		primary := m.meshNodes[0]
		for _, mn := range m.meshNodes {
			if mn.IsPrimary {
				primary = mn
				break
			}
		}
		for _, mn := range m.meshNodes {
			if !covered[mn.BSSID] {
				links = append(links, model.LinkState{
					Key:         "mesh-sense|" + mn.BSSID,
					FromID:      mn.ID,
					ToID:        "rx-local",
					Kind:        "sensing",
					X1:          mn.X,
					Y1:          mn.Y,
					Z1:          mn.Z,
					X2:          hx,
					Y2:          hy,
					Z2:          hz,
					MotionScore: mn.MotionScore,
					DeltaDB:     mn.DeltaDB,
					RSSI:        mn.RSSI,
				})
			}
			if !mn.IsPrimary {
				links = append(links, model.LinkState{
					Key:         fmt.Sprintf("mesh-backhaul|%s|%s", primary.ID, mn.ID),
					FromID:      primary.ID,
					ToID:        mn.ID,
					Kind:        "backhaul",
					X1:          primary.X,
					Y1:          primary.Y,
					Z1:          primary.Z,
					X2:          mn.X,
					Y2:          mn.Y,
					Z2:          mn.Z,
					MotionScore: math.Round(((primary.MotionScore+mn.MotionScore)*0.5)*1000) / 1000,
					DeltaDB:     mn.DeltaDB,
					RSSI:        mn.RSSI,
				})
			}
		}
	}

	sort.Slice(links, func(i, j int) bool { return links[i].Key < links[j].Key })
	return links
}

func (m *Mapper) isSameFloorSensingLinkLocked(lk model.LinkState) bool {
	if lk.Kind == "backhaul" {
		return false
	}
	if !strings.HasPrefix(lk.Key, "mesh-sense|") {
		return true
	}
	if lk.Z1 >= -0.5 && lk.Z1 <= 3.2 {
		return true
	}
	bssid := strings.TrimPrefix(lk.Key, "mesh-sense|")
	if _, overridden := m.meshLayerOverrides[bssid]; !overridden {
		if st := m.findSignalForLinkLocked(lk.Key); st != nil && len(st.lastCSI) > 0 {
			return true
		}
	}
	return false
}

func (m *Mapper) updateMotionGridLocked(links []model.LinkState, globalMotion float64) {
	cols := m.motionGrid.Cols
	rows := m.motionGrid.Rows
	if cols == 0 || rows == 0 {
		return
	}
	cellW := m.floorplan.WidthM / float64(cols)
	cellH := m.floorplan.HeightM / float64(rows)
	thresh := m.floorplan.Calibration.MotionThreshold
	if thresh < 0.03 {
		thresh = 0.03
	}
	hostFallbackGate := rfmath.Clamp(thresh*0.30, 0.015, 0.06)
	singleLinkGate := rfmath.Clamp(thresh*0.55, 0.02, 0.14)
	multiLinkGate := rfmath.Clamp(thresh*0.35, 0.015, 0.08)
	strongHitGate := rfmath.Clamp(thresh*0.70, 0.03, 0.18)
	gridFloor := rfmath.Clamp(thresh*0.12, 0.005, 0.025)

	if len(links) == 0 {
		hx, hy, _ := m.hostSensorPosLocked()
		for r := 0; r < rows; r++ {
			cy := (float64(r) + 0.5) * cellH
			for c := 0; c < cols; c++ {
				cx := (float64(c) + 0.5) * cellW
				idx := r*cols + c
				d := rfmath.Dist(hx, hy, cx, cy)
				val := 0.0
				if globalMotion >= hostFallbackGate && d < 3.6 {
					val = rfmath.Clamp(globalMotion*math.Exp(-(d*d)/4.2), 0, 1)
				}
				blended := 0.48*m.motionGrid.Values[idx] + 0.52*val
				if blended < gridFloor {
					blended = 0
				}
				m.motionGrid.Values[idx] = math.Round(blended*1000) / 1000
			}
		}
		return
	}

	// Restrict the 2D room motionGrid to same-floor ("room") sensing links so upper/lower floor
	// mesh AP perturbations stay on their own strata and never pull same-floor people across floors.
	var roomLinks []model.LinkState
	for _, lk := range links {
		if m.isSameFloorSensingLinkLocked(lk) {
			roomLinks = append(roomLinks, lk)
		}
	}
	if len(roomLinks) == 0 {
		for idx := range m.motionGrid.Values {
			blended := 0.48 * m.motionGrid.Values[idx]
			if blended < gridFloor {
				blended = 0
			}
			m.motionGrid.Values[idx] = math.Round(blended*1000) / 1000
		}
		return
	}

	// Distinguish single-receiver star topologies (1 laptop/Mac with 1..7 radial Mesh/Router
	// links meeting at Center) from multi-receiver RTI meshes (2+ spatially separated sensors).
	var rxCoords [][2]float64
	for _, lk := range roomLinks {
		exists := false
		for _, rc := range rxCoords {
			if rfmath.Dist(rc[0], rc[1], lk.X2, lk.Y2) <= 0.35 {
				exists = true
				break
			}
		}
		if !exists {
			rxCoords = append(rxCoords, [2]float64{lk.X2, lk.Y2})
		}
	}
	isSingleRxStar := len(rxCoords) <= 1

	var disturbedSensing []model.LinkState
	for _, lk := range roomLinks {
		if lk.MotionScore >= singleLinkGate {
			disturbedSensing = append(disturbedSensing, lk)
		}
	}

	if isSingleRxStar {
		type starBeam struct {
			lk     model.LinkState
			dx, dy float64
			lenSq  float64
			tFocus float64
		}
		var activeBeams []starBeam
		for _, lk := range roomLinks {
			if lk.MotionScore < multiLinkGate {
				continue
			}
			dx := lk.X2 - lk.X1
			dy := lk.Y2 - lk.Y1
			signedDelta := 0.0
			if st := m.findSignalForLinkLocked(lk.Key); st != nil {
				signedDelta = st.filteredRSSI - st.baselineRSSI
			}
			activeBeams = append(activeBeams, starBeam{
				lk:     lk,
				dx:     dx,
				dy:     dy,
				lenSq:  dx*dx + dy*dy,
				tFocus: rfmath.Clamp(0.5+signedDelta*0.04, 0.24, 0.76),
			})
		}
		rxX, rxY := m.floorplan.WidthM*0.5, m.floorplan.HeightM*0.5
		if len(rxCoords) > 0 {
			rxX, rxY = rxCoords[0][0], rxCoords[0][1]
		}

		for r := 0; r < rows; r++ {
			cy := (float64(r) + 0.5) * cellH
			for c := 0; c < cols; c++ {
				cx := (float64(c) + 0.5) * cellW
				idx := r*cols + c

				bestVal := 0.0
				hitCount := 0
				for _, bm := range activeBeams {
					excess := rfmath.FresnelExcessPath(bm.lk.X1, bm.lk.Y1, bm.lk.X2, bm.lk.Y2, cx, cy)
					if excess > 1.35 {
						continue
					}
					w := math.Exp(-excess / 0.28)
					projT := 0.5
					if bm.lenSq > 1e-6 {
						projT = rfmath.Clamp(((cx-bm.lk.X1)*bm.dx+(cy-bm.lk.Y1)*bm.dy)/bm.lenSq, 0, 1)
					}
					dtFocus := projT - bm.tFocus
					alongFocus := 0.80 + 0.20*math.Exp(-(dtFocus*dtFocus)/0.16)
					beamVal := bm.lk.MotionScore * w * alongFocus
					if beamVal > bestVal {
						bestVal = beamVal
					}
					if w > 0.25 && bm.lk.MotionScore >= strongHitGate {
						hitCount++
					}
				}

				val := 0.0
				if bestVal > 0 {
					boosted := bestVal
					if hitCount >= 2 {
						boosted *= 1.12
					}
					if rfmath.Dist(cx, cy, rxX, rxY) > 0.95 {
						calmDen := 0.0
						for _, lk := range roomLinks {
							if lk.MotionScore >= multiLinkGate {
								continue
							}
							cEx := rfmath.FresnelExcessPath(lk.X1, lk.Y1, lk.X2, lk.Y2, cx, cy)
							if cEx <= 1.35 {
								calmDen += math.Exp(-cEx / 0.28)
							}
						}
						boosted *= 1.0 / (1.0 + 0.06*calmDen)
					}
					val = rfmath.Clamp(boosted, 0, 1)
				}

				blended := 0.48*m.motionGrid.Values[idx] + 0.52*val
				if blended < gridFloor {
					blended = 0
				}
				m.motionGrid.Values[idx] = math.Round(blended*1000) / 1000
			}
		}
		return
	}

	if len(disturbedSensing) == 1 {
		activeLk := disturbedSensing[0]
		dx := activeLk.X2 - activeLk.X1
		dy := activeLk.Y2 - activeLk.Y1
		lenSq := dx*dx + dy*dy

		signedDelta := 0.0
		if st := m.findSignalForLinkLocked(activeLk.Key); st != nil {
			signedDelta = st.filteredRSSI - st.baselineRSSI
		}
		tFocus := rfmath.Clamp(0.5+signedDelta*0.04, 0.24, 0.76)

		for r := 0; r < rows; r++ {
			cy := (float64(r) + 0.5) * cellH
			for c := 0; c < cols; c++ {
				cx := (float64(c) + 0.5) * cellW
				idx := r*cols + c

				excess := rfmath.FresnelExcessPath(activeLk.X1, activeLk.Y1, activeLk.X2, activeLk.Y2, cx, cy)
				val := 0.0
				if excess <= 1.35 {
					w := math.Exp(-excess / 0.28)
					projT := 0.5
					if lenSq > 1e-6 {
						projT = rfmath.Clamp(((cx-activeLk.X1)*dx+(cy-activeLk.Y1)*dy)/lenSq, 0, 1)
					}
					dtFocus := projT - tFocus
					alongFocus := 0.78 + 0.22*math.Exp(-(dtFocus*dtFocus)/0.16)

					calmDen := 0.0
					for _, lk := range roomLinks {
						if lk.Key == activeLk.Key {
							continue
						}
						cEx := rfmath.FresnelExcessPath(lk.X1, lk.Y1, lk.X2, lk.Y2, cx, cy)
						if cEx <= 1.35 {
							calmDen += math.Exp(-cEx / 0.28)
						}
					}
					calmFactor := 1.0 / (1.0 + 0.10*calmDen)
					val = rfmath.Clamp(activeLk.MotionScore*w*alongFocus*calmFactor, 0, 1)
				}
				blended := 0.48*m.motionGrid.Values[idx] + 0.52*val
				if blended < gridFloor {
					blended = 0
				}
				m.motionGrid.Values[idx] = math.Round(blended*1000) / 1000
			}
		}
		return
	}

	for r := 0; r < rows; r++ {
		cy := (float64(r) + 0.5) * cellH
		for c := 0; c < cols; c++ {
			cx := (float64(c) + 0.5) * cellW
			idx := r*cols + c

			var num, den float64
			var activeHits int
			for _, lk := range roomLinks {
				excess := rfmath.FresnelExcessPath(lk.X1, lk.Y1, lk.X2, lk.Y2, cx, cy)
				if excess > 1.35 {
					continue
				}
				w := math.Exp(-excess / 0.28)
				// Include BOTH calm and disturbed links in the denominator so calm links
				// suppress single-beam streaks across empty rooms (true RTI back-projection).
				den += w
				if lk.MotionScore >= multiLinkGate {
					num += w * lk.MotionScore
					if w > 0.25 && lk.MotionScore >= strongHitGate {
						activeHits++
					}
				}
			}

			val := 0.0
			if den > 0.04 && num > 0 {
				base := num / (den + 0.45)
				// Reinforce true multi-link intersections while gently damping isolated single-link streaks.
				if activeHits >= 2 {
					base *= 1.35
				} else {
					base *= 0.72
				}
				val = rfmath.Clamp(base, 0, 1)
			}
			// Smooth temporal blend.
			blended := 0.48*m.motionGrid.Values[idx] + 0.52*val
			if blended < gridFloor {
				blended = 0
			}
			m.motionGrid.Values[idx] = math.Round(blended*1000) / 1000
		}
	}
}

type peakCandidate struct {
	x, y       float64
	confidence float64
	method     string
	obs        densePoseObs
	z          float64
	layer      string
}

func (m *Mapper) estimatedSampleRateHzLocked() float64 {
	if len(m.frameTimestamps) >= 2 {
		span := m.frameTimestamps[len(m.frameTimestamps)-1].Sub(m.frameTimestamps[0]).Seconds()
		if span > 0.1 {
			return rfmath.Clamp(float64(len(m.frameTimestamps)-1)/span, 1.0, 30.0)
		}
	}
	return 7.5
}

func (m *Mapper) extractDensePoseObservationLocked(px, py float64, links []model.LinkState) densePoseObs {
	type wSig struct {
		w  float64
		st *signalTracker
	}
	var weighted []wSig
	var closestFallback *signalTracker
	closestEx := math.Inf(1)

	for _, lk := range links {
		if lk.Kind == "backhaul" {
			continue
		}
		st := m.findSignalForLinkLocked(lk.Key)
		if st == nil {
			continue
		}
		ex := rfmath.FresnelExcessPath(lk.X1, lk.Y1, lk.X2, lk.Y2, px, py)
		w := math.Exp(-ex/0.55) * (0.12 + lk.MotionScore)
		if w > 0.025 {
			weighted = append(weighted, wSig{w: w, st: st})
		}
		if ex < closestEx {
			closestEx = ex
			closestFallback = st
		}
	}
	if len(weighted) == 0 {
		if closestFallback != nil {
			weighted = append(weighted, wSig{w: 0.25, st: closestFallback})
		} else {
			return emptyDensePoseObs()
		}
	}

	fps := m.estimatedSampleRateHzLocked()

	var wSum, shadowSum, dispSum, csiESum, cadSum, csiWSum float64
	var csiBands [densePoseParts]float64

	for _, ws := range weighted {
		w := ws.w
		st := ws.st
		wSum += w
		shadowSum += w * st.deltaDB
		dispSum += w * st.stdDev
		csiESum += w * st.csiEnergy
		cadSum += w * estimateRSSICadenceHz(st.window, fps)

		if len(st.lastCSI) >= densePoseParts && len(st.baselineCSI) == len(st.lastCSI) {
			n := len(st.lastCSI)
			var bandAcc [densePoseParts]float64
			var bandCnt [densePoseParts]int
			for k := 0; k < n; k++ {
				b := (k * densePoseParts) / n
				rel := math.Abs(st.lastCSI[k]-st.baselineCSI[k]) / (math.Abs(st.baselineCSI[k]) + 4.0)
				if isFinite(rel) {
					bandAcc[b] += rel
					bandCnt[b]++
				}
			}
			for b := 0; b < densePoseParts; b++ {
				if bandCnt[b] > 0 {
					csiBands[b] += w * (bandAcc[b] / float64(bandCnt[b]))
				}
			}
			csiWSum += w
		}
	}
	if wSum <= 1e-9 {
		return emptyDensePoseObs()
	}

	shadowDB := shadowSum / wSum
	dispDB := dispSum / wSum
	csiE := csiESum / wSum
	gaitHz := rfmath.Clamp(cadSum/wSum, 0, 3.5)

	hasCSI := csiWSum > 1e-6
	bodyParts := [densePoseParts]float64{1.0 / 6.0, 1.0 / 6.0, 1.0 / 6.0, 1.0 / 6.0, 1.0 / 6.0, 1.0 / 6.0}
	var heightEstM float64

	if hasCSI {
		bTot := 0.0
		for b := 0; b < densePoseParts; b++ {
			csiBands[b] /= csiWSum
			bTot += csiBands[b]
		}
		if bTot > 1e-6 {
			for b := 0; b < densePoseParts; b++ {
				bodyParts[b] = csiBands[b] / bTot
			}
		}
		heightEstM = rfmath.Clamp(
			1.52+0.34*rfmath.Clamp(shadowDB/9.0, 0, 1)+0.30*(bodyParts[0]+bodyParts[1]-0.32),
			1.48,
			2.02,
		)
	} else {
		shadowNorm := rfmath.Clamp(shadowDB/7.5, 0, 1)
		dispNorm := rfmath.Clamp(dispDB/3.0, 0, 1)
		cadNorm := rfmath.Clamp(gaitHz/2.2, 0, 1)
		raw := [densePoseParts]float64{
			0.14 + 0.10*shadowNorm,
			0.30 + 0.16*shadowNorm,
			0.11 + 0.08*dispNorm,
			0.11 + 0.08*dispNorm,
			0.17 + 0.10*cadNorm,
			0.17 + 0.10*cadNorm,
		}
		sum := 0.0
		for b := 0; b < densePoseParts; b++ {
			sum += raw[b]
		}
		for b := 0; b < densePoseParts; b++ {
			bodyParts[b] = raw[b] / sum
		}
		heightEstM = rfmath.Clamp(1.58+0.32*rfmath.Clamp(shadowDB/8.0, 0, 1), 1.52, 1.96)
	}

	var emb [densePoseDim]float64
	for b := 0; b < densePoseParts; b++ {
		emb[b] = bodyParts[b] * 2.4
	}
	emb[6] = rfmath.Clamp(shadowDB/10.0, 0, 1.2) * 0.75
	emb[7] = rfmath.Clamp(dispDB/4.0, 0, 1.2) * 0.55
	emb[8] = rfmath.Clamp(gaitHz/2.5, 0, 1.2) * 0.65
	emb[9] = rfmath.Clamp(((bodyParts[0]+bodyParts[1])/(bodyParts[4]+bodyParts[5]+0.05))*0.35, 0, 1.2)
	emb[10] = rfmath.Clamp(((bodyParts[2]+bodyParts[3])/(bodyParts[0]+bodyParts[1]+0.05))*0.45, 0, 1.2)
	emb[11] = rfmath.Clamp(csiE*0.65, 0, 0.8)
	normalizeVec12(&emb)

	return densePoseObs{
		valid:      true,
		hasCSI:     hasCSI,
		embedding:  emb,
		bodyParts:  bodyParts,
		shadowDB:   shadowDB,
		gaitHz:     gaitHz,
		heightEstM: heightEstM,
	}
}

func (m *Mapper) updateTargetsLocked(now time.Time, dt float64, links []model.LinkState) {
	thresh := m.floorplan.Calibration.MotionThreshold
	if thresh <= 0 {
		thresh = 0.26
	} else if thresh < 0.03 {
		thresh = 0.03
	}

	var peaks []peakCandidate
	var roomLinks []model.LinkState
	for _, lk := range links {
		if m.isSameFloorSensingLinkLocked(lk) {
			roomLinks = append(roomLinks, lk)
		}
	}

	// Method A1: Same-floor ("room") RTI peak detection across the 2D room motion grid.
	if len(roomLinks) >= 1 {
		var rxCoords [][2]float64
		anyLinkCSI := false
		for _, lk := range roomLinks {
			exists := false
			for _, rc := range rxCoords {
				if rfmath.Dist(rc[0], rc[1], lk.X2, lk.Y2) <= 0.35 {
					exists = true
					break
				}
			}
			if !exists {
				rxCoords = append(rxCoords, [2]float64{lk.X2, lk.Y2})
			}
			if !anyLinkCSI {
				if st := m.findSignalForLinkLocked(lk.Key); st != nil && len(st.lastCSI) > 0 {
					anyLinkCSI = true
				}
			}
		}
		maxRoomPeaks := 3
		if len(rxCoords) <= 1 && !anyLinkCSI {
			maxRoomPeaks = 1
		}

		cols := m.motionGrid.Cols
		rows := m.motionGrid.Rows
		cellW := m.floorplan.WidthM / float64(cols)
		cellH := m.floorplan.HeightM / float64(rows)

		type gridCell struct {
			c, r int
			val  float64
		}
		var hot []gridCell
		for r := 0; r < rows; r++ {
			for c := 0; c < cols; c++ {
				v := m.motionGrid.Values[r*cols+c]
				if v >= thresh {
					hot = append(hot, gridCell{c: c, r: r, val: v})
				}
			}
		}
		sort.Slice(hot, func(i, j int) bool { return hot[i].val > hot[j].val })

		// Non-maximum suppression with weighted local centroid refinement.
		for _, cell := range hot {
			if len(peaks) >= maxRoomPeaks {
				break
			}
			cx := (float64(cell.c) + 0.5) * cellW
			cy := (float64(cell.r) + 0.5) * cellH

			tooClose := false
			for _, p := range peaks {
				if rfmath.Dist(cx, cy, p.x, p.y) < 3.0 {
					tooClose = true
					break
				}
			}
			if tooClose {
				continue
			}

			// Compute weighted centroid in a 3x3 neighborhood around peak.
			var wx, wy, wSum float64
			for dr := -1; dr <= 1; dr++ {
				for dc := -1; dc <= 1; dc++ {
					nr, nc := cell.r+dr, cell.c+dc
					if nr >= 0 && nr < rows && nc >= 0 && nc < cols {
						v := m.motionGrid.Values[nr*cols+nc]
						if v > thresh*0.5 {
							wx += ((float64(nc) + 0.5) * cellW) * v
							wy += ((float64(nr) + 0.5) * cellH) * v
							wSum += v
						}
					}
				}
			}
			if wSum > 0 {
				cx = wx / wSum
				cy = wy / wSum
			}
			peaks = append(peaks, peakCandidate{
				x:          cx,
				y:          cy,
				confidence: rfmath.Clamp(cell.val, 0.25, 0.98),
				method:     "rti",
				obs:        m.extractDensePoseObservationLocked(cx, cy, roomLinks),
				z:          targetZForLayer("room"),
				layer:      "room",
			})
		}
	}

	// Method B: Same-floor active device fallback (k-NN Fingerprinting or Trilateration).
	if len(peaks) == 0 {
		obsLinks := links
		if len(roomLinks) > 0 {
			obsLinks = roomLinks
		}
		if x, y, conf, ok := m.localizeByKNNLocked(now); ok {
			peaks = append(peaks, peakCandidate{
				x: x, y: y, confidence: conf, method: "knn",
				obs:   m.extractDensePoseObservationLocked(x, y, obsLinks),
				z:     targetZForLayer("room"),
				layer: "room",
			})
		} else {
			sensingCnt := 0
			for _, lk := range links {
				if lk.Kind != "backhaul" {
					sensingCnt++
				}
			}
			if sensingCnt < 2 {
				if x, y, conf, ok := m.localizeByTrilaterationLocked(now); ok {
					peaks = append(peaks, peakCandidate{
						x: x, y: y, confidence: conf, method: "trilateration",
						obs:   m.extractDensePoseObservationLocked(x, y, obsLinks),
						z:     targetZForLayer("room"),
						layer: "room",
					})
				}
			}
		}
	}

	// Method A2: Independent different-floor ("above" / "below") peak detection.
	// Only triggers when motion is genuinely isolated or strongly dominant on another floor,
	// and always tags that peak with its own floor so it tracks as a separate person.
	if len(m.meshNodes) > 0 {
		apAnchors := m.indexAPAnchorsLocked()
		hx, hy, _ := m.hostSensorPosLocked()
		maxRoomMotion := 0.0
		for _, v := range m.motionGrid.Values {
			if v > maxRoomMotion {
				maxRoomMotion = v
			}
		}
		for _, lk := range roomLinks {
			if lk.MotionScore > maxRoomMotion {
				maxRoomMotion = lk.MotionScore
			}
		}
		for _, mn := range m.meshNodes {
			if mn.Layer == "room" && mn.MotionScore > maxRoomMotion {
				maxRoomMotion = mn.MotionScore
			}
		}

		roomIsCalm := maxRoomMotion < thresh*0.65
		dominantSpawnGate := math.Max(thresh*1.35, 0.32)

		for _, otherLayer := range []string{"above", "below"} {
			var layerNodes []model.MeshNode
			for _, mn := range m.meshNodes {
				if mn.Layer != otherLayer {
					continue
				}
				explicitOverride := m.meshLayerOverrides[mn.BSSID] == otherLayer
				if _, isPinned := apAnchors[mn.BSSID]; isPinned && !explicitOverride {
					continue
				}
				if !explicitOverride {
					if st := m.findSignalForLinkLocked("mesh-sense|" + mn.BSSID); st != nil && len(st.lastCSI) > 0 {
						continue
					}
				}
				layerNodes = append(layerNodes, mn)
			}
			if len(layerNodes) == 0 {
				continue
			}
			topMN := layerNodes[0]
			for _, mn := range layerNodes[1:] {
				if mn.MotionScore > topMN.MotionScore || (mn.MotionScore == topMN.MotionScore && mn.ID < topMN.ID) {
					topMN = mn
				}
			}
			floorMaxMotion := topMN.MotionScore
			hasActiveOnLayer := false
			for _, tg := range m.targets {
				if normalizeTargetLayer(tg.layer) == otherLayer {
					hasActiveOnLayer = true
					break
				}
			}
			triggered := false
			if hasActiveOnLayer {
				triggered = floorMaxMotion >= thresh*0.85
			} else if roomIsCalm {
				triggered = floorMaxMotion >= thresh
			} else {
				triggered = floorMaxMotion >= dominantSpawnGate && floorMaxMotion >= maxRoomMotion*1.45
			}
			if !triggered {
				continue
			}

			var wx, wy, wSum float64
			for _, mn := range layerNodes {
				if mn.MotionScore >= floorMaxMotion*0.55 {
					wx += mn.X * mn.MotionScore
					wy += mn.Y * mn.MotionScore
					wSum += mn.MotionScore
				}
			}
			cx, cy := topMN.X, topMN.Y
			if wSum > 0 {
				cx = wx / wSum
				cy = wy / wSum
			}
			signedDelta := 0.0
			if st := m.findSignalForLinkLocked("mesh-sense|" + topMN.BSSID); st != nil {
				signedDelta = st.filteredRSSI - st.baselineRSSI
			}
			tShift := rfmath.Clamp(0.16+signedDelta*0.025, 0.04, 0.34)
			maxX := math.Max(0.5, m.floorplan.WidthM-0.5)
			maxY := math.Max(0.5, m.floorplan.HeightM-0.5)
			px := rfmath.Clamp(cx+(hx-cx)*tShift, 0.5, maxX)
			py := rfmath.Clamp(cy+(hy-cy)*tShift, 0.5, maxY)

			layerBSSIDs := make(map[string]bool, len(layerNodes))
			for _, mn := range layerNodes {
				layerBSSIDs[mn.BSSID] = true
			}
			var floorLinks []model.LinkState
			for _, lk := range links {
				if lk.Kind == "backhaul" {
					continue
				}
				if strings.HasPrefix(lk.Key, "mesh-sense|") && layerBSSIDs[strings.TrimPrefix(lk.Key, "mesh-sense|")] {
					floorLinks = append(floorLinks, lk)
				}
			}
			obs := m.extractDensePoseObservationLocked(px, py, links)
			if len(floorLinks) > 0 {
				obs = m.extractDensePoseObservationLocked(px, py, floorLinks)
			}
			peaks = append(peaks, peakCandidate{
				x:          px,
				y:          py,
				confidence: rfmath.Clamp(floorMaxMotion, 0.25, 0.98),
				method:     "rti",
				obs:        obs,
				z:          targetZForLayer(otherLayer),
				layer:      otherLayer,
			})
		}
	}

	cutoffMS := now.Add(-m.trailRetentionLocked()).UnixMilli()
	identityCutoff := now.Add(-targetIdentityRetention)
	nowMS := now.UnixMilli()
	keptFaded := m.fadedTrails[:0]
	for _, ft := range m.fadedTrails {
		valid := ft.trail[:0]
		for _, p := range ft.trail {
			if p.TS == 0 || p.TS >= cutoffMS {
				valid = append(valid, p)
			}
		}
		ft.trail = valid
		if len(ft.trail) >= 2 || (!ft.lastSeen.IsZero() && !ft.lastSeen.Before(identityCutoff)) {
			keptFaded = append(keptFaded, ft)
		}
	}
	m.fadedTrails = keptFaded

	// Joint same-floor spatial (velocity-predicted) + DensePose cosine optimal assignment.
	// People are strictly locked to their floor and never hop across +Z or -Z strata.
	oldTargets := append([]*targetState(nil), m.targets...)
	usedPeak := make([]bool, len(peaks))
	costMatrix := make([][]float64, len(oldTargets))
	simMatrix := make([][]float64, len(oldTargets))
	predDT := rfmath.Clamp(dt, 0.05, 0.65)

	for ti, tg := range oldTargets {
		costMatrix[ti] = make([]float64, len(peaks))
		simMatrix[ti] = make([]float64, len(peaks))
		tgLayer := normalizeTargetLayer(tg.layer)
		predX := tg.tracker.X + rfmath.Clamp(tg.tracker.VX*predDT, -1.2, 1.2)
		predY := tg.tracker.Y + rfmath.Clamp(tg.tracker.VY*predDT, -1.2, 1.2)
		for pi, pk := range peaks {
			costMatrix[ti][pi] = -1
			if tgLayer != pk.layer {
				continue
			}
			dCurr := rfmath.Dist(tg.tracker.X, tg.tracker.Y, pk.x, pk.y)
			dPred := rfmath.Dist(predX, predY, pk.x, pk.y)
			if dCurr >= 3.8 && dPred >= 3.8 {
				continue
			}
			dEff := 0.65*dPred + 0.35*dCurr
			cost := dEff / 3.8
			sim := 0.0
			if tg.densepose.obsCount >= 2 && pk.obs.valid {
				sim = cosineSim12(&tg.densepose.emaEmbedding, &pk.obs.embedding)
				bioW := 1.1
				if tg.densepose.hasCSI && pk.obs.hasCSI {
					bioW = 2.4
				}
				cost += bioW * (1.0 - sim)
			}
			simMatrix[ti][pi] = sim
			costMatrix[ti][pi] = cost
		}
	}
	assignments := solveOptimalAssignment(costMatrix)

	type peerPosEntry struct {
		x, y  float64
		layer string
	}
	peerPos := make([]peerPosEntry, len(oldTargets))
	for i, tg := range oldTargets {
		peerPos[i] = peerPosEntry{x: tg.tracker.X, y: tg.tracker.Y, layer: normalizeTargetLayer(tg.layer)}
	}

	alive := make([]*targetState, 0, len(oldTargets))
	var newlyFaded []fadedTrail
	for ti, tg := range oldTargets {
		valid := tg.trail[:0]
		for _, p := range tg.trail {
			if p.TS == 0 || p.TS >= cutoffMS {
				valid = append(valid, p)
			}
		}
		tg.trail = valid
		tgLayer := normalizeTargetLayer(tg.layer)

		pi := -1
		if ti < len(assignments) {
			pi = assignments[ti]
		}
		if pi >= 0 {
			pk := peaks[pi]
			usedPeak[pi] = true
			sim := simMatrix[ti][pi]
			nearPeer := false
			for oi, pos := range peerPos {
				if oi != ti && pos.layer == tgLayer && rfmath.Dist(pk.x, pk.y, pos.x, pos.y) < densePoseCrossingFreeze {
					nearPeer = true
					break
				}
			}
			tg.prevVX = tg.tracker.VX
			tg.prevVY = tg.tracker.VY
			tg.tracker.Update(pk.x, pk.y, dt)
			tg.confidence = 0.6*tg.confidence + 0.4*pk.confidence
			tg.method = pk.method
			tg.lastUpdate = now
			tg.missed = 0
			tg.densepose.update(tg.id, pk.obs, sim, nearPeer)
			pt := model.Point2D{
				X:  math.Round(tg.tracker.X*100) / 100,
				Y:  math.Round(tg.tracker.Y*100) / 100,
				TS: nowMS,
			}
			if len(tg.trail) == 0 ||
				rfmath.Dist(tg.trail[len(tg.trail)-1].X, tg.trail[len(tg.trail)-1].Y, pt.X, pt.Y) >= 0.18 ||
				nowMS-tg.trail[len(tg.trail)-1].TS >= 2000 {
				tg.trail = append(tg.trail, pt)
				tg.trail = thinTrail(tg.trail, maxTrailPoints)
			}
			alive = append(alive, tg)
		} else {
			tg.missed++
			tg.confidence *= 0.8
			if tg.missed < 7 && now.Sub(tg.lastUpdate) < 1400*time.Millisecond {
				alive = append(alive, tg)
			} else if len(tg.trail) >= 1 {
				// Archive stationary target: preserve its locked floor and elevation permanently.
				lockedZ := targetZForLayer(tgLayer)
				seenAt := tg.lastUpdate
				if seenAt.Before(now) {
					seenAt = now
				}
				newlyFaded = append(newlyFaded, fadedTrail{
					id:        tg.id,
					label:     tg.label,
					x:         math.Round(tg.tracker.X*100) / 100,
					y:         math.Round(tg.tracker.Y*100) / 100,
					z:         lockedZ,
					layer:     tgLayer,
					method:    tg.method,
					lastSeen:  seenAt,
					trail:     append([]model.Point2D(nil), tg.trail...),
					densepose: tg.densepose,
				})
			}
		}
	}
	m.targets = alive
	for _, ft := range newlyFaded {
		dedup := m.fadedTrails[:0]
		for _, existing := range m.fadedTrails {
			if existing.id != ft.id {
				dedup = append(dedup, existing)
			}
		}
		m.fadedTrails = append(dedup, ft)
		if len(m.fadedTrails) > maxFadedTrails {
			m.fadedTrails = m.fadedTrails[len(m.fadedTrails)-maxFadedTrails:]
		}
	}

	// Re-acquire stationary/archived people on the SAME floor via joint spatial + DensePose
	// biometric matching before minting any new person ID.
	roomWasCalm, aboveWasCalm, belowWasCalm := true, true, true
	for _, tg := range m.targets {
		switch normalizeTargetLayer(tg.layer) {
		case "above":
			aboveWasCalm = false
		case "below":
			belowWasCalm = false
		default:
			roomWasCalm = false
		}
	}
	m.reacquireRestingTargetsLocked(peaks, usedPeak, [3]bool{false, false, false}, now, nowMS, cutoffMS)
	if roomWasCalm || aboveWasCalm || belowWasCalm {
		m.reacquireRestingTargetsLocked(peaks, usedPeak, [3]bool{roomWasCalm, aboveWasCalm, belowWasCalm}, now, nowMS, cutoffMS)
	}

	// Spawn genuinely new people for any remaining unmatched peaks, locked permanently to pk.layer.
	for pi, pk := range peaks {
		if usedPeak[pi] || len(m.targets) >= 3 {
			continue
		}
		usedPeak[pi] = true
		m.nextTargetSeq++
		id := fmt.Sprintf("target-%d", m.nextTargetSeq)
		m.targets = append(m.targets, &targetState{
			id:         id,
			label:      fmt.Sprintf("Person %d", m.nextTargetSeq),
			tracker:    NewTracker2D(pk.x, pk.y),
			z:          pk.z,
			layer:      pk.layer,
			confidence: pk.confidence,
			method:     pk.method,
			trail:      []model.Point2D{{X: math.Round(pk.x*100) / 100, Y: math.Round(pk.y*100) / 100, TS: nowMS}},
			lastUpdate: now,
			densepose:  newDensePoseStateFromObs(id, pk.obs),
		})
	}
}

func (m *Mapper) reacquireRestingTargetsLocked(
	peaks []peakCandidate,
	usedPeak []bool,
	allowAnyDistLayers [3]bool,
	now time.Time,
	nowMS, cutoffMS int64,
) {
	capacity := 3 - len(m.targets)
	if capacity <= 0 || len(m.fadedTrails) == 0 {
		return
	}
	var unmatchedPeaks []int
	for pi := range peaks {
		if !usedPeak[pi] {
			unmatchedPeaks = append(unmatchedPeaks, pi)
		}
	}
	if len(unmatchedPeaks) == 0 {
		return
	}
	var eligibleFaded []int
	for fi, ft := range m.fadedTrails {
		active := false
		for _, tg := range m.targets {
			if tg.id == ft.id {
				active = true
				break
			}
		}
		if !active {
			eligibleFaded = append(eligibleFaded, fi)
		}
	}
	if len(eligibleFaded) == 0 {
		return
	}

	maxRoomD := math.Hypot(m.floorplan.WidthM, m.floorplan.HeightM)
	if maxRoomD < 6.0 {
		maxRoomD = 6.0
	}
	costs := make([][]float64, len(eligibleFaded))
	sims := make([][]float64, len(eligibleFaded))
	for ri, fi := range eligibleFaded {
		ft := &m.fadedTrails[fi]
		ftLayer := normalizeTargetLayer(ft.layer)
		costs[ri] = make([]float64, len(unmatchedPeaks))
		sims[ri] = make([]float64, len(unmatchedPeaks))
		for ci, pi := range unmatchedPeaks {
			costs[ri][ci] = -1
			pk := peaks[pi]
			// Never cross floors during re-acquisition: a person on another floor is a different person.
			if ftLayer != pk.layer {
				continue
			}
			d := rfmath.Dist(ft.x, ft.y, pk.x, pk.y)
			bioReady := ft.densepose.obsCount >= 2 && pk.obs.valid
			sim := 0.0
			if bioReady {
				sim = cosineSim12(&ft.densepose.emaEmbedding, &pk.obs.embedding)
			}
			sims[ri][ci] = sim

			bothCSI := bioReady && ft.densepose.hasCSI && pk.obs.hasCSI
			strongCSIMatch := bothCSI && sim >= densePoseCSIStrongSim
			spatialOK := d <= targetReacquireGateM && (!bioReady || sim >= densePoseSpatialMinSim)
			allowAnyDistance := allowAnyDistLayers[0]
			switch pk.layer {
			case "above":
				allowAnyDistance = allowAnyDistLayers[1]
			case "below":
				allowAnyDistance = allowAnyDistLayers[2]
			}

			if !allowAnyDistance && !strongCSIMatch && !spatialOK {
				continue
			}
			normD := rfmath.Clamp(d/maxRoomD, 0, 1.5)
			cost := normD
			if bothCSI {
				cost = 2.8*(1.0-sim) + 0.55*normD
			} else if bioReady {
				cost = 1.35*(1.0-sim) + 0.85*normD
			}
			costs[ri][ci] = cost
		}
	}

	assignment := solveOptimalAssignment(costs)
	type matchedPair struct {
		fi   int
		pi   int
		sim  float64
		cost float64
	}
	var pairs []matchedPair
	for ri, ci := range assignment {
		if ci >= 0 {
			pairs = append(pairs, matchedPair{
				fi:   eligibleFaded[ri],
				pi:   unmatchedPeaks[ci],
				sim:  sims[ri][ci],
				cost: costs[ri][ci],
			})
		}
	}
	sort.Slice(pairs, func(i, j int) bool { return pairs[i].cost < pairs[j].cost })
	if len(pairs) > capacity {
		pairs = pairs[:capacity]
	}
	// Remove from fadedTrails in descending index order.
	sort.Slice(pairs, func(i, j int) bool { return pairs[i].fi > pairs[j].fi })

	for _, mp := range pairs {
		usedPeak[mp.pi] = true
		pk := peaks[mp.pi]
		ft := m.fadedTrails[mp.fi]
		m.fadedTrails = append(m.fadedTrails[:mp.fi], m.fadedTrails[mp.fi+1:]...)
		lockedLayer := normalizeTargetLayer(ft.layer)
		lockedZ := targetZForLayer(lockedLayer)

		valid := make([]model.Point2D, 0, len(ft.trail)+1)
		for _, p := range ft.trail {
			if p.TS == 0 || p.TS >= cutoffMS {
				valid = append(valid, p)
			}
		}
		pt := model.Point2D{
			X:  math.Round(pk.x*100) / 100,
			Y:  math.Round(pk.y*100) / 100,
			TS: nowMS,
		}
		if len(valid) == 0 ||
			rfmath.Dist(valid[len(valid)-1].X, valid[len(valid)-1].Y, pt.X, pt.Y) >= 0.05 ||
			nowMS-valid[len(valid)-1].TS >= 500 {
			valid = append(valid, pt)
			valid = thinTrail(valid, maxTrailPoints)
		}
		if ft.densepose.reidMatches < math.MaxUint32 {
			ft.densepose.reidMatches++
		}
		matchScore := mp.sim
		if matchScore <= 0 {
			matchScore = rfmath.Clamp(pk.confidence, 0.55, 0.90)
		}
		ft.densepose.update(ft.id, pk.obs, matchScore, false)
		ft.densepose.reidConfidence = rfmath.Clamp(matchScore, 0, 1)

		pauseDur := now.Sub(ft.lastSeen)
		jumpM := rfmath.Dist(ft.x, ft.y, pk.x, pk.y)
		shouldLog := (pauseDur >= 2*time.Second || jumpM >= 2.5) &&
			(ft.densepose.lastReIDEventAt.IsZero() || now.Sub(ft.densepose.lastReIDEventAt) >= 12*time.Second)
		if shouldLog {
			ft.densepose.lastReIDEventAt = now
		}

		modeTag := "RSSI Gait"
		if ft.densepose.hasCSI {
			modeTag = "CSI DensePose"
		}
		sigID := ft.densepose.signatureID
		if sigID == "" {
			sigID = computeDensePoseSignatureID(ft.id, &ft.densepose.emaEmbedding, ft.densepose.hasCSI)
			ft.densepose.signatureID = sigID
		}
		pct := int(math.Round(ft.densepose.reidConfidence * 100))

		m.targets = append(m.targets, &targetState{
			id:         ft.id,
			label:      ft.label,
			tracker:    NewTracker2D(pk.x, pk.y),
			z:          lockedZ,
			layer:      lockedLayer,
			confidence: pk.confidence,
			method:     pk.method,
			trail:      valid,
			lastUpdate: now,
			densepose:  ft.densepose,
		})
		if shouldLog {
			m.pushEventLocked(
				"info",
				"DensePose Re-ID",
				fmt.Sprintf("Re-identified %s (%s, %d%% %s)", ft.label, sigID, pct, modeTag),
				matchScore,
			)
		}
	}
}

// localizeByKNNLocked uses Weighted k-Nearest Neighbors (k=3) in RSSI signal space.
func (m *Mapper) localizeByKNNLocked(now time.Time) (float64, float64, float64, bool) {
	if len(m.floorplan.Fingerprints) < 2 {
		return 0, 0, 0, false
	}
	live := make(map[string]float64)
	for _, st := range m.signals {
		if now.Sub(st.lastSeen) <= 15*time.Second {
			live[st.bssid] = st.filteredRSSI
		}
	}
	if len(live) == 0 {
		return 0, 0, 0, false
	}

	type neighbor struct {
		fp   model.Fingerprint
		dist float64
	}
	var cands []neighbor
	for _, fp := range m.floorplan.Fingerprints {
		var sqSum float64
		overlap := 0
		for bssid, rssi := range live {
			if ref, ok := fp.Signals[bssid]; ok {
				d := rssi - ref
				sqSum += d * d
				overlap++
			}
		}
		if overlap == 0 {
			continue
		}
		rms := math.Sqrt(sqSum / float64(overlap))
		cands = append(cands, neighbor{fp: fp, dist: rms})
	}
	if len(cands) == 0 {
		return 0, 0, 0, false
	}
	sort.Slice(cands, func(i, j int) bool { return cands[i].dist < cands[j].dist })
	k := 3
	if len(cands) < k {
		k = len(cands)
	}
	var wx, wy, wSum float64
	for i := 0; i < k; i++ {
		w := 1.0 / (cands[i].dist + 1.0)
		wx += cands[i].fp.X * w
		wy += cands[i].fp.Y * w
		wSum += w
	}
	conf := rfmath.Clamp(1.0-(cands[0].dist/20.0), 0.25, 0.92)
	return wx / wSum, wy / wSum, conf, true
}

// localizeByTrilaterationLocked computes an inverse-distance weighted centroid from >= 2 anchored APs.
func (m *Mapper) localizeByTrilaterationLocked(now time.Time) (float64, float64, float64, bool) {
	aps := m.indexAPAnchorsLocked()
	pathLoss := m.floorplan.Calibration.PathLossExponent
	defaultTx := m.floorplan.Calibration.DefaultTxPower1m

	var wx, wy, wSum float64
	matched := 0
	for _, st := range m.signals {
		if now.Sub(st.lastSeen) > 15*time.Second {
			continue
		}
		ap, ok := aps[st.bssid]
		if !ok {
			continue
		}
		tx := ap.TxPower1m
		if tx == 0 {
			tx = rfmath.BandTxPower1m(defaultTx, st.freqMHz, st.channel)
		}
		d := rfmath.EstimateDistanceM(st.filteredRSSI, tx, pathLoss)
		w := 1.0 / (d*d + 0.5)
		wx += ap.X * w
		wy += ap.Y * w
		wSum += w
		matched++
	}
	if matched < 2 || wSum == 0 {
		return 0, 0, 0, false
	}
	conf := rfmath.Clamp(float64(matched)*0.24, 0.3, 0.85)
	return wx / wSum, wy / wSum, conf, true
}

func (m *Mapper) updateRoomsAndEventsLocked(now time.Time) {
	cols := m.motionGrid.Cols
	rows := m.motionGrid.Rows
	cellW := m.floorplan.WidthM / float64(cols)
	cellH := m.floorplan.HeightM / float64(rows)

	activeIDs := make(map[string]bool)
	for _, r := range m.floorplan.Rooms {
		activeIDs[r.ID] = true
		rs, ok := m.roomStates[r.ID]
		if !ok {
			rs = &model.RoomStatus{RoomID: r.ID, RoomName: r.Name, State: "calm", MeanSignalDBm: -70.0}
			m.roomStates[r.ID] = rs
		}
		rs.RoomName = r.Name

		// Sample max motion energy and mean coverage dBm inside room bounds.
		maxMotion := 0.0
		var covSum float64
		covCount := 0
		for row := 0; row < rows; row++ {
			cy := (float64(row) + 0.5) * cellH
			if cy < r.Y || cy > r.Y+r.H {
				continue
			}
			for col := 0; col < cols; col++ {
				cx := (float64(col) + 0.5) * cellW
				if cx < r.X || cx > r.X+r.W {
					continue
				}
				idx := row*cols + col
				if m.motionGrid.Values[idx] > maxMotion {
					maxMotion = m.motionGrid.Values[idx]
				}
				covSum += m.coverageGrid.Values[idx]
				covCount++
			}
		}

		// Count same-floor tracked targets inside this room.
		tCount := 0
		for _, tg := range m.targets {
			if normalizeTargetLayer(tg.layer) == "room" && rfmath.PointInRoom(tg.tracker.X, tg.tracker.Y, r) {
				tCount++
				if tg.method == "rti" && tg.missed == 0 && tg.confidence > maxMotion {
					maxMotion = tg.confidence
				}
			}
		}

		prevState := rs.State
		rs.MotionLevel = math.Round(maxMotion*1000) / 1000
		rs.TargetCount = tCount
		if covCount > 0 {
			rs.MeanSignalDBm = math.Round((covSum/float64(covCount))*10) / 10
		}

		newState := m.classifyMotionLocked(maxMotion)
		if tCount > 0 && newState == "calm" {
			newState = "subtle"
		}
		rs.State = newState
		rs.Occupied = newState != "calm" || tCount > 0
		if newState != "calm" {
			tNow := now
			rs.LastMotionAt = &tNow
		}

		// Emit room transition events without spamming.
		if prevState == "calm" && newState == "active" {
			m.pushEventLocked("active", r.Name, fmt.Sprintf("Active movement detected in %s", r.Name), maxMotion)
		} else if prevState == "active" && newState == "calm" {
			m.pushEventLocked("info", r.Name, fmt.Sprintf("%s returned to calm state", r.Name), maxMotion)
		}
	}

	for id := range m.roomStates {
		if !activeIDs[id] {
			delete(m.roomStates, id)
		}
	}
}

func (m *Mapper) classifyMotionLocked(level float64) string {
	thresh := m.floorplan.Calibration.MotionThreshold
	if thresh <= 0 {
		thresh = 0.26
	} else if thresh < 0.03 {
		thresh = 0.03
	}
	if level >= thresh {
		return "active"
	}
	if level >= thresh*0.52 {
		return "subtle"
	}
	return "calm"
}

func (m *Mapper) computeGlobalMetricsLocked(now time.Time, links []model.LinkState) (motionIndex, meanRSSI, maxCSI float64) {
	var rssiSum float64
	var activeCount int
	var sigScores []float64
	for _, st := range m.signals {
		if now.Sub(st.lastSeen) > 15*time.Second {
			continue
		}
		rssiSum += st.filteredRSSI
		activeCount++
		sigScores = append(sigScores, st.motionScore)
		if st.csiEnergy > maxCSI {
			maxCSI = st.csiEnergy
		}
	}
	if activeCount == 0 {
		return 0, -90, 0
	}
	meanRSSI = rssiSum / float64(activeCount)

	// Prefer active sensing links (mapped Router / Mesh / pinned APs) when available
	// so distant unmapped neighbor APs cannot trigger false ACTIVE state with 0 targets.
	var linkScores []float64
	for _, lk := range links {
		if lk.Kind != "backhaul" {
			linkScores = append(linkScores, lk.MotionScore)
		}
	}
	topScores := sigScores
	if len(linkScores) > 0 {
		topScores = linkScores
	}
	sort.Slice(topScores, func(i, j int) bool { return topScores[i] > topScores[j] })
	// Average up to top 3 disturbed links so one moving link is not diluted by idle neighbor APs.
	thresh := m.floorplan.Calibration.MotionThreshold
	if thresh < 0.03 {
		thresh = 0.03
	}
	activeGate := rfmath.Clamp(thresh*0.35, 0.015, 0.08)
	topGate := math.Max(activeGate, topScores[0]*0.45)
	var activeSum float64
	activeN := 0
	for _, s := range topScores {
		if s >= topGate && activeN < 3 {
			activeSum += s
			activeN++
		}
	}
	if activeN == 0 {
		motionIndex = topScores[0]
	} else {
		motionIndex = activeSum / float64(activeN)
	}
	return rfmath.Clamp(motionIndex, 0, 1), meanRSSI, maxCSI
}

func (m *Mapper) pushEventLocked(severity, roomName, msg string, energy float64) {
	now := time.Now()
	// Deduplicate identical messages within 3 seconds.
	if len(m.events) > 0 {
		last := m.events[0]
		if last.Message == msg && now.Sub(last.Timestamp) < 3*time.Second {
			return
		}
	}
	m.eventSeq++
	ev := model.MotionEvent{
		ID:        fmt.Sprintf("ev-%d", m.eventSeq),
		Timestamp: now,
		Severity:  severity,
		RoomName:  roomName,
		Message:   msg,
		Energy:    math.Round(energy*100) / 100,
	}
	m.events = append([]model.MotionEvent{ev}, m.events...)
	if len(m.events) > 40 {
		m.events = m.events[:40]
	}
}

func normalizeMapperWiFiGen(raw string) string {
	switch sanitizeMapperText(raw, 24) {
	case "Wi-Fi 1", "Wi-Fi 2", "Wi-Fi 3", "Wi-Fi 4", "Wi-Fi 5", "Wi-Fi 6", "Wi-Fi 6E", "Wi-Fi 7", "Wi-Fi 8":
		return sanitizeMapperText(raw, 24)
	default:
		return ""
	}
}

func goMacOUI(bssid string) string {
	if len(bssid) != 17 {
		return ""
	}
	for i := 0; i < 17; i++ {
		c := bssid[i]
		if i%3 == 2 {
			if c != ':' {
				return ""
			}
		} else {
			isHex := (c >= '0' && c <= '9') || (c >= 'a' && c <= 'f') || (c >= 'A' && c <= 'F')
			if !isHex {
				return ""
			}
		}
	}
	return strings.ToLower(bssid[:8])
}

func goStableHash(s string) uint64 {
	var h uint64 = 14695981039346656037
	for i := 0; i < len(s); i++ {
		h ^= uint64(s[i])
		h *= 1099511628211
	}
	return h
}

func computeStdDev(vals []float64) float64 {
	n := len(vals)
	if n < 2 {
		return 0
	}
	var sum float64
	for _, v := range vals {
		sum += v
	}
	mean := sum / float64(n)
	var sq float64
	for _, v := range vals {
		d := v - mean
		sq += d * d
	}
	return math.Sqrt(sq / float64(n))
}

func cloneGrid(g model.HeatmapGrid) model.HeatmapGrid {
	cp := g
	cp.Values = append([]float64(nil), g.Values...)
	return cp
}

type edgeCell struct {
	strength float64
	kindCode uint8 // 0 = boundary, 1 = partition, 2 = attenuation
	samples  int
	sideDir  int8 // +1 = walked on up/left side, -1 = walked on down/right side, 0 = gap/merged
}

type rawWallSeg struct {
	horiz      bool
	coord      float64
	start      float64
	end        float64
	confidence float64
	kindCode   uint8
	samples    int
	sideDir    int8
}

func wallKindStr(code uint8) string {
	switch code {
	case 2:
		return "attenuation"
	case 1:
		return "partition"
	default:
		return "boundary"
	}
}

func stampGridCell(grid *model.HeatmapGrid, width, height, x, y, amount float64) {
	if grid.Cols == 0 || grid.Rows == 0 || width <= 0 || height <= 0 {
		return
	}
	c := int(math.Floor((x / width) * float64(grid.Cols)))
	r := int(math.Floor((y / height) * float64(grid.Rows)))
	if c >= 0 && c < grid.Cols && r >= 0 && r < grid.Rows {
		idx := r*grid.Cols + c
		grid.Values[idx] = rfmath.Clamp(grid.Values[idx]+amount, 0, 1)
	}
}

func (m *Mapper) clearWallInferenceLocked() {
	for i := range m.walkGrid.Values {
		m.walkGrid.Values[i] = 0
	}
	for i := range m.stopGrid.Values {
		m.stopGrid.Values[i] = 0
	}
	for i := range m.rfAttenGrid.Values {
		m.rfAttenGrid.Values[i] = 0
	}
	m.inferredWalls = nil
	m.llmWalls = nil
	m.llmWallsSource = ""
	m.llmLastRefinedAt = time.Time{}
	m.llmLastStatus = ""
	m.walkSamples = 0
	m.wallExtractTicks = 0
	m.nextWallSeq = 0
}

func (m *Mapper) wallInferenceStatusLocked() model.WallInferenceStatus {
	cfg := m.floorplan.Calibration.WallInference
	llmActive := cfg.Mode != "edge" && len(m.llmWalls) > 0 && m.llmWallsSource == cfg.Mode
	activeSource := "edge"
	if llmActive {
		activeSource = cfg.Mode
	}
	statusMsg := "Edge detection active (no LLM)"
	if cfg.Mode != "edge" {
		if m.llmLastStatus != "" {
			statusMsg = m.llmLastStatus
		} else if cfg.Mode == "browser_llm" {
			statusMsg = "Browser 3B LLM ready (showing edge walls until refined)"
		} else {
			statusMsg = "Local LLM server ready (showing edge walls until refined)"
		}
	}
	lastRefined := ""
	if !m.llmLastRefinedAt.IsZero() {
		lastRefined = m.llmLastRefinedAt.UTC().Format(time.RFC3339)
	}
	return model.WallInferenceStatus{
		Mode:          cfg.Mode,
		ActiveSource:  activeSource,
		BrowserModel:  cfg.BrowserModel,
		LocalEndpoint: cfg.LocalEndpoint,
		LocalModel:    cfg.LocalModel,
		AutoRefineSec: cfg.AutoRefineSec,
		LLMWallCount:  len(m.llmWalls),
		EdgeWallCount: len(m.inferredWalls),
		LastRefinedAt: lastRefined,
		StatusMessage: statusMsg,
	}
}

func (m *Mapper) findSignalForLinkLocked(linkKey string) *signalTracker {
	if st, ok := m.signals[linkKey]; ok {
		return st
	}
	bssidHint := ""
	if strings.HasPrefix(linkKey, "mesh-sense|") {
		bssidHint = strings.TrimPrefix(linkKey, "mesh-sense|")
	} else if idx := strings.IndexByte(linkKey, '|'); idx >= 0 {
		bssidHint = linkKey[idx+1:]
	}
	if bssidHint == "" {
		return nil
	}
	var best *signalTracker
	for _, st := range m.signals {
		if st.bssid != bssidHint {
			continue
		}
		if best == nil ||
			st.lastSeen.After(best.lastSeen) ||
			(st.lastSeen.Equal(best.lastSeen) && st.key < best.key) {
			best = st
		}
	}
	return best
}

func (m *Mapper) updateWallInferenceLocked(dt float64, links []model.LinkState, globalMotion float64) {
	if m.calibrating {
		return
	}
	cols := m.walkGrid.Cols
	rows := m.walkGrid.Rows
	if cols == 0 || rows == 0 || len(m.walkGrid.Values) != cols*rows {
		return
	}
	width := m.floorplan.WidthM
	height := m.floorplan.HeightM
	cellW := width / float64(cols)
	cellH := height / float64(rows)
	thresh := m.floorplan.Calibration.MotionThreshold
	if thresh < 0.03 {
		thresh = 0.03
	}

	// 1. Gentle long-term decay (~7 minute constant) so recent walking shapes the room.
	walkDecay := math.Exp(-dt / 420.0)
	for i := range m.walkGrid.Values {
		w := m.walkGrid.Values[i] * walkDecay
		if w < 0.01 {
			w = 0
		}
		m.walkGrid.Values[i] = w
		s := m.stopGrid.Values[i] * walkDecay
		if s < 0.01 {
			s = 0
		}
		m.stopGrid.Values[i] = s
	}

	// 2. Accumulate active local RTI motion peaks (not broad link streaks) into walkGrid.
	frameMotionHits := 0
	if len(m.motionGrid.Values) == cols*rows {
		gridPeak := 0.0
		for _, v := range m.motionGrid.Values {
			if v > gridPeak {
				gridPeak = v
			}
		}
		peakFloor := math.Max(thresh, gridPeak*0.78)
		if gridPeak >= thresh {
			for r := 0; r < rows; r++ {
				for c := 0; c < cols; c++ {
					idx := r*cols + c
					mv := m.motionGrid.Values[idx]
					if mv < peakFloor {
						continue
					}
					isLocalPeak := true
					for dr := -1; dr <= 1 && isLocalPeak; dr++ {
						for dc := -1; dc <= 1; dc++ {
							if dr == 0 && dc == 0 {
								continue
							}
							nr, nc := r+dr, c+dc
							if nr >= 0 && nr < rows && nc >= 0 && nc < cols {
								if m.motionGrid.Values[nr*cols+nc] > mv+0.04 {
									isLocalPeak = false
									break
								}
							}
						}
					}
					if isLocalPeak {
						m.walkGrid.Values[idx] = rfmath.Clamp(m.walkGrid.Values[idx]+mv*0.22, 0, 1)
						frameMotionHits = 1
					}
				}
			}
		}
	}

	// 3. Accumulate tracked target presence, trail traversal, and turn/boundary stops.
	movingTargets := 0
	for _, tg := range m.targets {
		if normalizeTargetLayer(tg.layer) != "room" {
			continue
		}
		tx, ty := tg.tracker.X, tg.tracker.Y
		vx, vy := tg.tracker.VX, tg.tracker.VY
		curSpd := math.Hypot(vx, vy)
		prevSpd := math.Hypot(tg.prevVX, tg.prevVY)

		if tg.missed == 1 && curSpd >= 0.25 {
			dx := vx / curSpd
			dy := vy / curSpd
			ax := tx + dx*math.Max(cellW, 0.4)*0.85
			ay := ty + dy*math.Max(cellH, 0.4)*0.85
			stampGridCell(&m.stopGrid, width, height, ax, ay, 0.42)
			stampGridCell(&m.stopGrid, width, height, tx, ty, 0.22)
			continue
		}
		if tg.missed != 0 {
			continue
		}

		isMoving := tg.method == "rti" || globalMotion >= thresh*0.52 || curSpd >= 0.15
		if !isMoving {
			continue
		}
		movingTargets++
		confW := rfmath.Clamp(tg.confidence, 0.35, 1.0)

		tc := int(math.Floor(tx / cellW))
		tr := int(math.Floor(ty / cellH))
		for dr := -1; dr <= 1; dr++ {
			for dc := -1; dc <= 1; dc++ {
				nr := tr + dr
				nc := tc + dc
				if nr >= 0 && nr < rows && nc >= 0 && nc < cols {
					cx := (float64(nc) + 0.5) * cellW
					cy := (float64(nr) + 0.5) * cellH
					d := rfmath.Dist(cx, cy, tx, ty)
					if d <= 0.65 {
						gain := (1.0 - d/0.72) * 0.28 * confW
						idx := nr*cols + nc
						m.walkGrid.Values[idx] = rfmath.Clamp(m.walkGrid.Values[idx]+gain, 0, 1)
					}
				}
			}
		}

		if len(tg.trail) >= 2 {
			p1 := tg.trail[len(tg.trail)-2]
			p2 := tg.trail[len(tg.trail)-1]
			segD := rfmath.Dist(p1.X, p1.Y, p2.X, p2.Y)
			if segD >= 0.15 && segD <= 2.5 {
				steps := int(math.Max(2, math.Ceil(segD/0.25)))
				for s := 0; s <= steps; s++ {
					t := float64(s) / float64(steps)
					px := p1.X + (p2.X-p1.X)*t
					py := p1.Y + (p2.Y-p1.Y)*t
					stampGridCell(&m.walkGrid, width, height, px, py, 0.16*confW)
				}
			}
		}

		if prevSpd >= 0.25 {
			reversed := curSpd >= 0.18 && (tg.prevVX*vx+tg.prevVY*vy)/(prevSpd*curSpd) < 0.25
			stalled := curSpd < prevSpd*0.48
			if reversed || stalled {
				dx := tg.prevVX / prevSpd
				dy := tg.prevVY / prevSpd
				ax := tx + dx*math.Max(cellW, 0.4)*0.85
				ay := ty + dy*math.Max(cellH, 0.4)*0.85
				stampGridCell(&m.stopGrid, width, height, ax, ay, 0.42)
				stampGridCell(&m.stopGrid, width, height, tx, ty, 0.22)
			}
		}
	}

	if movingTargets > 0 {
		m.walkSamples += movingTargets
	} else if frameMotionHits > 0 {
		m.walkSamples++
	}

	// 4. Static excess RF link attenuation (calibrated/pinned anchors only, avoiding circular
	//    artifacts from clamped synthetic golden-angle auto-mesh placements).
	defaultTx := m.floorplan.Calibration.DefaultTxPower1m
	apAnchors := m.indexAPAnchorsLocked()
	frameAtten := make([]float64, cols*rows)
	for _, lk := range links {
		if lk.Kind == "backhaul" || math.Abs(lk.Z1-lk.Z2) >= 1.8 {
			continue
		}
		d := rfmath.Dist(lk.X1, lk.Y1, lk.X2, lk.Y2)
		if d < 1.2 {
			continue
		}
		st := m.findSignalForLinkLocked(lk.Key)
		if st == nil {
			continue
		}
		pinnedAP, hasPinned := apAnchors[st.bssid]
		_, _, hasFP := m.estimateAPFromFingerprintsLocked(st.bssid)
		if !hasPinned && !hasFP {
			continue
		}
		tx := rfmath.BandTxPower1m(defaultTx, st.freqMHz, st.channel)
		if hasPinned && pinnedAP.TxPower1m != 0 {
			tx = pinnedAP.TxPower1m
		}
		freeSpace := rfmath.PredictRSSI(tx, 2.0, d, 0)
		excess := freeSpace - st.baselineRSSI
		if excess <= 6.0 {
			continue
		}
		intensity := rfmath.Clamp((excess-6.0)/14.0, 0, 1)
		stepM := math.Max(math.Min(cellW, cellH), 0.2) * 0.6
		steps := int(math.Max(6, math.Ceil(d/stepM)))
		for s := 1; s < steps; s++ {
			t := 0.15 + 0.70*(float64(s)/float64(steps))
			px := lk.X1 + (lk.X2-lk.X1)*t
			py := lk.Y1 + (lk.Y2-lk.Y1)*t
			c := int(math.Floor(px / cellW))
			r := int(math.Floor(py / cellH))
			if c >= 0 && c < cols && r >= 0 && r < rows {
				idx := r*cols + c
				if intensity > frameAtten[idx] {
					frameAtten[idx] = intensity
				}
			}
		}
	}
	for i := range m.rfAttenGrid.Values {
		blended := 0.78*m.rfAttenGrid.Values[i] + 0.22*frameAtten[i]
		if blended < 0.015 {
			blended = 0
		}
		m.rfAttenGrid.Values[i] = blended
	}

	// 5. Require sufficient movement coverage before inferring walls (zero phantom walls when calm).
	walkedCells := 0
	for _, v := range m.walkGrid.Values {
		if v >= 0.20 {
			walkedCells++
		}
	}
	if walkedCells < 6 || m.walkSamples < 10 {
		if len(m.inferredWalls) > 0 {
			m.inferredWalls = nil
		}
		return
	}

	// 6. Periodically extract and temporally smooth clean axis-aligned wall segments.
	m.wallExtractTicks++
	if len(m.inferredWalls) > 0 && m.wallExtractTicks < 3 {
		return
	}
	m.wallExtractTicks = 0

	m.extractInferredWallsLocked()
}

func (m *Mapper) extractInferredWallsLocked() {
	cols := m.walkGrid.Cols
	rows := m.walkGrid.Rows
	if cols == 0 || rows == 0 {
		return
	}
	width := m.floorplan.WidthM
	height := m.floorplan.HeightM
	cellW := width / float64(cols)
	cellH := height / float64(rows)

	walkVal := append([]float64(nil), m.walkGrid.Values...)
	walked := make([]bool, len(walkVal))
	for i, v := range walkVal {
		walked[i] = v >= 0.20
	}

	// Close isolated 1-cell interior holes (surrounded on >= 3 sides by walked cells)
	// unless RF attenuation or turn/stop evidence indicates an obstacle.
	origWalked := append([]bool(nil), walked...)
	for r := 1; r < rows-1; r++ {
		for c := 1; c < cols-1; c++ {
			idx := r*cols + c
			if origWalked[idx] {
				continue
			}
			if m.rfAttenGrid.Values[idx] >= 0.25 || m.stopGrid.Values[idx] >= 0.25 {
				continue
			}
			nCnt := 0
			nSum := 0.0
			neighbors := [4][2]int{{r - 1, c}, {r + 1, c}, {r, c - 1}, {r, c + 1}}
			for _, nb := range neighbors {
				nidx := nb[0]*cols + nb[1]
				if origWalked[nidx] {
					nCnt++
					nSum += m.walkGrid.Values[nidx]
				}
			}
			if nCnt >= 3 {
				walked[idx] = true
				walkVal[idx] = (nSum / float64(nCnt)) * 0.75
			}
		}
	}

	var rawSegs []rawWallSeg

	// Scan horizontal grid lines (constant y = rowLine * cellH).
	for rowLine := 0; rowLine <= rows; rowLine++ {
		edges := make([]*edgeCell, cols)
		doorways := make([]bool, cols)
		for c := 0; c < cols; c++ {
			bUp := rowLine > 0 && walked[(rowLine-1)*cols+c]
			bDn := rowLine < rows && walked[rowLine*cols+c]
			doorways[c] = bUp && bDn
			edges[c] = evalHorizontalEdge(
				rowLine, c, cols, rows,
				walkVal, walked, m.stopGrid.Values, m.rfAttenGrid.Values,
			)
		}
		extractLineSegments(true, float64(rowLine)*cellH, cellW, edges, doorways, m.walkSamples, &rawSegs)
	}

	// Scan vertical grid lines (constant x = colLine * cellW).
	for colLine := 0; colLine <= cols; colLine++ {
		edges := make([]*edgeCell, rows)
		doorways := make([]bool, rows)
		for r := 0; r < rows; r++ {
			bLeft := colLine > 0 && walked[r*cols+(colLine-1)]
			bRight := colLine < cols && walked[r*cols+colLine]
			doorways[r] = bLeft && bRight
			edges[r] = evalVerticalEdge(
				colLine, r, cols, rows,
				walkVal, walked, m.stopGrid.Values, m.rfAttenGrid.Values,
			)
		}
		extractLineSegments(false, float64(colLine)*cellW, cellH, edges, doorways, m.walkSamples, &rawSegs)
	}

	merged := dedupRawWalls(rawSegs, cellW, cellH)

	prevWalls := m.inferredWalls
	usedPrev := make([]bool, len(prevWalls))
	nextWalls := make([]model.InferredWall, 0, len(merged))

	for _, cand := range merged {
		bestIdx := -1
		bestErr := math.Inf(1)
		for pi, pw := range prevWalls {
			if usedPrev[pi] {
				continue
			}
			pwHoriz := math.Abs(pw.Y1-pw.Y2) <= math.Abs(pw.X1-pw.X2)
			if pwHoriz != cand.horiz {
				continue
			}
			var pCoord, pStart, pEnd float64
			if pwHoriz {
				pCoord = pw.Y1
				pStart = math.Min(pw.X1, pw.X2)
				pEnd = math.Max(pw.X1, pw.X2)
			} else {
				pCoord = pw.X1
				pStart = math.Min(pw.Y1, pw.Y2)
				pEnd = math.Max(pw.Y1, pw.Y2)
			}
			perpErr := math.Abs(pCoord - cand.coord)
			if perpErr > 0.85 {
				continue
			}
			spanOverlap := math.Min(pEnd, cand.end) - math.Max(pStart, cand.start)
			if spanOverlap < -0.5 {
				continue
			}
			err := perpErr + 0.25*(math.Abs(pStart-cand.start)+math.Abs(pEnd-cand.end))
			if err < bestErr {
				bestErr = err
				bestIdx = pi
			}
		}

		kindStr := wallKindStr(cand.kindCode)
		maxPerp, maxAlong := width, height
		if cand.horiz {
			maxPerp, maxAlong = height, width
		}

		var wall model.InferredWall
		if bestIdx >= 0 {
			usedPrev[bestIdx] = true
			pw := prevWalls[bestIdx]
			var pCoord, pStart, pEnd float64
			if cand.horiz {
				pCoord = pw.Y1
				pStart = math.Min(pw.X1, pw.X2)
				pEnd = math.Max(pw.X1, pw.X2)
			} else {
				pCoord = pw.X1
				pStart = math.Min(pw.Y1, pw.Y2)
				pEnd = math.Max(pw.Y1, pw.Y2)
			}
			coord := math.Round(rfmath.Clamp(0.55*pCoord+0.45*cand.coord, 0, maxPerp)*100) / 100
			start := math.Round(rfmath.Clamp(0.45*pStart+0.55*cand.start, 0, maxAlong)*100) / 100
			end := math.Round(rfmath.Clamp(0.45*pEnd+0.55*cand.end, 0, maxAlong)*100) / 100
			conf := math.Round(rfmath.Clamp(0.60*pw.Confidence+0.40*cand.confidence, 0.25, 1.0)*100) / 100
			samples := cand.samples
			if samples < pw.Samples {
				samples = (pw.Samples + cand.samples) / 2
			}
			if samples < 1 {
				samples = 1
			}
			x1, y1, x2, y2 := coord, start, coord, end
			if cand.horiz {
				x1, y1, x2, y2 = start, coord, end, coord
			}
			wall = model.InferredWall{
				ID:         pw.ID,
				X1:         x1,
				Y1:         y1,
				X2:         x2,
				Y2:         y2,
				Confidence: conf,
				Kind:       kindStr,
				Samples:    samples,
				Source:     "edge",
			}
		} else {
			m.nextWallSeq++
			prefix := "iw-v"
			if cand.horiz {
				prefix = "iw-h"
			}
			coord := math.Round(rfmath.Clamp(cand.coord, 0, maxPerp)*100) / 100
			start := math.Round(rfmath.Clamp(cand.start, 0, maxAlong)*100) / 100
			end := math.Round(rfmath.Clamp(cand.end, 0, maxAlong)*100) / 100
			conf := math.Round(rfmath.Clamp(0.25*0.45+cand.confidence*0.55, 0.25, 1.0)*100) / 100
			samples := cand.samples
			if samples < 1 {
				samples = 1
			}
			x1, y1, x2, y2 := coord, start, coord, end
			if cand.horiz {
				x1, y1, x2, y2 = start, coord, end, coord
			}
			wall = model.InferredWall{
				ID:         fmt.Sprintf("%s-%d", prefix, m.nextWallSeq),
				X1:         x1,
				Y1:         y1,
				X2:         x2,
				Y2:         y2,
				Confidence: conf,
				Kind:       kindStr,
				Samples:    samples,
				Source:     "edge",
			}
		}

		if rfmath.Dist(wall.X1, wall.Y1, wall.X2, wall.Y2) >= 0.60 {
			nextWalls = append(nextWalls, wall)
		}
	}

	// Retain unmatched previous walls briefly with smooth decay unless walked through or superseded.
	for pi, pw := range prevWalls {
		if usedPrev[pi] {
			continue
		}
		if wallWalkedThrough(pw, cols, rows, cellW, cellH, walked) {
			continue
		}
		if wallOverlapsAny(pw, nextWalls, 0.85) {
			continue
		}
		decayed := math.Round((pw.Confidence-0.06)*100) / 100
		if decayed >= 0.25 && rfmath.Dist(pw.X1, pw.Y1, pw.X2, pw.Y2) >= 0.60 {
			pw.Confidence = decayed
			nextWalls = append(nextWalls, pw)
		}
	}

	sort.Slice(nextWalls, func(i, j int) bool {
		if nextWalls[i].Confidence != nextWalls[j].Confidence {
			return nextWalls[i].Confidence > nextWalls[j].Confidence
		}
		li := rfmath.Dist(nextWalls[i].X1, nextWalls[i].Y1, nextWalls[i].X2, nextWalls[i].Y2)
		lj := rfmath.Dist(nextWalls[j].X1, nextWalls[j].Y1, nextWalls[j].X2, nextWalls[j].Y2)
		if li != lj {
			return li > lj
		}
		return nextWalls[i].ID < nextWalls[j].ID
	})
	if len(nextWalls) > 12 {
		nextWalls = nextWalls[:12]
	}
	m.inferredWalls = nextWalls
}

func evalHorizontalEdge(
	rowLine, c, cols, rows int,
	walkVal []float64,
	walked []bool,
	stopVals, attenVals []float64,
) *edgeCell {
	bUp := rowLine > 0 && walked[(rowLine-1)*cols+c]
	bDn := rowLine < rows && walked[rowLine*cols+c]
	wUp, wDn := 0.0, 0.0
	if rowLine > 0 {
		wUp = walkVal[(rowLine-1)*cols+c]
	}
	if rowLine < rows {
		wDn = walkVal[rowLine*cols+c]
	}

	if bUp != bDn {
		var sideDir int8 = -1
		wIn, wOut := wDn, wUp
		walkedR, unwalkedR, stepDir := rowLine, rowLine-1, -1
		if bUp {
			sideDir = 1
			wIn, wOut = wUp, wDn
			walkedR, unwalkedR, stepDir = rowLine-1, rowLine, 1
		}
		contrast := wIn - wOut
		if contrast < 0.15 {
			return nil
		}
		stopUnwalked := 0.0
		attenUnwalked := 0.0
		if unwalkedR >= 0 && unwalkedR < rows {
			stopUnwalked = stopVals[unwalkedR*cols+c]
			attenUnwalked = attenVals[unwalkedR*cols+c]
		}
		stopScore := math.Max(stopUnwalked, stopVals[walkedR*cols+c]*0.7)
		attenScore := math.Max(attenUnwalked, attenVals[walkedR*cols+c]*0.6)

		isPartition := false
		for off := 2; off <= 4; off++ {
			probeR := walkedR + stepDir*off
			if probeR >= 0 && probeR < rows && walked[probeR*cols+c] {
				isPartition = true
				break
			}
		}

		var kindCode uint8
		if attenScore >= 0.30 {
			kindCode = 2
		} else if isPartition {
			kindCode = 1
		}
		strength := rfmath.Clamp(contrast*0.72+stopScore*0.38+attenScore*0.42, 0, 1)
		samples := 1 + int(math.Round(wIn*4.0))
		if stopScore >= 0.15 {
			samples += 2
		}
		if attenScore >= 0.25 {
			samples += 2
		}
		return &edgeCell{strength: strength, kindCode: kindCode, samples: samples, sideDir: sideDir}
	}

	if !bUp && !bDn && rowLine > 0 && rowLine < rows {
		attenScore := math.Max(attenVals[(rowLine-1)*cols+c], attenVals[rowLine*cols+c])
		if attenScore >= 0.30 {
			walkedUp := false
			for off := 2; off <= 4; off++ {
				pr := rowLine - off
				if pr >= 0 && pr < rows && walked[pr*cols+c] {
					walkedUp = true
					break
				}
			}
			walkedDn := false
			for off := 1; off <= 3; off++ {
				pr := rowLine + off
				if pr >= 0 && pr < rows && walked[pr*cols+c] {
					walkedDn = true
					break
				}
			}
			if walkedUp && walkedDn {
				strength := rfmath.Clamp(0.32+attenScore*0.65, 0, 1)
				samples := 2 + int(math.Round(attenScore*5.0))
				return &edgeCell{strength: strength, kindCode: 2, samples: samples, sideDir: 0}
			}
		}
	}
	return nil
}

func evalVerticalEdge(
	colLine, r, cols, rows int,
	walkVal []float64,
	walked []bool,
	stopVals, attenVals []float64,
) *edgeCell {
	bLeft := colLine > 0 && walked[r*cols+(colLine-1)]
	bRight := colLine < cols && walked[r*cols+colLine]
	wLeft, wRight := 0.0, 0.0
	if colLine > 0 {
		wLeft = walkVal[r*cols+(colLine-1)]
	}
	if colLine < cols {
		wRight = walkVal[r*cols+colLine]
	}

	if bLeft != bRight {
		var sideDir int8 = -1
		wIn, wOut := wRight, wLeft
		walkedC, unwalkedC, stepDir := colLine, colLine-1, -1
		if bLeft {
			sideDir = 1
			wIn, wOut = wLeft, wRight
			walkedC, unwalkedC, stepDir = colLine-1, colLine, 1
		}
		contrast := wIn - wOut
		if contrast < 0.15 {
			return nil
		}
		stopUnwalked := 0.0
		attenUnwalked := 0.0
		if unwalkedC >= 0 && unwalkedC < cols {
			stopUnwalked = stopVals[r*cols+unwalkedC]
			attenUnwalked = attenVals[r*cols+unwalkedC]
		}
		stopScore := math.Max(stopUnwalked, stopVals[r*cols+walkedC]*0.7)
		attenScore := math.Max(attenUnwalked, attenVals[r*cols+walkedC]*0.6)

		isPartition := false
		for off := 2; off <= 4; off++ {
			probeC := walkedC + stepDir*off
			if probeC >= 0 && probeC < cols && walked[r*cols+probeC] {
				isPartition = true
				break
			}
		}

		var kindCode uint8
		if attenScore >= 0.30 {
			kindCode = 2
		} else if isPartition {
			kindCode = 1
		}
		strength := rfmath.Clamp(contrast*0.72+stopScore*0.38+attenScore*0.42, 0, 1)
		samples := 1 + int(math.Round(wIn*4.0))
		if stopScore >= 0.15 {
			samples += 2
		}
		if attenScore >= 0.25 {
			samples += 2
		}
		return &edgeCell{strength: strength, kindCode: kindCode, samples: samples, sideDir: sideDir}
	}

	if !bLeft && !bRight && colLine > 0 && colLine < cols && r < rows {
		attenScore := math.Max(attenVals[r*cols+(colLine-1)], attenVals[r*cols+colLine])
		if attenScore >= 0.30 {
			walkedLeft := false
			for off := 2; off <= 4; off++ {
				pc := colLine - off
				if pc >= 0 && pc < cols && walked[r*cols+pc] {
					walkedLeft = true
					break
				}
			}
			walkedRight := false
			for off := 1; off <= 3; off++ {
				pc := colLine + off
				if pc >= 0 && pc < cols && walked[r*cols+pc] {
					walkedRight = true
					break
				}
			}
			if walkedLeft && walkedRight {
				strength := rfmath.Clamp(0.32+attenScore*0.65, 0, 1)
				samples := 2 + int(math.Round(attenScore*5.0))
				return &edgeCell{strength: strength, kindCode: 2, samples: samples, sideDir: 0}
			}
		}
	}
	return nil
}

func extractLineSegments(
	horiz bool,
	coord, stepM float64,
	edges []*edgeCell,
	doorways []bool,
	walkSamples int,
	out *[]rawWallSeg,
) {
	n := len(edges)
	if n < 2 {
		return
	}

	// Bridge single-cell unwalked notches along collinear runs without crossing walked doorways.
	bridged := append([]*edgeCell(nil), edges...)
	for i := 1; i < n-1; i++ {
		if bridged[i] == nil && !doorways[i] && edges[i-1] != nil && edges[i+1] != nil {
			left := edges[i-1]
			right := edges[i+1]
			if left.sideDir == right.sideDir || left.sideDir == 0 || right.sideDir == 0 {
				sd := left.sideDir
				if sd == 0 {
					sd = right.sideDir
				}
				kc := left.kindCode
				if right.kindCode > kc {
					kc = right.kindCode
				}
				bridged[i] = &edgeCell{
					strength: (left.strength + right.strength) * 0.42,
					kindCode: kc,
					samples:  1,
					sideDir:  sd,
				}
			}
		}
	}

	i := 0
	for i < n {
		first := bridged[i]
		if first == nil {
			i++
			continue
		}
		startIdx := i
		runDir := first.sideDir
		strSum := first.strength
		sampSum := first.samples
		nAtten := 0
		nPart := 0
		if first.kindCode == 2 {
			nAtten = 1
		} else if first.kindCode == 1 {
			nPart = 1
		}
		i++

		for i < n {
			e := bridged[i]
			if e == nil {
				break
			}
			if runDir != 0 && e.sideDir != 0 && runDir != e.sideDir {
				break
			}
			if runDir == 0 {
				runDir = e.sideDir
			}
			strSum += e.strength
			sampSum += e.samples
			if e.kindCode == 2 {
				nAtten++
			} else if e.kindCode == 1 {
				nPart++
			}
			i++
		}

		runLen := i - startIdx
		if runLen < 2 {
			continue
		}
		startM := float64(startIdx) * stepM
		endM := float64(i) * stepM
		segLenM := endM - startM
		avgStrength := strSum / float64(runLen)
		var kindCode uint8
		if nAtten >= 2 || nAtten*2 >= runLen {
			kindCode = 2
		} else if nPart >= 2 || nPart*2 >= runLen {
			kindCode = 1
		}
		lengthFactor := rfmath.Clamp((segLenM-0.6)/3.0, 0.10, 1.0)
		coverageFactor := rfmath.Clamp(float64(walkSamples)/45.0, 0.20, 1.0)
		kindBonus := 0.0
		if kindCode == 2 {
			kindBonus = 0.10
		} else if kindCode == 1 {
			kindBonus = 0.08
		}
		confidence := rfmath.Clamp(
			0.18+avgStrength*0.38+lengthFactor*0.22+coverageFactor*0.18+kindBonus,
			0.25,
			0.98,
		)
		if sampSum < 1 {
			sampSum = 1
		}
		*out = append(*out, rawWallSeg{
			horiz:      horiz,
			coord:      coord,
			start:      startM,
			end:        endM,
			confidence: confidence,
			kindCode:   kindCode,
			samples:    sampSum,
			sideDir:    runDir,
		})
	}
}

func dedupRawWalls(raw []rawWallSeg, cellW, cellH float64) []rawWallSeg {
	sort.Slice(raw, func(i, j int) bool {
		si := raw[i].confidence * math.Sqrt(math.Max(0.1, raw[i].end-raw[i].start))
		sj := raw[j].confidence * math.Sqrt(math.Max(0.1, raw[j].end-raw[j].start))
		if si != sj {
			return si > sj
		}
		if raw[i].horiz != raw[j].horiz {
			return !raw[i].horiz
		}
		if raw[i].coord != raw[j].coord {
			return raw[i].coord < raw[j].coord
		}
		return raw[i].start < raw[j].start
	})

	var merged []rawWallSeg
	for _, seg := range raw {
		cellPerp := cellW
		if seg.horiz {
			cellPerp = cellH
		}
		matchedIdx := -1
		mergeMode := 0 // 1 = divider collapse, 2 = touch merge, 3 = overlap dedup
		for idx, kept := range merged {
			if kept.horiz != seg.horiz {
				continue
			}
			perpDiff := math.Abs(kept.coord - seg.coord)
			ov := math.Min(kept.end, seg.end) - math.Max(kept.start, seg.start)
			minLen := math.Max(0.1, math.Min(kept.end-kept.start, seg.end-seg.start))

			// Collapse opposite faces of a narrow unwalked divider strip (1..2 cells thick)
			// onto a single centerline partition wall; never collapse across a walked corridor.
			if kept.sideDir != 0 &&
				seg.sideDir != 0 &&
				kept.sideDir == -seg.sideDir &&
				(seg.coord-kept.coord)*float64(kept.sideDir) > 0 &&
				perpDiff <= 2.1*cellPerp &&
				ov >= 0.45*minLen {
				matchedIdx = idx
				mergeMode = 1
				break
			}

			if perpDiff > 1.25*cellPerp {
				continue
			}

			if ov >= 0.45*minLen &&
				(kept.sideDir == 0 || seg.sideDir == 0 || kept.sideDir == seg.sideDir) {
				matchedIdx = idx
				mergeMode = 3
				break
			}

			// Merge 1-cell stairstepped collinear segments on the same side when they touch end-to-end.
			if kept.sideDir != 0 && kept.sideDir == seg.sideDir && perpDiff <= 1.05*cellPerp && ov >= -0.05 {
				matchedIdx = idx
				mergeMode = 2
				break
			}
		}
		if matchedIdx >= 0 {
			kept := &merged[matchedIdx]
			if mergeMode == 1 {
				kept.coord = 0.5 * (kept.coord + seg.coord)
				kept.start = math.Min(kept.start, seg.start)
				kept.end = math.Max(kept.end, seg.end)
				kept.sideDir = 0
				if kept.kindCode == 0 {
					kept.kindCode = 1
				}
				if seg.kindCode == 2 {
					kept.kindCode = 2
				}
				kept.confidence = rfmath.Clamp(math.Max(kept.confidence, seg.confidence)+0.06, 0.25, 0.98)
				kept.samples += seg.samples
			} else if mergeMode == 2 {
				lk := math.Max(0.1, kept.end-kept.start)
				ls := math.Max(0.1, seg.end-seg.start)
				kept.coord = (kept.coord*lk + seg.coord*ls) / (lk + ls)
				kept.start = math.Min(kept.start, seg.start)
				kept.end = math.Max(kept.end, seg.end)
				if seg.kindCode > kept.kindCode {
					kept.kindCode = seg.kindCode
				}
				kept.confidence = rfmath.Clamp(math.Max(kept.confidence, seg.confidence)+0.04, 0.25, 0.98)
				kept.samples += seg.samples
			} else {
				if seg.kindCode == 2 {
					kept.kindCode = 2
				}
				kept.confidence = rfmath.Clamp(math.Max(kept.confidence, seg.confidence)+0.03, 0.25, 0.98)
				add := seg.samples / 2
				if add < 1 {
					add = 1
				}
				kept.samples += add
			}
		} else {
			merged = append(merged, seg)
		}
	}
	return merged
}

func wallWalkedThrough(w model.InferredWall, cols, rows int, cellW, cellH float64, walked []bool) bool {
	horiz := math.Abs(w.Y1-w.Y2) <= math.Abs(w.X1-w.X2)
	if horiz {
		rl := int(math.Round(w.Y1 / cellH))
		if rl <= 0 || rl >= rows {
			return false
		}
		cStart := int(math.Floor(math.Min(w.X1, w.X2) / cellW))
		if cStart < 0 {
			cStart = 0
		}
		if cStart >= cols {
			cStart = cols - 1
		}
		cEnd := int(math.Ceil(math.Max(w.X1, w.X2) / cellW))
		if cEnd < 0 {
			cEnd = 0
		}
		if cEnd > cols {
			cEnd = cols
		}
		total, both := 0, 0
		for c := cStart; c < cEnd; c++ {
			total++
			if walked[(rl-1)*cols+c] && walked[rl*cols+c] {
				both++
			}
		}
		return total > 0 && both*10 >= total*4
	}
	cl := int(math.Round(w.X1 / cellW))
	if cl <= 0 || cl >= cols {
		return false
	}
	rStart := int(math.Floor(math.Min(w.Y1, w.Y2) / cellH))
	if rStart < 0 {
		rStart = 0
	}
	if rStart >= rows {
		rStart = rows - 1
	}
	rEnd := int(math.Ceil(math.Max(w.Y1, w.Y2) / cellH))
	if rEnd < 0 {
		rEnd = 0
	}
	if rEnd > rows {
		rEnd = rows
	}
	total, both := 0, 0
	for r := rStart; r < rEnd; r++ {
		total++
		if walked[r*cols+(cl-1)] && walked[r*cols+cl] {
			both++
		}
	}
	return total > 0 && both*10 >= total*4
}

func wallOverlapsAny(w model.InferredWall, others []model.InferredWall, perpTol float64) bool {
	wdx := w.X2 - w.X1
	wdy := w.Y2 - w.Y1
	wlen := math.Hypot(wdx, wdy)
	if wlen < 1e-6 {
		return false
	}
	ux, uy := wdx/wlen, wdy/wlen
	for _, o := range others {
		odx := o.X2 - o.X1
		ody := o.Y2 - o.Y1
		olen := math.Hypot(odx, ody)
		if olen < 1e-6 {
			continue
		}
		cosAngle := math.Abs((ux*odx + uy*ody) / olen)
		if cosAngle < 0.92 {
			continue
		}
		perp1 := math.Abs((o.X1-w.X1)*(-uy) + (o.Y1-w.Y1)*ux)
		perp2 := math.Abs((o.X2-w.X1)*(-uy) + (o.Y2-w.Y1)*ux)
		if math.Max(perp1, perp2) > perpTol {
			continue
		}
		p1 := (o.X1-w.X1)*ux + (o.Y1-w.Y1)*uy
		p2 := (o.X2-w.X1)*ux + (o.Y2-w.Y1)*uy
		os, oe := math.Min(p1, p2), math.Max(p1, p2)
		ov := math.Min(wlen, oe) - math.Max(0, os)
		minLen := math.Max(0.1, math.Min(wlen, olen))
		if ov >= 0.45*minLen {
			return true
		}
	}
	return false
}
