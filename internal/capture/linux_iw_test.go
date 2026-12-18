package capture

import "testing"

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

	link, err := ParseIWLink("Connected to 5a:04:4f:23:ff:4d (on wlp0s20f3)\n\tSSID: loudest\n\tfreq: 5805.0\n\tsignal: -44 dBm\n", "local")
	if err != nil {
		t.Fatalf("unexpected float freq iw link error: %v", err)
	}
	if link.FreqMHz != 5805 || link.Channel != 161 {
		t.Fatalf("unexpected float freq link: %+v", link)
	}
}
