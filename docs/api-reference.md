# CLI & HTTP/SSE API Reference

[Back to README](../README.md)

Both the Rust and Go backends expose identical CLI flags, REST routes, and SSE telemetry streams. All mutating routes (`POST`, `PUT`, `DELETE`) and sensitive reads (`GET /api/state`, `/api/stream`, `/api/recordings`, `/api/walls/config`, `/api/walls/context`) enforce Same-Origin checks and loopback `Host` validation when bound to loopback.

## CLI Flags

### Server Mode (`wavemap`)

```bash
./dist/wavemap \
  --listen 127.0.0.1:8080 \
  --data-dir ./data \
  --mode auto \
  --iface "" \
  --udp-addr 127.0.0.1:5500 \
  --hz 8
```

| Flag | Default | Description |
| --- | --- | --- |
| `--listen` | `127.0.0.1:8080` | HTTP listen address (`host:port` or `:port`). Warns on any non-loopback bind. |
| `--data-dir` | `./data` | Directory (`0700`) for `floorplan.json` and `recordings/*.jsonl`. |
| `--mode` | `auto` | Capture mode: `auto`, `macos_wifi`, `linux_iw`, `linux_proc`, `udp_csi`, or `simulator`. |
| `--iface` | `""` (auto) | Wi-Fi interface name (e.g. `en0`, `wlan0`); Ethernet/virtual NICs are rejected. |
| `--udp-addr` | `127.0.0.1:5500` | UDP listen address for `udp_csi` mode (validated on startup; warns if non-loopback). |
| `--hz` | `8` | SSE UI telemetry broadcast rate in Hz (clamped to `1..=60`). |

### UDP Test Emitter (`wavemap emit-udp`)

```bash
./dist/wavemap emit-udp \
  --target 127.0.0.1:5500 \
  --node node-west \
  --bssid aa:bb:cc:11:22:01 \
  --duration 20s
```

Always include a unit suffix (`ms`, `s`, or `m`, e.g. `20s`) on `--duration` for full compatibility across both Rust and Go binaries.

## HTTP & SSE Endpoints

### Health, State & Live Stream

| Method & Path | Description |
| --- | --- |
| `GET /api/health` | Returns `{"status":"ok","backend":"rust|go","os":"...","arch":"..."}`. |
| `GET /api/state` | Returns current `floorplan`, `telemetry` snapshot (each `targets[]` entry includes a `densepose` RF Re-ID profile with `signature_id`, `mode`, `posture`, `reid_confidence`, `reid_matches`, `height_est_m`, `gait_hz`, 6-zone `body_parts`, and 12-D `embedding`), and `recordings` list. |
| `GET /api/stream` | Server-Sent Events (`text/event-stream`) pushing JSON telemetry snapshots at `--hz` (capped at `32` concurrent clients). |

### Floorplan & RF Fingerprints

| Method & Path | Description |
| --- | --- |
| `PUT /api/floorplan` | Sanitizes and atomically saves a floorplan JSON object to `floorplan.json`. |
| `POST /api/floorplan/preset` | Loads a built-in floorplan preset (`{"preset":"room|studio|apartment|blank"}`). |
| `POST /api/fingerprints` | Captures an RF survey fingerprint at `{"x":3.0,"y":4.0,"label":"..."}`. |
| `DELETE /api/fingerprints` | Clears all fingerprints, or a single fingerprint when `?id=<id>` is passed. |

### Capture, Calibration, Mesh & Simulator

| Method & Path | Description |
| --- | --- |
| `POST /api/source` | Switches capture `mode` / `interface` / `udp_addr` and/or updates `motion_threshold` (`0.03..0.90`), `path_loss_exponent` (`1.5..5.0`), and `trail_retention_min` (`1..60`). |
| `POST /api/mesh/config` | Configures `auto_mesh`, `max_nodes` (`0` = all detected Wi-Fi signals up to `512`, or `1..512`), `base_ssid`, and per-AP vertical layer overrides via `override_bssid` and `override_layer` (`above`, `room`, `below`). |
| `POST /api/calibration/baseline` | Starts a calm-room baseline calibration (`{"duration_sec":3.0}`, optional JSON body; valid range `0 < duration_sec <= 15`). |
| `POST /api/simulator/control` | Controls simulator `paused`, `auto_walk`, `speed_scale` (`0.2..3.0`), `person_count` (`0..3`), and primary walker destination (`move_to_x`, `move_to_y`, `immediate`). |
| `POST /api/ingest` | Ingests a single RSSI/CSI sample or `"samples": [...]` batch (`202 Accepted`; see [UDP CSI Protocol](udp-csi-protocol.md)). |

### Session Recordings & Replay (REST API)

| Method & Path | Description |
| --- | --- |
| `GET /api/recordings` | Lists regular `.jsonl` recording files (newest first, up to `256` entries). |
| `POST /api/recordings/start` | Starts recording frames to a new `0600` JSONL file (`{"label":"..."}`, optional JSON body). |
| `POST /api/recordings/stop` | Stops the active recording and returns the updated recordings list. |
| `POST /api/recordings/replay` | Replays a saved recording (`{"name":"capture-....jsonl"}`; capped at `50 MiB` / `20_000` frames). |

### Wall Inference (Edge / Browser 3B / Local LLM)

| Method & Path | Description |
| --- | --- |
| `GET /api/walls/config` | Returns current wall inference mode, model/endpoint settings, and active wall counts. |
| `POST /api/walls/config` | Updates `mode` (`edge`, `browser_llm`, `local_llm`), `browser_model` (3-model allowlist), `local_endpoint` (loopback HTTP only), `local_model`, and `auto_refine_sec` (`0` or `15..300`). |
| `GET /api/walls/context` | Returns the compact ASCII + JSON room occupancy grid and prompts for LLM wall refinement. |
| `POST /api/walls/clear` | Clears LLM-refined walls and falls back immediately to deterministic edge detection. |
| `POST /api/walls/refined` | Validates proposed walls (`{"source":"browser_llm|local_llm","model":"...","walls":[...]}`) against bounds and walked-space guardrails. |
| `POST /api/walls/llm/test` | Probes `GET <loopback>/v1/models` on the configured or supplied loopback LLM endpoint. |
| `POST /api/walls/llm/refine` | Calls `POST <loopback>/v1/chat/completions` and applies validated walls (single-flight `429` concurrency guard). |
