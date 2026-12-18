package capture

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"math"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"runtime"
	"strconv"
	"strings"
	"sync"
	"time"

	"wavemap/internal/model"
	"wavemap/internal/rfmath"
)

const maxCmdOutputBytes = 8 * 1024 * 1024

var cleanSubprocessEnv = []string{
	"PATH=/usr/sbin:/sbin:/usr/bin:/bin",
	"LC_ALL=C",
	"LANG=C",
}

type limitedBuffer struct {
	buf   bytes.Buffer
	limit int
}

func (l *limitedBuffer) Write(p []byte) (int, error) {
	if l.buf.Len() < l.limit {
		rem := l.limit - l.buf.Len()
		if len(p) <= rem {
			_, _ = l.buf.Write(p)
		} else {
			_, _ = l.buf.Write(p[:rem])
		}
	}
	// Discard excess bytes gracefully without failing the child pipe write.
	return len(p), nil
}

// runBoundedCommand executes a trusted absolute binary with a sanitized environment,
// isolated Unix process group teardown on cancel/timeout, and bounded stdout/stderr buffers.
func runBoundedCommand(ctx context.Context, path string, args ...string) ([]byte, []byte, error) {
	cmd := exec.CommandContext(ctx, path, args...)
	cmd.Env = cleanSubprocessEnv
	cmd.Stdin = nil
	configureSubprocess(cmd)
	var outBuf = limitedBuffer{limit: maxCmdOutputBytes}
	var errBuf = limitedBuffer{limit: maxCmdOutputBytes}
	cmd.Stdout = &outBuf
	cmd.Stderr = &errBuf
	err := cmd.Run()
	return outBuf.buf.Bytes(), errBuf.buf.Bytes(), err
}

var (
	trustedIWPaths    = []string{"/usr/sbin/iw", "/sbin/iw", "/usr/bin/iw", "/bin/iw"}
	trustedNMCLIPaths = []string{"/usr/bin/nmcli", "/bin/nmcli", "/usr/sbin/nmcli", "/sbin/nmcli"}
)

func checkTrustedAncestors(target string) bool {
	cur := filepath.Dir(target)
	depth := 0
	for {
		info, err := os.Stat(cur)
		if err != nil || !info.IsDir() || !isTrustedOwner(info) {
			return false
		}
		sticky := (info.Mode() & os.ModeSticky) != 0
		if (info.Mode().Perm()&0o022) != 0 && (depth == 0 || !sticky) {
			return false
		}
		depth++
		next := filepath.Dir(cur)
		if next == cur {
			break
		}
		cur = next
	}
	return depth > 0
}

// IsTrustedExecutablePath verifies that path is an absolute path to a regular,
// executable file whose ancestor directories (both original and canonical) are trusted
// and non-writable by group/others, and is not group- or world-writable itself.
func IsTrustedExecutablePath(path string) bool {
	if !filepath.IsAbs(path) {
		return false
	}
	if !checkTrustedAncestors(path) {
		return false
	}
	canon, err := filepath.EvalSymlinks(path)
	if err != nil {
		return false
	}
	info, err := os.Stat(canon)
	if err != nil || !info.Mode().IsRegular() {
		return false
	}
	perm := info.Mode().Perm()
	if (perm&0o111) == 0 || (perm&0o022) != 0 || !isTrustedOwner(info) {
		return false
	}
	return checkTrustedAncestors(canon)
}

// ResolveTrustedBinary picks the first trusted system binary from fixed absolute paths
// and returns its canonical path so callers execute the exact verified target.
func ResolveTrustedBinary(candidates []string) (string, bool) {
	for _, cand := range candidates {
		if IsTrustedExecutablePath(cand) {
			if canon, err := filepath.EvalSymlinks(cand); err == nil {
				return canon, true
			}
		}
	}
	return "", false
}

