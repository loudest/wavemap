package capture

import (
	"context"
	"errors"
	"fmt"
	"math"
	"os/exec"
	"regexp"
	"runtime"
	"strconv"
	"strings"
	"sync"
	"time"

	"wavemap/internal/model"
	"wavemap/internal/rfmath"
)

var (
	iwBSSHeaderRe = regexp.MustCompile(`^BSS\s+([0-9a-fA-F:]{17})`)
	iwFreqRe      = regexp.MustCompile(`^\s*freq:\s+(\d+(?:\.\d+)?)`)
	iwSignalRe    = regexp.MustCompile(`^\s*signal:\s+(-?\d+(?:\.\d+)?)\s*dBm`)
	iwSSIDRe      = regexp.MustCompile(`^\s*SSID:\s*(.*)$`)
	iwDSChanRe    = regexp.MustCompile(`^\s*DS Parameter set:\s*channel\s+(\d+)`)
	iwLinkConnRe  = regexp.MustCompile(`Connected to\s+([0-9a-fA-F:]{17})`)
)

// LinuxIWSource collects Wi-Fi AP RSSI measurements on Ubuntu/Linux using `iw` (with `nmcli` fallback).
type LinuxIWSource struct {
	iface        string
	pollInterval time.Duration
	scanInterval time.Duration

	mu      sync.RWMutex
	healthy bool
	msg     string
}

// NewLinuxIWSource creates a Linux iw/nmcli Wi-Fi scanner.
func NewLinuxIWSource(iface string, pollInterval time.Duration) *LinuxIWSource {
	if pollInterval <= 0 {
		pollInterval = 250 * time.Millisecond
	}
	if iface == "" {
		if detected := DetectLinuxWirelessInterfaces(); len(detected) > 0 {
			iface = detected[0]
		} else {
			iface = "wlan0"
		}
	}
	return &LinuxIWSource{
		iface:        iface,
		pollInterval: pollInterval,
		scanInterval: 2500 * time.Millisecond,
		msg:          "initializing Linux iw scanner",
	}
}

func (s *LinuxIWSource) Mode() model.SourceMode { return model.SourceLinuxIW }
func (s *LinuxIWSource) InterfaceName() string  { return s.iface }

func (s *LinuxIWSource) Status() (bool, string) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	return s.healthy, s.msg
}

func (s *LinuxIWSource) setStatus(ok bool, msg string) {
	s.mu.Lock()
	s.healthy = ok
	s.msg = msg
	s.mu.Unlock()
}

