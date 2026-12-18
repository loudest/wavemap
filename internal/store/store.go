package store

import (
	"bufio"
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"runtime"
	"sort"
	"strings"
	"sync"
	"time"

	"wavemap/internal/model"
)

const (
	maxFloorplanBytes       = 2 * 1024 * 1024
	maxRecordingBytes       = 50 * 1024 * 1024
	maxTotalRecordingBytes  = 512 * 1024 * 1024
	maxRecordingFiles       = 256
	maxRecordingLines       = 50000
	maxReplayFrames         = 20000
	maxListRecordings       = 256
	maxScanRecordingEntries = 1024
	maxRecordingPrefixLen   = 48
)

func isSafeRecordingFilename(name string) bool {
	if name == "" || len(name) > 128 || strings.HasPrefix(name, ".") || !strings.HasSuffix(name, ".jsonl") {
		return false
	}
	if strings.Contains(name, "/") || strings.Contains(name, "\\") || strings.Contains(name, "..") {
		return false
	}
	for i := 0; i < len(name); i++ {
		b := name[i]
		ok := (b >= 'a' && b <= 'z') || (b >= 'A' && b <= 'Z') || (b >= '0' && b <= '9') || b == '-' || b == '_' || b == '.'
		if !ok {
			return false
		}
	}
	return true
}

func readBoundedJSONLLine(r *bufio.Reader, maxLen int) ([]byte, bool, error) {
	var buf []byte
	oversized := false
	for {
		frag, err := r.ReadSlice('\n')
		if errors.Is(err, bufio.ErrBufferFull) {
			if !oversized {
				if len(buf)+len(frag) > maxLen {
					oversized = true
					buf = nil
				} else {
					buf = append(buf, frag...)
				}
			}
			continue
		}
		if err != nil && !errors.Is(err, io.EOF) {
			return nil, false, err
		}
		if len(frag) == 0 && len(buf) == 0 && !oversized && errors.Is(err, io.EOF) {
			return nil, false, io.EOF
		}
		if !oversized {
			if len(buf)+len(frag) > maxLen {
				oversized = true
				buf = nil
			} else {
				buf = append(buf, frag...)
			}
		}
		break
	}
	if oversized {
		return nil, true, nil
	}
	buf = bytes.TrimRight(buf, "\r\n")
	return buf, false, nil
}

// Store manages floorplan JSON persistence and RF session JSONL recordings.
type Store struct {
	dataDir     string
	recordDir   string
	fpMu        sync.Mutex
	recMu       sync.Mutex
	recFile     *os.File
	recName     string
	recBytes    int64
	recMaxBytes int64
}

// RecordingInfo describes a saved RF capture log.
type RecordingInfo struct {
	Name      string    `json:"name"`
	SizeBytes int64     `json:"size_bytes"`
	ModTime   time.Time `json:"mod_time"`
}

// NewStore creates a store backed by dataDir.
func NewStore(dataDir string) (*Store, error) {
	if dataDir == "" {
		dataDir = "./data"
	}
	recDir := filepath.Join(dataDir, "recordings")
	if err := ensurePrivateDir(dataDir); err != nil {
		return nil, fmt.Errorf("create data directory: %w", err)
	}
	if err := ensurePrivateDir(recDir); err != nil {
		return nil, fmt.Errorf("create recordings directory: %w", err)
	}
	return &Store{
		dataDir:   dataDir,
		recordDir: recDir,
	}, nil
}

func (s *Store) floorplanPath() string {
	return filepath.Join(s.dataDir, "floorplan.json")
}

// LoadFloorplan loads the saved floorplan or returns the default single-room 3D preset.
func (s *Store) LoadFloorplan() (model.Floorplan, error) {
	path := s.floorplanPath()
	f, err := openRegularFileNoFollow(path)
	if err != nil {
		if os.IsNotExist(err) {
			fp := PresetFloorplan("room")
			_ = s.SaveFloorplan(fp)
			return fp, nil
		}
		return model.Floorplan{}, fmt.Errorf("invalid floorplan file")
	}
	defer f.Close()
	info, err := f.Stat()
	if err != nil || !info.Mode().IsRegular() || info.Size() > maxFloorplanBytes {
		return model.Floorplan{}, fmt.Errorf("invalid floorplan file")
	}
	raw, err := io.ReadAll(io.LimitReader(f, maxFloorplanBytes+1))
	if err != nil {
		return model.Floorplan{}, err
	}
	if int64(len(raw)) > maxFloorplanBytes {
		return model.Floorplan{}, fmt.Errorf("invalid floorplan file")
	}
	var fp model.Floorplan
	if err := json.Unmarshal(raw, &fp); err != nil {
		return PresetFloorplan("room"), nil
	}
	if fp.WidthM <= 0 || fp.HeightM <= 0 {
		return PresetFloorplan("room"), nil
	}
	return fp, nil
}

