package capture

import (
	"context"
	"fmt"
	"net"
	"os"
	"path/filepath"
	"runtime"
	"sort"
	"strconv"
	"strings"

	"wavemap/internal/model"
)

// IsValidInterfaceName checks strict network interface syntax (IFNAMSIZ <= 15, leading alphanumeric,
// no path separators, traversal sequences, NUL bytes, whitespace, or leading dashes).
func IsValidInterfaceName(iface string) bool {
	name := strings.TrimSpace(iface)
	if name == "" || len(name) > 15 || strings.Contains(name, "..") {
		return false
	}
	for i := 0; i < len(name); i++ {
		b := name[i]
		isAlnum := (b >= 'a' && b <= 'z') || (b >= 'A' && b <= 'Z') || (b >= '0' && b <= '9')
		if i == 0 {
			if !isAlnum {
				return false
			}
			continue
		}
		if !isAlnum && b != '.' && b != '_' && b != '-' {
			return false
		}
	}
	return true
}

// IsValidUDPAddr validates a UDP listen address (:port, ip:port, [ipv6]:port, or localhost:port)
// without performing DNS resolution.
func IsValidUDPAddr(addr string) bool {
	trimmed := strings.TrimSpace(addr)
	if trimmed == "" || len(trimmed) > 128 {
		return false
	}
	for i := 0; i < len(trimmed); i++ {
		if trimmed[i] <= 0x20 || trimmed[i] == 0x7f {
			return false
		}
	}
	host, portStr, err := net.SplitHostPort(trimmed)
	if err != nil || portStr == "" {
		return false
	}
	p, err := strconv.Atoi(portStr)
	if err != nil || p < 0 || p > 65535 {
		return false
	}
	if host == "" || strings.EqualFold(host, "localhost") {
		return true
	}
	return net.ParseIP(host) != nil
}

