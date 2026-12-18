# UDP CSI & Multi-Node Sensor Ingest Protocol

[Back to README](../README.md)

> **Status**: Implemented in both the Rust and Go backends (UDP listener, `POST /api/ingest`, OFDM CSI subcarrier processing, and the `emit-udp` test emitter), but **disabled and hidden in the web UI by default** (`UDP_CSI_UI_ENABLED = false` in `internal/server/web/app.js`).

## Enabling via CLI or HTTP Ingest

Launch WaveMap in `udp_csi` mode bound to loopback (default `127.0.0.1:5500`):

```bash
./dist/wavemap --listen 127.0.0.1:8080 --mode udp_csi --udp-addr 127.0.0.1:5500
```

You can also push JSON frames over HTTP to `POST /api/ingest` while running any capture mode.

## Packet Format

Send JSON packets over UDP to `127.0.0.1:5500` (or `POST /api/ingest`) from any Linux/MacOS node, Raspberry Pi, or ESP32-CSI / Nexmon / PicoScenes bridge:

```json
{
  "source_node": "node-west",
  "bssid": "aa:bb:cc:11:22:01",
  "ssid": "HomeMesh-5G",
  "freq_mhz": 5180,
  "rssi": -56.4,
  "csi": [22.1, 24.0, 21.8, 19.5, 23.4]
}
```

Batch format is also supported using a `"samples": [...]` array (up to `256` samples per frame, `512` CSI subcarriers per sample, `65_535` bytes per UDP datagram).

## Built-In Local Test Emitter

To test UDP CSI ingestion locally, start WaveMap with `--mode udp_csi --udp-addr 127.0.0.1:5500` and run the built-in test emitter (always include the `s` unit suffix on `--duration` so it works identically on both Rust and Go backends):

```bash
./dist/wavemap emit-udp --target 127.0.0.1:5500 --node node-west --bssid aa:bb:cc:11:22:01 --duration 30s
```
