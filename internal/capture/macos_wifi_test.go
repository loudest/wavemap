package capture

import (
	"testing"
	"time"

	"wavemap/internal/model"
)

func TestParseSystemProfilerJSON(t *testing.T) {
	raw := `{
	  "SPAirPortDataType": [
	    {
	      "spairport_airport_interfaces": [
	        {
	          "_name": "en0",
	          "spairport_current_network_information": {
	            "_name": "<redacted>",
	            "spairport_network_channel": "161 (5GHz, 80MHz)",
	            "spairport_security_mode": "spairport_security_mode_wpa3_personal",
	            "spairport_signal_noise": "-42 dBm / -83 dBm"
	          },
	          "spairport_airport_other_local_wireless_networks": [
	            {
	              "_name": "<redacted>",
	              "spairport_network_channel": "10 (2GHz, 20MHz)",
	              "spairport_security_mode": "spairport_security_mode_wpa2_personal",
	              "spairport_signal_noise": "-36 dBm / -81 dBm"
	            },
	            {
	              "_name": "Studio5G",
	              "spairport_network_bssid": "AA:BB:CC:11:22:33",
	              "spairport_network_channel": "36 (5GHz, 80MHz)",
	              "spairport_security_mode": "spairport_security_mode_wpa3_personal",
	              "spairport_signal_noise": "-55 dBm / -89 dBm"
	            }
	          ]
	        }
	      ]
	    }
	  ]
	}`

	iface, got := ParseSystemProfilerJSON([]byte(raw), "", "local")
	if iface != "en0" {
		t.Fatalf("expected en0, got %q", iface)
	}
	if len(got) != 3 {
		t.Fatalf("expected 3 AP samples, got %d", len(got))
	}
	if got[0].Channel != 161 || got[0].FreqMHz != 5805 || got[0].RSSI != -42 {
		t.Fatalf("unexpected connected sample: %+v", got[0])
	}
	foundNamed := false
	for _, sm := range got {
		if sm.BSSID == "aa:bb:cc:11:22:33" && sm.SSID == "Studio5G" {
			foundNamed = true
		}
	}
	if !foundNamed {
		t.Fatalf("expected named AP Studio5G in %+v", got)
	}
}

func TestRedactedAPMatcherNoRankShuffle(t *testing.T) {
	matcher := NewRedactedAPMatcher()
	now := time.Now()
	conn := &model.SignalSample{
		BSSID:   "mac:en0:connected:ch161",
		SSID:    "loudest (connected)",
		Channel: 161,
		FreqMHz: 5805,
		RSSI:    -35.0,
	}

	// Scan 1: connected duplicate (-33) + distant neighbor (-75).
	s1 := matcher.Assign([]RawMacAP{
		{Channel: 161, Band: "5GHz", Width: "80MHz", Security: "WPA3", RSSI: -33.0, Noise: -95.0},
		{Channel: 161, Band: "5GHz", Width: "80MHz", Security: "WPA3", RSSI: -75.0, Noise: -95.0},
	}, conn, "local", now)
	if len(s1) != 1 || s1[0].BSSID != "mac:ch161-5ghz-80mhz-wpa3:1" || s1[0].RSSI != -75.0 {
		t.Fatalf("expected connected dup stripped and neighbor on slot :1, got %+v", s1)
	}

	// Scan 2: new strong AP (-48) appears; distant neighbor (-74) must stay on slot :1.
	s2 := matcher.Assign([]RawMacAP{
		{Channel: 161, Band: "5GHz", Width: "80MHz", Security: "WPA3", RSSI: -35.0, Noise: -95.0},
		{Channel: 161, Band: "5GHz", Width: "80MHz", Security: "WPA3", RSSI: -48.0, Noise: -95.0},
		{Channel: 161, Band: "5GHz", Width: "80MHz", Security: "WPA3", RSSI: -74.0, Noise: -95.0},
	}, conn, "local", now.Add(4*time.Second))
	if len(s2) != 2 {
		t.Fatalf("expected 2 non-connected APs, got %+v", s2)
	}
	byID := map[string]float64{}
	for _, sm := range s2 {
		byID[sm.BSSID] = sm.RSSI
	}
	if byID["mac:ch161-5ghz-80mhz-wpa3:1"] != -74.0 || byID["mac:ch161-5ghz-80mhz-wpa3:2"] != -48.0 {
		t.Fatalf("expected persistent nearest-RSSI slot assignment, got %+v", byID)
	}
}

