package main

import (
	"context"
	"encoding/json"
	"flag"
	"fmt"
	"log"
	"math"
	"net"
	"net/http"
	"os"
	"os/signal"
	"runtime"
	"strings"
	"sync"
	"syscall"
	"time"

	"wavemap/internal/capture"
	"wavemap/internal/model"
	"wavemap/internal/server"
)

func main() {
	if len(os.Args) > 1 && os.Args[1] == "emit-udp" {
		runUDPEmitter(os.Args[2:])
		return
	}

	listenAddr := flag.String("listen", "127.0.0.1:8080", "HTTP server listen address (e.g. 127.0.0.1:8080 or 0.0.0.0:8080)")
	dataDir := flag.String("data-dir", "./data", "Directory for floorplan JSON and session recordings")
	modeStr := flag.String("mode", "auto", "Capture mode: auto, macos_wifi, linux_iw, linux_proc, udp_csi, simulator")
	iface := flag.String("iface", "", "Wireless interface (e.g. en0 on macOS, wlan0 on Linux; auto-detected if empty)")
	udpAddr := flag.String("udp-addr", "127.0.0.1:5500", "UDP listen address for CSI/RSSI packets")
	hz := flag.Int("hz", 8, "SSE UI telemetry broadcast rate in Hz")
	flag.Parse()

	mode := resolveMode(*modeStr)
	broadcastHz := *hz
	if broadcastHz < 1 {
		broadcastHz = 1
	} else if broadcastHz > 60 {
		broadcastHz = 60
	}
	if !capture.IsValidUDPAddr(*udpAddr) {
		log.Fatalf("invalid --udp-addr %q: expected host:port or :port", *udpAddr)
	}
	if trimmed := strings.TrimSpace(*iface); trimmed != "" && !strings.EqualFold(trimmed, "auto") {
		if _, err := capture.ValidateSourceWiFiInterface(mode, trimmed); err != nil {
			log.Printf("WARNING: %v", err)
		}
	}

	listen := strings.TrimSpace(*listenAddr)
	if listen == "" {
		listen = "127.0.0.1:8080"
	}

	ln, err := net.Listen("tcp", listen)
	if err != nil {
		log.Fatalf("failed to bind %s: %v", listen, err)
	}

	srv, err := server.New(server.Config{
		ListenAddr:  listen,
		DataDir:     *dataDir,
		InitialMode: mode,
		Interface:   *iface,
		UDPAddr:     *udpAddr,
		BroadcastHz: broadcastHz,
	})
	if err != nil {
		_ = ln.Close()
		log.Fatalf("failed to initialize WaveMap server: %v", err)
	}
	srv.SetBoundAddr(ln.Addr())

	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()

	srv.StartBackground(ctx)

	httpServer := &http.Server{
		Addr:              listen,
		Handler:           srv.Handler(),
		BaseContext:       func(net.Listener) context.Context { return ctx },
		ReadHeaderTimeout: 10 * time.Second,
		IdleTimeout:       60 * time.Second,
		MaxHeaderBytes:    16 << 10,
	}

	boundStr := ln.Addr().String()
	if !server.IsLoopbackListenAddr(boundStr) {
		log.Printf("SECURITY WARNING: binding unauthenticated HTTP API to %s; prefer 127.0.0.1:8080 or protect with a firewall/reverse proxy.", boundStr)
	}
	if mode == model.SourceUDPCSI && !server.IsLoopbackListenAddr(*udpAddr) {
		log.Printf("SECURITY WARNING: binding unauthenticated UDP CSI ingest to non-loopback address %s; restrict with a firewall or bind to 127.0.0.1:5500.", *udpAddr)
	}

	go func() {
		<-ctx.Done()
		shutdownCtx, cancel := context.WithTimeout(context.Background(), 4*time.Second)
		defer cancel()
		_ = httpServer.Shutdown(shutdownCtx)
	}()

	displayURL := "http://" + boundStr
	log.Printf("WaveMap Wi-Fi Room Mapper & Movement Tracker starting on %s (mode=%s, os=%s/%s)",
		displayURL, mode, runtime.GOOS, runtime.GOARCH)
	limitedLn := newLimitListener(ln, 128)
	if err := httpServer.Serve(limitedLn); err != nil && err != http.ErrServerClosed {
		log.Fatalf("HTTP server error: %v", err)
	}
}