func (s *LinuxIWSource) Start(ctx context.Context, out chan<- model.SignalFrame) error {
	if runtime.GOOS != "linux" {
		s.setStatus(false, fmt.Sprintf("linux_iw requires Linux (current OS: %s); switch to Simulator or UDP CSI mode", runtime.GOOS))
		<-ctx.Done()
		return nil
	}

	iwPath, iwErr := exec.LookPath("iw")
	nmcliPath, nmcliErr := exec.LookPath("nmcli")
	if iwErr != nil && nmcliErr != nil {
		s.setStatus(false, "neither 'iw' nor 'nmcli' found; install with: sudo apt install iw")
		<-ctx.Done()
		return nil
	}

	s.setStatus(true, fmt.Sprintf("scanning interface %s", s.iface))

	ticker := time.NewTicker(s.pollInterval)
	defer ticker.Stop()

	type bgScanState struct {
		mu      sync.Mutex
		seq     uint64
		samples []model.SignalSample
		err     error
	}

	bg := &bgScanState{}
	if seed := s.seedCachedScan(ctx, iwPath, iwErr == nil, nmcliPath, nmcliErr == nil); len(seed) > 0 {
		bg.samples = seed
		bg.seq = 1
	}

	// Run active rescans asynchronously so 4 Hz connected-link polling never stalls.
	go func() {
		iwActivePermitted := iwErr == nil
		for {
			if ctx.Err() != nil {
				return
			}
			samples, err := s.activeScan(ctx, iwPath, iwErr == nil, nmcliPath, nmcliErr == nil, &iwActivePermitted)
			bg.mu.Lock()
			if err == nil && len(samples) > 0 {
				bg.samples = samples
				bg.seq++
				bg.err = nil
			} else if err != nil {
				bg.err = err
			}
			bg.mu.Unlock()

			select {
			case <-ctx.Done():
				return
			case <-time.After(3500 * time.Millisecond):
			}
		}
	}()

	var (
		lastEmittedSeq uint64
		knownAPCount   int
	)

	for {
		select {
		case <-ctx.Done():
			return nil
		case now := <-ticker.C:
			var (
				freshScan []model.SignalSample
				scanErr   error
			)
			bg.mu.Lock()
			knownAPCount = len(bg.samples)
			if bg.seq != lastEmittedSeq && len(bg.samples) > 0 {
				freshScan = make([]model.SignalSample, len(bg.samples))
				copy(freshScan, bg.samples)
				lastEmittedSeq = bg.seq
			}
			scanErr = bg.err
			bg.mu.Unlock()

			// Only emit scanned neighbor APs when a fresh scan completes so their rolling
			// windows see genuine RF updates instead of repeated stale copies every 250ms.
			frameSamples := freshScan
			hasLiveLink := false

			if iwErr == nil {
				if linkSample, err := s.pollIWLink(ctx, iwPath); err == nil {
					hasLiveLink = true
					cleanSSID := ""
					if !isPlaceholderSSID(linkSample.SSID) {
						cleanSSID = linkSample.SSID
					} else {
						for _, existing := range frameSamples {
							if strings.EqualFold(existing.BSSID, linkSample.BSSID) && !isPlaceholderSSID(existing.SSID) {
								cleanSSID = existing.SSID
								break
							}
						}
					}
					if cleanSSID != "" {
						if !strings.Contains(strings.ToLower(cleanSSID), "(connected)") {
							linkSample.SSID = cleanSSID + " (connected)"
						} else {
							linkSample.SSID = cleanSSID
						}
					}

					filtered := make([]model.SignalSample, 0, len(frameSamples)+1)
					filtered = append(filtered, linkSample)
					for _, existing := range frameSamples {
						if !strings.EqualFold(existing.BSSID, linkSample.BSSID) {
							filtered = append(filtered, existing)
						}
					}
					frameSamples = filtered

					totalAPs := knownAPCount
					if len(frameSamples) > totalAPs {
						totalAPs = len(frameSamples)
					}
					s.setStatus(true, fmt.Sprintf("live link + %d APs on %s", totalAPs, s.iface))
				}
			}

			if !hasLiveLink {
				if knownAPCount > 0 {
					s.setStatus(true, fmt.Sprintf("capturing %d APs on %s", knownAPCount, s.iface))
				} else if scanErr != nil {
					s.setStatus(false, scanErr.Error())
				}
			}

			if len(frameSamples) == 0 {
				continue
			}

			frame := model.SignalFrame{
				Timestamp:  now,
				SourceMode: model.SourceLinuxIW,
				Interface:  s.iface,
				Samples:    frameSamples,
			}
			select {
			case out <- frame:
			case <-ctx.Done():
				return nil
			}
		}
	}
}

func (s *LinuxIWSource) seedCachedScan(ctx context.Context, iwPath string, hasIW bool, nmcliPath string, hasNMCLI bool) []model.SignalSample {
	// When iw is available, keep all RSSI values in true kernel dBm rather than mixing
	// with nmcli's 0..100% synthetic dBm conversion (which creates false 5-10 dB jumps).
	if hasIW {
		if samples, err := s.scanIWDump(ctx, iwPath); err == nil {
			return samples
		}
	}
	if hasNMCLI {
		if samples, err := s.scanWithNMCLI(ctx, nmcliPath, false); err == nil && len(samples) > 0 {
			return samples
		}
	}
	return nil
}

func (s *LinuxIWSource) activeScan(ctx context.Context, iwPath string, hasIW bool, nmcliPath string, hasNMCLI bool, iwActivePermitted *bool) ([]model.SignalSample, error) {
	if hasIW && *iwActivePermitted {
		cmdCtx, cancel := context.WithTimeout(ctx, 4*time.Second)
		out, err := exec.CommandContext(cmdCtx, iwPath, "dev", s.iface, "scan").CombinedOutput()
		cancel()
		if err == nil {
			samples := ParseIWScan(string(out), "local")
			if len(samples) > 0 {
				return samples, nil
			}
		} else {
			low := strings.ToLower(string(out))
			if strings.Contains(low, "operation not permitted") || strings.Contains(low, "permission denied") {
				*iwActivePermitted = false
			}
		}
	}

	if hasNMCLI {
		if nmSamples, err := s.scanWithNMCLI(ctx, nmcliPath, true); err == nil {
			if hasIW {
				if iwSamples, iwErr := s.scanIWDump(ctx, iwPath); iwErr == nil && len(iwSamples) > 0 {
					nmSSIDs := make(map[string]string, len(nmSamples))
					for _, sm := range nmSamples {
						if !isPlaceholderSSID(sm.SSID) {
							nmSSIDs[strings.ToLower(sm.BSSID)] = sm.SSID
						}
					}
					for i := range iwSamples {
						if isPlaceholderSSID(iwSamples[i].SSID) {
							if real, ok := nmSSIDs[strings.ToLower(iwSamples[i].BSSID)]; ok {
								iwSamples[i].SSID = real
							}
						}
					}
					return iwSamples, nil
				}
			}
			if len(nmSamples) > 0 {
				return nmSamples, nil
			}
		}
	}

	if hasIW {
		dump, err := s.scanIWDump(ctx, iwPath)
		if err == nil && len(dump) > 0 {
			return dump, nil
		}
	}

	return nil, fmt.Errorf("iw/nmcli scan returned no APs on %s (tip: run sudo setcap cap_net_admin,cap_net_raw+eip ./wavemap)", s.iface)
}

