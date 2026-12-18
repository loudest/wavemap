package capture

import (
	"context"
	"encoding/json"
	"fmt"
	"os/exec"
	"runtime"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"

	"wavemap/internal/model"
	"wavemap/internal/rfmath"
)

// MacOSWifiSource scans real Wi-Fi APs on macOS using `system_profiler SPAirPortDataType -json`
// (compatible with modern macOS 14+/15+/27+ where Apple removed the legacy `airport` CLI).
type MacOSWifiSource struct {
	iface         string
	pollInterval  time.Duration

	mu            sync.RWMutex
	healthy       bool
	msg           string
	connectedSSID string
	knownSSIDs    []string
	ssidRedacted  bool
}

// NewMacOSWifiSource creates a macOS Wi-Fi scanner.
func NewMacOSWifiSource(iface string, pollInterval time.Duration) *MacOSWifiSource {
	if pollInterval <= 0 {
		pollInterval = 3 * time.Second
	}
	if iface == "" || iface == "auto" {
		if detected := DetectMacOSWirelessInterfaces(); len(detected) > 0 {
			iface = detected[0]
		} else {
			iface = "en0"
		}
	}
	return &MacOSWifiSource{
		iface:        iface,
		pollInterval: pollInterval,
		msg:          "initializing macOS Wi-Fi scanner",
	}
}

func (s *MacOSWifiSource) Mode() model.SourceMode { return model.SourceMacOSWifi }
func (s *MacOSWifiSource) InterfaceName() string  { return s.iface }

func (s *MacOSWifiSource) Status() (bool, string) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	return s.healthy, s.msg
}

func (s *MacOSWifiSource) setStatus(ok bool, msg string) {
	s.mu.Lock()
	s.healthy = ok
	s.msg = msg
	s.mu.Unlock()
}

// DetectMacOSWirelessInterfaces returns Wi-Fi device names on macOS via `networksetup`.
func DetectMacOSWirelessInterfaces() []string {
	if runtime.GOOS != "darwin" {
		return nil
	}
	out, err := exec.Command("networksetup", "-listallhardwareports").CombinedOutput()
	if err == nil {
		var ifaces []string
		sawWifi := false
		for _, line := range strings.Split(string(out), "\n") {
			t := strings.TrimSpace(line)
			if strings.HasPrefix(t, "Hardware Port:") {
				low := strings.ToLower(t)
				sawWifi = strings.Contains(low, "wi-fi") || strings.Contains(low, "airport")
			} else if sawWifi && strings.HasPrefix(t, "Device:") {
				dev := strings.TrimSpace(strings.TrimPrefix(t, "Device:"))
				if dev != "" {
					ifaces = append(ifaces, dev)
				}
				sawWifi = false
			}
		}
		if len(ifaces) > 0 {
			return ifaces
		}
	}
	return []string{"en0"}
}

// SSIDMetadata exposes known/connected SSIDs and redaction status on macOS.
func (s *MacOSWifiSource) SSIDMetadata() (connected string, known []string, redacted bool) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	return s.connectedSSID, append([]string(nil), s.knownSSIDs...), s.ssidRedacted
}

// ListMacOSPreferredSSIDs reads saved Wi-Fi names from `networksetup -listpreferredwirelessnetworks`.
func ListMacOSPreferredSSIDs(iface string) []string {
	if runtime.GOOS != "darwin" {
		return nil
	}
	if iface == "" || iface == "auto" {
		iface = "en0"
	}
	out, err := exec.Command("networksetup", "-listpreferredwirelessnetworks", iface).Output()
	if err != nil {
		return nil
	}
	var names []string
	seen := make(map[string]bool)
	for i, line := range strings.Split(string(out), "\n") {
		if i == 0 && strings.Contains(strings.ToLower(line), "preferred networks") {
			continue
		}
		name := strings.TrimSpace(line)
		if name != "" && !isMacRedacted(name) && !seen[name] {
			seen[name] = true
			names = append(names, name)
		}
	}
	return names
}