// SanitizeUntrustedText strips ASCII control characters and bounds external text fields.
func SanitizeUntrustedText(raw string, maxRunes int) string {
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

// Source streams Wi-Fi signal frames from hardware, network UDP, or the RF simulator.
type Source interface {
	Mode() model.SourceMode
	InterfaceName() string
	Status() (healthy bool, message string)
	Start(ctx context.Context, out chan<- model.SignalFrame) error
}

// DetectWirelessInterfaces discovers verified Wi-Fi interfaces on either Linux or MacOS (excluding Ethernet).
func DetectWirelessInterfaces() []string {
	if runtime.GOOS == "darwin" {
		return DetectMacOSWirelessInterfaces()
	}
	return DetectLinuxWirelessInterfaces()
}

// IsLinuxSysfsWiFi checks whether an interface under sysNetDir (usually /sys/class/net)
// is a real IEEE 802.11 Wi-Fi device and NOT Ethernet, loopback, bridge, or virtual.
func IsLinuxSysfsWiFi(sysNetDir, iface string) bool {
	name := strings.TrimSpace(iface)
	if !IsValidInterfaceName(name) || name == "lo" {
		return false
	}
	base := filepath.Join(sysNetDir, name)
	if _, err := os.Stat(base); err != nil {
		return false
	}
	if raw, err := os.ReadFile(filepath.Join(base, "uevent")); err == nil {
		for _, line := range strings.Split(string(raw), "\n") {
			t := strings.TrimSpace(line)
			if strings.HasPrefix(t, "DEVTYPE=") {
				dt := strings.ToLower(strings.TrimSpace(strings.TrimPrefix(t, "DEVTYPE=")))
				if dt == "wlan" {
					return true
				}
				switch dt {
				case "bridge", "vlan", "bond", "wwan", "dsa", "veth", "tun", "tap", "dummy", "wireguard":
					return false
				}
			}
		}
	}
	if _, err := os.Stat(filepath.Join(base, "wireless")); err == nil {
		return true
	}
	if _, err := os.Stat(filepath.Join(base, "phy80211")); err == nil {
		return true
	}
	return false
}

func classifyLinuxNonWiFi(sysNetDir, iface string) string {
	if !IsValidInterfaceName(iface) {
		return "invalid interface name"
	}
	base := filepath.Join(sysNetDir, iface)
	if _, err := os.Stat(base); err == nil {
		if raw, err := os.ReadFile(filepath.Join(base, "uevent")); err == nil {
			for _, line := range strings.Split(string(raw), "\n") {
				t := strings.TrimSpace(line)
				if strings.HasPrefix(t, "DEVTYPE=") {
					if dt := strings.TrimSpace(strings.TrimPrefix(t, "DEVTYPE=")); dt != "" {
						return fmt.Sprintf("non-wireless (%s)", dt)
					}
				}
			}
		}
		if raw, err := os.ReadFile(filepath.Join(base, "type")); err == nil {
			switch strings.TrimSpace(string(raw)) {
			case "772":
				return "loopback"
			case "1":
				return "Ethernet"
			}
		}
		return "non-wireless"
	}
	low := strings.ToLower(iface)
	switch {
	case strings.HasPrefix(low, "eth"), strings.HasPrefix(low, "enp"), strings.HasPrefix(low, "eno"), strings.HasPrefix(low, "ens"):
		return "Ethernet"
	case low == "lo":
		return "loopback"
	default:
		return "not a Wi-Fi interface"
	}
}

// DetectLinuxWirelessInterfacesIn discovers verified Wi-Fi interfaces inside a sysfs net directory.
func DetectLinuxWirelessInterfacesIn(sysNetDir string) []string {
	entries, err := os.ReadDir(sysNetDir)
	if err != nil {
		return nil
	}
	var ifaces []string
	for _, entry := range entries {
		name := entry.Name()
		if IsLinuxSysfsWiFi(sysNetDir, name) {
			ifaces = append(ifaces, name)
		}
	}
	sort.Slice(ifaces, func(i, j int) bool {
		rank := func(s string) int {
			low := strings.ToLower(s)
			if strings.HasPrefix(low, "p2p") || strings.HasPrefix(low, "mon") || strings.HasPrefix(low, "ap") {
				return 1
			}
			return 0
		}
		ri, rj := rank(ifaces[i]), rank(ifaces[j])
		if ri != rj {
			return ri < rj
		}
		return ifaces[i] < ifaces[j]
	})
	return ifaces
}

// ValidateLinuxWiFiInterfaceIn ensures the requested (or auto-selected) Linux interface is Wi-Fi, not Ethernet.
func ValidateLinuxWiFiInterfaceIn(sysNetDir, requested string) (string, error) {
	req := strings.TrimSpace(requested)
	wifiIfaces := DetectLinuxWirelessInterfacesIn(sysNetDir)
	availHint := "none detected"
	if len(wifiIfaces) > 0 {
		availHint = strings.Join(wifiIfaces, ", ")
	}
	if req == "" || strings.EqualFold(req, "auto") {
		if len(wifiIfaces) > 0 {
			return wifiIfaces[0], nil
		}
		return "", fmt.Errorf("no Wi-Fi interface detected on Linux (Ethernet interfaces cannot scan Wi-Fi RF)")
	}
	if !IsValidInterfaceName(req) {
		return "", fmt.Errorf("invalid Wi-Fi interface name")
	}
	if IsLinuxSysfsWiFi(sysNetDir, req) {
		return req, nil
	}
	kind := classifyLinuxNonWiFi(sysNetDir, req)
	if kind == "not a Wi-Fi interface" {
		return "", fmt.Errorf("interface '%s' is not a Linux Wi-Fi interface (detected Wi-Fi: %s)", req, availHint)
	}
	return "", fmt.Errorf("interface '%s' is %s, not Wi-Fi; select a Wi-Fi interface instead (detected Wi-Fi: %s)", req, kind, availHint)
}

// DetectLinuxWirelessInterfaces discovers wireless network interfaces via /sys/class/net/*/{wireless,phy80211,uevent}.
func DetectLinuxWirelessInterfaces() []string {
	if runtime.GOOS != "linux" {
		return nil
	}
	return DetectLinuxWirelessInterfacesIn("/sys/class/net")
}

// ValidateLinuxWiFiInterface ensures the requested (or auto-selected) Linux interface is Wi-Fi and not Ethernet.
func ValidateLinuxWiFiInterface(requested string) (string, error) {
	if runtime.GOOS != "linux" {
		return "", fmt.Errorf("Linux Wi-Fi capture requires Linux (current OS: %s)", runtime.GOOS)
	}
	return ValidateLinuxWiFiInterfaceIn("/sys/class/net", requested)
}

// ValidateSourceWiFiInterface rejects Ethernet or invalid interfaces for Wi-Fi capture modes on the current OS.
func ValidateSourceWiFiInterface(mode model.SourceMode, iface string) (string, error) {
	trimmed := strings.TrimSpace(iface)
	if trimmed != "" && !strings.EqualFold(trimmed, "auto") && !IsValidInterfaceName(trimmed) {
		return "", fmt.Errorf("invalid Wi-Fi interface name")
	}
	switch mode {
	case model.SourceMacOSWifi:
		if runtime.GOOS == "darwin" {
			return ValidateMacOSWiFiInterface(trimmed)
		}
	case model.SourceLinuxIW, model.SourceLinuxProc:
		if runtime.GOOS == "linux" {
			return ValidateLinuxWiFiInterface(trimmed)
		}
	}
	return trimmed, nil
}
