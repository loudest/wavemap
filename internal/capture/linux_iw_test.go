package capture

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestParseIWScan(t *testing.T) {
	sampleOut := `BSS 24:a4:3c:10:22:33(on wlan0) -- associated
	freq: 5180
	signal: -48.00 dBm
	SSID: HomeMesh-5G
BSS 24:a4:3c:10:22:44(on wlan0)
	freq: 2437
	signal: -64.50 dBm
	SSID: Office-IoT
	DS Parameter set: channel 6
BSS de:ad:be:ef:00:01(on wlan0)
	freq: 5745
	signal: -79.00 dBm
	SSID: 
`
	got := ParseIWScan(sampleOut, "ubuntu-node")
	if len(got) != 3 {
		t.Fatalf("expected 3 samples, got %d", len(got))
	}
	if got[0].BSSID != "24:a4:3c:10:22:33" || got[0].SSID != "HomeMesh-5G" || got[0].RSSI != -48.0 || got[0].Channel != 36 {
		t.Fatalf("unexpected sample[0]: %+v", got[0])
	}
	if got[1].Channel != 6 || got[1].RSSI != -64.5 || got[1].SourceNode != "ubuntu-node" {
		t.Fatalf("unexpected sample[1]: %+v", got[1])
	}
	if got[2].SSID != "<hidden>" || got[2].Channel != 149 {
		t.Fatalf("unexpected sample[2]: %+v", got[2])
	}
}

func TestParseIWLink(t *testing.T) {
	raw := `Connected to 24:a4:3c:10:22:33 (on wlan0)
	SSID: HomeMesh-5G
	freq: 5220
	signal: -51 dBm
	tx bitrate: 866.7 MBit/s
`
	got, err := ParseIWLink(raw, "local")
	if err != nil {
		t.Fatalf("unexpected error: %v", err)
	}
	if got.BSSID != "24:a4:3c:10:22:33" || got.RSSI != -51 || got.Channel != 44 {
		t.Fatalf("unexpected link sample: %+v", got)
	}

	if _, err := ParseIWLink("Not connected.\n", "local"); err == nil {
		t.Fatal("expected error for disconnected interface")
	}
}

func TestParseNMCLI(t *testing.T) {
	raw := `24:A4:3C:10:22:33:HomeMesh-5G:36:5180 MHz:82
AA:BB:CC:DD:EE:FF:My:Colon:SSID:6:2437 MHz:50
`
	got := ParseNMCLI(raw, "local")
	if len(got) != 2 {
		t.Fatalf("expected 2 nmcli samples, got %d", len(got))
	}
	if got[0].BSSID != "24:a4:3c:10:22:33" || got[0].Channel != 36 || got[0].FreqMHz != 5180 {
		t.Fatalf("unexpected nmcli[0]: %+v", got[0])
	}
	if got[1].SSID != "My:Colon:SSID" || got[1].Channel != 6 {
		t.Fatalf("unexpected nmcli[1]: %+v", got[1])
	}
}

func TestParseIWFloatFreqAndDedup(t *testing.T) {
	dupRaw := `BSS 5a:04:4f:23:ff:4d(on wlp0s20f3) -- associated
	freq: 5805.0
	signal: -47.00 dBm
	SSID: loudest
	DS Parameter set: channel 161
BSS 5a:04:4f:23:ff:4d(on wlp0s20f3)
	freq: 5805.0
	signal: -45.00 dBm
	DS Parameter set: channel 161
`
	got := ParseIWScan(dupRaw, "local")
	if len(got) != 1 {
		t.Fatalf("expected 1 deduplicated sample, got %d (%+v)", len(got), got)
	}
	if got[0].SSID != "loudest" || got[0].FreqMHz != 5805 || got[0].Channel != 161 {
		t.Fatalf("unexpected deduplicated sample: %+v", got[0])
	}

	link, err := ParseIWLink("Connected to 5a:04:4f:23:ff:4d (on wlp0s20f3)\n\tSSID: loudest\n\tfreq: 5805.0\n\tsignal: -44 dBm\n\ttx bitrate: 1200.9 MBit/s 80MHz HE-MCS 11 HE-NSS 2\n", "local")
	if err != nil {
		t.Fatalf("unexpected float freq iw link error: %v", err)
	}
	if link.FreqMHz != 5805 || link.Channel != 161 || link.WiFiGen != "Wi-Fi 6" {
		t.Fatalf("unexpected float freq link: %+v", link)
	}
}

