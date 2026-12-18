package capture

import (
	"context"
	"os"
	"path/filepath"
	"runtime"
	"sort"

	"wavemap/internal/model"
)

// Source streams Wi-Fi signal frames from hardware, network UDP, or the RF simulator.
type Source interface {
	Mode() model.SourceMode
	InterfaceName() string
	Status() (healthy bool, message string)
	Start(ctx context.Context, out chan<- model.SignalFrame) error
}

// DetectWirelessInterfaces discovers wireless interfaces on either Linux or macOS.
func DetectWirelessInterfaces() []string {
	if runtime.GOOS == "darwin" {
		return DetectMacOSWirelessInterfaces()
	}
	return DetectLinuxWirelessInterfaces()
}

// DetectLinuxWirelessInterfaces discovers wireless network interfaces via /sys/class/net/*/wireless.
func DetectLinuxWirelessInterfaces() []string {
	if runtime.GOOS != "linux" {
		return nil
	}
	entries, err := os.ReadDir("/sys/class/net")
	if err != nil {
		return nil
	}
	var ifaces []string
	for _, entry := range entries {
		name := entry.Name()
		wirelessPath := filepath.Join("/sys/class/net", name, "wireless")
		if _, err := os.Stat(wirelessPath); err == nil {
			ifaces = append(ifaces, name)
			continue
		}
		phyPath := filepath.Join("/sys/class/net", name, "phy80211")
		if _, err := os.Stat(phyPath); err == nil {
			ifaces = append(ifaces, name)
		}
	}
	sort.Strings(ifaces)
	return ifaces
}
