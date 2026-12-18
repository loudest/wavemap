# Features, Views & Supported Wi-Fi Standards

[Back to README](../README.md)

## Supported Platforms & Wi-Fi Standards

- **Operating Systems**: **MacOS** (Apple Silicon & Intel; Rust uses CoreWLAN Objective-C FFI with `system_profiler` fallback, Go uses `system_profiler` + `networksetup`) and **Linux** (Ubuntu/Debian and other distributions via trusted system `iw` / `nmcli` binaries and `/proc/net/wireless`). The UI filters capture source options primarily by the **WaveMap host server OS** (so SSH-tunneling from a Mac/iPad to an Ubuntu Linux server exposes Linux capture drivers, and vice versa), falling back to client browser OS detection before initial state loads.
- **Wi-Fi-Only Interface Verification**: Both MacOS (`CoreWLAN` + `/usr/sbin/networksetup`) and Linux (`/sys/class/net/*/{uevent,wireless,phy80211}`) verify that capture interfaces are genuine IEEE 802.11 Wi-Fi devices and explicitly reject Ethernet, bridge, loopback, and virtual NICs.
- **Wi-Fi Bands**: **2.4 GHz** (Ch 1-14), **5 GHz** (Ch 36-177), and **6 GHz** (Ch 1-233, including Ch 2 / 5935 MHz), with continuous band-aware Friis distance calibration and band-tuned RSSI motion sensitivity.
- **Wi-Fi Generations**: Legacy **Wi-Fi 1 (802.11b)**, **Wi-Fi 2 (802.11a)**, and **Wi-Fi 3 (802.11g)** through **Wi-Fi 4 (802.11n)**, **Wi-Fi 5 (802.11ac)**, **Wi-Fi 6 / 6E (802.11ax)**, **Wi-Fi 7 (802.11be)**, and provisional forward-compatible **Wi-Fi 8 (draft IEEE 802.11bn / UHR)** IE/bitrate string parsing, including 20/40/80/160/320 MHz channels and Linux Wi-Fi 7/8 Multi-Link Operation (MLO).

## Movement-First Responsive Interface

- Focused 2-column workspace: a hero movement radar/map stage alongside a compact Movement & Activity panel, with Wi-Fi source, Wall Inference, calibration, visible dotted trail duration, mesh mapper, vertical strata, and signal list organized inside a slide-over **Settings** drawer (session recording and replay are exposed via the [REST API](api-reference.md)).
- Camera view presets ordered **`2D` -> `Side` -> `3D Orbit`**.
- Opens in **2D** mode by default with **Above (+Z)** and **Below (-Z)** disabled. In 2D mode, click any point on the map to center there, drag to pan freely, and double-click or click **Center** (`C`) to re-center on `Center`.
- Enabling **Above (+Z)** or **Below (-Z)** (or clicking **Side** / **3D Orbit**) transitions smoothly into the 3D wireframe + heatmap renderer. Entering **Side** or **3D Orbit** enables **Above (+3.4m)** alongside **Current Room (0m)** while keeping **Below (-Z)** disabled by default until manually toggled on. In 3D modes, toggle **Auto Orbit** (`O`) for continuous smooth camera rotation.

## Movement-Inferred Wall Detection (3 Modes in Settings)

- **Edge Detection (No LLM, Default)**: Analyzes walking trajectories, abrupt movement stops/reversals, and calibrated Fresnel RF excess attenuation (from manually pinned or fingerprint-localized anchors) at 4-8 Hz to infer perimeter and interior walls (`inferred_walls`), toggled via the **Walls** overlay button and tracked live in the header `WALLS` counter.
- **Browser 3B LLM (WebGPU)**: Optional hybrid mode running a 1.5B/3B WebLLM model (`Qwen2.5-3B-Instruct`, `Llama-3.2-3B-Instruct`, or `Qwen2.5-1.5B-Instruct`) inside an isolated `/llm-worker.js` Web Worker (requiring WebGPU with `shader-f16` support) with backend deterministic anti-hallucination guardrails that reject proposed walls crossing walked space. Selecting and loading this mode downloads the pinned `@mlc-ai/web-llm` JS runtime (`cdn.jsdelivr.net`), prebuilt WebGPU `.wasm` libraries (`raw.githubusercontent.com`), and quantized model weights (`huggingface.co` / `hf.co`) on-demand and caches them locally in the browser (Cache Storage / IndexedDB); nothing is bundled in the WaveMap binary.
- **Local LLM Server (`127.0.0.1`)**: Optional hybrid mode calling a loopback OpenAI-compatible server (LM Studio `:1234`, Ollama `:11434`, or custom loopback URL) from the Rust/Go backend with strict loopback-only SSRF guards, zero redirects, and walked-space wall validation.

