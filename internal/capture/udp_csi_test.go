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
}
