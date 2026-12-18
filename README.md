# WaveMap - MacOS & Linux Wi-Fi Movement Detector & 3D RF Mapper

WaveMap is a single-binary web application for device-free movement detection, movement-inferred wall discovery, and 3D vertical Wi-Fi topography on **MacOS** and **Linux**. It supports **2.4 GHz, 5 GHz, and 6 GHz** bands across **Wi-Fi 1 through Wi-Fi 8 (802.11b / a / g / n / ac / ax / be / bn)** and ships with **feature-parity Rust and Go backends** (zero external crate/module dependencies, zero Swift) using **automatic Rust-first toolchain detection**: whenever `cargo` and `rustc` are installed, the build and Linux installer compile and run the **Rust** backend, falling back to **Go** only when Rust is unavailable.

## Demo Previews (1080p, Anonymized)

*All previews are supersampled from 4K Retina to 1080p (`1920x1080`) in isolated simulator mode with all Wi-Fi SSIDs (`AnonWiFi-6E`), router identifiers, mesh nodes, and telemetry fully anonymized (zero real network, host, or file metadata PII).*

### 2D View (Default)

![WaveMap 1080p 2D Layout Demo (Anonymized Wi-Fi & Mesh Telemetry)](docs/wavemap-demo-2d.png)

### Side Elevation View

![WaveMap 1080p Side Layout Demo (Anonymized Wi-Fi & Mesh Telemetry)](docs/wavemap-demo-side.png)

## Supported Platforms & Wi-Fi Standards

- **Operating Systems**: **MacOS** (Apple Silicon & Intel via CoreWLAN FFI / `system_profiler`) and **Linux** (Ubuntu/Debian and other distributions via trusted system `iw` / `nmcli` binaries and `/proc/net/wireless`). The browser automatically detects the client OS to show only Apple capture sources (`AirPort Scanner` + `Live RF Simulator`) on iOS/iPadOS/MacOS and only Linux capture sources (`iw`/`nmcli`, `/proc/net/wireless`, + `Live RF Simulator`) on Linux.
- **Wi-Fi-Only Interface Verification**: Both MacOS (`CoreWLAN` + `/usr/sbin/networksetup`) and Linux (`/sys/class/net/*/{uevent,wireless,phy80211}`) verify that capture interfaces are genuine IEEE 802.11 Wi-Fi devices and explicitly reject Ethernet, bridge, loopback, and virtual NICs.
- **Wi-Fi Bands**: **2.4 GHz** (Ch 1-14), **5 GHz** (Ch 36-177), and **6 GHz** (Ch 1-233, including Ch 2 / 5935 MHz), with band-aware Friis distance calibration and band-tuned RSSI motion sensitivity.
- **Wi-Fi Generations**: Legacy **Wi-Fi 1 (802.11b)**, **Wi-Fi 2 (802.11a)**, and **Wi-Fi 3 (802.11g)** through **Wi-Fi 4 (802.11n)**, **Wi-Fi 5 (802.11ac)**, **Wi-Fi 6 / 6E (802.11ax)**, **Wi-Fi 7 (802.11be)**, and **Wi-Fi 8 (802.11bn / UHR)**, including 20/40/80/160/320 MHz channels and Linux Wi-Fi 7/8 Multi-Link Operation (MLO).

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

Target either backend explicitly:

```bash
make build-rust   # Builds rust/ -> dist/wavemap (and dist/wavemap-rust)
make build-go     # Builds cmd/wavemap -> dist/wavemap (and dist/wavemap-go)
```

Both backends embed the exact same zero-build HTML5/Canvas/SSE frontend (`internal/server/web/*`) and share identical REST/SSE APIs, signal/wall/tracking engines, security controls, floorplan JSON format, and CLI flags. The active backend (`rust` or `go`) is returned by `GET /api/health` and displayed in Settings.

## Capabilities

- **Movement-First Responsive Interface**:
  - Focused 2-column workspace: a hero movement radar/map stage alongside a compact Movement & Activity panel, with Wi-Fi source, calibration, trail duration, mesh mapper, vertical strata, signal list, and session recording/replay organized inside a slide-over **Settings** drawer.
  - Camera view presets ordered **`2D` -> `Side` -> `3D Orbit`**.
  - Opens in **2D** mode by default with **Above (+Z)** and **Below (-Z)** disabled. In 2D mode, click any point on the map to center there, drag to pan freely, and double-click or click **Center** (`C`) to re-center on `YOU`.
  - Enabling **Above (+Z)** or **Below (-Z)** (or clicking **Side** / **3D Orbit**) transitions smoothly into the 3D wireframe + heatmap renderer scanning **Above (+3.4m)**, **Current Room (0m)**, and **Below (-3.0m)**. In 3D modes, toggle **Auto Orbit** (`O`) for continuous smooth camera rotation.