// SaveFloorplan persists the floorplan atomically to disk with private 0600 permissions.
func (s *Store) SaveFloorplan(fp model.Floorplan) error {
	s.fpMu.Lock()
	defer s.fpMu.Unlock()
	fp.UpdatedAt = time.Now()
	data, err := json.MarshalIndent(fp, "", "  ")
	if err != nil {
		return err
	}
	if int64(len(data)) > maxFloorplanBytes {
		return fmt.Errorf("floorplan exceeds maximum size limit")
	}
	tmpFile, err := os.CreateTemp(s.dataDir, "floorplan-*.tmp")
	if err != nil {
		return err
	}
	tmpPath := tmpFile.Name()
	if _, err := tmpFile.Write(data); err != nil {
		_ = tmpFile.Close()
		_ = os.Remove(tmpPath)
		return err
	}
	if err := tmpFile.Sync(); err != nil {
		_ = tmpFile.Close()
		_ = os.Remove(tmpPath)
		return err
	}
	if err := tmpFile.Close(); err != nil {
		_ = os.Remove(tmpPath)
		return err
	}
	if err := os.Rename(tmpPath, s.floorplanPath()); err != nil {
		_ = os.Remove(tmpPath)
		return err
	}
	syncDirNoFollow(s.dataDir)
	return nil
}

func (s *Store) recordingQuotaUsage() (int, int64) {
	dirF, err := os.Open(s.recordDir)
	if err != nil {
		return 0, 0
	}
	defer dirF.Close()
	count := 0
	var totalBytes int64
	scanned := 0
	for scanned < maxScanRecordingEntries {
		batch, err := dirF.ReadDir(256)
		for _, e := range batch {
			scanned++
			if scanned > maxScanRecordingEntries {
				break
			}
			if e.IsDir() || !isSafeRecordingFilename(e.Name()) {
				continue
			}
			info, ierr := e.Info()
			if ierr != nil || !info.Mode().IsRegular() {
				continue
			}
			count++
			totalBytes += info.Size()
		}
		if err != nil {
			break
		}
	}
	return count, totalBytes
}

// StartRecording opens a new JSONL file to record incoming SignalFrames.
func (s *Store) StartRecording(label string) (string, error) {
	s.recMu.Lock()
	defer s.recMu.Unlock()
	if s.recFile != nil {
		return s.recName, nil
	}
	existingCount, existingBytes := s.recordingQuotaUsage()
	if existingCount >= maxRecordingFiles {
		return "", fmt.Errorf("recording file count limit reached")
	}
	if existingBytes >= maxTotalRecordingBytes {
		return "", fmt.Errorf("recording storage quota exceeded")
	}
	remQuota := maxTotalRecordingBytes - existingBytes
	maxFileBytes := int64(maxRecordingBytes)
	if remQuota < maxFileBytes {
		maxFileBytes = remQuota
	}
	safe := strings.Map(func(r rune) rune {
		if (r >= 'a' && r <= 'z') || (r >= 'A' && r <= 'Z') || (r >= '0' && r <= '9') || r == '-' || r == '_' {
			return r
		}
		return '-'
	}, strings.TrimSpace(label))
	if len(safe) > maxRecordingPrefixLen {
		safe = safe[:maxRecordingPrefixLen]
	}
	safe = strings.Trim(safe, "-")
	if safe == "" {
		safe = "capture"
	}
	ts := time.Now().Format("20060102-150405")
	var (
		name string
		f    *os.File
		err  error
	)
	for attempt := 0; attempt < 32; attempt++ {
		if attempt == 0 {
			name = fmt.Sprintf("%s-%s.jsonl", safe, ts)
		} else {
			name = fmt.Sprintf("%s-%s-%d.jsonl", safe, ts, attempt)
		}
		f, err = os.OpenFile(filepath.Join(s.recordDir, name), os.O_CREATE|os.O_WRONLY|os.O_EXCL, 0o600)
		if err == nil {
			break
		}
		if !os.IsExist(err) {
			return "", err
		}
	}
	if f == nil {
		return "", fmt.Errorf("failed to create recording file")
	}
	s.recFile = f
	s.recName = name
	s.recBytes = 0
	s.recMaxBytes = maxFileBytes
	return name, nil
}

