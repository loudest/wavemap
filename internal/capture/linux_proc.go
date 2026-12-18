package capture

import (
	"context"
	"fmt"
	"os"
	"runtime"
	"strconv"
	"strings"
	"sync"
	"time"

	"wavemap/internal/model"
	"wavemap/internal/rfmath"
)

// LinuxProcSource polls /proc/net/wireless directly at high frequency (zero subprocess overhead).
type LinuxProcSource struct {
	iface        string
	procPath     string
	pollInterval time.Duration

	mu      sync.RWMutex
	healthy bool
	msg     string
}

// NewLinuxProcSource creates a /proc/net/wireless poller.
func NewLinuxProcSource(iface string, pollInterval time.Duration) *LinuxProcSource {
	if pollInterval <= 0 {
		pollInterval = 100 * time.Millisecond
	}
	return &LinuxProcSource{
		iface:        iface,
		procPath:     "/proc/net/wireless",
		pollInterval: pollInterval,
		msg:          "initializing /proc/net/wireless reader",
	}
}

func (s *LinuxProcSource) Mode() model.SourceMode { return model.SourceLinuxProc }
func (s *LinuxProcSource) InterfaceName() string {
	if s.iface != "" {
		return s.iface
	}
	return "auto"
}

func (s *LinuxProcSource) Status() (bool, string) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	return s.healthy, s.msg
}

func (s *LinuxProcSource) setStatus(ok bool, msg string) {
	s.mu.Lock()
	s.healthy = ok
	s.msg = msg
	s.mu.Unlock()
}

func (s *LinuxProcSource) Start(ctx context.Context, out chan<- model.SignalFrame) error {
	if runtime.GOOS != "linux" {
		s.setStatus(false, fmt.Sprintf("/proc/net/wireless is Linux-only (current OS: %s); use MacOS CoreWLAN or Simulator mode", runtime.GOOS))
		<-ctx.Done()
		return nil
	}

	if _, err := ValidateLinuxWiFiInterface(s.iface); err != nil {
		s.setStatus(false, err.Error())
		<-ctx.Done()
		return nil
	}

	ticker := time.NewTicker(s.pollInterval)
	defer ticker.Stop()

	for {
		select {
		case <-ctx.Done():
			return nil
		case now := <-ticker.C:
			raw, err := os.ReadFile(s.procPath)
			if err != nil {
				s.setStatus(false, fmt.Sprintf("cannot read %s: %v", s.procPath, err))
				continue
			}
			samples := ParseProcWireless(string(raw), s.iface, "local")
			if len(samples) == 0 {
				s.setStatus(false, "no active wireless links in /proc/net/wireless (connect to Wi-Fi or check interface name)")
				continue
			}
			s.setStatus(true, fmt.Sprintf("reading %d interface(s) from /proc/net/wireless", len(samples)))
			frame := model.SignalFrame{
				Timestamp:  now,
				SourceMode: model.SourceLinuxProc,
				Interface:  s.InterfaceName(),
				Samples:    samples,
			}
			select {
			case out <- frame:
			case <-ctx.Done():
				return nil
			}
		}
	}
}

// ParseProcWireless parses /proc/net/wireless content into SignalSample values.
func ParseProcWireless(raw string, filterIface string, sourceNode string) []model.SignalSample {
	if sourceNode == "" {
		sourceNode = "local"
	}
	lines := strings.Split(raw, "\n")
	var samples []model.SignalSample

	for i, line := range lines {
		if len(samples) >= 64 {
			break
		}
		// First two lines are table headers.
		if i < 2 {
			continue
		}
		colonIdx := strings.IndexByte(line, ':')
		if colonIdx < 0 {
			continue
		}
		iface := SanitizeUntrustedText(line[:colonIdx], 32)
		if iface == "" {
			continue
		}
		if filterIface != "" && filterIface != "auto" && iface != filterIface {
			continue
		}
		fields := strings.Fields(line[colonIdx+1:])
		if len(fields) < 4 {
			continue
		}
		// fields: status, link, level, noise, ...
		linkVal, _ := strconv.ParseFloat(strings.TrimSuffix(fields[1], "."), 64)
		levelVal, err := strconv.ParseFloat(strings.TrimSuffix(fields[2], "."), 64)
		if err != nil {
			continue
		}
		noiseVal, err := strconv.ParseFloat(strings.TrimSuffix(fields[3], "."), 64)
		if err != nil {
			noiseVal = -95
		}
		// Some drivers report level as unsigned 0..255 offset by -256.
		if levelVal > 0 {
			levelVal -= 256.0
		}
		if noiseVal > 0 {
			noiseVal -= 256.0
		}
		if noiseVal == 0 {
			noiseVal = -95.0
		}

		quality := rfmath.Clamp(linkVal/70.0, 0, 1)
		if linkVal <= 0 {
			quality = rfmath.RSSIToQuality(levelVal)
		}

		samples = append(samples, model.SignalSample{
			BSSID:       "proc:" + iface,
			SSID:        iface + " (active link)",
			RSSI:        levelVal,
			Noise:       noiseVal,
			LinkQuality: quality,
			SourceNode:  sourceNode,
		})
	}
	return samples
}