type limitListener struct {
	net.Listener
	sem       chan struct{}
	done      chan struct{}
	closeOnce sync.Once
}

func newLimitListener(l net.Listener, maxConns int) net.Listener {
	return &limitListener{
		Listener: l,
		sem:      make(chan struct{}, maxConns),
		done:     make(chan struct{}),
	}
}

func (l *limitListener) Accept() (net.Conn, error) {
	select {
	case <-l.done:
		return nil, net.ErrClosed
	case l.sem <- struct{}{}:
	}
	c, err := l.Listener.Accept()
	if err != nil {
		<-l.sem
		return nil, err
	}
	return &limitListenerConn{Conn: c, sem: l.sem}, nil
}

func (l *limitListener) Close() error {
	var err error
	l.closeOnce.Do(func() {
		close(l.done)
		err = l.Listener.Close()
	})
	return err
}

type limitListenerConn struct {
	net.Conn
	sem       chan struct{}
	closeOnce sync.Once
}

func (c *limitListenerConn) Close() error {
	err := c.Conn.Close()
	c.closeOnce.Do(func() {
		<-c.sem
	})
	return err
}

func resolveMode(flagVal string) model.SourceMode {
	switch flagVal {
	case "simulator":
		return model.SourceSimulator
	case "linux_iw":
		return model.SourceLinuxIW
	case "linux_proc":
		return model.SourceLinuxProc
	case "macos_wifi":
		return model.SourceMacOSWifi
	case "udp_csi":
		return model.SourceUDPCSI
	default:
		if runtime.GOOS == "darwin" && len(capture.DetectMacOSWirelessInterfaces()) > 0 {
			return model.SourceMacOSWifi
		}
		if runtime.GOOS == "linux" && len(capture.DetectLinuxWirelessInterfaces()) > 0 {
			return model.SourceLinuxIW
		}
		return model.SourceSimulator
	}
}

// runUDPEmitter streams synthetic multi-node CSI/RSSI UDP JSON packets for testing udp_csi mode.
func runUDPEmitter(args []string) {
	fs := flag.NewFlagSet("emit-udp", flag.ExitOnError)
	target := fs.String("target", "127.0.0.1:5500", "Target UDP host:port")
	node := fs.String("node", "node-west", "Sensor node ID matching a floorplan sensor anchor")
	bssid := fs.String("bssid", "aa:bb:cc:11:22:01", "AP BSSID matching a floorplan AP anchor")
	duration := fs.Duration("duration", 20*time.Second, "How long to emit test packets")
	_ = fs.Parse(args)

	conn, err := net.Dial("udp", *target)
	if err != nil {
		log.Fatalf("failed to dial UDP %s: %v", *target, err)
	}
	defer conn.Close()

	log.Printf("Emitting UDP CSI/RSSI telemetry to %s (node=%s, bssid=%s) for %s...", *target, *node, *bssid, *duration)
	end := time.Now().Add(*duration)
	ticker := time.NewTicker(125 * time.Millisecond)
	defer ticker.Stop()

	t := 0.0
	for now := range ticker.C {
		if now.After(end) {
			break
		}
		t += 0.25
		// Alternate calm vs simulated human crossing wave.
		motion := 0.0
		if math.Sin(t*0.35) > 0.1 {
			motion = (math.Sin(t*0.35) - 0.1) * 1.1
		}
		rssi := -54.0 - motion*7.5 + math.Sin(t*2.1)*motion*1.8
		csi := make([]float64, 52)
		for k := range csi {
			csi[k] = math.Round((22.0+4.0*math.Sin(float64(k)*0.18)+motion*8.5*math.Sin(float64(k)*0.45+t*2.0))*100) / 100
		}
		pkt := capture.UDPPacket{
			SourceNode: *node,
			BSSID:      *bssid,
			SSID:       "UDP-CSI-AP",
			FreqMHz:    5180,
			RSSI:       &rssi,
			CSI:        csi,
		}
		data, _ := json.Marshal(pkt)
		_, _ = conn.Write(data)
	}
	fmt.Println("UDP emission complete.")
}
