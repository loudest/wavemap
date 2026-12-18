# WaveMap 3D - Agent Engineering Guide

WaveMap 3D is a single-binary Wi-Fi room mapping, 3D vertical RF topography, Mesh auto-mapping, and device-free movement tracking web application for **MacOS** and **Linux** supporting 2.4 GHz, 5 GHz, and 6 GHz across Wi-Fi 4 through Wi-Fi 7 (802.11n / ac / ax / be).

This repository is structured as an agentic codebase with an executable verification harness (`harness/`), workspace skills (`.agents/skills/`), and lifecycle hooks (`.agents/hooks.json`).

## Repository Layout

- `rust/`: Preferred zero-dependency Rust backend (`Cargo.toml` + `src/{main,json,model,rfmath,capture,macos_wifi,engine,store,server}.rs`). Embeds `internal/server/web/*` via `include_str!`.
- `cmd/wavemap/` & `internal/`: Fallback zero-dependency Go backend (`model`, `rfmath`, `capture`, `engine`, `store`, `server`) with full REST/SSE/engine parity.
- `internal/server/web/`: Shared zero-build HTML5/CSS/Canvas3D frontend (`index.html`, `styles.css`, `app.js`).
- `harness/`: Deterministic agent verification harness (`run.sh`, `smoke_test.sh`, `eval_rubric.md`).
- `.agents/`: Auto-discovered workspace skills (`skills/*/SKILL.md`) and lifecycle hooks (`hooks.json`, `hooks/`).
- `scripts/` & `deploy/`: Rust-first build automation (`build.sh`), Ubuntu installer (`install-ubuntu.sh`), and systemd unit (`wavemap.service`).

## Non-Negotiable Invariants

1. **Rust Preferred Over Go, Zero Swift**:
   - Auto-detect Rust (`cargo` + `rustc`) and prefer building the Rust backend over Go.
   - Keep full Go fallback parity (used when Rust is unavailable or for static Linux cross-compilation from MacOS).
   - Never add Swift code or Swift compilation steps.
2. **Zero External Dependencies**:
   - `rust/Cargo.toml` must have an empty `[dependencies]` section (Rust stdlib + MacOS CoreWLAN FFI only).
   - `go.mod` must have zero external `require` entries (Go stdlib only).
   - `internal/server/web/` must require no Node/npm build pipeline.
3. **Dual-Backend Parity**:
   - Any change to REST endpoints, SSE payload fields, floorplan schema, RF math, Mesh locking, or trail retention MUST be implemented identically in both `rust/` and `internal/`.
4. **Core Product Behavior**:
   - Default `Top 2D` single-room view on initial load with `Above (+Z)` and `Below (-Z)` disabled; enabling either vertical layer (or selecting `Side Z-Slice` / `3D Orbit`) activates 3D topography scanning Above (+Z), Current Room (0m), and Below (-Z) with wireframes and heatmaps.
   - Static Mesh and Wi-Fi node placement: lock discovered coordinates so nodes never jiggle on live RSSI fluctuation.
   - When Mesh Auto-Mapper is OFF (`auto_mesh: false`), retain the single primary connected router and identify its location prominently in the UI (`ROUTER LOCATION (FROM YOU)`, `ROUTER:` canvas badge, `[ROUTER]` sidebar card).
   - Distinct 3D vs 2D markers: 3D uses dark red Pyramid (`YOU`), shaded Cubes (Wi-Fi/Mesh), and multi-color Orbs (Targets); 2D (`Top 2D`) uses dark red Triangle (`YOU`), Squares (Wi-Fi/Mesh), and multi-color Circles (Targets).
   - Target movement trails use per-target colors with dotted lines and persist for 10 minutes (`600_000` ms) before disappearing.
   - Dual-platform RF parity: both MacOS (`macos_wifi`) and Linux (`linux_iw` / `linux_proc`) must support 2.4 GHz, 5 GHz, and 6 GHz bands across Wi-Fi 4 through Wi-Fi 7 (including band-aware Friis distance calibration, band-tuned RSSI motion tracking, and Linux Wi-Fi 7 MLO).
   - Bump cache-bust query params (`?v=...`) in `internal/server/web/index.html` whenever changing `app.js` or `styles.css`.
5. **Writing Style**:
   - Never use em dashes (U+2014) anywhere in code, comments, UI copy, or documentation.

## Closed-Loop Agent Workflow

1. **Preflight**: Run `./harness/run.sh preflight` to inspect host toolchains and OS.
2. **Consult Relevant Skill**: Load the matching skill in `.agents/skills/`:
   - `build-wavemap`: Building Rust/Go/Linux binaries and running unit tests.
   - `verify-wavemap`: Running the full harness, live API/SSE smoke tests, and browser UI checks.
   - `extend-wavemap`: Modifying RF drivers, RTI/Mesh engine, or 3D/2D UI while preserving parity.
   - `deploy-ubuntu`: Installing and hardening WaveMap on Ubuntu Linux with `systemd`.
3. **Implement & Verify**: Make changes, then run `./harness/run.sh all` (or `make verify`).
4. **Evaluate Against Rubric**: Check `harness/eval_rubric.md` before committing.
