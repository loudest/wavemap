package model

import (
	"strings"
	"time"
)

// SourceMode identifies the active Wi-Fi data capture backend.
type SourceMode string

const (
	SourceSimulator SourceMode = "simulator"
	SourceLinuxIW   SourceMode = "linux_iw"
	SourceLinuxProc SourceMode = "linux_proc"
	SourceMacOSWifi SourceMode = "macos_wifi"
	SourceUDPCSI    SourceMode = "udp_csi"
)

// SignalSample represents one Wi-Fi observation from an AP or CSI sensor link.
type SignalSample struct {
	BSSID       string    `json:"bssid"`
	SSID        string    `json:"ssid"`
	Channel     int       `json:"channel"`
	FreqMHz     int       `json:"freq_mhz"`
	WiFiGen     string    `json:"wifi_gen,omitempty"`
	RSSI        float64   `json:"rssi"`                  // Signal strength in dBm (typically -95 to -20)
	Noise       float64   `json:"noise"`                 // Noise floor in dBm (typically -95)
	LinkQuality float64   `json:"link_quality"`          // Normalized 0..1 link quality
	CSI         []float64 `json:"csi,omitempty"`         // Optional OFDM subcarrier amplitudes
	SourceNode  string    `json:"source_node,omitempty"` // Sensor node ID ("local" or remote node ID)
}

// SignalFrame is a timestamped batch of Wi-Fi signal observations.
type SignalFrame struct {
	Timestamp  time.Time      `json:"timestamp"`
	SourceMode SourceMode     `json:"source_mode"`
	Interface  string         `json:"interface"`
	Samples    []SignalSample `json:"samples"`
	Error      string         `json:"error,omitempty"`
}

// Room defines a named rectangular room zone on the floorplan in meters.
type Room struct {
	ID    string  `json:"id"`
	Name  string  `json:"name"`
	X     float64 `json:"x"`
	Y     float64 `json:"y"`
	W     float64 `json:"w"`
	H     float64 `json:"h"`
	Color string  `json:"color"`
}

// Wall defines a structural barrier with an RF attenuation factor in dB.
type Wall struct {
	ID            string  `json:"id"`
	X1            float64 `json:"x1"`
	Y1            float64 `json:"y1"`
	X2            float64 `json:"x2"`
	Y2            float64 `json:"y2"`
	Material      string  `json:"material"`       // drywall, glass, wood, concrete, exterior
	AttenuationDB float64 `json:"attenuation_db"` // RF signal loss through wall
}

// Anchor represents a placed Wi-Fi Access Point (tx) or receiver/sensor node (rx).
type Anchor struct {
	ID        string  `json:"id"`
	Label     string  `json:"label"`
	Role      string  `json:"role"`      // "ap" (transmitter) or "sensor" (receiver / Ubuntu host / ESP32)
	BSSID     string  `json:"bssid"`     // Bound BSSID for APs
	NodeID    string  `json:"node_id"`   // Bound source_node ID for sensors
	X         float64 `json:"x"`
	Y         float64 `json:"y"`
	TxPower1m float64 `json:"tx_power_1m"` // Reference RSSI at 1 meter (dBm, e.g. -38)
}

// Fingerprint records an RF survey measurement at a physical coordinate (X, Y).
type Fingerprint struct {
	ID         string             `json:"id"`
	Label      string             `json:"label,omitempty"`
	X          float64            `json:"x"`
	Y          float64            `json:"y"`
	MeanRSSI   float64            `json:"mean_rssi"`
	Signals    map[string]float64 `json:"signals"` // BSSID -> RSSI dBm
	SampleSize int                `json:"sample_size"`
	RecordedAt time.Time          `json:"recorded_at"`
}

const (
	DefaultBrowserLLMModel  = "Qwen2.5-3B-Instruct-q4f16_1-MLC"
	DefaultLocalLLMEndpoint = "http://127.0.0.1:1234"
)

// IsAllowedBrowserLLMModel validates a Browser 3B WebLLM model ID against the supported allowlist.
func IsAllowedBrowserLLMModel(m string) bool {
	switch strings.TrimSpace(m) {
	case "Qwen2.5-3B-Instruct-q4f16_1-MLC",
		"Llama-3.2-3B-Instruct-q4f16_1-MLC",
		"Qwen2.5-1.5B-Instruct-q4f16_1-MLC":
		return true
	default:
		return false
	}
}

// WallInferenceConfig controls how WaveMap infers walls (default: deterministic edge detection without LLM).
type WallInferenceConfig struct {
	Mode          string `json:"mode"`            // "edge" | "browser_llm" | "local_llm"
	BrowserModel  string `json:"browser_model"`   // WebLLM model ID
	LocalEndpoint string `json:"local_endpoint"`  // Loopback OpenAI-compatible URL
	LocalModel    string `json:"local_model"`     // Optional model override (empty = auto)
	AutoRefineSec int    `json:"auto_refine_sec"` // 0 = manual, 15..300 = periodic
}