func TestMacOSWiFi4To7AndBandIsolation(t *testing.T) {
	if got := parseMacPHYMode("802.11n", "2.4GHz"); got != "Wi-Fi 4" {
		t.Fatalf("expected Wi-Fi 4, got %q", got)
	}
	if got := parseMacPHYMode("802.11ac", "5GHz"); got != "Wi-Fi 5" {
		t.Fatalf("expected Wi-Fi 5, got %q", got)
	}
	if got := parseMacPHYMode("802.11ax", "5GHz"); got != "Wi-Fi 6" {
		t.Fatalf("expected Wi-Fi 6, got %q", got)
	}
	if got := parseMacPHYMode("802.11ax", "6GHz"); got != "Wi-Fi 6E" {
		t.Fatalf("expected Wi-Fi 6E, got %q", got)
	}
	if got := parseMacPHYMode("802.11be", "6GHz"); got != "Wi-Fi 7" {
		t.Fatalf("expected Wi-Fi 7, got %q", got)
	}

	ch2, band2, width2 := parseMacChannelSpec("2 (6GHz, 320MHz)")
	freq2 := channelToFreqMHz(ch2, band2)
	if ch2 != 2 || band2 != "6GHz" || width2 != "320MHz" || freq2 != 5935 {
		t.Fatalf("expected 6GHz Ch2 320MHz @ 5935 MHz, got ch=%d band=%q width=%q freq=%d", ch2, band2, width2, freq2)
	}

	// Connected on 2.4 GHz Ch 1 must NOT strip a 6 GHz Ch 1 Wi-Fi 7 AP.
	matcher := NewRedactedAPMatcher()
	now := time.Now()
	conn := &model.SignalSample{
		BSSID:   "mac:en0:connected:2g:ch1",
		SSID:    "Home24 (connected)",
		Channel: 1,
		FreqMHz: 2412,
		WiFiGen: "Wi-Fi 4",
		RSSI:    -42.0,
	}
	res := matcher.Assign([]RawMacAP{
		{Channel: 1, Band: "2.4GHz", Width: "20MHz", Security: "WPA2", WiFiGen: "Wi-Fi 4", RSSI: -41.0, Noise: -92.0},
		{Channel: 1, Band: "6GHz", Width: "320MHz", Security: "WPA3", WiFiGen: "Wi-Fi 7", RSSI: -44.0, Noise: -95.0},
	}, conn, "local", now)
	if len(res) != 1 || res[0].FreqMHz != 5955 || res[0].WiFiGen != "Wi-Fi 7" {
		t.Fatalf("expected 6GHz Ch1 Wi-Fi 7 AP preserved when connected to 2.4GHz Ch1, got %+v", res)
	}
}

func TestMacOSWiFiOnlyRejectsEthernet(t *testing.T) {
	raw := `
Hardware Port: USB 10/100/1G/2.5G LAN
Device: en8
Ethernet Address: 00:e0:4c:68:00:0f

Hardware Port: Ethernet Adapter (en4)
Device: en4
Ethernet Address: f6:19:13:d6:51:6c

Hardware Port: Thunderbolt Bridge
Device: bridge0
Ethernet Address: 36:4f:1f:d5:e9:40

Hardware Port: Ethernet
Device: en0
Ethernet Address: aa:bb:cc:dd:ee:00

Hardware Port: Wi-Fi
Device: en1
Ethernet Address: bc:d0:74:27:28:74

Hardware Port: 802.11ac USB WLAN
Device: en9
Ethernet Address: bc:d0:74:27:28:99
`
	ports := ParseMacOSHardwarePorts(raw)
	if len(ports) != 6 {
		t.Fatalf("expected 6 hardware ports, got %d", len(ports))
	}

	got, err := ValidateMacOSWiFiInterfaceWith("", ports)
	if err != nil || got != "en1" {
		t.Fatalf("expected auto to pick Wi-Fi en1 (not Ethernet en0), got %q err=%v", got, err)
	}
	if got, err := ValidateMacOSWiFiInterfaceWith("en9", ports); err != nil || got != "en9" {
		t.Fatalf("expected USB WLAN en9 to be accepted as Wi-Fi, got %q err=%v", got, err)
	}
	for _, wired := range []string{"en0", "en4", "en8", "bridge0"} {
		if _, err := ValidateMacOSWiFiInterfaceWith(wired, ports); err == nil {
			t.Fatalf("expected wired/non-Wi-Fi interface %q to be rejected", wired)
		}
	}
	ethOnly := ParseMacOSHardwarePorts("Hardware Port: Ethernet\nDevice: en0\n")
	if _, err := ValidateMacOSWiFiInterfaceWith("", ethOnly); err == nil {
		t.Fatal("expected Ethernet-only MacOS host to return error instead of falling back to en0")
	}
}

func TestParsePHYModeWiFi1ToWiFi8(t *testing.T) {
	cases := []struct {
		raw  string
		band string
		want string
	}{
		{"802.11b", "2.4GHz", "Wi-Fi 1"},
		{"802.11a", "5GHz", "Wi-Fi 2"},
		{"802.11b/g", "2.4GHz", "Wi-Fi 3"},
		{"802.11a/b/g", "2.4GHz", "Wi-Fi 3"},
		{"802.11a/b/g", "5GHz", "Wi-Fi 2"},
		{"802.11a/b/g/n", "2.4GHz", "Wi-Fi 4"},
		{"802.11a/n/ac", "5GHz", "Wi-Fi 5"},
		{"802.11a/n/ac/ax", "5GHz", "Wi-Fi 6"},
		{"802.11ax", "6GHz", "Wi-Fi 6E"},
		{"802.11a/n/ac/ax/be", "6GHz", "Wi-Fi 7"},
		{"802.11a/n/ac/ax/be/bn", "6GHz", "Wi-Fi 8"},
		{"Wi-Fi 8 (UHR)", "5GHz", "Wi-Fi 8"},
		{"none", "5GHz", ""},
	}
	for _, tc := range cases {
		if got := parseMacPHYMode(tc.raw, tc.band); got != tc.want {
			t.Fatalf("parseMacPHYMode(%q, %q) = %q, want %q", tc.raw, tc.band, got, tc.want)
		}
	}
}