var (
	iwBSSHeaderRe = regexp.MustCompile(`^BSS\s+([0-9a-fA-F:]{17})`)
	iwFreqRe      = regexp.MustCompile(`^\s*freq:\s+(\d+(?:\.\d+)?)`)
	iwSignalRe    = regexp.MustCompile(`^\s*signal:\s+(-?\d+(?:\.\d+)?)\s*dBm`)
	iwSSIDRe      = regexp.MustCompile(`^\s*SSID:\s*(.*)$`)
	iwDSChanRe    = regexp.MustCompile(`^\s*DS Parameter set:\s*channel\s+(\d+)`)
	iwPrimChanRe  = regexp.MustCompile(`^\s*\*\s*primary channel:\s*(\d+)`)
	iwLinkConnRe     = regexp.MustCompile(`Connected to\s+([0-9a-fA-F:]{17})`)
	iwLinkMLORe      = regexp.MustCompile(`^\s*Link\s+\d+.*BSSID[:\s]+([0-9a-fA-F:]{17})`)
	iwInlineFreqRe   = regexp.MustCompile(`\bfreq:\s+(\d+(?:\.\d+)?)`)
	iwInlineSignalRe = regexp.MustCompile(`\bsignal:\s+(-?\d+(?:\.\d+)?)\s*dBm`)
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
	return &LinuxIWSource{
		iface:        strings.TrimSpace(iface),
		pollInterval: pollInterval,
		scanInterval: 2500 * time.Millisecond,
		msg:          "initializing Linux iw scanner",
	}
}