func (s *MacOSWifiSource) Start(ctx context.Context, out chan<- model.SignalFrame) error {
	if runtime.GOOS != "darwin" {
		s.setStatus(false, fmt.Sprintf("macos_wifi requires macOS (current OS: %s); switch to Linux iw or Simulator mode", runtime.GOOS))
		<-ctx.Done()
		return nil
	}

	known := ListMacOSPreferredSSIDs(s.iface)
	s.mu.Lock()
	s.knownSSIDs = known
	if len(known) > 0 {
		s.connectedSSID = known[0]
	}
	s.mu.Unlock()

	s.setStatus(true, fmt.Sprintf("scanning macOS Wi-Fi on %s via system_profiler", s.iface))

	runScan := func() {
		cmdCtx, cancel := context.WithTimeout(ctx, 10*time.Second)
		defer cancel()
		raw, err := exec.CommandContext(cmdCtx, "/usr/sbin/system_profiler", "SPAirPortDataType", "-json").Output()
		if err != nil {
			s.setStatus(false, fmt.Sprintf("system_profiler scan failed: %v", err))
			return
		}
		ifaceName, samples := ParseSystemProfilerJSON(raw, s.iface, "local")
		if len(samples) == 0 {
			s.setStatus(false, fmt.Sprintf("macOS Wi-Fi scan returned 0 APs on %s (ensure Wi-Fi is enabled)", s.iface))
			return
		}
		if ifaceName != "" {
			s.iface = ifaceName
		}

		anyRedacted := false
		connName := ""
		for i := range samples {
			if strings.HasPrefix(samples[i].SSID, "Connected AP") {
				anyRedacted = true
				if len(known) > 0 {
					samples[i].SSID = known[0] + " (connected)"
					connName = known[0]
				}
			} else if strings.HasSuffix(samples[i].SSID, "(connected)") {
				connName = strings.TrimSpace(strings.TrimSuffix(samples[i].SSID, "(connected)"))
			} else if strings.HasPrefix(samples[i].SSID, "AP Ch") {
				anyRedacted = true
			}
		}
		if connName == "" && len(known) > 0 {
			connName = known[0]
		}

		s.mu.Lock()
		s.healthy = true
		s.connectedSSID = connName
		s.ssidRedacted = anyRedacted
		note := ""
		if connName != "" {
			note = " | Wi-Fi: " + connName
		}
		s.msg = fmt.Sprintf("macOS AirPort: %d APs on %s%s", len(samples), s.iface, note)
		s.mu.Unlock()

		frame := model.SignalFrame{
			Timestamp:  time.Now(),
			SourceMode: model.SourceMacOSWifi,
			Interface:  s.iface,
			Samples:    samples,
		}
		select {
		case out <- frame:
		case <-ctx.Done():
		}
	}

	runScan()
	ticker := time.NewTicker(s.pollInterval)
	defer ticker.Stop()

	for {
		select {
		case <-ctx.Done():
			return nil
		case <-ticker.C:
			runScan()
		}
	}
}

type spRoot struct {
	Data []spEntry `json:"SPAirPortDataType"`
}

type spEntry struct {
	Interfaces []spInterface `json:"spairport_airport_interfaces"`
}

type spInterface struct {
	Name    string      `json:"_name"`
	Current *spNetwork  `json:"spairport_current_network_information"`
	Others  []spNetwork `json:"spairport_airport_other_local_wireless_networks"`
}

type spNetwork struct {
	Name        string `json:"_name"`
	BSSID       string `json:"spairport_network_bssid"`
	Channel     string `json:"spairport_network_channel"`
	Security    string `json:"spairport_security_mode"`
	SignalNoise string `json:"spairport_signal_noise"`
}

