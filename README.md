# WaveMap 3D - MacOS & Linux Wi-Fi Room Mapper & Movement Tracker

WaveMap 3D is a single-binary web application for mapping indoor rooms using Wi-Fi signals and tracking real-time movement across rooms on **MacOS** and **Linux**. It supports **2.4 GHz, 5 GHz, and 6 GHz** bands across **Wi-Fi 4 through Wi-Fi 7 (802.11n / ac / ax / be)** and provides **feature-parity Rust and Go backends** (zero external crate/module dependencies, zero Swift) with **automatic Rust-first toolchain detection**: whenever `cargo` and `rustc` are installed, the build and Linux installer automatically build and use the **Rust** backend, falling back to **Go** only when Rust is unavailable.

## Supported Platforms & Wi-Fi Standards

- **Operating Systems**: **MacOS** (Apple Silicon & Intel via CoreWLAN / `system_profiler`) and **Linux** (Ubuntu/Debian and other distributions via `iw` / `nmcli` and `/proc/net/wireless`).
- **Wi-Fi Bands**: **2.4 GHz** (Ch 1-14), **5 GHz** (Ch 36-177), and **6 GHz** (Ch 1-233, including Ch 2 / 5935 MHz), with band-aware Friis distance calibration and band-tuned RSSI motion sensitivity.
- **Wi-Fi Generations**: **Wi-Fi 4 (802.11n)**, **Wi-Fi 5 (802.11ac)**, **Wi-Fi 6 / 6E (802.11ax)**, and **Wi-Fi 7 (802.11be)**, including 20/40/80/160/320 MHz channels and Linux Wi-Fi 7 Multi-Link Operation (MLO).

## Backend Auto-Detection (Rust Preferred over Go)

Check which toolchain will be selected on your machine:

```bash
./scripts/build.sh --detect
# or
make detect
```

Build the preferred backend (`dist/wavemap`):

```bash
make build
```

You can also target either backend explicitly:

```bash
make build-rust   # Builds rust/ -> dist/wavemap (and dist/wavemap-rust)
make build-go     # Builds cmd/wavemap -> dist/wavemap (and dist/wavemap-go)
```

Both backends share the exact same embedded HTML5/Canvas/SSE frontend (`internal/server/web/*`), REST/SSE API contract, floorplan JSON format, and CLI flags. The active backend (`rust` or `go`) is displayed live in the UI header badge and returned by `GET /api/health`.

## Capabilities

- **5 Live Wi-Fi Data Sources** (auto-detected by OS on startup and switchable live in the browser):
  1. **MacOS CoreWLAN / AirPort Scanner (`macos_wifi`)**: Automatically selected on MacOS. Polls connected AP RSSI, noise, band (2.4 / 5 / 6 GHz), and active Wi-Fi generation (Wi-Fi 4 to Wi-Fi 7) at ~4 Hz while running non-blocking background CoreWLAN / `system_profiler` AP scans (zero Swift, handling MacOS 14+/27+ privacy redaction with persistent band-isolated AP matching).
  2. **Linux `iw` / `nmcli` Scanner (`linux_iw`)**: Automatically selected on Linux when a wireless NIC is detected via `/sys/class/net/*/wireless`, combining non-blocking background BSS scans (`iw dev <iface> scan` / `scan dump`, with `nmcli` fallback) with 4 Hz `iw dev <iface> link` polling supporting single-link Wi-Fi 4/5/6/6E and Wi-Fi 7 MLO multi-link associations across 2.4 / 5 / 6 GHz.
  3. **Linux `/proc/net/wireless` Poller (`linux_proc`)**: Zero-subprocess kernel reader polling active Wi-Fi link signal and noise levels at ~8-10 Hz.
  4. **UDP CSI & Multi-Node Sensor Ingest (`udp_csi` + `POST /api/ingest`)**: Receives JSON packets with RSSI and OFDM Channel State Information (CSI) subcarrier amplitude arrays from distributed Linux or MacOS hosts, Raspberry Pis, or ESP32-CSI / Nexmon / PicoScenes nodes.
  5. **Physics-Based Multi-Wall RF Simulator (`simulator`)**: Models Log-Distance Path Loss, Keenan-Motley wall attenuation (drywall, glass, wood, concrete), Fresnel-zone human-body shadowing, and 52-subcarrier OFDM CSI synthesis across 2.4 GHz and 5 GHz (Wi-Fi 4 to Wi-Fi 7) for testing and calibration on any machine.