func (s *LinuxIWSource) Mode() model.SourceMode { return model.SourceLinuxIW }
func (s *LinuxIWSource) InterfaceName() string {
	s.mu.RLock()
	defer s.mu.RUnlock()
	if s.iface != "" {
		return s.iface
	}
	return "auto"
}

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
		s.setStatus(false, fmt.Sprintf("linux_iw requires Linux (current OS: %s); switch to MacOS CoreWLAN or Simulator mode", runtime.GOOS))
		<-ctx.Done()
		return nil
	}

	validIface, err := ValidateLinuxWiFiInterface(s.iface)
	if err != nil {
		s.setStatus(false, err.Error())
		<-ctx.Done()
		return nil
	}
	s.mu.Lock()
	s.iface = validIface
	s.mu.Unlock()

	iwPath, hasIW := ResolveTrustedBinary(trustedIWPaths)
	nmcliPath, hasNMCLI := ResolveTrustedBinary(trustedNMCLIPaths)
	if !hasIW && !hasNMCLI {
		s.setStatus(false, "neither 'iw' nor 'nmcli' found in trusted system paths; install with: sudo apt install iw")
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
	if seed := s.seedCachedScan(ctx, iwPath, hasIW, nmcliPath, hasNMCLI); len(seed) > 0 {
		bg.samples = seed
		bg.seq = 1
	}

	// Run active rescans asynchronously so 4 Hz connected-link polling never stalls.
	go func() {
		iwActivePermitted := hasIW
		for {
			if ctx.Err() != nil {
				return
			}
			samples, err := s.activeScan(ctx, iwPath, hasIW, nmcliPath, hasNMCLI, &iwActivePermitted)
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
				freshScan   []model.SignalSample
				scanErr     error
				cachedSSIDs map[string]string
				cachedGens  map[string]string
			)
			bg.mu.Lock()
			knownAPCount = len(bg.samples)
			if len(bg.samples) > 0 {
				cachedSSIDs = make(map[string]string, len(bg.samples))
				cachedGens = make(map[string]string, len(bg.samples))
				for _, sm := range bg.samples {
					k := strings.ToLower(sm.BSSID)
					if !isPlaceholderSSID(sm.SSID) {
						cachedSSIDs[k] = sm.SSID
					}
					if sm.WiFiGen != "" {
						cachedGens[k] = sm.WiFiGen
					}
				}
			}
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

			if hasIW {
				if linkSamples, err := s.pollIWLinkSamples(ctx, iwPath); err == nil && len(linkSamples) > 0 {
					hasLiveLink = true
					liveBSSIDs := make(map[string]bool, len(linkSamples))
					for i := range linkSamples {
						k := strings.ToLower(linkSamples[i].BSSID)
						liveBSSIDs[k] = true
						cleanSSID := ""
						if !isPlaceholderSSID(linkSamples[i].SSID) {
							cleanSSID = linkSamples[i].SSID
						} else if cached, ok := cachedSSIDs[k]; ok {
							cleanSSID = cached
						}
						if gen, ok := cachedGens[k]; ok && wifiGenRank(gen) > wifiGenRank(linkSamples[i].WiFiGen) {
							linkSamples[i].WiFiGen = gen
						}
						if cleanSSID != "" {
							if !strings.Contains(strings.ToLower(cleanSSID), "(connected)") {
								linkSamples[i].SSID = cleanSSID + " (connected)"
							} else {
								linkSamples[i].SSID = cleanSSID
							}
						}
					}

					filtered := make([]model.SignalSample, 0, len(frameSamples)+len(linkSamples))
					filtered = append(filtered, linkSamples...)
					for _, existing := range frameSamples {
						if !liveBSSIDs[strings.ToLower(existing.BSSID)] {
							filtered = append(filtered, existing)
						}
					}
					frameSamples = filtered

					totalAPs := knownAPCount
					if len(frameSamples) > totalAPs {
						totalAPs = len(frameSamples)
					}
					if len(linkSamples) > 1 {
						s.setStatus(true, fmt.Sprintf("live MLO (%d links) + %d APs on %s", len(linkSamples), totalAPs, s.iface))
					} else {
						s.setStatus(true, fmt.Sprintf("live link + %d APs on %s", totalAPs, s.iface))
					}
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
		stdout, stderr, err := runBoundedCommand(cmdCtx, iwPath, "dev", s.iface, "scan")
		cancel()
		if err == nil {
			samples := ParseIWScan(string(stdout), "local")
			if len(samples) > 0 {
				return samples, nil
			}
		} else {
			low := strings.ToLower(string(stderr))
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

	return nil, fmt.Errorf("iw/nmcli scan returned no APs on %s (tip: run via systemd AmbientCapabilities or sudo for active iw scanning)", s.iface)
}

func (s *LinuxIWSource) scanIWDump(ctx context.Context, iwPath string) ([]model.SignalSample, error) {
	cmdCtx, cancel := context.WithTimeout(ctx, 2*time.Second)
	defer cancel()
	stdout, stderr, err := runBoundedCommand(cmdCtx, iwPath, "dev", s.iface, "scan", "dump")
	if err != nil {
		return nil, fmt.Errorf("iw scan dump failed on %s (%v): %s", s.iface, err, strings.TrimSpace(string(stderr)))
	}
	return ParseIWScan(string(stdout), "local"), nil
}

func (s *LinuxIWSource) pollIWLinkSamples(ctx context.Context, iwPath string) ([]model.SignalSample, error) {
	cmdCtx, cancel := context.WithTimeout(ctx, 1*time.Second)
	defer cancel()
	stdout, _, err := runBoundedCommand(cmdCtx, iwPath, "dev", s.iface, "link")
	if err != nil {
		return nil, err
	}
	return ParseIWLinkSamples(string(stdout), "local")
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
	stdout, _, err := runBoundedCommand(cmdCtx, nmcliPath, "-t", "-e", "no", "-f", "BSSID,SSID,CHAN,FREQ,SIGNAL", "dev", "wifi", "list", "ifname", s.iface, "--rescan", rescanArg)
	if err != nil {
		return nil, err
	}
	return ParseNMCLI(string(stdout), "local"), nil
}

func wifiGenFromRank(rank, freqMHz int) string {
	switch rank {
	case 8:
		return "Wi-Fi 8"
	case 7:
		return "Wi-Fi 7"
	case 6:
		if freqMHz >= 5925 && freqMHz <= 7125 {
			return "Wi-Fi 6E"
		}
		return "Wi-Fi 6"
	case 5:
		if freqMHz >= 2400 && freqMHz < 3000 {
			return "Wi-Fi 4"
		}
		return "Wi-Fi 5"
	case 4:
		return "Wi-Fi 4"
	case 3:
		if freqMHz >= 5925 && freqMHz <= 7125 {
			return "Wi-Fi 6E"
		}
		if freqMHz >= 5000 {
			return "Wi-Fi 2"
		}
		return "Wi-Fi 3"
	case 2:
		return "Wi-Fi 2"
	case 1:
		return "Wi-Fi 1"
	default:
		return ""
	}
}

func wifiGenRank(gen string) int {
	switch gen {
	case "Wi-Fi 8":
		return 80
	case "Wi-Fi 7":
		return 70
	case "Wi-Fi 6E":
		return 65
	case "Wi-Fi 6":
		return 60
	case "Wi-Fi 5":
		return 50
	case "Wi-Fi 4":
		return 40
	case "Wi-Fi 3":
		return 30
	case "Wi-Fi 2":
		return 20
	case "Wi-Fi 1":
		return 10
	default:
		return 0
	}
}

func isLegacyOFDMRate(mbps float64) bool {
	for _, r := range []float64{6, 9, 12, 18, 24, 36, 48, 54} {
		if math.Abs(mbps-r) <= 0.05 {
			return true
		}
	}
	return false
}

func isLegacyDSSSRate(mbps float64) bool {
	for _, r := range []float64{1, 2, 5.5, 11} {
		if math.Abs(mbps-r) <= 0.05 {
			return true
		}
	}
	return false
}

func scanLegacyRateFlags(trimmed string) (bool, bool) {
	low := strings.ToLower(trimmed)
	var rest string
	switch {
	case strings.HasPrefix(low, "supported rates:"):
		rest = strings.TrimPrefix(low, "supported rates:")
	case strings.HasPrefix(low, "extended supported rates:"):
		rest = strings.TrimPrefix(low, "extended supported rates:")
	default:
		return false, false
	}
	var hasOFDM, hasDSSS bool
	for _, tok := range strings.Fields(rest) {
		clean := strings.TrimSuffix(tok, "*")
		if rate, err := strconv.ParseFloat(clean, 64); err == nil {
			if isLegacyOFDMRate(rate) {
				hasOFDM = true
			} else if isLegacyDSSSRate(rate) {
				hasDSSS = true
			}
		}
	}
	return hasOFDM, hasDSSS
}

func detectIWScanGenRank(trimmed string) int {
	low := strings.ToLower(trimmed)
	switch {
	case strings.HasPrefix(low, "uhr capabilities"),
		strings.HasPrefix(low, "uhr operation"),
		strings.HasPrefix(low, "uhr mac capabilities"),
		strings.HasPrefix(low, "uhr phy capabilities"),
		strings.HasPrefix(low, "elr capabilities"),
		strings.HasPrefix(low, "npca:"),
		strings.HasPrefix(low, "npca "):
		return 8
	case strings.HasPrefix(low, "eht capabilities"),
		strings.HasPrefix(low, "eht operation"),
		strings.HasPrefix(low, "eht mac capabilities"),
		strings.HasPrefix(low, "eht phy capabilities"),
		strings.HasPrefix(low, "multi-link:"):
		return 7
	case strings.HasPrefix(low, "he capabilities"),
		strings.HasPrefix(low, "he operation"),
		strings.HasPrefix(low, "he mac capabilities"),
		strings.HasPrefix(low, "he phy capabilities"):
		return 6
	case strings.HasPrefix(low, "vht capabilities"),
		strings.HasPrefix(low, "vht operation"):
		return 5
	case strings.HasPrefix(low, "ht capabilities"),
		strings.HasPrefix(low, "ht operation"):
		return 4
	case strings.HasPrefix(low, "erp:"):
		return 3
	default:
		return 0
	}
}

func detectIWBitrateGenRank(line string) int {
	best := 0
	for _, tok := range strings.Fields(line) {
		u := strings.ToUpper(tok)
		if strings.HasPrefix(u, "UHR-MCS") || strings.HasPrefix(u, "UHR-NSS") {
			return 8
		}
		if strings.HasPrefix(u, "EHT-MCS") || strings.HasPrefix(u, "EHT-NSS") || u == "320MHZ" {
			if best < 7 {
				best = 7
			}
		} else if strings.HasPrefix(u, "HE-MCS") || strings.HasPrefix(u, "HE-NSS") {
			if best < 6 {
				best = 6
			}
		} else if strings.HasPrefix(u, "VHT-MCS") || strings.HasPrefix(u, "VHT-NSS") {
			if best < 5 {
				best = 5
			}
		} else if u == "MCS" {
			if best < 4 {
				best = 4
			}
		}
	}
	return best
}

func parseIWLegacyBitrateFlags(trimmed string) (bool, bool) {
	var rest string
	if strings.HasPrefix(trimmed, "tx bitrate:") {
		rest = strings.TrimPrefix(trimmed, "tx bitrate:")
	} else if strings.HasPrefix(trimmed, "rx bitrate:") {
		rest = strings.TrimPrefix(trimmed, "rx bitrate:")
	} else {
		return false, false
	}
	fields := strings.Fields(rest)
	if len(fields) == 0 {
		return false, false
	}
	rate, err := strconv.ParseFloat(fields[0], 64)
	if err != nil {
		return false, false
	}
	return isLegacyOFDMRate(rate), isLegacyDSSSRate(rate)
}

func resolveLegacyRank(genRank int, sawOFDM, sawDSSS bool, freqMHz int) int {
	if genRank > 0 {
		return genRank
	}
	if freqMHz >= 5925 && freqMHz <= 7125 {
		return 6
	}
	if freqMHz >= 5000 && (sawOFDM || sawDSSS) {
		return 2
	}
	if sawOFDM {
		return 3
	}
	if sawDSSS {
		return 1
	}
	return 0
}

func isHiddenIWSSID(s string) bool {
	trimmed := strings.TrimSpace(s)
	return trimmed == "" || strings.TrimSpace(strings.ReplaceAll(trimmed, `\x00`, "")) == ""
}

const maxScanSamples = 512

// NormalizeWiFiGen validates an untrusted Wi-Fi generation label against the canonical Wi-Fi 1..8 allowlist.
func NormalizeWiFiGen(raw string) string {
	switch SanitizeUntrustedText(raw, 24) {
	case "Wi-Fi 1", "Wi-Fi 2", "Wi-Fi 3", "Wi-Fi 4", "Wi-Fi 5", "Wi-Fi 6", "Wi-Fi 6E", "Wi-Fi 7", "Wi-Fi 8":
		return SanitizeUntrustedText(raw, 24)
	default:
		return ""
	}
}

// ParseIWScan parses output from `iw dev <iface> scan` or `iw dev <iface> scan dump`
// across 2.4 GHz, 5 GHz, and 6 GHz (Wi-Fi 1 through Wi-Fi 8).
func ParseIWScan(raw string, sourceNode string) []model.SignalSample {
	if sourceNode == "" {
		sourceNode = "local"
	}
	lines := strings.Split(raw, "\n")
	var (
		samples       []model.SignalSample
		cur           *model.SignalSample
		hasRSSI       bool
		curGenRank    int
		sawOFDMLegacy bool
		sawDSSSLegacy bool
	)

	flush := func() {
		if cur != nil && cur.BSSID != "" && hasRSSI && len(samples) < maxScanSamples {
			if cur.Channel == 0 && cur.FreqMHz > 0 {
				cur.Channel = rfmath.FreqMHzToChannel(cur.FreqMHz)
			}
			if cur.SSID == "" {
				cur.SSID = "<hidden>"
			}
			if finalRank := resolveLegacyRank(curGenRank, sawOFDMLegacy, sawDSSSLegacy, cur.FreqMHz); finalRank > 0 {
				cur.WiFiGen = wifiGenFromRank(finalRank, cur.FreqMHz)
			}
			cur.Noise = -95
			cur.LinkQuality = rfmath.RSSIToQuality(cur.RSSI)
			samples = append(samples, *cur)
		}
		curGenRank = 0
		sawOFDMLegacy = false
		sawDSSSLegacy = false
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
			if v, err := strconv.ParseFloat(m[1], 64); err == nil && !math.IsNaN(v) && !math.IsInf(v, 0) && v >= 2000 && v <= 10000 {
				cur.FreqMHz = int(math.Round(v))
			}
		} else if m := iwSignalRe.FindStringSubmatch(line); m != nil {
			if v, err := strconv.ParseFloat(m[1], 64); err == nil && !math.IsNaN(v) && !math.IsInf(v, 0) && v >= -120 && v <= 0 {
				cur.RSSI = v
				hasRSSI = true
			}
		} else if m := iwSSIDRe.FindStringSubmatch(line); m != nil {
			clean := SanitizeUntrustedText(m[1], 64)
			if isHiddenIWSSID(clean) {
				cur.SSID = ""
			} else {
				cur.SSID = clean
			}
		} else if m := iwDSChanRe.FindStringSubmatch(line); m != nil {
			if v, err := strconv.Atoi(m[1]); err == nil {
				cur.Channel = v
			}
		} else if m := iwPrimChanRe.FindStringSubmatch(line); m != nil && cur.Channel == 0 {
			if v, err := strconv.Atoi(m[1]); err == nil {
				cur.Channel = v
			}
		} else {
			trimmed := strings.TrimSpace(line)
			if r := detectIWScanGenRank(trimmed); r > curGenRank {
				curGenRank = r
			}
			if ofdm, dsss := scanLegacyRateFlags(trimmed); ofdm || dsss {
				sawOFDMLegacy = sawOFDMLegacy || ofdm
				sawDSSSLegacy = sawDSSSLegacy || dsss
			}
		}
	}
	flush()
	return dedupSamples(samples)
}

// ParseIWLinkSamples parses output from `iw dev <iface> link`, supporting legacy single-link
// (Wi-Fi 1-6E) and Wi-Fi 7/8 (802.11be/bn) MLO multi-link associations across 2.4/5/6 GHz.
func ParseIWLinkSamples(raw string, sourceNode string) ([]model.SignalSample, error) {
	if sourceNode == "" {
		sourceNode = "local"
	}
	if strings.HasPrefix(strings.TrimLeft(raw, " \t\r\n"), "Not connected.") {
		return nil, errors.New("interface not connected to an AP")
	}

	type linkAccum struct {
		bssid      string
		freqMHz    int
		rssi       float64
		hasRSSI    bool
		genRank    int
		legacyOFDM bool
		legacyDSSS bool
	}

	var (
		rootBSSID string
		rootSSID  string
		isMLD     bool
		single    linkAccum
		mloLinks  []linkAccum
		curMLO    *linkAccum
		skipMLO   bool
	)

	for _, line := range strings.Split(raw, "\n") {
		trimmed := strings.TrimSpace(line)
		if m := iwLinkConnRe.FindStringSubmatch(line); m != nil {
			rootBSSID = strings.ToLower(m[1])
		} else if strings.HasPrefix(trimmed, "MLD addr:") {
			isMLD = true
		} else if m := iwSSIDRe.FindStringSubmatch(line); m != nil {
			clean := SanitizeUntrustedText(m[1], 64)
			if isHiddenIWSSID(clean) {
				rootSSID = ""
			} else {
				rootSSID = clean
			}
		} else if m := iwLinkMLORe.FindStringSubmatch(line); m != nil {
			if curMLO != nil && len(mloLinks) < 16 {
				mloLinks = append(mloLinks, *curMLO)
			}
			if len(mloLinks) < 16 {
				acc := &linkAccum{bssid: strings.ToLower(m[1])}
				if fm := iwInlineFreqRe.FindStringSubmatch(line); fm != nil {
					if v, err := strconv.ParseFloat(fm[1], 64); err == nil && !math.IsNaN(v) && !math.IsInf(v, 0) && v >= 2000 && v <= 10000 {
						acc.freqMHz = int(math.Round(v))
					}
				}
				if sm := iwInlineSignalRe.FindStringSubmatch(line); sm != nil {
					if v, err := strconv.ParseFloat(sm[1], 64); err == nil && !math.IsNaN(v) && !math.IsInf(v, 0) && v >= -120 && v <= 0 {
						acc.rssi = v
						acc.hasRSSI = true
					}
				}
				curMLO = acc
				skipMLO = false
			} else {
				curMLO = nil
				skipMLO = true
			}
		} else {
			if skipMLO {
				continue
			}
			target := &single
			if curMLO != nil {
				target = curMLO
			}
			if m := iwFreqRe.FindStringSubmatch(line); m != nil {
				if v, err := strconv.ParseFloat(m[1], 64); err == nil && !math.IsNaN(v) && !math.IsInf(v, 0) && v >= 2000 && v <= 10000 {
					target.freqMHz = int(math.Round(v))
				}
			} else if m := iwSignalRe.FindStringSubmatch(line); m != nil {
				if v, err := strconv.ParseFloat(m[1], 64); err == nil && !math.IsNaN(v) && !math.IsInf(v, 0) && v >= -120 && v <= 0 {
					target.rssi = v
					target.hasRSSI = true
				}
			} else if strings.HasPrefix(trimmed, "tx bitrate:") || strings.HasPrefix(trimmed, "rx bitrate:") {
				if r := detectIWBitrateGenRank(trimmed); r > 0 {
					if r > target.genRank {
						target.genRank = r
					}
				} else {
					ofdm, dsss := parseIWLegacyBitrateFlags(trimmed)
					target.legacyOFDM = target.legacyOFDM || ofdm
					target.legacyDSSS = target.legacyDSSS || dsss
				}
			}
		}
	}
	if curMLO != nil {
		mloLinks = append(mloLinks, *curMLO)
	}

	ssid := rootSSID
	if ssid == "" {
		ssid = "<connected>"
	}

	var out []model.SignalSample
	for _, lk := range mloLinks {
		if lk.bssid != "" && lk.hasRSSI {
			rank := resolveLegacyRank(lk.genRank, lk.legacyOFDM, lk.legacyDSSS, lk.freqMHz)
			if isMLD && rank < 7 {
				rank = 7
			}
			out = append(out, model.SignalSample{
				BSSID:       lk.bssid,
				SSID:        ssid,
				Channel:     rfmath.FreqMHzToChannel(lk.freqMHz),
				FreqMHz:     lk.freqMHz,
				WiFiGen:     wifiGenFromRank(rank, lk.freqMHz),
				RSSI:        lk.rssi,
				Noise:       -95,
				LinkQuality: rfmath.RSSIToQuality(lk.rssi),
				SourceNode:  sourceNode,
			})
		}
	}
	if len(out) > 0 {
		return out, nil
	}

	if rootBSSID == "" || !single.hasRSSI {
		return nil, errors.New("incomplete iw link output")
	}
	rank := resolveLegacyRank(single.genRank, single.legacyOFDM, single.legacyDSSS, single.freqMHz)
	if isMLD && rank < 7 {
		rank = 7
	}
	return []model.SignalSample{{
		BSSID:       rootBSSID,
		SSID:        ssid,
		Channel:     rfmath.FreqMHzToChannel(single.freqMHz),
		FreqMHz:     single.freqMHz,
		WiFiGen:     wifiGenFromRank(rank, single.freqMHz),
		RSSI:        single.rssi,
		Noise:       -95,
		LinkQuality: rfmath.RSSIToQuality(single.rssi),
		SourceNode:  sourceNode,
	}}, nil
}

// ParseIWLink parses output from `iw dev <iface> link`, returning the primary connected link.
func ParseIWLink(raw string, sourceNode string) (model.SignalSample, error) {
	samples, err := ParseIWLinkSamples(raw, sourceNode)
	if err != nil {
		return model.SignalSample{}, err
	}
	return samples[0], nil
}

func isMacAddress(s string) bool {
	if len(s) != 17 {
		return false
	}
	for i := 0; i < 17; i++ {
		c := s[i]
		if i%3 == 2 {
			if c != ':' {
				return false
			}
		} else {
			isHex := (c >= '0' && c <= '9') || (c >= 'a' && c <= 'f') || (c >= 'A' && c <= 'F')
			if !isHex {
				return false
			}
		}
	}
	return true
}

// ParseNMCLI parses output from `nmcli -t -e no -f BSSID,SSID,CHAN,FREQ,SIGNAL dev wifi list`.
func ParseNMCLI(raw string, sourceNode string) []model.SignalSample {
	if sourceNode == "" {
		sourceNode = "local"
	}
	var samples []model.SignalSample
	for _, line := range strings.Split(raw, "\n") {
		if len(samples) >= maxScanSamples {
			break
		}
		line = strings.TrimSpace(line)
		if line == "" {
			continue
		}
		// BSSID contains 5 colons (17 ASCII hex/colon bytes), so validate it strictly first.
		if len(line) < 18 || line[17] != ':' || !isMacAddress(line[:17]) {
			continue
		}
		bssid := strings.ToLower(line[:17])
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
		ssid := SanitizeUntrustedText(strings.Join(rest[:n-3], ":"), 64)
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
			if wifiGenRank(sm.WiFiGen) > wifiGenRank(cur.WiFiGen) {
				cur.WiFiGen = sm.WiFiGen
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