- **Movement-Inferred Wall Detection (3 Modes in Settings)**:
  - **Edge Detection (No LLM, Default)**: Analyzes target walking trajectories, abrupt movement stops/reversals, and Fresnel RF excess attenuation at 4-8 Hz to automatically infer perimeter and interior walls (`inferred_walls`), toggled via the **Walls** overlay button and tracked live in the header `WALLS` counter.
  - **Browser 3B LLM (WebGPU)**: Optional hybrid mode running a 3B WebLLM model (`Qwen2.5-3B-Instruct`, `Llama-3.2-3B-Instruct`, or `Qwen2.5-1.5B-Instruct`) inside an isolated `/llm-worker.js` Web Worker with backend deterministic anti-hallucination guardrails that reject proposed walls crossing walked space.
  - **Local LLM Server (`127.0.0.1`)**: Optional hybrid mode calling a loopback OpenAI-compatible server (LM Studio `:1234`, Ollama `:11434`, or custom loopback URL) from the Rust/Go backend with strict loopback-only SSRF guards, zero redirects, and walked-space wall validation.
- **Persistent Person Identity & Configurable Dotted Trails (1m to 60m)**:
  - Distinct 3D vs 2D markers: 3D renders `YOU` as a dark red Pyramid, Wi-Fi/Mesh nodes as shaded Cubes, and moving People (`Person 1`, `Person 2`, ...) as multi-color Orbs; 2D switches to dark red Triangle, flat Squares, and Circles.
  - Each person renders a distinct colored dotted movement trail with a configurable visible duration in **Settings -> Trail Duration** (default **10m**, adjustable from **1m** up to **60m**, with oldest-half trail thinning to cap memory and SSE payload size).
  - When a person stops moving for an extended period (even past visible trail fade) and starts moving again, WaveMap re-acquires and keeps the **original person identity** instead of creating a brand-new label.
- **Static Mesh Auto-Mapper & Connected Router Identification**:
  - Uses the connected Wi-Fi base station name and locks discovered Mesh node coordinates (zero jiggle on RSSI fluctuations).
  - Turning Mesh Auto-Mapping off (`AUTO: OFF`) retains and highlights the single connected **Router location** across the canvas (`ROUTER:` tag), proximity HUD, `ROUTER LOCATION (FROM YOU)` card, and Settings drawer.
- **5 Live Wi-Fi Data Sources** (auto-detected by OS on startup and switchable live in Settings):
  1. **MacOS CoreWLAN / AirPort Scanner (`macos_wifi`)**: Automatically selected on MacOS. Polls connected AP RSSI, noise, band (2.4 / 5 / 6 GHz), and active Wi-Fi generation (Wi-Fi 1 through Wi-Fi 8) at ~4 Hz while running non-blocking background CoreWLAN / `system_profiler` AP scans (zero Swift, handling MacOS 14+/27+ privacy redaction with persistent band-isolated AP matching).
  2. **Linux `iw` / `nmcli` Scanner (`linux_iw`)**: Automatically selected on Linux when a verified Wi-Fi NIC is detected under `/sys/class/net`, combining non-blocking background BSS scans (`iw dev <iface> scan` / `scan dump`, with `nmcli` fallback from trusted system paths only) with 4 Hz `iw dev <iface> link` polling supporting legacy Wi-Fi 1-3 (802.11b/a/g), Wi-Fi 4/5/6/6E, and Wi-Fi 7/8 (802.11be/bn UHR) MLO multi-link associations.
  3. **Linux `/proc/net/wireless` Poller (`linux_proc`)**: Zero-subprocess kernel reader polling active Wi-Fi link signal and noise levels at ~8-10 Hz.
  4. **UDP CSI & Multi-Node Sensor Ingest (`udp_csi` + `POST /api/ingest`)** *(disabled in UI by default, implemented in backend)*: Implemented in both Rust and Go backends to receive JSON packets with RSSI and OFDM Channel State Information (CSI) subcarrier amplitude arrays from distributed Linux/MacOS hosts, Raspberry Pis, or ESP32-CSI / Nexmon / PicoScenes nodes. It is disabled and hidden in the Settings UI by default (`UDP_CSI_UI_ENABLED = false` in `internal/server/web/app.js`), and can be used via CLI (`--mode udp_csi --udp-addr 127.0.0.1:5500`) or `POST /api/ingest`.
  5. **Physics-Based Multi-Wall RF Simulator (`simulator`)**: Models Log-Distance Path Loss, Keenan-Motley wall attenuation (drywall, glass, wood, concrete), Fresnel-zone human-body shadowing, and 52-subcarrier OFDM CSI synthesis across 2.4 GHz and 5 GHz for testing and calibration on any machine.