## RF DensePose Person Re-Identification & Configurable Dotted Trails

- **Biometric Person Re-ID (CSI + RSSI-Only Fallback)**: WaveMap runs a native zero-dependency RF DensePose-inspired Re-ID engine in both Rust and Go. On 52-subcarrier CSI streams (`simulator`, `udp_csi`, or `POST /api/ingest`), it extracts a location-invariant 12-D L2-normalized RF body/gait embedding (`mode: "csi_densepose"`) across 6 anatomical scattering bands (`head`, `torso`, `left_arm`, `right_arm`, `left_leg`, `right_leg`) plus shadowing cross-section and cadence. On scalar RSSI-only hardware (MacOS CoreWLAN and Linux `iw` / `/proc/net/wireless`), it cleanly falls back to `mode: "rssi_gait_profile"` using RSSI shadowing depth, multipath dispersion, and oscillation cadence without fabricating CSI data.
- **Crossing & Pause Continuity**: Replaces greedy nearest-neighbor matching with exact optimal joint spatial (velocity-predicted) + DensePose cosine assignment and occlusion-aware signature freezing when two people cross within `1.6 m`, preventing ID swaps. Resting identities and locked `dp-xxxxxxxx` signatures persist across long pauses so resuming people are matched back to their original identity (even when waking up on the opposite side of the room under CSI mode).
- **Floor-Locked Person Identities (3D Orbit & Side Views)**: Each tracked person is permanently locked to their floor stratum (`Same Floor` at `0.0m`, `Above +Z` at `+3.4m`, or `Below -Z` at `-3.0m`) with torso orbs, articulated DensePose silhouettes, drop pins, and dotted trails anchored strictly to that floor plane so people never hop through the ceiling or floor. Isolated motion on a different floor spawns and tracks a separate person ID rather than moving a same-floor person across floors.
- **Pose Overlay & Tracked People Panel**: Toggle the **Pose** overlay pill in the stage toolbar to show/hide the 2D biometric Re-ID ring + shoulder silhouette or 3D articulated RF posture skeleton scaled by estimated stature and gait cadence, while preserving `Center` (red dot), Wi-Fi/Mesh (Cubes/Squares), and People (multi-color Orbs/Circles). The **Tracked People** panel lists each active or resting person's floor stratum, locked `signature_id`, posture (`standing`, `walking`, `running`, `crouching`, `stationary`), Re-ID confidence, re-identification count, and 6-zone energy bar.
- **Configurable Dotted Trails**: Each person renders a distinct colored dotted movement trail with a configurable visible duration in **Settings -> Visible Dotted Trails** (under *Mesh & RF Calibration*; default **10m**, adjustable from **1m** up to **60m**, with oldest-half trail thinning to cap memory and SSE payload size).

## Static Mesh Auto-Mapper & Connected Router Identification

- Uses the connected Wi-Fi base station name and locks discovered Mesh node coordinates (zero jiggle on RSSI fluctuations), scaling **Max Mesh Nodes** dynamically up to **all detected Wi-Fi signals** (`All` by default, up to `512` tracked signals, or manually capped via the Settings slider), rendering compact cubes (3D) / squares (2D) matched to the Center dot scale with a **Wi-Fi / Mesh** toolbar button to hide or show them on the map.
- Turning Mesh Auto-Mapping off (`AUTO: OFF`) retains and highlights the single connected **Router location** across the canvas (`ROUTER:` tag), proximity HUD, `ROUTER LOCATION (FROM CENTER)` card, and Settings drawer.

## 5 Wi-Fi Capture Data Sources

Auto-detected by OS on startup and switchable live in Settings:

