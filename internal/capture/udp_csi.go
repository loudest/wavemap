package capture

import (
	"context"
	"encoding/json"
	"fmt"
	"math"
	"net"
	"strings"
	"sync"
	"time"

	"wavemap/internal/model"
	"wavemap/internal/rfmath"
)

const (
	maxUDPPacketBytes  = 65535
	maxSamplesPerFrame = 256
	maxCSISubcarriers  = 512
	maxCSIAmplitude    = 1_000_000.0
	maxUDPPacketsPerS  = 500
)

// UDPPacketSample decodes a batch item with pointer RSSI so missing "rssi" cannot default to 0 dBm.
type UDPPacketSample struct {
	BSSID       string    `json:"bssid"`
	SSID        string    `json:"ssid,omitempty"`
	Channel     int       `json:"channel,omitempty"`
	FreqMHz     int       `json:"freq_mhz,omitempty"`
	WiFiGen     string    `json:"wifi_gen,omitempty"`
	RSSI        *float64  `json:"rssi"`
	Noise       float64   `json:"noise,omitempty"`
	LinkQuality float64   `json:"link_quality,omitempty"`
	CSI         []float64 `json:"csi,omitempty"`
	SourceNode  string    `json:"source_node,omitempty"`
}

// UDPPacket accepts either a single sample or a batch of samples over UDP JSON.
// Compatible with ESP32-CSI bridges, Linux Nexmon/PicoScenes forwarders, and multi-node Ubuntu scanners.
type UDPPacket struct {
	SourceNode string            `json:"source_node"`
	Interface  string            `json:"interface,omitempty"`
	BSSID      string            `json:"bssid,omitempty"`
	SSID       string            `json:"ssid,omitempty"`
	Channel    int               `json:"channel,omitempty"`
	FreqMHz    int               `json:"freq_mhz,omitempty"`
	WiFiGen    string            `json:"wifi_gen,omitempty"`
	RSSI       *float64          `json:"rssi,omitempty"`
	Noise      float64           `json:"noise,omitempty"`
	CSI        []float64         `json:"csi,omitempty"`
	Samples    []UDPPacketSample `json:"samples,omitempty"`
}

// UDPCSISource listens on a UDP socket for JSON RSSI/CSI telemetry frames.
type UDPCSISource struct {
	addr string

	mu      sync.RWMutex
	healthy bool
	msg     string
	packets uint64
}

// NewUDPCSISource creates a UDP JSON ingest source bound to addr (e.g. "127.0.0.1:5500").
func NewUDPCSISource(addr string) *UDPCSISource {
	if addr == "" {
		addr = "127.0.0.1:5500"
	}
	return &UDPCSISource{
		addr: addr,
		msg:  fmt.Sprintf("starting UDP CSI listener on %s", addr),
	}
}

func (s *UDPCSISource) Mode() model.SourceMode { return model.SourceUDPCSI }
func (s *UDPCSISource) InterfaceName() string  { return "udp:" + s.addr }

func (s *UDPCSISource) Status() (bool, string) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	return s.healthy, s.msg
}

func (s *UDPCSISource) setStatus(ok bool, msg string) {
	s.mu.Lock()
	s.healthy = ok
	s.msg = msg
	s.mu.Unlock()
}

func (s *UDPCSISource) Start(ctx context.Context, out chan<- model.SignalFrame) error {
	pc, err := net.ListenPacket("udp", s.addr)
	if err != nil {
		s.setStatus(false, fmt.Sprintf("failed to bind UDP %s: %v", s.addr, err))
		<-ctx.Done()
		return nil
	}
	defer pc.Close()

	actualAddr := pc.LocalAddr().String()
	s.setStatus(true, fmt.Sprintf("listening on UDP %s (waiting for RSSI/CSI packets)", actualAddr))

	go func() {
		<-ctx.Done()
		_ = pc.Close()
	}()

	buf := make([]byte, 65535)
	rateWindowStart := time.Now()
	rateCount := 0
	for {
		n, remoteAddr, err := pc.ReadFrom(buf)
		if err != nil {
			if ctx.Err() != nil {
				return nil
			}
			continue
		}
		now := time.Now()
		if now.Sub(rateWindowStart) >= time.Second {
			rateWindowStart = now
			rateCount = 0
		}
		rateCount++
		if rateCount > maxUDPPacketsPerS {
			continue
		}
		frame, ok := ParseUDPPacket(buf[:n], remoteAddr.String())
		if !ok {
			continue
		}

		s.mu.Lock()
		s.packets++
		pkts := s.packets
		s.healthy = true
		s.msg = fmt.Sprintf("UDP %s active (%d packets received, last from %s)", actualAddr, pkts, remoteAddr.String())
		s.mu.Unlock()

		select {
		case out <- frame:
		default:
			// Drop frame under backpressure so UDP socket reader never stalls.
		}
	}
}

