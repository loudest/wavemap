package capture

import "testing"

func TestParseProcWireless(t *testing.T) {
	raw := `Inter-| sta-|   Quality        |   Discarded packets               | Missed | WE
 face | tus | link level noise |  nwid  crypt   frag  retry   misc | beacon | 22
 wlp2s0: 0000   58.  -52.  -96.        0      0      0      0     12        0
 wlan1: 0000   42.  190.  161.        0      0      0      0      0        0
`
	got := ParseProcWireless(raw, "", "local")
	if len(got) != 2 {
		t.Fatalf("expected 2 samples, got %d", len(got))
	}
	if got[0].BSSID != "proc:wlp2s0" || got[0].RSSI != -52 || got[0].Noise != -96 {
		t.Fatalf("unexpected wlp2s0 sample: %+v", got[0])
	}
	// Unsigned 190 -> 190 - 256 = -66 dBm
	if got[1].RSSI != -66 || got[1].Noise != -95 {
		t.Fatalf("unexpected unsigned conversion for wlan1: %+v", got[1])
	}

	filtered := ParseProcWireless(raw, "wlp2s0", "local")
	if len(filtered) != 1 || filtered[0].BSSID != "proc:wlp2s0" {
		t.Fatalf("filter failed: %+v", filtered)
	}
}