1. **MacOS CoreWLAN / AirPort Scanner (`macos_wifi`)**: Automatically selected on MacOS. Polls connected AP RSSI, noise, band (2.4 / 5 / 6 GHz), and active Wi-Fi generation (Wi-Fi 1 through Wi-Fi 7 via official CoreWLAN `CWPHYMode` values, plus provisional Wi-Fi 8 string parsing) at ~4 Hz while running non-blocking background CoreWLAN / `system_profiler` AP scans (zero Swift, handling MacOS 14+/27+ privacy redaction with persistent band-isolated AP matching and Apple Silicon M1+ integer-quantized RSSI sensitivity).
2. **Linux `iw` / `nmcli` Scanner (`linux_iw`)**: Automatically selected on Linux when a verified Wi-Fi NIC is detected under `/sys/class/net`, combining non-blocking background BSS scans (`iw dev <iface> scan` / `scan dump`, with `nmcli` fallback from trusted system paths only) with 4 Hz `iw dev <iface> link` polling supporting legacy Wi-Fi 1-3 (802.11b/a/g), Wi-Fi 4/5/6/6E, Wi-Fi 7 (802.11be) MLO, and provisional draft Wi-Fi 8 (802.11bn UHR) string parsing.
3. **Linux `/proc/net/wireless` Poller (`linux_proc`)**: Zero-subprocess kernel reader polling active Wi-Fi link signal and noise levels at ~8-10 Hz.
4. **UDP CSI & Multi-Node Sensor Ingest (`udp_csi` + `POST /api/ingest`)** *(disabled in UI by default, implemented in backend)*: Implemented in both Rust and Go backends for JSON RSSI and OFDM CSI packets (rate-limited at 500 packets/s). Disabled and hidden in the Settings UI by default (`UDP_CSI_UI_ENABLED = false`); see [UDP CSI Protocol](udp-csi-protocol.md) for CLI and HTTP usage.
5. **Physics-Based Multi-Wall RF Simulator (`simulator`)**: Models Log-Distance Path Loss, Keenan-Motley wall attenuation (drywall, glass, wood, concrete), Fresnel-zone human-body shadowing, and a synthetic 52-subcarrier perturbation waveform across 2.4 GHz and 5 GHz for testing and calibration on any machine.

## Physical Sensing Limits (Measured Physics vs Visual Heuristics)

WaveMap works with both **multi-node spatially calibrated sensors** (`udp_csi` / `POST /api/ingest` or the simulator) and a **single consumer laptop using scalar Wi-Fi RSSI**. Understanding what is physically measurable in each setup helps interpret the map accurately:

- **Directly observable on a single consumer laptop (RSSI only)**:
  - **Temporal movement detection**: Human motion crossing or approaching an AP-to-laptop RF path perturbs RSSI variance and creates measurable dips/spikes relative to the calibrated calm baseline.
  - **Coarse active-device k-NN fingerprinting**: Recording manual survey fingerprints (`POST /api/fingerprints`) estimates the scanning laptop's approximate position (~2-4 m accuracy).
- **Directly observable with multiple calibrated receivers (`udp_csi` / `POST /api/ingest` or `simulator`)**:
  - **Multi-link Radio Tomographic Imaging (RTI)**, 2D person localization across intersecting Fresnel links, multi-subcarrier CSI energy analysis, and 6-band `csi_densepose` biometric person re-identification across crossings and pauses.
- **Visual heuristics in single-laptop RSSI mode (not physically observable from scalar RSSI alone)**:
  - **DensePose `rssi_gait_profile` fallback**: Single-laptop RSSI drivers do not expose OFDM subcarriers or antenna phase arrays, so WaveMap honestly reports `mode: "rssi_gait_profile"` (scalar RSSI shadowing depth, dispersion, and oscillation cadence) and treats the 3D wireframe silhouette as a coarse motion/posture visualization rather than true multi-antenna 3D keypoint reconstruction.
  - **Auto-mapped Router / Mesh 2D bearings**: A single omnidirectional Wi-Fi NIC has no angle-of-arrival measurement. Unanchored APs are placed at an estimated radial distance with illustrative golden-angle bearings (reflected by low confidence `0.22-0.28`; pin anchors or capture survey fingerprints to ground coordinates).
  - **3D Vertical Strata (`Above +3.4m` / `Below -3.0m`)**: Scalar RSSI cannot distinguish same-floor through-wall APs from upstairs/downstairs APs. Initial layer assignments are heuristics that you can manually override per AP (`Up` / `Rm` / `Dn`) in **Settings -> Mesh & RF Calibration**.
  - **Synthetic backhaul links & single-link 2D trajectories / inferred walls**: Backhaul lines visually connect mesh satellites without measuring AP-to-AP signal strength. On a single active link, `Person 1` projects motion intensity along the estimated link beam rather than measuring true 2D range; multi-node RTI or simulator mode is required for true spatial wall and multi-person localization.
