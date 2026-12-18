# WaveMap - MacOS & Linux Wi-Fi Movement Detector & 3D RF Mapper

WaveMap is a single-binary web application for device-free movement detection, movement-inferred wall discovery, and 3D vertical Wi-Fi topography on **MacOS** and **Linux**. It supports **2.4 GHz, 5 GHz, and 6 GHz** across **Wi-Fi 1 through Wi-Fi 7** (with provisional forward-compatible **Wi-Fi 8 / draft 802.11bn** string parsing) and ships with **zero-dependency Rust and Go backends** (zero Swift), automatically preferring **Rust** whenever `cargo` and `rustc` are installed.

## Demo Previews (1080p, Anonymized)

*Supersampled from 4K Retina to 1080p (`1920x1080`) in isolated simulator mode with all Wi-Fi SSIDs (`AnonWiFi-6E`), router names, mesh nodes, and file metadata fully anonymized.*

### 2D View (Default)

![WaveMap 1080p 2D Layout Demo (Anonymized Wi-Fi & Mesh Telemetry)](docs/wavemap-demo-2d.png)

### Side Elevation View

![WaveMap 1080p Side Layout Demo (Anonymized Wi-Fi & Mesh Telemetry)](docs/wavemap-demo-side.png)

## Highlights

- **Movement-First 2D & 3D Views**: Defaults to clean **2D** with click-to-center/pan (`2D` -> `Side` -> `3D Orbit`, plus 3D `Auto Orbit`), rendering `YOU` (Triangle/Pyramid), static Wi-Fi/Mesh nodes (Squares/Cubes), and tracked **People** (`Person 1`, `Person 2`, ...) with RF DensePose-inspired biometric re-identification, optional 2D/3D pose silhouettes, and configurable 1m to 60m colored dotted trails.
- **Movement-Inferred Walls (3 Modes)**: Deterministic **Edge Detection** by default (zero extra RAM or network), plus optional **Browser 3B LLM (WebGPU)** and **Local LLM Server (`127.0.0.1`)** refinement with backend walked-space anti-hallucination guardrails.
- **MacOS & Linux Wi-Fi-Only Capture**: Auto-detects MacOS CoreWLAN or Linux `iw`/`nmcli` & `/proc/net/wireless` across Wi-Fi 1-7 (plus provisional Wi-Fi 8 parsing and Linux MLO), rejecting Ethernet/virtual NICs. **UDP CSI & Multi-Node Sensor Ingest** is implemented in both backends and disabled in the web UI by default. See [Physical Sensing Limits](docs/features.md#physical-sensing-limits-measured-physics-vs-visual-heuristics) for single-laptop RSSI vs multi-node capabilities.
- **Hardened by Default**: Loopback-only HTTP (`127.0.0.1:8080`) and UDP (`127.0.0.1:5500`), DNS rebinding and CSRF guards, strict CSP with scoped `/llm-worker.js` isolation, `O_NOFOLLOW` + atomic `0600` storage, and least-privilege Ubuntu `systemd` deployment.

## Quick Start

```bash
# Auto-detect Rust (preferred) or Go, build dist/wavemap, and run on http://127.0.0.1:8080
make run
```

Common commands:

```bash
make detect   # Show whether Rust or Go will be built
make build    # Build preferred backend to dist/wavemap
make test     # Run Rust unit tests + Go vet/race tests
make verify   # Run full lint, test, build, and live smoke harness
```

## Documentation

| Section | Description |
| --- | --- |
| [Features, Views & Wi-Fi Sources](docs/features.md) | 2D/Side/3D Orbit UI, 3-mode Wall Inference, Person trails, static Mesh/Router mapping, Wi-Fi 1-8 bands, and all 5 capture sources. |
| [Setup, Building & Deployment](docs/setup-and-deployment.md) | Rust-first backend auto-detection, running on MacOS, Ubuntu Linux `systemd` installation, and SSH tunneling. |
| [Security & Hardening](docs/security.md) | Loopback defaults, DNS rebinding/CSRF guards, scoped Worker CSP, Local LLM SSRF controls, HTTP/JSON limits, and storage/capability hygiene. |
| [UDP CSI & Multi-Node Protocol](docs/udp-csi-protocol.md) | Disabled-in-UI / implemented-in-backend UDP CSI & `POST /api/ingest` JSON schema and built-in `emit-udp` test emitter. |
| [CLI & HTTP/SSE API Reference](docs/api-reference.md) | Complete CLI flags (`wavemap`, `emit-udp`), all 23 `/api/*` endpoints, and SSE stream overview. |
| [Architecture & Agentic Harness](docs/architecture-and-agents.md) | Project layout, Rust/Go parity invariants, `harness/run.sh`, evaluation rubric, and `.agents/skills/`. |

## License

Licensed under the Apache License, Version 2.0. See [LICENSE](LICENSE) for the full license text.