func (s *LinuxIWSource) scanIWDump(ctx context.Context, iwPath string) ([]model.SignalSample, error) {
	cmdCtx, cancel := context.WithTimeout(ctx, 2*time.Second)
	defer cancel()
	out, err := exec.CommandContext(cmdCtx, iwPath, "dev", s.iface, "scan", "dump").CombinedOutput()
	if err != nil {
		return nil, fmt.Errorf("iw scan dump failed on %s (%v): %s", s.iface, err, strings.TrimSpace(string(out)))
	}
	return ParseIWScan(string(out), "local"), nil
}

func (s *LinuxIWSource) pollIWLink(ctx context.Context, iwPath string) (model.SignalSample, error) {
	cmdCtx, cancel := context.WithTimeout(ctx, 1*time.Second)
	defer cancel()
	out, err := exec.CommandContext(cmdCtx, iwPath, "dev", s.iface, "link").CombinedOutput()
	if err != nil {
		return model.SignalSample{}, err
	}
	return ParseIWLink(string(out), "local")
}

func (s *LinuxIWSource) scanWithNMCLI(ctx context.Context, nmcliPath string, rescan bool) ([]model.SignalSample, error) {
	timeout := 3 * time.Second
	rescanArg := "no"
	if rescan {
		timeout = 8 * time.Second
		rescanArg = "yes"
	}
	cmdCtx, cancel := context.WithTimeout(ctx, timeout)
	defer cancel()
	out, err := exec.CommandContext(cmdCtx, nmcliPath, "-t", "-e", "no", "-f", "BSSID,SSID,CHAN,FREQ,SIGNAL", "dev", "wifi", "list", "ifname", s.iface, "--rescan", rescanArg).CombinedOutput()
	if err != nil {
		return nil, err
	}
	return ParseNMCLI(string(out), "local"), nil
}

// ParseIWScan parses output from `iw dev <iface> scan` or `iw dev <iface> scan dump`.
func ParseIWScan(raw string, sourceNode string) []model.SignalSample {
	if sourceNode == "" {
		sourceNode = "local"
	}
	lines := strings.Split(raw, "\n")
	var (
		samples []model.SignalSample
		cur     *model.SignalSample
		hasRSSI bool
	)

	flush := func() {
		if cur != nil && cur.BSSID != "" && hasRSSI {
			if cur.Channel == 0 && cur.FreqMHz > 0 {
				cur.Channel = rfmath.FreqMHzToChannel(cur.FreqMHz)
			}
			if cur.SSID == "" {
				cur.SSID = "<hidden>"
			}
			cur.Noise = -95
			cur.LinkQuality = rfmath.RSSIToQuality(cur.RSSI)
			samples = append(samples, *cur)
		}
	}

	for _, line := range lines {
		if m := iwBSSHeaderRe.FindStringSubmatch(line); m != nil {
			flush()
			cur = &model.SignalSample{
				BSSID:      strings.ToLower(m[1]),
				SourceNode: sourceNode,
			}
			hasRSSI = false
			continue
		}
		if cur == nil {
			continue
		}
		if m := iwFreqRe.FindStringSubmatch(line); m != nil {
			if v, err := strconv.ParseFloat(m[1], 64); err == nil {
				cur.FreqMHz = int(math.Round(v))
			}
		} else if m := iwSignalRe.FindStringSubmatch(line); m != nil {
			if v, err := strconv.ParseFloat(m[1], 64); err == nil {
				cur.RSSI = v
				hasRSSI = true
			}
		} else if m := iwSSIDRe.FindStringSubmatch(line); m != nil {
			cur.SSID = strings.TrimSpace(m[1])
		} else if m := iwDSChanRe.FindStringSubmatch(line); m != nil {
			if v, err := strconv.Atoi(m[1]); err == nil {
				cur.Channel = v
			}
		}
	}
	flush()
	return dedupSamples(samples)
}

