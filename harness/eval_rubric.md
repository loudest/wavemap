# WaveMap 3D Agent Evaluation Rubric

Every agent change should satisfy all applicable gates below before committing.

## 1. Architecture & Dependency Gates
- [ ] Rust (`rust/`) is auto-detected and preferred over Go (`cmd/wavemap/`, `internal/`) when installed.
- [ ] Zero external Rust crates (`rust/Cargo.toml` `[dependencies]` empty) and zero external Go modules (`go.mod` has no `require`).
- [ ] Zero Swift source files exist in the repository.
- [ ] Any API, SSE, RF math, Mesh locking, or trail retention change is implemented identically in both Rust and Go.
- [ ] Both MacOS and Linux capture drivers and RF engines support 2.4 GHz, 5 GHz, and 6 GHz across Wi-Fi 4 through Wi-Fi 7 (including band-aware distance calibration, 2.4/5/6 GHz tracking, and Linux Wi-Fi 7 MLO).
- [ ] Zero em dashes (U+2014) in code, comments, UI copy, or documentation.

## 2. Automated Verification Gates (`./harness/run.sh all`)
- [ ] `preflight`: Toolchain and platform detected cleanly.
- [ ] `lint`: Zero-deps, zero-Swift, zero-em-dash, valid `hooks.json`, valid `.agents/skills/*/SKILL.md`, valid JS syntax.
- [ ] `test`: All Rust unit tests pass with zero warnings; all Go `-race` tests pass.
- [ ] `build`: `dist/wavemap` (preferred backend) and Linux targets build cleanly.
- [ ] `smoke`: Live server passes `/api/health`, static assets, `/api/stream` SSE, `auto_mesh: false` primary Router retention, 10-minute departed target trail persistence, and `/api/fingerprints` round-trip.

## 3. Live 3D / 2D UI Gates (When Touching Frontend or Capture)
- [ ] Default view is `Side Z-Slice` with zoomed-in Single-Room 3D topography (Above, Room, Below wireframes + heatmaps).
- [ ] 3D mode (`Side Z-Slice`, `3D Orbit`): `YOU` = dark red Pyramid, Wi-Fi/Mesh = shaded Cubes, Targets = multi-color Orbs.
- [ ] 2D mode (`Top 2D`, or disabling both `Above (+Z)` and `Below (-Z)`): flat 2D floorplan with `YOU` = dark red Triangle, Wi-Fi/Mesh = flat Squares, Targets = multi-color Circles; bottom legend switches cleanly and re-enabling Above/Below restores 3D.
- [ ] Mesh and Wi-Fi node coordinates remain static (0.00m drift) across live RSSI fluctuations.
- [ ] Turning `AUTO: OFF` hides satellites while highlighting the connected Router across canvas (`ROUTER:`), top-left proximity pill, bottom-right `ROUTER LOCATION (FROM YOU)` 4-row HUD (zero overlap), header (`ROUTER 1`), and sidebar (`[ROUTER]`).
- [ ] Target movement trails render in distinct per-target dotted lines and persist for 10 minutes after a target stops moving.
- [ ] Zero browser console errors, page errors, or failed HTTP requests.
