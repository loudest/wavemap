package capture

import (
	"context"
	"encoding/json"
	"fmt"
	"net"
	"strings"
	"sync"
	"time"

	"wavemap/internal/model"
	"wavemap/internal/rfmath"
)

// UDPPacket accepts either a single sample or a batch of samples over UDP JSON.
// Compatible with ESP32-CSI bridges, Linux Nexmon/PicoScenes forwarders, and multi-node Ubuntu scanners.
type UDPPacket struct {
	SourceNode string               `json:"source_node"`
	Interface  string               `json:"interface,omitempty"`
	BSSID      string               `json:"bssid,omitempty"`
	SSID       string               `json:"ssid,omitempty"`
	Channel    int                  `json:"channel,omitempty"`
	FreqMHz    int                  `json:"freq_mhz,omitempty"`
	WiFiGen    string               `json:"wifi_gen,omitempty"`
	RSSI       *float64             `json:"rssi,omitempty"`
	Noise      float64              `json:"noise,omitempty"`
	CSI        []float64            `json:"csi,omitempty"`
	Samples    []model.SignalSample `json:"samples,omitempty"`
}

// UDPCSISource listens on a UDP socket for JSON RSSI/CSI telemetry frames.
type UDPCSISource struct {
	addr string

	mu      sync.RWMutex
	healthy bool
	msg     string
	packets uint64
}

// NewUDPCSISource creates a UDP JSON ingest source bound to addr (e.g. ":5500").
func NewUDPCSISource(addr string) *UDPCSISource {
	if addr == "" {
		addr = ":5500"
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
	for {
		n, remoteAddr, err := pc.ReadFrom(buf)
		if err != nil {
			if ctx.Err() != nil {
				return nil
			}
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
		case <-ctx.Done():
			return nil
		}
	}
}

// ParseUDPPacket decodes a raw UDP JSON payload into a normalized SignalFrame.
func ParseUDPPacket(payload []byte, fallbackNode string) (model.SignalFrame, bool) {
	var pkt UDPPacket
	if err := json.Unmarshal(payload, &pkt); err != nil {
		return model.SignalFrame{}, false
	}

	node := strings.TrimSpace(pkt.SourceNode)
	if node == "" {
		node = fallbackNode
		if host, _, err := net.SplitHostPort(fallbackNode); err == nil && host != "" {
			node = host
		}
	}

	var samples []model.SignalSample
	if len(pkt.Samples) > 0 {
		for _, sm := range pkt.Samples {
			if sm.BSSID == "" {
				continue
			}
			sm.BSSID = strings.ToLower(sm.BSSID)
			if sm.SourceNode == "" {
				sm.SourceNode = node
			}
			if sm.Noise == 0 {
				sm.Noise = -95
			}
			if sm.Channel == 0 && sm.FreqMHz > 0 {
				sm.Channel = rfmath.FreqMHzToChannel(sm.FreqMHz)
			}
			if sm.LinkQuality == 0 {
				sm.LinkQuality = rfmath.RSSIToQuality(sm.RSSI)
			}
			samples = append(samples, sm)
		}
	} else if pkt.BSSID != "" && pkt.RSSI != nil {
		noise := pkt.Noise
		if noise == 0 {
			noise = -95
		}
		ch := pkt.Channel
		if ch == 0 && pkt.FreqMHz > 0 {
			ch = rfmath.FreqMHzToChannel(pkt.FreqMHz)
		}
		ssid := pkt.SSID
		if ssid == "" {
			ssid = "csi-link"
		}
		samples = append(samples, model.SignalSample{
			BSSID:       strings.ToLower(pkt.BSSID),
			SSID:        ssid,
			Channel:     ch,
			FreqMHz:     pkt.FreqMHz,
			WiFiGen:     pkt.WiFiGen,
			RSSI:        *pkt.RSSI,
			Noise:       noise,
			LinkQuality: rfmath.RSSIToQuality(*pkt.RSSI),
			CSI:         pkt.CSI,
			SourceNode:  node,
		})
	}

	if len(samples) == 0 {
		return model.SignalFrame{}, false
	}

	iface := pkt.Interface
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