// AppendFrame writes one SignalFrame if recording is currently active.
func (s *Store) AppendFrame(frame model.SignalFrame) {
	s.recMu.Lock()
	defer s.recMu.Unlock()
	if s.recFile == nil {
		return
	}
	line, err := json.Marshal(frame)
	if err != nil {
		return
	}
	addBytes := int64(len(line) + 1)
	if s.recBytes+addBytes > s.recMaxBytes {
		_ = s.recFile.Close()
		s.recFile = nil
		s.recName = ""
		s.recBytes = 0
		return
	}
	line = append(line, '\n')
	if n, err := s.recFile.Write(line); err == nil {
		s.recBytes += int64(n)
	} else {
		_ = s.recFile.Close()
		s.recFile = nil
		s.recName = ""
		s.recBytes = 0
	}
}

// StopRecording closes the active recording file.
func (s *Store) StopRecording() string {
	s.recMu.Lock()
	defer s.recMu.Unlock()
	if s.recFile == nil {
		return ""
	}
	name := s.recName
	_ = s.recFile.Close()
	s.recFile = nil
	s.recName = ""
	s.recBytes = 0
	return name
}

// RecordingStatus reports whether a capture is being recorded and its filename.
func (s *Store) RecordingStatus() (bool, string) {
	s.recMu.Lock()
	defer s.recMu.Unlock()
	return s.recFile != nil, s.recName
}

// ListRecordings lists saved JSONL recordings newest first (bounded scan & top-256).
func (s *Store) ListRecordings() ([]RecordingInfo, error) {
	dirF, err := os.Open(s.recordDir)
	if err != nil {
		return nil, err
	}
	defer dirF.Close()
	out := make([]RecordingInfo, 0)
	scanned := 0
	for scanned < maxScanRecordingEntries {
		batch, rerr := dirF.ReadDir(256)
		for _, e := range batch {
			scanned++
			if scanned > maxScanRecordingEntries {
				break
			}
			if e.IsDir() || !isSafeRecordingFilename(e.Name()) {
				continue
			}
			info, ierr := e.Info()
			if ierr != nil || !info.Mode().IsRegular() || info.Size() > maxRecordingBytes {
				continue
			}
			out = append(out, RecordingInfo{
				Name:      e.Name(),
				SizeBytes: info.Size(),
				ModTime:   info.ModTime(),
			})
		}
		if rerr != nil {
			if errors.Is(rerr, io.EOF) {
				break
			}
			return nil, rerr
		}
	}
	sort.Slice(out, func(i, j int) bool { return out[i].ModTime.After(out[j].ModTime) })
	if len(out) > maxListRecordings {
		out = out[:maxListRecordings]
	}
	return out, nil
}

// LoadRecording reads all SignalFrames from a saved JSONL recording.
func (s *Store) LoadRecording(name string) ([]model.SignalFrame, error) {
	if !isSafeRecordingFilename(name) {
		return nil, fmt.Errorf("invalid recording name")
	}
	fullPath := filepath.Join(s.recordDir, name)
	f, err := openRegularFileNoFollow(fullPath)
	if err != nil {
		return nil, fmt.Errorf("recording not found")
	}
	defer f.Close()
	info, err := f.Stat()
	if err != nil || !info.Mode().IsRegular() || info.Size() > maxRecordingBytes {
		return nil, fmt.Errorf("invalid recording file")
	}

	frames := make([]model.SignalFrame, 0)
	reader := bufio.NewReaderSize(io.LimitReader(f, maxRecordingBytes), 64*1024)
	linesRead := 0
	for len(frames) < maxReplayFrames && linesRead < maxRecordingLines {
		linesRead++
		line, oversized, err := readBoundedJSONLLine(reader, 256*1024)
		if err != nil {
			if errors.Is(err, io.EOF) {
				break
			}
			return nil, fmt.Errorf("failed to read recording")
		}
		if oversized || len(line) == 0 {
			continue
		}
		var fr model.SignalFrame
		if err := json.Unmarshal(line, &fr); err == nil {
			frames = append(frames, fr)
		}
	}
	return frames, nil
}