- **Single-Room 3D Topography & Volumetric RF Analytics**:
  - Default **Top 2D** plan view with **Above (+Z)** and **Below (-Z)** disabled on initial load; enabling either vertical stratum or choosing **Side Z-Slice** / **3D Orbit** switches to the 3D wireframe + heatmap renderer scanning **Above (+3.4m)**, **Current Room (0m)**, and **Below (-3.0m)**.
  - **Static Mesh Wi-Fi Auto-Mapper & Router Identification**: Uses the connected Wi-Fi base station name and locks discovered Mesh node coordinates (zero jiggle on RSSI noise). Turning Mesh Auto-Mapping off (`AUTO: OFF`) retains and highlights the connected **Router location** on the 3D/2D map, top-left proximity HUD, bottom-right `ROUTER LOCATION (FROM YOU)` card, and sidebar.
  - **Distinct 3D vs 2D Shapes & 10-Minute Target Trails**: 3D mode renders `YOU` as a dark red Pyramid, Wi-Fi/Mesh as shaded Cubes, and moving Targets as multi-color Orbs; 2D mode switches to Triangle, Squares, and Circles. Target trails draw as per-target colored dotted lines and persist for **10 minutes** after targets stop moving before disappearing.
  - **Walk-Through RF Fingerprinting & RTI Motion**: Click locations to record RF fingerprints (IDW signal coverage map + excess wall obstruction map) and run Fresnel-ellipse Radio Tomographic Imaging (RTI) with Alpha-Beta target tracking, 3-second calm baseline calibration, and JSONL recording/replay.

## Quick Start

### Run Locally (Auto-Selects Rust if Installed, Else Go)

```bash
make run
```

Open `http://localhost:8080` in your browser. `--mode auto` selects `macos_wifi` automatically on **MacOS**, `linux_iw` automatically on **Linux** when a wireless NIC is present, and falls back to **RF Physics Simulator** mode when no active wireless interface is available.

### Run on MacOS

```bash
make build
./dist/wavemap --listen 127.0.0.1:8080 --mode auto
```

On MacOS, `--mode auto` binds to `en0` (or the detected CoreWLAN interface) and scans 2.4 GHz, 5 GHz, and 6 GHz APs across Wi-Fi 4 through Wi-Fi 7.

### Test Both Backends

```bash
make test
```

### Deploy on Linux (Ubuntu / Debian)

Copy the repository to your Ubuntu machine and run:

```bash
chmod +x scripts/build.sh scripts/install-ubuntu.sh
sudo ./scripts/install-ubuntu.sh
```

The installer automatically:
1. Detects Rust (`cargo` + `rustc`) and compiles the native Rust release binary if present.
2. Otherwise uses a pre-built Rust Linux binary, or falls back to Go / pre-built static Go Linux binaries (`dist/wavemap-linux-amd64` or `dist/wavemap-linux-arm64`).
3. Installs `iw` and `libcap2-bin`, grants `CAP_NET_ADMIN` + `CAP_NET_RAW` for non-root scanning, and configures the `wavemap.service` systemd unit.

Or run manually on Ubuntu:

```bash
sudo apt install iw
sudo setcap cap_net_admin,cap_net_raw+eip ./dist/wavemap
./dist/wavemap --listen 0.0.0.0:8080 --mode linux_iw --iface wlan0
```

## UDP CSI / Multi-Node Telemetry Protocol

Send JSON packets over UDP to port `5500` (or `POST /api/ingest`) from any Linux node or ESP32-CSI bridge:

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

Batch format is also supported using a `"samples": [...]` array.

To test UDP CSI ingestion locally, switch the UI to **UDP CSI / Multi-Node Ingest** and run the built-in test emitter:

```bash
./dist/wavemap emit-udp --target 127.0.0.1:5500 --node node-west --bssid aa:bb:cc:11:22:01 --duration 30
```

## Agentic Harness & Skills

This repository is packaged as an agent-ready codebase with an executable verification harness, auto-discovered workspace skills, and lifecycle hooks:

- `AGENTS.md`: Root agent rules, architecture map, and non-negotiable engineering invariants.
- `.agents/skills/`: Auto-discovered skills (`build-wavemap`, `verify-wavemap`, `extend-wavemap`, `deploy-ubuntu`).
- `.agents/hooks.json`: `SessionStart` bootstrap hook pointing coding agents at `AGENTS.md`, skills, and the harness.
- `harness/run.sh`: Deterministic multi-stage verification harness (`preflight`, `lint`, `test`, `build`, `smoke`, `all`, with `--json` support).
- `harness/smoke_test.sh` & `harness/eval_rubric.md`: Live HTTP/SSE/Mesh-OFF/10m-trail smoke assertions and acceptance rubric.

Run the full agent verification harness locally:

```bash
make verify
# or
./harness/run.sh all --json
```

## Project Structure

- `rust/`: Preferred zero-dependency Rust backend (`Cargo.toml` + `src/{main,json,model,rfmath,capture,macos_wifi,engine,store,server}.rs`), embedding `internal/server/web/*`.
- `cmd/wavemap/` & `internal/`: Fallback zero-dependency Go backend and shared embedded web UI (`internal/server/web/`).
- `harness/` & `.agents/`: Executable agent verification harness, evaluation rubric, workspace skills, and lifecycle hooks.
- `scripts/build.sh` & `Makefile`: Rust-first toolchain detection and build automation.
- `deploy/wavemap.service` & `scripts/install-ubuntu.sh`: Ubuntu systemd deployment assets with Rust-first detection.

## License

Licensed under the Apache License, Version 2.0. See [LICENSE](LICENSE) for the full license text.
