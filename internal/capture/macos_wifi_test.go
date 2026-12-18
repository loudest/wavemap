package capture

import "testing"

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
	if got[2].BSSID != "aa:bb:cc:11:22:33" || got[2].SSID != "Studio5G" {
		t.Fatalf("unexpected named AP sample: %+v", got[2])
	}
}