// ParseIWLink parses output from `iw dev <iface> link`.
func ParseIWLink(raw string, sourceNode string) (model.SignalSample, error) {
	if sourceNode == "" {
		sourceNode = "local"
	}
	if strings.Contains(raw, "Not connected.") {
		return model.SignalSample{}, errors.New("interface not connected to an AP")
	}
	var sample model.SignalSample
	sample.SourceNode = sourceNode
	sample.Noise = -95
	hasRSSI := false

	for _, line := range strings.Split(raw, "\n") {
		if m := iwLinkConnRe.FindStringSubmatch(line); m != nil {
			sample.BSSID = strings.ToLower(m[1])
		} else if m := iwSSIDRe.FindStringSubmatch(line); m != nil {
			sample.SSID = strings.TrimSpace(m[1])
		} else if m := iwFreqRe.FindStringSubmatch(line); m != nil {
			if v, err := strconv.ParseFloat(m[1], 64); err == nil {
				freqInt := int(math.Round(v))
				sample.FreqMHz = freqInt
				sample.Channel = rfmath.FreqMHzToChannel(freqInt)
			}
		} else if m := iwSignalRe.FindStringSubmatch(line); m != nil {
			if v, err := strconv.ParseFloat(m[1], 64); err == nil {
				sample.RSSI = v
				hasRSSI = true
			}
		}
	}
	if sample.BSSID == "" || !hasRSSI {
		return model.SignalSample{}, errors.New("incomplete iw link output")
	}
	if sample.SSID == "" {
		sample.SSID = "<connected>"
	}
	sample.LinkQuality = rfmath.RSSIToQuality(sample.RSSI)
	return sample, nil
}

// ParseNMCLI parses output from `nmcli -t -e no -f BSSID,SSID,CHAN,FREQ,SIGNAL dev wifi list`.
func ParseNMCLI(raw string, sourceNode string) []model.SignalSample {
	if sourceNode == "" {
		sourceNode = "local"
	}
	var samples []model.SignalSample
	for _, line := range strings.Split(raw, "\n") {
		line = strings.TrimSpace(line)
		if line == "" {
			continue
		}
		// BSSID contains 5 colons (17 chars), so extract it first.
		if len(line) < 18 {
			continue
		}
		bssid := strings.ToLower(line[:17])
		if line[17] != ':' {
			continue
		}
		rest := strings.Split(line[18:], ":")
		if len(rest) < 4 {
			continue
		}
		// SSID might contain colons, so read numeric fields from the end.
		n := len(rest)
		sigPct, err := strconv.ParseFloat(strings.TrimSpace(rest[n-1]), 64)
		if err != nil {
			continue
		}
		freqStr := strings.Fields(rest[n-2])
		freq := 0
		if len(freqStr) > 0 {
			freq, _ = strconv.Atoi(freqStr[0])
		}
		ch, _ := strconv.Atoi(strings.TrimSpace(rest[n-3]))
		ssid := strings.Join(rest[:n-3], ":")
		if ssid == "" {
			ssid = "<hidden>"
		}
		// Convert NetworkManager 0..100 signal percent to approximate dBm (-95 to -35).
		rssi := -95.0 + (rfmath.Clamp(sigPct, 0, 100)/100.0)*60.0
		if ch == 0 && freq > 0 {
			ch = rfmath.FreqMHzToChannel(freq)
		}
		samples = append(samples, model.SignalSample{
			BSSID:       bssid,
			SSID:        ssid,
			Channel:     ch,
			FreqMHz:     freq,
			RSSI:        rssi,
			Noise:       -95,
			LinkQuality: rfmath.Clamp(sigPct/100.0, 0, 1),
			SourceNode:  sourceNode,
		})
	}
	return dedupSamples(samples)
}

func isPlaceholderSSID(s string) bool {
	t := strings.TrimSpace(s)
	return t == "" || t == "<hidden>" || t == "<connected>"
}

// dedupSamples coalesces duplicate BSSID entries returned by iw scan dump or nmcli,
// preferring non-hidden SSIDs and preserving valid channel/frequency metadata.
func dedupSamples(samples []model.SignalSample) []model.SignalSample {
	out := make([]model.SignalSample, 0, len(samples))
	idxByBSSID := make(map[string]int, len(samples))
	for _, sm := range samples {
		key := strings.ToLower(sm.BSSID)
		if idx, exists := idxByBSSID[key]; exists {
			cur := &out[idx]
			curPH := isPlaceholderSSID(cur.SSID)
			newPH := isPlaceholderSSID(sm.SSID)
			if curPH && !newPH {
				cur.SSID = sm.SSID
			}
			if cur.FreqMHz == 0 && sm.FreqMHz > 0 {
				cur.FreqMHz = sm.FreqMHz
			}
			if cur.Channel == 0 && sm.Channel > 0 {
				cur.Channel = sm.Channel
			}
			if (!newPH || curPH) && sm.RSSI > cur.RSSI {
				cur.RSSI = sm.RSSI
				cur.LinkQuality = sm.LinkQuality
			}
		} else {
			idxByBSSID[key] = len(out)
			out = append(out, sm)
		}
	}
	return out
}