// ParseUDPPacket decodes a raw UDP JSON payload into a normalized SignalFrame.
func ParseUDPPacket(payload []byte, fallbackNode string) (model.SignalFrame, bool) {
	if len(payload) > maxUDPPacketBytes {
		return model.SignalFrame{}, false
	}
	var pkt UDPPacket
	if err := json.Unmarshal(payload, &pkt); err != nil {
		return model.SignalFrame{}, false
	}

	rawNode := strings.TrimSpace(pkt.SourceNode)
	if rawNode == "" {
		rawNode = fallbackNode
		if host, _, err := net.SplitHostPort(fallbackNode); err == nil && host != "" {
			rawNode = host
		}
	}
	node := SanitizeUntrustedText(rawNode, 64)
	if node == "" {
		node = "udp-node"
	}

	filterCSI := func(raw []float64) []float64 {
		if len(raw) == 0 {
			return nil
		}
		limit := len(raw)
		if limit > maxCSISubcarriers {
			limit = maxCSISubcarriers
		}
		out := make([]float64, 0, limit)
		for _, v := range raw[:limit] {
			if !math.IsNaN(v) && !math.IsInf(v, 0) && v >= 0 && v <= maxCSIAmplitude {
				out = append(out, v)
			}
		}
		return out
	}

	var samples []model.SignalSample
	if len(pkt.Samples) > 0 {
		limit := len(pkt.Samples)
		if limit > maxSamplesPerFrame {
			limit = maxSamplesPerFrame
		}
		for _, rawSm := range pkt.Samples[:limit] {
			if rawSm.RSSI == nil {
				continue
			}
			rssi := *rawSm.RSSI
			bssid := strings.ToLower(SanitizeUntrustedText(rawSm.BSSID, 64))
			if bssid == "" || math.IsNaN(rssi) || math.IsInf(rssi, 0) || rssi < -120 || rssi >= 0 {
				continue
			}
			srcNode := SanitizeUntrustedText(rawSm.SourceNode, 64)
			if srcNode == "" {
				srcNode = node
			}
			noise := rawSm.Noise
			if math.IsNaN(noise) || math.IsInf(noise, 0) || noise == 0 || noise < -120 || noise > -10 {
				noise = -95
			}
			freq := rawSm.FreqMHz
			if freq < 0 || freq > 10000 {
				freq = 0
			}
			ch := rawSm.Channel
			if ch < 0 || ch > 300 {
				ch = 0
			}
			if ch == 0 && freq > 0 {
				ch = rfmath.FreqMHzToChannel(freq)
			}
			lq := rawSm.LinkQuality
			if math.IsNaN(lq) || math.IsInf(lq, 0) || lq == 0 {
				lq = rfmath.RSSIToQuality(rssi)
			} else {
				lq = rfmath.Clamp(lq, 0, 1)
			}
			samples = append(samples, model.SignalSample{
				BSSID:       bssid,
				SSID:        SanitizeUntrustedText(rawSm.SSID, 64),
				Channel:     ch,
				FreqMHz:     freq,
				WiFiGen:     NormalizeWiFiGen(rawSm.WiFiGen),
				RSSI:        rssi,
				Noise:       noise,
				LinkQuality: lq,
				CSI:         filterCSI(rawSm.CSI),
				SourceNode:  srcNode,
			})
		}
	} else if pkt.BSSID != "" && pkt.RSSI != nil {
		bssid := strings.ToLower(SanitizeUntrustedText(pkt.BSSID, 64))
		rssi := *pkt.RSSI
		if bssid == "" || math.IsNaN(rssi) || math.IsInf(rssi, 0) || rssi < -120 || rssi >= 0 {
			return model.SignalFrame{}, false
		}
		noise := pkt.Noise
		if math.IsNaN(noise) || math.IsInf(noise, 0) || noise == 0 || noise < -120 || noise > -10 {
			noise = -95
		}
		freq := pkt.FreqMHz
		if freq < 0 || freq > 10000 {
			freq = 0
		}
		ch := pkt.Channel
		if ch < 0 || ch > 300 {
			ch = 0
		}
		if ch == 0 && freq > 0 {
			ch = rfmath.FreqMHzToChannel(freq)
		}
		ssid := SanitizeUntrustedText(pkt.SSID, 64)
		if ssid == "" {
			ssid = "csi-link"
		}
		samples = append(samples, model.SignalSample{
			BSSID:       bssid,
			SSID:        ssid,
			Channel:     ch,
			FreqMHz:     freq,
			WiFiGen:     NormalizeWiFiGen(pkt.WiFiGen),
			RSSI:        rssi,
			Noise:       noise,
			LinkQuality: rfmath.RSSIToQuality(rssi),
			CSI:         filterCSI(pkt.CSI),
			SourceNode:  node,
		})
	}

	if len(samples) == 0 {
		return model.SignalFrame{}, false
	}

	iface := SanitizeUntrustedText(pkt.Interface, 32)
	if iface == "" {
		iface = "udp"
	}

	return model.SignalFrame{
		Timestamp:  time.Now(),
		SourceMode: model.SourceUDPCSI,
		Interface:  iface,
		Samples:    samples,
	}, true
}
