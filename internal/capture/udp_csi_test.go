package capture

import "testing"

func TestParseUDPPacketSingleAndBatch(t *testing.T) {
	single := `{"source_node":"esp32-living","bssid":"AA:BB:CC:11:22:01","ssid":"MainAP","freq_mhz":5180,"rssi":-54.5,"csi":[21.1,24.5,19.8,22.0]}`
	f1, ok := ParseUDPPacket([]byte(single), "192.168.1.50:9999")
	if !ok || len(f1.Samples) != 1 {
		t.Fatalf("failed to parse single UDP packet: ok=%v frame=%+v", ok, f1)
	}
	if f1.Samples[0].BSSID != "aa:bb:cc:11:22:01" || f1.Samples[0].Channel != 36 || len(f1.Samples[0].CSI) != 4 {
		t.Fatalf("unexpected single sample: %+v", f1.Samples[0])
	}

	batch := `{"source_node":"rpi-office","samples":[{"bssid":"aa:bb:cc:11:22:01","ssid":"AP1","rssi":-58},{"bssid":"aa:bb:cc:11:22:02","ssid":"AP2","rssi":-67}]}`
	f2, ok := ParseUDPPacket([]byte(batch), "10.0.0.5:5500")
	if !ok || len(f2.Samples) != 2 {
		t.Fatalf("failed to parse batch UDP packet: ok=%v frame=%+v", ok, f2)
	}
	if f2.Samples[1].SourceNode != "rpi-office" {
		t.Fatalf("expected inherited source_node, got %q", f2.Samples[1].SourceNode)
	}

	// Untrusted wifi_gen strings must normalize strictly against Wi-Fi 1..8 allowlist.
	spoofed := `{"source_node":"n1","samples":[{"bssid":"aa:bb:cc:11:22:01","rssi":-55,"wifi_gen":"Wi-Fi 8"},{"bssid":"aa:bb:cc:11:22:02","rssi":-60,"wifi_gen":"Wi-Fi 99<script>"}]}`
	f3, ok := ParseUDPPacket([]byte(spoofed), "127.0.0.1:5500")
	if !ok || len(f3.Samples) != 2 {
		t.Fatalf("expected 2 samples, got ok=%v len=%d", ok, len(f3.Samples))
	}
	if f3.Samples[0].WiFiGen != "Wi-Fi 8" || f3.Samples[1].WiFiGen != "" {
		t.Fatalf("unexpected normalized WiFiGen values: %q, %q", f3.Samples[0].WiFiGen, f3.Samples[1].WiFiGen)
	}
}
