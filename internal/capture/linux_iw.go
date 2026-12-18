package capture

import (
	"context"
	"errors"
	"fmt"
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
	iwFreqRe      = regexp.MustCompile(`^\s*freq:\s+(\d+)`)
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

	var (
		cachedScan []model.SignalSample
		lastScan   time.Time
	)

	for {
		select {
		case <-ctx.Done():
			return nil
		case now := <-ticker.C:
			// Refresh full BSS table periodically (cached dump first, then active scan if permitted).
			if now.Sub(lastScan) >= s.scanInterval || len(cachedScan) == 0 {
				var (
					samples []model.SignalSample
					err     error
				)
				if iwErr == nil {
					samples, err = s.scanWithIW(ctx, iwPath)
				}
				if (err != nil || len(samples) == 0) && nmcliErr == nil {
					if nmSamples, nmErr := s.scanWithNMCLI(ctx, nmcliPath); nmErr == nil && len(nmSamples) > 0 {
						samples = nmSamples
						err = nil
					}
				}
				if err != nil {
					s.setStatus(false, err.Error())
				} else {
					cachedScan = samples
					lastScan = now
					s.setStatus(true, fmt.Sprintf("capturing %d APs on %s", len(samples), s.iface))
				}
			}

			// Merge high-rate connected link RSSI so motion perturbations update at pollInterval.
			merged := make([]model.SignalSample, len(cachedScan))
			copy(merged, cachedScan)

			if iwErr == nil {
				if linkSample, err := s.pollIWLink(ctx, iwPath); err == nil {
					replaced := false
					for i := range merged {
						if strings.EqualFold(merged[i].BSSID, linkSample.BSSID) {
							merged[i].RSSI = linkSample.RSSI
							merged[i].LinkQuality = linkSample.LinkQuality
							if linkSample.FreqMHz > 0 {
								merged[i].FreqMHz = linkSample.FreqMHz
								merged[i].Channel = linkSample.Channel
							}
							replaced = true
							break
						}
					}
					if !replaced {
						merged = append(merged, linkSample)
					}
					s.setStatus(true, fmt.Sprintf("live link + %d APs on %s", len(merged), s.iface))
				}
			}

			if len(merged) == 0 {
				continue
			}

			frame := model.SignalFrame{
				Timestamp:  now,
				SourceMode: model.SourceLinuxIW,
				Interface:  s.iface,
				Samples:    merged,
			}
			select {
			case out <- frame:
			case <-ctx.Done():
				return nil
			}
		}
	}
}

func (s *LinuxIWSource) scanWithIW(ctx context.Context, iwPath string) ([]model.SignalSample, error) {
	// Try `iw dev <iface> scan dump` first (fast, non-blocking, often works without root).
	cmdCtx, cancel := context.WithTimeout(ctx, 2*time.Second)
	defer cancel()

	out, err := exec.CommandContext(cmdCtx, iwPath, "dev", s.iface, "scan", "dump").CombinedOutput()
	if err == nil {
		samples := ParseIWScan(string(out), "local")
		if len(samples) > 0 {
			return samples, nil
		}
	}

	// Trigger an active scan (requires CAP_NET_ADMIN / sudo).
	cmdCtx2, cancel2 := context.WithTimeout(ctx, 4*time.Second)
	defer cancel2()
	out2, err2 := exec.CommandContext(cmdCtx2, iwPath, "dev", s.iface, "scan").CombinedOutput()
	if err2 != nil {
		return nil, fmt.Errorf("iw scan failed on %s (%v): %s (tip: run sudo setcap cap_net_admin,cap_net_raw+eip ./wavemap)", s.iface, err2, strings.TrimSpace(string(out2)))
	}
	return ParseIWScan(string(out2), "local"), nil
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

func (s *LinuxIWSource) scanWithNMCLI(ctx context.Context, nmcliPath string) ([]model.SignalSample, error) {
	cmdCtx, cancel := context.WithTimeout(ctx, 3*time.Second)
	defer cancel()
	out, err := exec.CommandContext(cmdCtx, nmcliPath, "-t", "-e", "no", "-f", "BSSID,SSID,CHAN,FREQ,SIGNAL", "dev", "wifi", "list", "ifname", s.iface).CombinedOutput()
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
			if v, err := strconv.Atoi(m[1]); err == nil {
				cur.FreqMHz = v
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
	return samples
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
			if v, err := strconv.Atoi(m[1]); err == nil {
				sample.FreqMHz = v
				sample.Channel = rfmath.FreqMHzToChannel(v)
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
	return samples
}