// DefaultWallInferenceConfig returns the default edge-only (no LLM) wall inference configuration.
func DefaultWallInferenceConfig() WallInferenceConfig {
	return WallInferenceConfig{
		Mode:          "edge",
		BrowserModel:  DefaultBrowserLLMModel,
		LocalEndpoint: DefaultLocalLLMEndpoint,
		LocalModel:    "",
		AutoRefineSec: 0,
	}
}

// WallInferenceStatus summarizes live wall inference configuration and refinement state.
type WallInferenceStatus struct {
	Mode          string `json:"mode"`
	ActiveSource  string `json:"active_source"` // "edge" | "browser_llm" | "local_llm"
	BrowserModel  string `json:"browser_model"`
	LocalEndpoint string `json:"local_endpoint"`
	LocalModel    string `json:"local_model"`
	AutoRefineSec int    `json:"auto_refine_sec"`
	LLMWallCount  int    `json:"llm_wall_count"`
	EdgeWallCount int    `json:"edge_wall_count"`
	LastRefinedAt string `json:"last_refined_at"`
	StatusMessage string `json:"status_message"`
}

// ProposedWall is a candidate wall segment submitted by an LLM refiner before deterministic guardrail validation.
type ProposedWall struct {
	X1         float64 `json:"x1"`
	Y1         float64 `json:"y1"`
	X2         float64 `json:"x2"`
	Y2         float64 `json:"y2"`
	Kind       string  `json:"kind,omitempty"`
	Material   string  `json:"material,omitempty"`
	Confidence float64 `json:"confidence,omitempty"`
}

// CalibrationConfig holds RF propagation and motion detection parameters.
type CalibrationConfig struct {
	PathLossExponent  float64             `json:"path_loss_exponent"`  // Typically 2.0 (free space) to 3.5 (indoor)
	DefaultTxPower1m  float64             `json:"default_tx_power_1m"` // Reference RSSI at 1m (default -38 dBm)
	MotionThreshold   float64             `json:"motion_threshold"`    // Normalized motion energy threshold (0.03..0.95)
	BaselineAlpha     float64             `json:"baseline_alpha"`      // Slow baseline adaptation rate
	GridResolutionM   float64             `json:"grid_resolution_m"`   // Spatial grid cell size in meters (e.g. 0.4)
	TrailRetentionMin int                 `json:"trail_retention_min"` // Visible dotted trail window in minutes (1..60, default 10)
	WallInference     WallInferenceConfig `json:"wall_inference"`
}

// Floorplan contains the physical room layout, anchors, survey data, and calibration.
type Floorplan struct {
	Name         string            `json:"name"`
	WidthM       float64           `json:"width_m"`
	HeightM      float64           `json:"height_m"`
	Rooms        []Room            `json:"rooms"`
	Walls        []Wall            `json:"walls"`
	Anchors      []Anchor          `json:"anchors"`
	Fingerprints []Fingerprint     `json:"fingerprints"`
	Calibration  CalibrationConfig `json:"calibration"`
	UpdatedAt    time.Time         `json:"updated_at"`
}

// TrackedSignal is the processed real-time telemetry for a single AP or sensor-AP link.
type TrackedSignal struct {
	Key          string    `json:"key"`           // source_node + "|" + bssid
	SourceNode   string    `json:"source_node"`
	BSSID        string    `json:"bssid"`
	SSID         string    `json:"ssid"`
	Channel      int       `json:"channel"`
	FreqMHz      int       `json:"freq_mhz"`
	WiFiGen      string    `json:"wifi_gen,omitempty"`
	RawRSSI      float64   `json:"raw_rssi"`
	FilteredRSSI float64   `json:"filtered_rssi"`
	BaselineRSSI float64   `json:"baseline_rssi"`
	DeltaDB      float64   `json:"delta_db"`
	StdDev       float64   `json:"std_dev"`
	CSIEnergy    float64   `json:"csi_energy"`
	MotionScore  float64   `json:"motion_score"` // 0..1 normalized link perturbation
	EstDistanceM float64   `json:"est_distance_m"`
	AnchorID     string    `json:"anchor_id,omitempty"`
	LastSeen     time.Time `json:"last_seen"`
}