## Security & Hardening

WaveMap is designed for local loopback operation by default and enforces defense-in-depth across both Rust and Go backends:

- **Loopback-Only Defaults**: HTTP listens on `127.0.0.1:8080` and UDP CSI on `127.0.0.1:5500` by default (including `deploy/wavemap.service`). Binding either HTTP or UDP CSI to any non-loopback address (including explicit LAN IPs, `0.0.0.0`, or `:port`) logs a startup security warning; `--hz` is clamped to `1..=60` and `--udp-addr` is validated at startup.
- **DNS Rebinding & Cross-Site Protection**: Loopback listeners reject non-loopback `Host` headers (`403`) on all routes including `/api/stream`. Mutating endpoints and sensitive read routes (`/api/state`, `/api/stream`, `/api/recordings`, `/api/walls/*`) enforce Same-Origin `Origin` and `Sec-Fetch-Site` validation and reject duplicate security headers.
- **Browser Hardening Headers & Scoped Worker CSP**: Sets strict `Content-Security-Policy` (`script-src 'self'; connect-src 'self'`) on the main page and all API routes, plus `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer`, `Cross-Origin-Resource-Policy: same-origin`, `Cross-Origin-Opener-Policy: same-origin`, and `Permissions-Policy`. Optional Browser 3B WebGPU CSP expansion is scoped exclusively to `/llm-worker.js` only when enabled, enforces a 3-model allowlist, guards concurrent/timed-out worker calls, and caps prompt/output sizes; optional Local LLM Server calls are strictly restricted to loopback (`127.0.0.1`, `localhost`, `[::1]`) with path allowlisting, redirect blocking, strict upstream HTTP/chunked framing and read deadlines, model-ID sanitization, and single-flight `429` concurrency capping. All untrusted RF labels are HTML-escaped in the UI.
- **Wire & Input Limits**: Bounded HTTP request lines, headers, query params (`64`), `1 MiB` request bodies (`413`), chunk counts (`4096`), and total `15s` request read deadlines (`408`), strict origin-form targets, UTF-8 request validation, ASCII-digit-only `Content-Length`, exact single `Transfer-Encoding: chunked` with ASCII-hex sizes, `Content-Length` + `Transfer-Encoding` request-smuggling rejection, trailing JSON token rejection (`400`), RFC 8259 control-byte and hex-only `\uXXXX` enforcement, JSON nesting depth (`64`) and value count (`32_768`) caps, finite-number validation, scan beacon-flood (`512`) / MLO link (`16`) / proc (`64`) / calibration map caps, canonical `Wi-Fi 1..8` allowlist normalization, and full `Floorplan` / interface / `udp_addr` / RSSI sanitization.
- **Privileged Binary & Storage Safety**: Linux `iw`/`nmcli` resolve strictly from non-writable system binaries inside non-writable system directories (`/usr/sbin`, `/sbin`, `/usr/bin`, `/bin`) instead of `$PATH`, and MacOS `networksetup` calls enforce 5s timeouts. The Ubuntu installer requires root, rejects symlink binaries, restricts `/usr/local/bin/wavemap` to `root:wavemap` mode `0750` before applying `setcap`, and avoids symlink-following `chown`. Persistence uses `0700` data directories, atomic `O_EXCL` `0600` writes for `floorplan.json` and recordings, `O_NOFOLLOW` symlink-safe opens, bounded JSONL line reads (`256 KiB`), symlink-filtered recording listings (`<= 256`), and bounded replay/recording limits.

## Quick Start

### Run Locally (Auto-Selects Rust if Installed, Else Go)

```bash
make run
```

Open `http://127.0.0.1:8080` in your browser. `--mode auto` selects `macos_wifi` on **MacOS**, `linux_iw` on **Linux** when a verified Wi-Fi NIC is present, and falls back to **RF Physics Simulator** when no Wi-Fi interface is available.

### Run on MacOS

```bash
make build
./dist/wavemap --listen 127.0.0.1:8080 --mode auto
```

