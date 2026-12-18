package capture

import (
	"context"
	"encoding/json"
	"fmt"
	"math"
	"runtime"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"

	"wavemap/internal/model"
	"wavemap/internal/rfmath"
)

const (
	macOSIfacesCacheTTL       = 15 * time.Second
	maxRedactedSlotsPerBucket = 64
	maxRedactedTotalSlots     = 512
	maxRedactedPairs          = 4096
)

var (
	macOSIfacesCacheMu sync.Mutex
	macOSIfacesCache   []string
	macOSIfacesCacheAt time.Time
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

// NewMacOSWifiSource creates a MacOS Wi-Fi scanner.
func NewMacOSWifiSource(iface string, pollInterval time.Duration) *MacOSWifiSource {
	if pollInterval <= 0 {
		pollInterval = 3 * time.Second
	}
	return &MacOSWifiSource{
		iface:        strings.TrimSpace(iface),
		pollInterval: pollInterval,
		msg:          "initializing MacOS Wi-Fi scanner",
	}
}

func (s *MacOSWifiSource) Mode() model.SourceMode { return model.SourceMacOSWifi }
func (s *MacOSWifiSource) InterfaceName() string {
	s.mu.RLock()
	defer s.mu.RUnlock()
	if s.iface != "" {
		return s.iface
	}
	return "auto"
}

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

// MacHardwarePort represents a hardware port reported by `networksetup -listallhardwareports`.
type MacHardwarePort struct {
	PortName string
	Device   string
	IsWiFi   bool
}

func hasASCIIWord(lower, word string) bool {
	parts := strings.FieldsFunc(lower, func(r rune) bool {
		return !((r >= 'a' && r <= 'z') || (r >= '0' && r <= '9'))
	})
	for _, p := range parts {
		if p == word {
			return true
		}
	}
	return false
}

func isMacOSWiFiPort(portName, device string) bool {
	dev := strings.ToLower(strings.TrimSpace(device))
	if dev == "" ||
		strings.HasPrefix(dev, "awdl") ||
		strings.HasPrefix(dev, "llw") ||
		strings.HasPrefix(dev, "bridge") ||
		strings.HasPrefix(dev, "utun") ||
		strings.HasPrefix(dev, "lo") ||
		strings.HasPrefix(dev, "anpi") ||
		strings.HasPrefix(dev, "ap") {
		return false
	}
	low := strings.ToLower(portName)
	looksWiFi := strings.Contains(low, "wi-fi") ||
		strings.Contains(low, "wifi") ||
		strings.Contains(low, "airport") ||
		strings.Contains(low, "802.11") ||
		strings.Contains(low, "wireless lan") ||
		hasASCIIWord(low, "wlan")
	looksWiredOrVirtual := strings.Contains(low, "ethernet") ||
		(hasASCIIWord(low, "lan") && !strings.Contains(low, "wireless lan")) ||
		strings.Contains(low, "thunderbolt") ||
		strings.Contains(low, "bridge") ||
		strings.Contains(low, "bluetooth") ||
		strings.Contains(low, "firewire") ||
		strings.Contains(low, "modem") ||
		hasASCIIWord(low, "vpn")
	return looksWiFi && !looksWiredOrVirtual
}

// ParseMacOSHardwarePorts parses `networksetup -listallhardwareports` into structured ports.
func ParseMacOSHardwarePorts(raw string) []MacHardwarePort {
	var ports []MacHardwarePort
	curPort := ""
	for _, line := range strings.Split(raw, "\n") {
		t := strings.TrimSpace(line)
		if strings.HasPrefix(t, "Hardware Port:") {
			curPort = strings.TrimSpace(strings.TrimPrefix(t, "Hardware Port:"))
		} else if curPort != "" && strings.HasPrefix(t, "Device:") {
			dev := strings.TrimSpace(strings.TrimPrefix(t, "Device:"))
			if dev != "" {
				ports = append(ports, MacHardwarePort{
					PortName: curPort,
					Device:   dev,
					IsWiFi:   isMacOSWiFiPort(curPort, dev),
				})
			}
			curPort = ""
		}
	}
	return ports
}

// ValidateMacOSWiFiInterfaceWith verifies that the requested (or auto-selected) MacOS interface is Wi-Fi, not Ethernet.
func ValidateMacOSWiFiInterfaceWith(requested string, ports []MacHardwarePort) (string, error) {
	req := strings.TrimSpace(requested)
	var wifiIfaces []string
	for _, p := range ports {
		if p.IsWiFi {
			wifiIfaces = append(wifiIfaces, p.Device)
		}
	}
	availHint := "none detected"
	if len(wifiIfaces) > 0 {
		availHint = strings.Join(wifiIfaces, ", ")
	}
	if req == "" || strings.EqualFold(req, "auto") {
		if len(wifiIfaces) > 0 {
			return wifiIfaces[0], nil
		}
		return "", fmt.Errorf("no Wi-Fi interface detected on MacOS (Ethernet interfaces are not supported for Wi-Fi scanning)")
	}
	if !IsValidInterfaceName(req) {
		return "", fmt.Errorf("invalid Wi-Fi interface name")
	}
	for _, w := range wifiIfaces {
		if w == req {
			return req, nil
		}
	}
	for _, p := range ports {
		if p.Device == req {
			return "", fmt.Errorf("interface '%s' is not Wi-Fi (%s); select a Wi-Fi interface instead (detected Wi-Fi: %s)", req, p.PortName, availHint)
		}
	}
	return "", fmt.Errorf("interface '%s' is not a MacOS Wi-Fi interface (detected Wi-Fi: %s)", req, availHint)
}

func listMacOSHardwarePorts() []MacHardwarePort {
	if runtime.GOOS != "darwin" {
		return nil
	}
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	out, _, err := runBoundedCommand(ctx, "/usr/sbin/networksetup", "-listallhardwareports")
	if err != nil {
		return nil
	}
	return ParseMacOSHardwarePorts(string(out))
}

// DetectMacOSWirelessInterfaces returns verified Wi-Fi device names on MacOS (excluding Ethernet/Thunderbolt/bridges).
// Results are cached for 15 seconds so high-rate telemetry ticks do not repeatedly fork networksetup.
func DetectMacOSWirelessInterfaces() []string {
	if runtime.GOOS != "darwin" {
		return nil
	}
	macOSIfacesCacheMu.Lock()
	if !macOSIfacesCacheAt.IsZero() && time.Since(macOSIfacesCacheAt) < macOSIfacesCacheTTL {
		out := append([]string(nil), macOSIfacesCache...)
		macOSIfacesCacheMu.Unlock()
		return out
	}
	macOSIfacesCacheMu.Unlock()

	var ifaces []string
	for _, p := range listMacOSHardwarePorts() {
		if p.IsWiFi && IsValidInterfaceName(p.Device) {
			ifaces = append(ifaces, p.Device)
		}
	}
	macOSIfacesCacheMu.Lock()
	macOSIfacesCache = append([]string(nil), ifaces...)
	macOSIfacesCacheAt = time.Now()
	macOSIfacesCacheMu.Unlock()
	return ifaces
}

// ValidateMacOSWiFiInterface ensures the requested (or auto-selected) MacOS interface is Wi-Fi and not Ethernet.
func ValidateMacOSWiFiInterface(requested string) (string, error) {
	if runtime.GOOS != "darwin" {
		return "", fmt.Errorf("macos_wifi requires MacOS (current OS: %s)", runtime.GOOS)
	}
	return ValidateMacOSWiFiInterfaceWith(requested, listMacOSHardwarePorts())
}

// SSIDMetadata exposes known/connected SSIDs and redaction status on MacOS.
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
	if iface == "" || strings.EqualFold(iface, "auto") {
		detected := DetectMacOSWirelessInterfaces()
		if len(detected) == 0 {
			return nil
		}
		iface = detected[0]
	} else if !IsValidInterfaceName(iface) {
		return nil
	}
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	out, _, err := runBoundedCommand(ctx, "/usr/sbin/networksetup", "-listpreferredwirelessnetworks", iface)
	if err != nil {
		return nil
	}
	var names []string
	seen := make(map[string]bool)
	for i, line := range strings.Split(string(out), "\n") {
		if i == 0 && strings.Contains(strings.ToLower(line), "preferred networks") {
			continue
		}
		name := SanitizeUntrustedText(line, 64)
		if name == "" || isMacRedacted(name) || strings.HasPrefix(name, "AuthorizationCreate") || strings.HasPrefix(name, "Error:") {
			continue
		}
		if !seen[name] {
			seen[name] = true
			names = append(names, name)
		}
	}
	return names
}