// PresetFloorplan returns a ready-to-use floorplan template.
func PresetFloorplan(name string) model.Floorplan {
	defaultThresh := 0.26
	if runtime.GOOS == "darwin" {
		// Apple Silicon (M1/M2/M3/M4) and Intel Mac CoreWLAN report firmware-smoothed 1 dBm
		// integer RSSI; 0.18 balances idle quantization rejection with reliable walk detection.
		defaultThresh = 0.18
	}
	cal := model.CalibrationConfig{
		PathLossExponent:  2.65,
		DefaultTxPower1m:  -38.0,
		MotionThreshold:   defaultThresh,
		BaselineAlpha:     0.008,
		GridResolutionM:   0.4,
		TrailRetentionMin: 10,
		WallInference:     model.DefaultWallInferenceConfig(),
	}

	switch name {
	case "room", "":
		return model.Floorplan{
			Name:        "Single Room 3D Volume (Mesh Auto-Map)",
			WidthM:      10.0,
			HeightM:     8.0,
			Calibration: cal,
			Rooms: []model.Room{
				{ID: "rm-main", Name: "Current Room", X: 0.4, Y: 0.4, W: 9.2, H: 7.2, Color: "#06b6d4"},
			},
			Walls: []model.Wall{
				{ID: "w-n", X1: 0.4, Y1: 0.4, X2: 9.6, Y2: 0.4, Material: "drywall", AttenuationDB: 3.5},
				{ID: "w-s", X1: 0.4, Y1: 7.6, X2: 9.6, Y2: 7.6, Material: "drywall", AttenuationDB: 3.5},
				{ID: "w-w", X1: 0.4, Y1: 0.4, X2: 0.4, Y2: 7.6, Material: "drywall", AttenuationDB: 3.5},
				{ID: "w-e", X1: 9.6, Y1: 0.4, X2: 9.6, Y2: 7.6, Material: "drywall", AttenuationDB: 3.5},
			},
			Anchors: []model.Anchor{
				{ID: "rx-local", Label: "Center", Role: "sensor", NodeID: "local", X: 5.0, Y: 4.0},
			},
			UpdatedAt: time.Now(),
		}

	case "studio":
		return model.Floorplan{
			Name:        "Ubuntu Studio Loft",
			WidthM:      10.0,
			HeightM:     8.0,
			Calibration: cal,
			Rooms: []model.Room{
				{ID: "rm-main", Name: "Main Studio", X: 0.4, Y: 0.4, W: 6.2, H: 7.2, Color: "#0ea5e9"},
				{ID: "rm-work", Name: "Work Bay", X: 6.6, Y: 0.4, W: 3.0, H: 4.0, Color: "#10b981"},
				{ID: "rm-bath", Name: "Utility", X: 6.6, Y: 4.4, W: 3.0, H: 3.2, Color: "#8b5cf6"},
			},
			Walls: []model.Wall{
				{ID: "w-outer-n", X1: 0.4, Y1: 0.4, X2: 9.6, Y2: 0.4, Material: "concrete", AttenuationDB: 10.0},
				{ID: "w-outer-s", X1: 0.4, Y1: 7.6, X2: 9.6, Y2: 7.6, Material: "concrete", AttenuationDB: 10.0},
				{ID: "w-outer-w", X1: 0.4, Y1: 0.4, X2: 0.4, Y2: 7.6, Material: "concrete", AttenuationDB: 10.0},
				{ID: "w-outer-e", X1: 9.6, Y1: 0.4, X2: 9.6, Y2: 7.6, Material: "concrete", AttenuationDB: 10.0},
				{ID: "w-int-1", X1: 6.6, Y1: 0.4, X2: 6.6, Y2: 2.4, Material: "glass", AttenuationDB: 2.0},
				{ID: "w-int-2", X1: 6.6, Y1: 3.8, X2: 6.6, Y2: 7.6, Material: "drywall", AttenuationDB: 3.5},
				{ID: "w-int-3", X1: 6.6, Y1: 4.4, X2: 9.6, Y2: 4.4, Material: "drywall", AttenuationDB: 3.5},
			},
			Anchors: []model.Anchor{
				{ID: "ap-1", Label: "Router-North", Role: "ap", BSSID: "aa:bb:cc:11:22:01", X: 1.4, Y: 1.1, TxPower1m: -38},
				{ID: "ap-2", Label: "Mesh-East", Role: "ap", BSSID: "aa:bb:cc:11:22:02", X: 8.8, Y: 1.4, TxPower1m: -38},
				{ID: "rx-1", Label: "Ubuntu-South", Role: "sensor", NodeID: "node-south", X: 5.0, Y: 7.0},
				{ID: "rx-2", Label: "ESP32-West", Role: "sensor", NodeID: "node-west", X: 1.0, Y: 6.4},
			},
			UpdatedAt: time.Now(),
		}

	case "blank":
		return model.Floorplan{
			Name:        "Custom Floorplan",
			WidthM:      12.0,
			HeightM:     9.0,
			Calibration: cal,
			Rooms:       []model.Room{},
			Walls:       []model.Wall{},
			Anchors: []model.Anchor{
				{ID: "rx-local", Label: "Ubuntu-Host", Role: "sensor", NodeID: "local", X: 6.0, Y: 4.5},
			},
			UpdatedAt: time.Now(),
		}

	default: // "apartment"
		return model.Floorplan{
			Name:        "Smart Apartment (RF Mesh Demo)",
			WidthM:      14.0,
			HeightM:     10.0,
			Calibration: cal,
			Rooms: []model.Room{
				{ID: "rm-living", Name: "Living Room", X: 0.5, Y: 0.5, W: 5.5, H: 4.8, Color: "#0ea5e9"},
				{ID: "rm-office", Name: "Home Office", X: 8.0, Y: 0.5, W: 5.5, H: 4.8, Color: "#10b981"},
				{ID: "rm-hall", Name: "Hallway", X: 6.0, Y: 0.5, W: 2.0, H: 9.0, Color: "#6366f1"},
				{ID: "rm-bedroom", Name: "Bedroom", X: 0.5, Y: 5.3, W: 5.5, H: 4.2, Color: "#a855f7"},
				{ID: "rm-kitchen", Name: "Kitchen & Dining", X: 8.0, Y: 5.3, W: 5.5, H: 4.2, Color: "#f59e0b"},
			},
			Walls: []model.Wall{
				// Exterior concrete boundary
				{ID: "w-ext-n", X1: 0.5, Y1: 0.5, X2: 13.5, Y2: 0.5, Material: "concrete", AttenuationDB: 10.0},
				{ID: "w-ext-s", X1: 0.5, Y1: 9.5, X2: 13.5, Y2: 9.5, Material: "concrete", AttenuationDB: 10.0},
				{ID: "w-ext-w", X1: 0.5, Y1: 0.5, X2: 0.5, Y2: 9.5, Material: "concrete", AttenuationDB: 10.0},
				{ID: "w-ext-e", X1: 13.5, Y1: 0.5, X2: 13.5, Y2: 9.5, Material: "concrete", AttenuationDB: 10.0},
				// Interior partitions with doorway openings
				{ID: "w-liv-bed", X1: 0.5, Y1: 5.3, X2: 6.0, Y2: 5.3, Material: "drywall", AttenuationDB: 3.5},
				{ID: "w-liv-hall-a", X1: 6.0, Y1: 0.5, X2: 6.0, Y2: 2.3, Material: "drywall", AttenuationDB: 3.5},
				{ID: "w-liv-hall-b", X1: 6.0, Y1: 3.8, X2: 6.0, Y2: 6.4, Material: "drywall", AttenuationDB: 3.5},
				{ID: "w-bed-hall", X1: 6.0, Y1: 8.0, X2: 6.0, Y2: 9.5, Material: "drywall", AttenuationDB: 3.5},
				{ID: "w-off-hall-a", X1: 8.0, Y1: 0.5, X2: 8.0, Y2: 2.4, Material: "glass", AttenuationDB: 2.0},
				{ID: "w-off-hall-b", X1: 8.0, Y1: 3.9, X2: 8.0, Y2: 6.2, Material: "drywall", AttenuationDB: 3.5},
				{ID: "w-kit-hall", X1: 8.0, Y1: 7.8, X2: 8.0, Y2: 9.5, Material: "drywall", AttenuationDB: 3.5},
				{ID: "w-off-kit", X1: 8.0, Y1: 5.3, X2: 11.4, Y2: 5.3, Material: "wood", AttenuationDB: 4.0},
			},
			Anchors: []model.Anchor{
				{ID: "ap-living", Label: "AP-Living-5G", Role: "ap", BSSID: "aa:bb:cc:11:22:01", X: 1.2, Y: 1.2, TxPower1m: -38},
				{ID: "ap-office", Label: "AP-Office-5G", Role: "ap", BSSID: "aa:bb:cc:11:22:02", X: 12.8, Y: 1.2, TxPower1m: -38},
				{ID: "ap-kitchen", Label: "AP-Kitchen-2G", Role: "ap", BSSID: "aa:bb:cc:11:22:03", X: 12.8, Y: 8.8, TxPower1m: -39},
				{ID: "rx-west", Label: "Ubuntu-Node-W", Role: "sensor", NodeID: "node-west", X: 1.2, Y: 8.8},
				{ID: "rx-center", Label: "ESP32-Hall", Role: "sensor", NodeID: "node-center", X: 7.0, Y: 1.1},
				{ID: "rx-south", Label: "Ubuntu-Node-S", Role: "sensor", NodeID: "node-south", X: 7.0, Y: 9.0},
			},
			UpdatedAt: time.Now(),
		}
	}
}