// LinkState describes an active 3D RF sensing or mesh backhaul link.
type LinkState struct {
	Key         string  `json:"key"`
	FromID      string  `json:"from_id"`
	ToID        string  `json:"to_id"`
	Kind        string  `json:"kind"` // "sensing" or "backhaul"
	X1          float64 `json:"x1"`
	Y1          float64 `json:"y1"`
	Z1          float64 `json:"z1"`
	X2          float64 `json:"x2"`
	Y2          float64 `json:"y2"`
	Z2          float64 `json:"z2"`
	MotionScore float64 `json:"motion_score"`
	DeltaDB     float64 `json:"delta_db"`
	RSSI        float64 `json:"rssi"`
}

// MeshNode represents an auto-mapped Wi-Fi Mesh AP node in 3D space (above, room, below).
type MeshNode struct {
	ID           string  `json:"id"`
	BSSID        string  `json:"bssid"`
	SSID         string  `json:"ssid"`
	IsPrimary    bool    `json:"is_primary"`
	Layer        string  `json:"layer"` // "above" | "room" | "below"
	X            float64 `json:"x"`
	Y            float64 `json:"y"`
	Z            float64 `json:"z"`
	RSSI         float64 `json:"rssi"`
	DeltaDB      float64 `json:"delta_db"`
	MotionScore  float64 `json:"motion_score"`
	EstDistanceM float64 `json:"est_distance_m"`
	Channel      int     `json:"channel"`
	Band         string  `json:"band"`
	WiFiGen      string  `json:"wifi_gen,omitempty"`
	Confidence   float64 `json:"confidence"`
}

// LayerSummary summarizes RF topology and motion for Above, Room, or Below strata.
type LayerSummary struct {
	Layer       string  `json:"layer"`
	Label       string  `json:"label"`
	ElevationM  float64 `json:"elevation_m"`
	NodeCount   int     `json:"node_count"`
	MeanRSSI    float64 `json:"mean_rssi"`
	MotionLevel float64 `json:"motion_level"`
	State       string  `json:"state"`
}

// Point2D represents a coordinate in meters with an optional timestamp in Unix ms.
type Point2D struct {
	X  float64 `json:"x"`
	Y  float64 `json:"y"`
	TS int64   `json:"ts,omitempty"`
}

// DensePoseProfile carries an RF DensePose-inspired biometric signature and posture
// estimate used to keep the same person's identity across path crossings and long pauses.
type DensePoseProfile struct {
	SignatureID    string    `json:"signature_id"`
	Mode           string    `json:"mode"`    // "csi_densepose" | "rssi_gait_profile"
	Posture        string    `json:"posture"` // "standing" | "walking" | "running" | "crouching" | "stationary"
	ReIDConfidence float64   `json:"reid_confidence"`
	ReIDMatches    uint32    `json:"reid_matches"`
	HeightEstM     float64   `json:"height_est_m"`
	GaitHz         float64   `json:"gait_hz"`
	BodyParts      []float64 `json:"body_parts"` // [head, torso, left_arm, right_arm, left_leg, right_leg]
	Embedding      []float64 `json:"embedding"`  // 12-D L2-normalized RF DensePose Re-ID vector
}

// TrackedTarget represents an estimated moving person or tracked device in 3D space.
type TrackedTarget struct {
	ID         string            `json:"id"`
	Label      string            `json:"label"`
	Active     bool              `json:"active"`
	X          float64           `json:"x"`
	Y          float64           `json:"y"`
	Z          float64           `json:"z"`
	Layer      string            `json:"layer"`
	VX         float64           `json:"vx"`
	VY         float64           `json:"vy"`
	SpeedMPS   float64           `json:"speed_mps"`
	Confidence float64           `json:"confidence"` // 0..1
	RoomID     string            `json:"room_id,omitempty"`
	RoomName   string            `json:"room_name,omitempty"`
	Method     string            `json:"method"` // "rti", "knn", "trilateration", "fused"
	Trail      []Point2D         `json:"trail"`
	DensePose  *DensePoseProfile `json:"densepose,omitempty"`
}

// RoomStatus summarizes live occupancy and movement state for one room.
type RoomStatus struct {
	RoomID        string    `json:"room_id"`
	RoomName      string    `json:"room_name"`
	MotionLevel   float64   `json:"motion_level"` // 0..1
	State         string    `json:"state"`        // "calm", "subtle", "active"
	Occupied      bool      `json:"occupied"`
	TargetCount   int       `json:"target_count"`
	MeanSignalDBm float64    `json:"mean_signal_dbm"`
	LastMotionAt  *time.Time `json:"last_motion_at,omitempty"`
}

// MotionEvent records a notable movement or zone transition event.
type MotionEvent struct {
	ID        string    `json:"id"`
	Timestamp time.Time `json:"timestamp"`
	Severity  string    `json:"severity"` // "info", "subtle", "active"
	RoomName  string    `json:"room_name"`
	Message   string    `json:"message"`
	Energy    float64   `json:"energy"`
}