// ParseSystemProfilerJSON parses `system_profiler SPAirPortDataType -json` into SignalSample slices.
func ParseSystemProfilerJSON(raw []byte, filterIface string, sourceNode string) (string, []model.SignalSample) {
	if sourceNode == "" {
		sourceNode = "local"
	}
	var root spRoot
	if err := json.Unmarshal(raw, &root); err != nil {
		return "", nil
	}

	var samples []model.SignalSample
	chosenIface := ""

	for _, entry := range root.Data {
		for _, iface := range entry.Interfaces {
			if iface.Name == "" || strings.HasPrefix(iface.Name, "awdl") || strings.HasPrefix(iface.Name, "llw") {
				continue
			}
			if filterIface != "" && filterIface != "auto" && iface.Name != filterIface {
				continue
			}
			chosenIface = iface.Name

			if iface.Current != nil {
				if rssi, noise, ok := parseSignalNoise(iface.Current.SignalNoise); ok {
					ch, band, _ := parseMacChannelSpec(iface.Current.Channel)
					freq := channelToFreqMHz(ch, band)
					bssid := strings.ToLower(strings.TrimSpace(iface.Current.BSSID))
					if isMacRedacted(bssid) {
						bssid = fmt.Sprintf("mac:%s:connected:ch%d", iface.Name, ch)
					}
					ssid := strings.TrimSpace(iface.Current.Name)
					if isMacRedacted(ssid) {
						ssid = fmt.Sprintf("Connected AP (Ch%d %s)", ch, band)
					} else {
						ssid += " (connected)"
					}
					samples = append(samples, model.SignalSample{
						BSSID:       bssid,
						SSID:        ssid,
						Channel:     ch,
						FreqMHz:     freq,
						RSSI:        rssi,
						Noise:       noise,
						LinkQuality: rfmath.RSSIToQuality(rssi),
						SourceNode:  sourceNode,
					})
				}
			}

			type parsedNet struct {
				ch    int
				band  string
				width string
				sec   string
				name  string
				bssid string
				rssi  float64
				noise float64
			}
			var others []parsedNet
			for _, n := range iface.Others {
				rssi, noise, ok := parseSignalNoise(n.SignalNoise)
				if !ok {
					continue
				}
				ch, band, width := parseMacChannelSpec(n.Channel)
				others = append(others, parsedNet{
					ch:    ch,
					band:  band,
					width: width,
					sec:   shortMacSecurity(n.Security),
					name:  strings.TrimSpace(n.Name),
					bssid: strings.ToLower(strings.TrimSpace(n.BSSID)),
					rssi:  rssi,
					noise: noise,
				})
			}
			sort.Slice(others, func(i, j int) bool {
				if others[i].ch != others[j].ch {
					return others[i].ch < others[j].ch
				}
				if others[i].sec != others[j].sec {
					return others[i].sec < others[j].sec
				}
				return others[i].rssi > others[j].rssi
			})

			groups := make(map[string]int)
			for _, n := range others {
				gkey := fmt.Sprintf("ch%d-%s-%s-%s", n.ch, n.band, n.width, n.sec)
				groups[gkey]++
				idx := groups[gkey]

				bssid := n.bssid
				if isMacRedacted(bssid) {
					bssid = strings.ToLower(fmt.Sprintf("mac:%s:%d", gkey, idx))
				}
				ssid := n.name
				if isMacRedacted(ssid) {
					if idx > 1 {
						ssid = fmt.Sprintf("AP Ch%d (%s %s) #%d", n.ch, n.band, n.sec, idx)
					} else {
						ssid = fmt.Sprintf("AP Ch%d (%s %s)", n.ch, n.band, n.sec)
					}
				}
				samples = append(samples, model.SignalSample{
					BSSID:       bssid,
					SSID:        ssid,
					Channel:     n.ch,
					FreqMHz:     channelToFreqMHz(n.ch, n.band),
					RSSI:        n.rssi,
					Noise:       n.noise,
					LinkQuality: rfmath.RSSIToQuality(n.rssi),
					SourceNode:  sourceNode,
				})
			}

			if len(samples) > 0 {
				return chosenIface, samples
			}
		}
	}
	return chosenIface, samples
}

func isMacRedacted(s string) bool {
	low := strings.ToLower(strings.TrimSpace(s))
	return low == "" || low == "<redacted>" || low == "redacted" || low == "(null)"
}

func parseSignalNoise(raw string) (float64, float64, bool) {
	parts := strings.Split(raw, "/")
	if len(parts) < 2 {
		return 0, -95, false
	}
	f1 := strings.Fields(parts[0])
	if len(f1) == 0 {
		return 0, -95, false
	}
	rssi, err := strconv.ParseFloat(f1[0], 64)
	if err != nil || rssi == 0 || rssi < -110 || rssi > -5 {
		return 0, -95, false
	}
	noise := -95.0
	f2 := strings.Fields(parts[1])
	if len(f2) > 0 {
		if nv, err := strconv.ParseFloat(f2[0], 64); err == nil {
			noise = nv
		}
	}
	return rssi, noise, true
}

func parseMacChannelSpec(raw string) (int, string, string) {
	fields := strings.Fields(raw)
	ch := 0
	if len(fields) > 0 {
		ch, _ = strconv.Atoi(fields[0])
	}
	band := "2.4GHz"
	if strings.Contains(raw, "6GHz") {
		band = "6GHz"
	} else if strings.Contains(raw, "5GHz") || ch > 14 {
		band = "5GHz"
	}
	width := "20MHz"
	switch {
	case strings.Contains(raw, "160MHz"):
		width = "160MHz"
	case strings.Contains(raw, "80MHz"):
		width = "80MHz"
	case strings.Contains(raw, "40MHz"):
		width = "40MHz"
	}
	return ch, band, width
}

func channelToFreqMHz(ch int, band string) int {
	if ch <= 0 {
		return 0
	}
	if strings.Contains(band, "6GHz") {
		return 5950 + ch*5
	}
	if strings.Contains(band, "5GHz") || ch > 14 {
		return 5000 + ch*5
	}
	if ch == 14 {
		return 2484
	}
	return 2407 + ch*5
}

func shortMacSecurity(raw string) string {
	low := strings.ToLower(raw)
	switch {
	case strings.Contains(low, "wpa3"):
		return "WPA3"
	case strings.Contains(low, "wpa2"):
		return "WPA2"
	case strings.Contains(low, "wpa"):
		return "WPA"
	case strings.Contains(low, "none") || strings.Contains(low, "open"):
		return "Open"
	default:
		return "WiFi"
	}
}