func (s *MacOSWifiSource) Start(ctx context.Context, out chan<- model.SignalFrame) error {
	if runtime.GOOS != "darwin" {
		s.setStatus(false, fmt.Sprintf("macos_wifi requires MacOS (current OS: %s); switch to Linux iw or Simulator mode", runtime.GOOS))
		<-ctx.Done()
		return nil
	}

	validIface, err := ValidateMacOSWiFiInterface(s.iface)
	if err != nil {
		s.setStatus(false, err.Error())
		<-ctx.Done()
		return nil
	}
	s.mu.Lock()
	s.iface = validIface
	s.mu.Unlock()

	known := ListMacOSPreferredSSIDs(validIface)
	s.mu.Lock()
	s.knownSSIDs = known
	if len(known) > 0 {
		s.connectedSSID = known[0]
	}
	s.mu.Unlock()

	s.setStatus(true, fmt.Sprintf("scanning MacOS Wi-Fi on %s via system_profiler", validIface))

	matcher := NewRedactedAPMatcher()
	runScan := func() {
		cmdCtx, cancel := context.WithTimeout(ctx, 10*time.Second)
		defer cancel()
		raw, _, err := runBoundedCommand(cmdCtx, "/usr/sbin/system_profiler", "SPAirPortDataType", "-json")
		if err != nil {
			s.setStatus(false, fmt.Sprintf("system_profiler scan failed: %v", err))
			return
		}
		curIface := s.InterfaceName()
		ifaceName, samples := parseSystemProfilerJSONWithMatcher(raw, curIface, "local", matcher, time.Now())
		if len(samples) == 0 {
			s.setStatus(false, fmt.Sprintf("MacOS Wi-Fi scan returned 0 APs on %s (ensure Wi-Fi is enabled)", curIface))
			return
		}
		if ifaceName != "" {
			curIface = ifaceName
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
		s.iface = curIface
		s.healthy = true
		s.connectedSSID = connName
		s.ssidRedacted = anyRedacted
		note := ""
		if connName != "" {
			note = " | Wi-Fi: " + connName
		}
		s.msg = fmt.Sprintf("MacOS AirPort: %d APs on %s%s", len(samples), curIface, note)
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
	PHYMode     string `json:"spairport_network_phymode"`
	Security    string `json:"spairport_security_mode"`
	SignalNoise string `json:"spairport_signal_noise"`
}

// RawMacAP holds a nearby AP reading prior to persistent redacted-slot assignment.
type RawMacAP struct {
	Channel  int
	Band     string
	Width    string
	WiFiGen  string
	Security string
	SSID     string
	BSSID    string
	RSSI     float64
	Noise    float64
}

type redactedSlot struct {
	idx      int
	rssiEMA  float64
	lastSeen time.Time
}

// RedactedAPMatcher assigns stable synthetic IDs to macOS redacted APs across scans via
// nearest-RSSI matching per (channel, band, width, security) bucket and strips connected duplicates.
type RedactedAPMatcher struct {
	slots   map[string][]*redactedSlot
	nextIdx map[string]int
}

func NewRedactedAPMatcher() *RedactedAPMatcher {
	return &RedactedAPMatcher{
		slots:   make(map[string][]*redactedSlot),
		nextIdx: make(map[string]int),
	}
}

func (m *RedactedAPMatcher) Assign(raw []RawMacAP, connHint *model.SignalSample, sourceNode string, now time.Time) []model.SignalSample {
	if sourceNode == "" {
		sourceNode = "local"
	}
	var out []model.SignalSample
	var redacted []RawMacAP

	connBSSID := ""
	connRedacted := false
	if connHint != nil {
		connBSSID = strings.ToLower(strings.TrimSpace(connHint.BSSID))
		connRedacted = strings.Contains(connBSSID, ":connected")
	}

	for _, ap := range raw {
		bssid := strings.ToLower(strings.TrimSpace(ap.BSSID))
		if !isMacRedacted(bssid) {
			if connBSSID != "" && bssid == connBSSID {
				continue
			}
			ssid := strings.TrimSpace(ap.SSID)
			if isMacRedacted(ssid) {
				ssid = fmt.Sprintf("AP Ch%d (%s %s)", ap.Channel, ap.Band, ap.Security)
			}
			out = append(out, model.SignalSample{
				BSSID:       bssid,
				SSID:        ssid,
				Channel:     ap.Channel,
				FreqMHz:     channelToFreqMHz(ap.Channel, ap.Band),
				WiFiGen:     ap.WiFiGen,
				RSSI:        ap.RSSI,
				Noise:       ap.Noise,
				LinkQuality: rfmath.RSSIToQuality(ap.RSSI),
				SourceNode:  sourceNode,
			})
		} else {
			redacted = append(redacted, ap)
		}
	}

	if connRedacted && connHint != nil && connHint.Channel > 0 {
		connBand := rfmath.BandFromFreqChannel(connHint.FreqMHz, connHint.Channel)
		bestIdx := -1
		bestDiff := 8.0
		for i, ap := range redacted {
			if ap.Channel != connHint.Channel {
				continue
			}
			if ap.Band != "" && ap.Band != connBand {
				continue
			}
			diff := ap.RSSI - connHint.RSSI
			if diff < 0 {
				diff = -diff
			}
			if diff <= bestDiff {
				bestDiff = diff
				bestIdx = i
			}
		}
		if bestIdx >= 0 {
			redacted = append(redacted[:bestIdx], redacted[bestIdx+1:]...)
		}
	}

	for gkey, slots := range m.slots {
		kept := slots[:0]
		for _, sl := range slots {
			if now.Sub(sl.lastSeen) <= 45*time.Second {
				kept = append(kept, sl)
			}
		}
		if len(kept) == 0 {
			delete(m.slots, gkey)
			delete(m.nextIdx, gkey)
		} else {
			m.slots[gkey] = kept
		}
	}

	grouped := make(map[string][]RawMacAP)
	var keys []string
	for _, ap := range redacted {
		gkey := strings.ToLower(fmt.Sprintf("ch%d-%s-%s-%s", ap.Channel, ap.Band, ap.Width, ap.Security))
		if _, ok := grouped[gkey]; !ok {
			keys = append(keys, gkey)
		}
		grouped[gkey] = append(grouped[gkey], ap)
	}
	sort.Strings(keys)

	type pair struct {
		oi   int
		si   int
		diff float64
	}

	totalSlots := 0
	for _, sl := range m.slots {
		totalSlots += len(sl)
	}
	for _, gkey := range keys {
		obs := grouped[gkey]
		sort.Slice(obs, func(i, j int) bool { return obs[i].RSSI > obs[j].RSSI })
		if len(obs) > maxRedactedSlotsPerBucket {
			obs = obs[:maxRedactedSlotsPerBucket]
		}
		slots := m.slots[gkey]

		var pairs []pair
	pairLoop:
		for oi, ap := range obs {
			for si, sl := range slots {
				if len(pairs) >= maxRedactedPairs {
					break pairLoop
				}
				d := ap.RSSI - sl.rssiEMA
				if d < 0 {
					d = -d
				}
				if d <= 12.0 {
					pairs = append(pairs, pair{oi: oi, si: si, diff: d})
				}
			}
		}
		sort.Slice(pairs, func(i, j int) bool { return pairs[i].diff < pairs[j].diff })

		obsIdx := make([]int, len(obs))
		slotUsed := make([]bool, len(slots))
		for _, pr := range pairs {
			if obsIdx[pr.oi] == 0 && !slotUsed[pr.si] {
				obsIdx[pr.oi] = slots[pr.si].idx
				slotUsed[pr.si] = true
				slots[pr.si].rssiEMA = 0.75*slots[pr.si].rssiEMA + 0.25*obs[pr.oi].RSSI
				slots[pr.si].lastSeen = now
			}
		}

		for oi, ap := range obs {
			idx := obsIdx[oi]
			if idx == 0 {
				if totalSlots >= maxRedactedTotalSlots && len(slots) < maxRedactedSlotsPerBucket {
					idx = oi + 1
				} else {
					if len(slots) >= maxRedactedSlotsPerBucket {
						oldestI := 0
						for si := 1; si < len(slots); si++ {
							if slots[si].lastSeen.Before(slots[oldestI].lastSeen) {
								oldestI = si
							}
						}
						slots = append(slots[:oldestI], slots[oldestI+1:]...)
						if totalSlots > 0 {
							totalSlots--
						}
					}
					m.nextIdx[gkey]++
					idx = m.nextIdx[gkey]
					slots = append(slots, &redactedSlot{idx: idx, rssiEMA: ap.RSSI, lastSeen: now})
					totalSlots++
				}
			}
			bssid := fmt.Sprintf("mac:%s:%d", gkey, idx)
			ssid := strings.TrimSpace(ap.SSID)
			if isMacRedacted(ssid) {
				if idx > 1 {
					ssid = fmt.Sprintf("AP Ch%d (%s %s) #%d", ap.Channel, ap.Band, ap.Security, idx)
				} else {
					ssid = fmt.Sprintf("AP Ch%d (%s %s)", ap.Channel, ap.Band, ap.Security)
				}
			}
			out = append(out, model.SignalSample{
				BSSID:       bssid,
				SSID:        ssid,
				Channel:     ap.Channel,
				FreqMHz:     channelToFreqMHz(ap.Channel, ap.Band),
				WiFiGen:     ap.WiFiGen,
				RSSI:        ap.RSSI,
				Noise:       ap.Noise,
				LinkQuality: rfmath.RSSIToQuality(ap.RSSI),
				SourceNode:  sourceNode,
			})
		}
		m.slots[gkey] = slots
	}
	return out
}

// ParseSystemProfilerJSON parses `system_profiler SPAirPortDataType -json` into SignalSample slices.
func ParseSystemProfilerJSON(raw []byte, filterIface string, sourceNode string) (string, []model.SignalSample) {
	return parseSystemProfilerJSONWithMatcher(raw, filterIface, sourceNode, NewRedactedAPMatcher(), time.Now())
}

func parseSystemProfilerJSONWithMatcher(raw []byte, filterIface string, sourceNode string, matcher *RedactedAPMatcher, now time.Time) (string, []model.SignalSample) {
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
			if filterIface != "" && !strings.EqualFold(filterIface, "auto") && iface.Name != filterIface {
				continue
			}
			chosenIface = iface.Name

			var connSample *model.SignalSample
			if iface.Current != nil {
				if rssi, noise, ok := parseSignalNoise(iface.Current.SignalNoise); ok {
					ch, band, _ := parseMacChannelSpec(iface.Current.Channel)
					freq := channelToFreqMHz(ch, band)
					wifiGen := parseMacPHYMode(iface.Current.PHYMode, band)
					bssid := strings.ToLower(SanitizeUntrustedText(iface.Current.BSSID, 64))
					if isMacRedacted(bssid) {
						bssid = fmt.Sprintf("mac:%s:connected:%s:ch%d", iface.Name, macBandTag(band), ch)
					}
					ssid := SanitizeUntrustedText(iface.Current.Name, 64)
					if isMacRedacted(ssid) {
						ssid = fmt.Sprintf("Connected AP (Ch%d %s)", ch, band)
					} else {
						ssid += " (connected)"
					}
					cs := model.SignalSample{
						BSSID:       bssid,
						SSID:        ssid,
						Channel:     ch,
						FreqMHz:     freq,
						WiFiGen:     wifiGen,
						RSSI:        rssi,
						Noise:       noise,
						LinkQuality: rfmath.RSSIToQuality(rssi),
						SourceNode:  sourceNode,
					}
					connSample = &cs
					samples = append(samples, cs)
				}
			}

			var others []RawMacAP
			for _, n := range iface.Others {
				if len(others) >= 512 {
					break
				}
				rssi, noise, ok := parseSignalNoise(n.SignalNoise)
				if !ok {
					continue
				}
				ch, band, width := parseMacChannelSpec(n.Channel)
				others = append(others, RawMacAP{
					Channel:  ch,
					Band:     band,
					Width:    width,
					WiFiGen:  parseMacPHYMode(n.PHYMode, band),
					Security: shortMacSecurity(n.Security),
					SSID:     SanitizeUntrustedText(n.Name, 64),
					BSSID:    strings.ToLower(SanitizeUntrustedText(n.BSSID, 64)),
					RSSI:     rssi,
					Noise:    noise,
				})
			}
			samples = append(samples, matcher.Assign(others, connSample, sourceNode, now)...)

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
	if err != nil || math.IsNaN(rssi) || math.IsInf(rssi, 0) || rssi == 0 || rssi < -110 || rssi > -5 {
		return 0, -95, false
	}
	noise := -95.0
	f2 := strings.Fields(parts[1])
	if len(f2) > 0 {
		if nv, err := strconv.ParseFloat(f2[0], 64); err == nil && !math.IsNaN(nv) && !math.IsInf(nv, 0) && nv != 0 && nv >= -120 && nv <= -10 {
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
	case strings.Contains(raw, "320MHz"):
		width = "320MHz"
	case strings.Contains(raw, "160MHz"):
		width = "160MHz"
	case strings.Contains(raw, "80MHz"):
		width = "80MHz"
	case strings.Contains(raw, "40MHz"):
		width = "40MHz"
	}
	return ch, band, width
}

func macBandTag(band string) string {
	switch {
	case strings.Contains(band, "6GHz"):
		return "6g"
	case strings.Contains(band, "5GHz"):
		return "5g"
	default:
		return "2g"
	}
}

func parseMacPHYMode(raw, band string) string {
	low := strings.ToLower(strings.TrimSpace(raw))
	if low == "" || low == "none" {
		return ""
	}
	hasTok := func(tok string) bool {
		parts := strings.FieldsFunc(low, func(r rune) bool {
			return !((r >= 'a' && r <= 'z') || (r >= '0' && r <= '9'))
		})
		for _, p := range parts {
			if p == tok || strings.HasSuffix(p, "11"+tok) {
				return true
			}
		}
		return false
	}
	has80211 := strings.Contains(low, "802.11") || strings.Contains(low, "11")
	is24G := strings.Contains(band, "2.4") || strings.Contains(band, "2GHz")
	is5G := strings.Contains(band, "5GHz") || strings.Contains(band, "5g")
	is6G := strings.Contains(band, "6GHz") || strings.Contains(band, "6g")

	switch {
	case hasTok("bn") || hasTok("uhr") || strings.Contains(low, "wi-fi 8") || strings.Contains(low, "wifi 8"):
		return "Wi-Fi 8"
	case hasTok("be") || hasTok("eht") || strings.Contains(low, "wi-fi 7") || strings.Contains(low, "wifi 7"):
		return "Wi-Fi 7"
	case hasTok("ax") || strings.Contains(low, "wi-fi 6") || strings.Contains(low, "wifi 6"):
		if is6G {
			return "Wi-Fi 6E"
		}
		return "Wi-Fi 6"
	case hasTok("ac") || strings.Contains(low, "wi-fi 5") || strings.Contains(low, "wifi 5"):
		// IEEE 802.11ac (Wi-Fi 5) is strictly 5 GHz; 2.4 GHz vendor VHT/TurboQAM APs are Wi-Fi 4.
		if is24G {
			return "Wi-Fi 4"
		}
		return "Wi-Fi 5"
	case (has80211 && hasTok("n")) || strings.Contains(low, "wi-fi 4") || strings.Contains(low, "wifi 4"):
		return "Wi-Fi 4"
	case strings.Contains(low, "wi-fi 3") || strings.Contains(low, "wifi 3"):
		return "Wi-Fi 3"
	case strings.Contains(low, "wi-fi 2") || strings.Contains(low, "wifi 2"):
		return "Wi-Fi 2"
	case strings.Contains(low, "wi-fi 1") || strings.Contains(low, "wifi 1"):
		return "Wi-Fi 1"
	case has80211:
		if is5G {
			if hasTok("a") || hasTok("g") {
				return "Wi-Fi 2"
			}
			return ""
		}
		if hasTok("g") {
			return "Wi-Fi 3"
		}
		if !is24G && hasTok("a") {
			return "Wi-Fi 2"
		}
		if hasTok("b") {
			return "Wi-Fi 1"
		}
		if hasTok("a") {
			return "Wi-Fi 2"
		}
		return ""
	default:
		return ""
	}
}

func channelToFreqMHz(ch int, band string) int {
	if ch <= 0 {
		return 0
	}
	if strings.Contains(band, "6GHz") {
		if ch == 2 {
			return 5935
		}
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