// HeatmapGrid is a compact 2D matrix sent over SSE.
type HeatmapGrid struct {
	Cols   int       `json:"cols"`
	Rows   int       `json:"rows"`
	Min    float64   `json:"min"`
	Max    float64   `json:"max"`
	Values []float64 `json:"values"` // Row-major length = Cols * Rows
}

// HistoryPoint represents a single point in the live motion waveform chart.
type HistoryPoint struct {
	Timestamp   int64   `json:"ts"`
	MotionIndex float64 `json:"motion"`
	MeanRSSI    float64 `json:"rssi"`
	CSIEnergy   float64 `json:"csi"`
}

// SimPerson describes a simulated walker (only populated in simulator mode for ground-truth comparison).
type SimPerson struct {
	ID   string  `json:"id"`
	Name string  `json:"name"`
	X    float64 `json:"x"`
	Y    float64 `json:"y"`
}

// SimulatorState exposes simulator controls and optional ground-truth markers.
type SimulatorState struct {
	Active      bool        `json:"active"`
	Paused      bool        `json:"paused"`
	AutoWalk    bool        `json:"auto_walk"`
	SpeedScale  float64     `json:"speed_scale"`
	PersonCount int         `json:"person_count"`
	People      []SimPerson `json:"people,omitempty"`
}

// CaptureStatus reports the health and configuration of the active capture source.
type CaptureStatus struct {
	Backend         string     `json:"backend"`
	Mode            SourceMode `json:"mode"`
	Interface       string     `json:"interface"`
	UDPAddr         string     `json:"udp_addr"`
	Healthy         bool       `json:"healthy"`
	StatusMessage   string     `json:"status_message"`
	SampleRateHz    float64    `json:"sample_rate_hz"`
	FramesReceived  uint64     `json:"frames_received"`
	AvailableIfaces []string   `json:"available_ifaces"`
	OS              string     `json:"os"`
	ConnectedSSID   string     `json:"connected_ssid,omitempty"`
	KnownSSIDs      []string   `json:"known_ssids,omitempty"`
	SSIDRedacted    bool       `json:"ssid_redacted"`
	Recording       bool       `json:"recording"`
	RecordingName   string     `json:"recording_name,omitempty"`
	Replaying       bool       `json:"replaying"`
	Calibrating     bool       `json:"calibrating"`
	CalibratePct    int        `json:"calibrate_pct"`
}

// InferredWall represents a movement- and RF-inferred structural barrier segment.
type InferredWall struct {
	ID         string  `json:"id"`
	X1         float64 `json:"x1"`
	Y1         float64 `json:"y1"`
	X2         float64 `json:"x2"`
	Y2         float64 `json:"y2"`
	Confidence float64 `json:"confidence"`         // 0.25..1.0
	Kind       string  `json:"kind"`               // "boundary" | "partition" | "attenuation"
	Samples    int     `json:"samples"`
	Source     string  `json:"source,omitempty"`   // "edge" | "browser_llm" | "local_llm"
	Material   string  `json:"material,omitempty"` // "" | "drywall" | "wood" | "glass" | "concrete"
}

// TelemetrySnapshot is the full real-time state pushed to web clients over SSE.
type TelemetrySnapshot struct {
	Timestamp         time.Time           `json:"timestamp"`
	Capture           CaptureStatus       `json:"capture"`
	Simulator         SimulatorState      `json:"simulator"`
	MotionIndex       float64             `json:"motion_index"` // Global 0..1 motion index
	MotionState       string              `json:"motion_state"` // "calm", "subtle", "active"
	AutoMesh          bool                `json:"auto_mesh"`
	MaxMeshNodes      int                 `json:"max_mesh_nodes"`
	TrailRetentionMin int                 `json:"trail_retention_min"`
	WallInference     WallInferenceStatus `json:"wall_inference"`
	Signals           []TrackedSignal `json:"signals"`
	MeshNodes        []MeshNode      `json:"mesh_nodes"`
	Layers           []LayerSummary  `json:"layers"`
	Links            []LinkState     `json:"links"`
	Targets          []TrackedTarget `json:"targets"`
	Rooms            []RoomStatus    `json:"rooms"`
	InferredWalls    []InferredWall  `json:"inferred_walls"`
	MotionGrid       HeatmapGrid     `json:"motion_grid"`
	CoverageGrid     HeatmapGrid     `json:"coverage_grid"`
	ObstructionGrid  HeatmapGrid     `json:"obstruction_grid"`
	AboveGrid        HeatmapGrid     `json:"above_grid"`
	BelowGrid        HeatmapGrid     `json:"below_grid"`
	CSISpectrum      []float64       `json:"csi_spectrum"`
	History          []HistoryPoint  `json:"history"`
	Events           []MotionEvent   `json:"events"`
	FingerprintCount int             `json:"fingerprint_count"`
}
