# WaveMap Agent Evaluation Rubric

Every agent change should satisfy all applicable gates below before committing.

## 1. Architecture, Parity & Security Gates
- [ ] Rust (`rust/`) is auto-detected and preferred over Go (`cmd/wavemap/`, `internal/`) when installed.
- [ ] Zero external Rust crates (`rust/Cargo.toml` has no external entries in `[dependencies]`) and zero external Go modules (`go.mod` has no `require`).
- [ ] Zero Swift source files exist in the repository.
- [ ] Any API, SSE, RF math, wall inference, Mesh locking, target persistence, trail retention, or security change is implemented identically in both Rust and Go.
- [ ] Both MacOS and Linux capture drivers verify Wi-Fi-only interfaces (rejecting Ethernet/bridge/loopback) and support 2.4 GHz, 5 GHz, and 6 GHz across Wi-Fi 1 through Wi-Fi 8 (802.11b/a/g/n/ac/ax/be/bn, including Linux Wi-Fi 7/8 MLO).
- [ ] Security controls hold in both backends: loopback default binds + non-loopback HTTP/UDP warnings + `--hz` clamp (`1..=60`) + startup `--udp-addr` validation, DNS rebinding `Host` guard on all routes (including `/api/stream`), Same-Origin `Origin` + `Sec-Fetch-Site` checks on mutating routes and sensitive reads (including `/api/walls/config` and `/api/walls/context`), strict main-page CSP and scoped `/llm-worker.js` CSP (`default-src 'none'`, no `connect-src 'self'`, `data:` + `hf.co`), pinned WebLLM + 3-model Browser 3B allowlist + `shader-f16` check + worker concurrency/timeout guards, loopback-only LLM SSRF guard + path allowlist + redirect blocking + single-flight `429` cap, CSP/nosniff/DENY/Referrer-Policy/CORP/COOP/Permissions-Policy headers, `1 MiB` body cap, `4096` chunk cap, remaining-deadline `15s` request read timeout (`408`), RFC 9112 colon-whitespace & truncated-EOF rejection, strict UTF-8 / origin-form target / digit-only `Content-Length` / exact single `Transfer-Encoding: chunked` / CL+TE rejection / trailing JSON token rejection / strict optional JSON `400`, RFC 8259 control-byte, strict number grammar & UTF-16 surrogate pair decoding, JSON depth (`64`) & value count (`32_768`) caps, UDP `500 pkt/s` rate limit, scan beacon-flood (`512`) / MLO (`16`) / proc (`64`) / calibration map caps, `Wi-Fi 1..8` allowlist normalization, symlink-canonicalized root/euid-owned non-writable Linux `iw`/`nmcli` binaries and parent directories, bounded subprocess timeouts, `0750 root:wavemap` + systemd `AmbientCapabilities` without conflicting `setcap` in `scripts/install-ubuntu.sh`, object-only `Floorplan` sanitization, and atomic `0600` + `fsync` + arch-correct `O_NOFOLLOW` bounded-line symlink-safe storage.
- [ ] Zero em dashes (U+2014) in code, comments, UI copy, commit messages, or documentation.

## 2. Automated Verification Gates (`./harness/run.sh all`)
- [ ] `preflight`: Toolchain and platform detected cleanly.
- [ ] `lint`: Zero-deps, zero-Swift, zero-em-dash, valid `hooks.json`, valid `.agents/skills/*/SKILL.md`, valid JS syntax.
- [ ] `test`: All Rust unit tests pass with zero warnings; `go vet ./...` and Go `-race` tests pass across all packages (`capture`, `engine`, `server`, `store`).
- [ ] `build`: `dist/wavemap` (preferred backend) and Linux targets build cleanly.
- [ ] `smoke`: Live server passes `/api/health`, static asset & UI invariant checks, `/api/stream` SSE, `auto_mesh: false` primary Router retention, departed trail persistence, target identity persistence on resume, custom 1-60m trail duration (`10m` default), default `edge` wall inference mode + guardrail round-trip, `/api/fingerprints` round-trip, and live security probes (CSP/nosniff/DENY/Referrer/CORP/COOP/Permissions-Policy, strict default `/llm-worker.js` CSP, DNS rebinding `403`, cross-site read/CSRF `403`, LLM SSRF & model allowlist `400`, malformed JSON & trailing JSON smuggling `400`, duplicate `Transfer-Encoding` `400`, interface traversal `400`, invalid trail bounds `400`, deep JSON `400`, oversized body `413`).

## 3. Live 2D / 3D UI Gates (When Touching Frontend or Capture)
- [ ] Clean movement-first layout without removed controls (no room preset selector, export/import floorplan, Survey Pt, Pin AP, or Erase buttons), with server-OS-first (and browser-OS fallback) filtering on `#source-mode` (Apple: AirPort Scanner + Simulator; Linux: Linux options + Simulator) and Wi-Fi 1-8 signal badges.
- [ ] View buttons are ordered **`2D` -> `Side` -> `3D Orbit`**.
- [ ] Initial load defaults to **`2D`** with `Above (+Z)` and `Below (-Z)` disabled (`YOU` = dark red Triangle, Wi-Fi/Mesh = flat Squares, People = multi-color Circles, 2D legend visible, header chip `PEOPLE`).
- [ ] In `2D` mode, clicking moves/centers the clicked point, dragging pans smoothly, and `Center` (`C` / double-click) re-centers on `YOU`.
- [ ] Enabling `Above (+Z)` or `Below (-Z)` (or clicking `Side` / `3D Orbit`) switches to 3D mode (`YOU` = dark red Pyramid, Wi-Fi/Mesh = shaded Cubes, People = multi-color Orbs, 3D legend visible) with a working `Auto Orbit` toggle (`O`); disabling both vertical layers switches back to 2D.
- [ ] Movement-inferred walls (`inferred_walls`) default to **Edge (No LLM)** in Settings (with optional **Browser 3B** WebGPU and **Local Server** loopback modes), render when `Walls` is enabled, and increment the `WALLS` header chip as movement explores the room.
- [ ] Mesh and Wi-Fi node coordinates remain static (0.00m drift) across live RSSI fluctuations; `AUTO: OFF` hides satellites and highlights the connected Router (`ROUTER LOCATION (FROM YOU)`, `ROUTER:`, `[ROUTER]`).
- [ ] Person dotted trails use distinct per-person colors, honor `Settings -> Visible Dotted Trails` (default `10m`, max `60m`), and retain original person identity when movement resumes after a pause.
- [ ] Zero browser console errors, page errors, or failed HTTP requests.