On MacOS, `--mode auto` selects the CoreWLAN Wi-Fi interface (e.g., `en0`) and scans 2.4 GHz, 5 GHz, and 6 GHz APs across Wi-Fi 1 through Wi-Fi 8.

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
3. Creates the `wavemap` system user/group, installs `/usr/local/bin/wavemap` as `root:wavemap` mode `0750`, grants `CAP_NET_ADMIN` + `CAP_NET_RAW` for non-root scanning (blocked from other local users), provisions `0700` `/var/lib/wavemap`, and installs the hardened `wavemap.service` systemd unit bound to `127.0.0.1:8080`.

For remote access from another machine, tunnel over SSH:

```bash
ssh -L 8080:127.0.0.1:8080 user@ubuntu-host
```

Or run manually on Ubuntu (loopback default):

```bash
sudo apt install iw
sudo setcap cap_net_admin,cap_net_raw+eip ./dist/wavemap
./dist/wavemap --listen 127.0.0.1:8080 --mode linux_iw --iface wlan0
```

## UDP CSI & Multi-Node Sensor Ingest (Disabled in UI, Implemented in Backend)

UDP CSI & Multi-Node Sensor Ingest is implemented in both the Rust and Go backends (UDP listener, `POST /api/ingest`, CSI subcarrier processing, and the `emit-udp` test emitter), but is disabled and hidden in the web UI by default (`UDP_CSI_UI_ENABLED = false` in `internal/server/web/app.js`).

When enabled via CLI (`--mode udp_csi --udp-addr 127.0.0.1:5500`) or `POST /api/ingest`, send JSON packets from any Linux/MacOS node or ESP32-CSI bridge:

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

To test UDP CSI ingestion locally, launch WaveMap with `--mode udp_csi --udp-addr 127.0.0.1:5500` and run the built-in test emitter:

```bash
./dist/wavemap emit-udp --target 127.0.0.1:5500 --node node-west --bssid aa:bb:cc:11:22:01 --duration 30
```

## Agentic Harness & Skills

This repository is packaged as an agent-ready codebase with an executable verification harness, auto-discovered workspace skills, and lifecycle hooks:

- `AGENTS.md`: Root agent rules, architecture map, security invariants, and engineering checklist.
- `.agents/skills/`: Auto-discovered skills:
  - `build-wavemap`: Rust-first toolchain detection, unit/race tests, and release/Linux builds.
  - `verify-wavemap`: Full harness, live API/SSE/security smoke probes, and browser UI verification.
  - `extend-wavemap`: Dual-backend Rust/Go feature parity and frontend asset hygiene.
  - `security-audit-wavemap`: Repeatable security and vulnerability audit checklist and verification workflow.
  - `deploy-ubuntu`: Hardened Ubuntu Linux systemd installation and troubleshooting.
- `.agents/hooks.json`: `SessionStart` bootstrap hook pointing coding agents at `AGENTS.md`, skills, and the harness.
- `harness/run.sh`: Deterministic multi-stage verification harness (`preflight`, `lint`, `test`, `build`, `smoke`, `all`, with `--json` support).
- `harness/smoke_test.sh` & `harness/eval_rubric.md`: Live HTTP/SSE/Mesh-OFF/target-persistence/1-60m-trail/security smoke assertions and acceptance rubric.

Run the full agent verification harness locally:

```bash
make verify
# or
./harness/run.sh all --json
```

## Project Structure

- `rust/`: Preferred zero-dependency Rust backend (`Cargo.toml` + `src/{main,json,model,rfmath,capture,macos_wifi,engine,llm,store,server}.rs`), embedding `internal/server/web/*`.
- `cmd/wavemap/` & `internal/`: Fallback zero-dependency Go backend (`model`, `rfmath`, `capture`, `engine`, `store`, `server`) and shared embedded web UI (`internal/server/web/`).
- `harness/` & `.agents/`: Executable agent verification harness, evaluation rubric, 5 workspace skills, and lifecycle hooks.
- `scripts/build.sh` & `Makefile`: Rust-first toolchain detection and build automation.
- `docs/`: Documentation assets including anonymized 1080p demo previews (`wavemap-demo-2d.png`, `wavemap-demo-side.png`).
- `deploy/wavemap.service` & `scripts/install-ubuntu.sh`: Hardened Ubuntu systemd deployment assets with Rust-first detection.

## License

Licensed under the Apache License, Version 2.0. See [LICENSE](LICENSE) for the full license text.