func TestParseIWWiFi4To7AndMLO(t *testing.T) {
	scanRaw := `BSS 00:11:22:33:44:04(on wlan0)
	freq: 2437
	signal: -56.00 dBm
	SSID: Legacy24-N
	HT capabilities:
	HT operation:
		* primary channel: 6
BSS 00:11:22:33:44:05(on wlan0)
	freq: 5220.0
	signal: -52.00 dBm
	SSID: Office5-AC
	HT capabilities:
	VHT capabilities:
BSS 00:11:22:33:44:06(on wlan0)
	freq: 5935.0
	signal: -50.00 dBm
	SSID: Studio6E
	HE capabilities:
BSS 00:11:22:33:44:07(on wlan0)
	freq: 5180.0
	signal: -46.00 dBm
	SSID: Mesh7-MLO
	HT capabilities:
	VHT capabilities:
	HE capabilities:
	EHT capabilities:
`
	got := ParseIWScan(scanRaw, "local")
	if len(got) != 4 {
		t.Fatalf("expected 4 samples, got %d", len(got))
	}
	if got[0].Channel != 6 || got[0].WiFiGen != "Wi-Fi 4" {
		t.Fatalf("expected Wi-Fi 4 Ch6, got %+v", got[0])
	}
	if got[1].Channel != 44 || got[1].WiFiGen != "Wi-Fi 5" {
		t.Fatalf("expected Wi-Fi 5 Ch44, got %+v", got[1])
	}
	if got[2].Channel != 2 || got[2].WiFiGen != "Wi-Fi 6E" {
		t.Fatalf("expected Wi-Fi 6E Ch2 (5935 MHz), got %+v", got[2])
	}
	if got[3].Channel != 36 || got[3].WiFiGen != "Wi-Fi 7" {
		t.Fatalf("expected Wi-Fi 7 Ch36, got %+v", got[3])
	}

	linkN, err := ParseIWLink("Connected to 00:11:22:33:44:04 (on wlan0)\n\tSSID: Legacy24-N\n\tfreq: 2437\n\tsignal: -58 dBm\n\ttx bitrate: 144.4 MBit/s MCS 15 short GI\n", "local")
	if err != nil {
		t.Fatalf("unexpected Wi-Fi 4 link error: %v", err)
	}
	if linkN.Channel != 6 || linkN.WiFiGen != "Wi-Fi 4" {
		t.Fatalf("unexpected Wi-Fi 4 link: %+v", linkN)
	}

	mloRaw := `Connected to 24:a4:3c:10:22:00 (on wlan0)
	MLD addr: 24:a4:3c:10:22:00
	SSID: HomeMesh-7
	Link 0 BSSID 24:a4:3c:10:22:01
		freq: 2437.0
		signal: -45 dBm
		tx bitrate: 286.8 MBit/s 40MHz EHT-MCS 11 EHT-NSS 2
	Link 1 BSSID 24:a4:3c:10:22:02
		freq: 5180.0
		signal: -49 dBm
		tx bitrate: 2882.4 MBit/s 160MHz EHT-MCS 13 EHT-NSS 2
`
	mlo, err := ParseIWLinkSamples(mloRaw, "local")
	if err != nil {
		t.Fatalf("unexpected MLO link error: %v", err)
	}
	if len(mlo) != 2 {
		t.Fatalf("expected 2 MLO links, got %d (%+v)", len(mlo), mlo)
	}
	if mlo[0].BSSID != "24:a4:3c:10:22:01" || mlo[0].Channel != 6 || mlo[0].WiFiGen != "Wi-Fi 7" {
		t.Fatalf("unexpected MLO link 0: %+v", mlo[0])
	}
	if mlo[1].BSSID != "24:a4:3c:10:22:02" || mlo[1].Channel != 36 || mlo[1].WiFiGen != "Wi-Fi 7" {
		t.Fatalf("unexpected MLO link 1: %+v", mlo[1])
	}
}

func TestLinuxWiFiOnlyRejectsEthernet(t *testing.T) {
	base := t.TempDir()
	mustMkdir := func(rel string) {
		t.Helper()
		if err := os.MkdirAll(filepath.Join(base, rel), 0o755); err != nil {
			t.Fatal(err)
		}
	}
	mustWrite := func(rel, content string) {
		t.Helper()
		if err := os.WriteFile(filepath.Join(base, rel), []byte(content), 0o644); err != nil {
			t.Fatal(err)
		}
	}

	mustMkdir("lo")
	mustWrite("lo/type", "772\n")
	mustMkdir("eth0")
	mustWrite("eth0/type", "1\n")
	mustMkdir("enp3s0")
	mustWrite("enp3s0/type", "1\n")
	mustMkdir("br0")
	mustWrite("br0/type", "1\n")
	mustWrite("br0/uevent", "DEVTYPE=bridge\nINTERFACE=br0\n")
	mustMkdir("wlp0s20f3/wireless")
	mustWrite("wlp0s20f3/type", "1\n")
	mustWrite("wlp0s20f3/uevent", "DEVTYPE=wlan\nINTERFACE=wlp0s20f3\n")
	mustMkdir("wlan1/phy80211")
	mustWrite("wlan1/type", "1\n")

	detected := DetectLinuxWirelessInterfacesIn(base)
	if len(detected) != 2 || detected[0] != "wlan1" || detected[1] != "wlp0s20f3" {
		t.Fatalf("expected only [wlan1 wlp0s20f3], got %+v", detected)
	}
	if got, err := ValidateLinuxWiFiInterfaceIn(base, ""); err != nil || got != "wlan1" {
		t.Fatalf("expected auto to pick wlan1, got %q err=%v", got, err)
	}
	if got, err := ValidateLinuxWiFiInterfaceIn(base, "wlp0s20f3"); err != nil || got != "wlp0s20f3" {
		t.Fatalf("expected wlp0s20f3 accepted, got %q err=%v", got, err)
	}
	for _, bad := range []string{"eth0", "enp3s0", "br0", "lo"} {
		_, err := ValidateLinuxWiFiInterfaceIn(base, bad)
		if err == nil || !strings.Contains(err.Error(), "not Wi-Fi") {
			t.Fatalf("expected non-Wi-Fi error for %q, got %v", bad, err)
		}
	}

	ethOnly := t.TempDir()
	if err := os.MkdirAll(filepath.Join(ethOnly, "eth0"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(ethOnly, "eth0/type"), []byte("1\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	if _, err := ValidateLinuxWiFiInterfaceIn(ethOnly, ""); err == nil {
		t.Fatal("expected Ethernet-only Linux host to return error instead of falling back to wlan0")
	}
}

func TestResolveTrustedBinaryRejectsWorldWritable(t *testing.T) {
	dir := t.TempDir()
	if err := os.Chmod(dir, 0o755); err != nil {
		t.Fatal(err)
	}
	good := filepath.Join(dir, "good-tool")
	if err := os.WriteFile(good, []byte("#!/bin/sh\nexit 0\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(good, 0o755); err != nil {
		t.Fatal(err)
	}
	badWW := filepath.Join(dir, "world-writable")
	if err := os.WriteFile(badWW, []byte("#!/bin/sh\nexit 0\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(badWW, 0o777); err != nil {
		t.Fatal(err)
	}
	badNoExec := filepath.Join(dir, "no-exec")
	if err := os.WriteFile(badNoExec, []byte("plain"), 0o644); err != nil {
		t.Fatal(err)
	}
	wwDir := filepath.Join(dir, "writable-parent")
	if err := os.MkdirAll(wwDir, 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(wwDir, 0o777); err != nil {
		t.Fatal(err)
	}
	badParentBin := filepath.Join(wwDir, "tool")
	if err := os.WriteFile(badParentBin, []byte("#!/bin/sh\nexit 0\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(badParentBin, 0o755); err != nil {
		t.Fatal(err)
	}

	if !IsTrustedExecutablePath(good) {
		t.Fatalf("expected %s to be trusted", good)
	}
	if IsTrustedExecutablePath(badWW) {
		t.Fatalf("world-writable binary must be rejected")
	}
	if IsTrustedExecutablePath(badNoExec) {
		t.Fatalf("non-executable file must be rejected")
	}
	if IsTrustedExecutablePath(badParentBin) {
		t.Fatalf("binary inside world-writable parent directory must be rejected")
	}
	if IsTrustedExecutablePath("relative/iw") {
		t.Fatalf("relative path must be rejected")
	}
	expectedCanon, err := filepath.EvalSymlinks(good)
	if err != nil {
		t.Fatal(err)
	}
	picked, ok := ResolveTrustedBinary([]string{badWW, good})
	if !ok || picked != expectedCanon {
		t.Fatalf("expected %s to be picked over world-writable candidate, got %q ok=%v", expectedCanon, picked, ok)
	}

	// Non-sticky world-writable grandparent must also be rejected.
	nestedParent := filepath.Join(wwDir, "safe-child")
	if err := os.MkdirAll(nestedParent, 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(nestedParent, 0o755); err != nil {
		t.Fatal(err)
	}
	badGrandparentBin := filepath.Join(nestedParent, "tool")
	if err := os.WriteFile(badGrandparentBin, []byte("#!/bin/sh\nexit 0\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(badGrandparentBin, 0o755); err != nil {
		t.Fatal(err)
	}
	if IsTrustedExecutablePath(badGrandparentBin) {
		t.Fatalf("binary under non-sticky world-writable grandparent must be rejected")
	}
}

func TestParseIWLegacyWiFi1To3AndWiFi8UHR(t *testing.T) {
	scanRaw := `BSS 00:11:22:33:44:01(on wlan0)
	freq: 2412.0
	signal: -68.00 dBm
	SSID: Old11b
	Supported rates: 1.0* 2.0* 5.5* 11.0*
BSS 00:11:22:33:44:02(on wlan0)
	freq: 5180.0
	signal: -62.00 dBm
	SSID: Legacy11a
	Supported rates: 6.0* 9.0 12.0* 18.0 24.0* 36.0 48.0 54.0
BSS 00:11:22:33:44:03(on wlan0)
	freq: 2437.0
	signal: -59.00 dBm
	SSID: Legacy11g
	Supported rates: 1.0* 2.0* 5.5* 11.0* 6.0 9.0 12.0 18.0
	ERP: <no flags>
	Extended supported rates: 24.0 36.0 48.0 54.0
BSS 00:11:22:33:44:08(on wlan0)
	freq: 6175.0
	signal: -44.00 dBm
	SSID: NextGen8-UHR
	HE capabilities:
	EHT capabilities:
	UHR capabilities:
`
	got := ParseIWScan(scanRaw, "local")
	if len(got) != 4 {
		t.Fatalf("expected 4 APs, got %d: %+v", len(got), got)
	}
	wantGens := []string{"Wi-Fi 1", "Wi-Fi 2", "Wi-Fi 3", "Wi-Fi 8"}
	for i, want := range wantGens {
		if got[i].WiFiGen != want {
			t.Fatalf("AP %d expected %q, got %q", i, want, got[i].WiFiGen)
		}
	}

	linkB, err := ParseIWLink("Connected to 00:11:22:33:44:01 (on wlan0)\n\tSSID: Old11b\n\tfreq: 2412\n\tsignal: -67 dBm\n\ttx bitrate: 11.0 MBit/s\n", "local")
	if err != nil || linkB.WiFiGen != "Wi-Fi 1" {
		t.Fatalf("expected Wi-Fi 1 link, got %+v err=%v", linkB, err)
	}
	linkA, err := ParseIWLink("Connected to 00:11:22:33:44:02 (on wlan0)\n\tSSID: Legacy11a\n\tfreq: 5180\n\tsignal: -60 dBm\n\ttx bitrate: 54.0 MBit/s\n", "local")
	if err != nil || linkA.WiFiGen != "Wi-Fi 2" {
		t.Fatalf("expected Wi-Fi 2 link, got %+v err=%v", linkA, err)
	}
	linkG, err := ParseIWLink("Connected to 00:11:22:33:44:03 (on wlan0)\n\tSSID: Legacy11g\n\tfreq: 2437\n\tsignal: -58 dBm\n\ttx bitrate: 54.0 MBit/s\n", "local")
	if err != nil || linkG.WiFiGen != "Wi-Fi 3" {
		t.Fatalf("expected Wi-Fi 3 link, got %+v err=%v", linkG, err)
	}
	link8, err := ParseIWLinkSamples("Connected to 00:11:22:33:44:08 (on wlan0)\n\tMLD addr: 00:11:22:33:44:08\n\tSSID: NextGen8-UHR\n\tLink 0 BSSID 00:11:22:33:44:18\n\t\tfreq: 5180.0\n\t\tsignal: -42 dBm\n\t\ttx bitrate: 5764.8 MBit/s 320MHz UHR-MCS 13 UHR-NSS 2\n", "local")
	if err != nil || len(link8) != 1 || link8[0].WiFiGen != "Wi-Fi 8" {
		t.Fatalf("expected Wi-Fi 8 MLO link, got %+v err=%v", link8, err)
	}

	// Adversarial non-ASCII UTF-8 lines in nmcli output must be rejected cleanly.
	nonASCII := strings.Repeat("\u00e9", 10) + ":EvilSSID:6:2437:80\n"
	if gotBad := ParseNMCLI(nonASCII, "local"); len(gotBad) != 0 {
		t.Fatalf("expected non-ASCII nmcli line to be rejected, got %+v", gotBad)
	}
}
