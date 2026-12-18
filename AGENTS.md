# WaveMap - Agent Engineering Guide

WaveMap is a single-binary Wi-Fi movement detector, movement-inferred wall mapper, 3D vertical RF topography viewer, and Mesh auto-mapper for **MacOS** and **Linux**, supporting 2.4 GHz, 5 GHz, and 6 GHz across Wi-Fi 1 through Wi-Fi 8 (802.11b / a / g / n / ac / ax / be / bn).

This repository is structured as an agentic codebase with an executable verification harness (`harness/`), workspace skills (`.agents/skills/`), and lifecycle hooks (`.agents/hooks.json`).

## Repository Layout

- `rust/`: Preferred zero-dependency Rust backend (`Cargo.toml` + `src/{main,json,model,rfmath,capture,macos_wifi,engine,llm,store,server}.rs`). Embeds `internal/server/web/*` via `include_str!`.
- `cmd/wavemap/` & `internal/`: Fallback zero-dependency Go backend (`model`, `rfmath`, `capture`, `engine`, `store`, `server` including `llm.go`) with full REST/SSE/engine/security parity.
- `internal/server/web/`: Shared zero-build HTML5/CSS/Canvas frontend (`index.html`, `styles.css`, `app.js`, `llm-worker.js`).
- `harness/`: Deterministic agent verification harness (`run.sh`, `smoke_test.sh`, `eval_rubric.md`).
- `.agents/`: Auto-discovered workspace skills (`skills/*/SKILL.md`) and lifecycle hooks (`hooks.json`, `hooks/`).
- `scripts/` & `deploy/`: Rust-first build automation (`build.sh`), Ubuntu installer (`install-ubuntu.sh`), and hardened systemd unit (`wavemap.service`).

## Non-Negotiable Invariants

1. **Rust Preferred Over Go, Zero Swift**:
   - Auto-detect Rust (`cargo` + `rustc`) and prefer building the Rust backend over Go.
   - Keep full Go fallback parity (used when Rust is unavailable or for static Linux cross-compilation from MacOS).
   - Never add Swift code or Swift compilation steps.
2. **Zero External Dependencies**:
   - `rust/Cargo.toml` must have zero external entries in `[dependencies]` (or omit `[dependencies]` entirely; Rust stdlib + MacOS CoreWLAN FFI only).
   - `go.mod` must have zero external `require` entries (Go stdlib only).
   - `internal/server/web/` must require no Node/npm build pipeline.
3. **Dual-Backend Parity**:
   - Any change to REST endpoints, SSE payload fields, floorplan schema, RF math, wall inference, Mesh locking, target identity persistence, trail retention, or security controls MUST be implemented identically in both `rust/` and `internal/`.
4. **Core Product Behavior**:
   - **Movement-First Responsive UI**: Keep the clean 2-column workspace (hero radar stage + compact Movement panel + slide-over Settings drawer). Do not re-introduce removed clutter controls (room presets, floorplan import/export, Survey Pt, Pin AP, Erase modes).
   - **Camera Views & Controls**: Order view buttons **`2D` -> `Side` -> `3D Orbit`**. Initial load defaults to **`2D`** with `Above (+Z)` and `Below (-Z)` disabled. In `2D` mode, clicking pans/centers the clicked point, dragging pans freely, and `Center` (`C` / double-click) re-centers on `YOU`. Enabling `Above (+Z)` or `Below (-Z)` (or choosing `Side` / `3D Orbit`) activates 3D topography scanning Above (+Z), Current Room (0m), and Below (-Z) with wireframes, heatmaps, and an `Auto Orbit` toggle (`O`).
   - **Movement-Inferred Walls (3 Modes in Settings)**: Default to **Edge Detection (No LLM)** (`mode: "edge"`), maintaining 4-8 Hz trajectory + stop/reversal + RF attenuation wall inference (`inferred_walls`) rendered in both 2D and 3D views with the `Walls` toggle and `WALLS` header chip. Support optional **Browser 3B** (isolated `/llm-worker.js` WebGPU worker with vetted 3-model allowlist) and **Local Server** (loopback-only OpenAI-compatible LM Studio/Ollama), both validated by backend deterministic anti-hallucination guardrails rejecting walls crossing heavily walked cells.
   - **Static Mesh & Router Identification**: Lock discovered Mesh and Wi-Fi coordinates so nodes never jiggle on live RSSI fluctuation. When Mesh Auto-Mapper is OFF (`auto_mesh: false`), retain the single primary connected router and identify its location (`ROUTER LOCATION (FROM YOU)`, `ROUTER:` badge, `[ROUTER]` drawer card).
   - **Distinct 3D vs 2D Markers**: 3D renders dark red Pyramid (`YOU`), shaded Cubes (Wi-Fi/Mesh), and multi-color Orbs (`People`: `Person 1`, `Person 2`, ...); 2D renders dark red Triangle (`YOU`), flat Squares (Wi-Fi/Mesh), and multi-color Circles (`People`).
   - **Persistent Person Identity & Configurable Dotted Trails**: Keep original person identity (ID + `Person N` label; UI header shows `PEOPLE`) when someone stops for a long period and resumes moving (24h resting identity retention). Render per-person colored dotted trails with a Settings-configurable timeframe (`trail_retention_min`: default **10m**, range **1m to 60m**), bounded via oldest-half trail thinning (`<= 900` points, `<= 8` archived trails).
   - **Wi-Fi-Only Dual-Platform RF Parity**: Both MacOS (`macos_wifi`, including Apple Silicon M1+ integer-quantized RSSI sensitivity and low-threshold `0.03-0.04` support) and Linux (`linux_iw` / `linux_proc`) must support 2.4 GHz, 5 GHz, and 6 GHz across Wi-Fi 1 through Wi-Fi 8 (802.11b/a/g/n/ac/ax/be/bn, including Linux Wi-Fi 7/8 MLO) and strictly validate that capture interfaces are Wi-Fi and NEVER Ethernet. The browser UI detects the client OS to filter capture source options accordingly (Apple: AirPort Scanner + Simulator; Linux: Linux options + Simulator). **UDP CSI & Multi-Node Sensor Ingest** (`udp_csi` + `POST /api/ingest`) is fully implemented in both Rust and Go backends, but disabled/hidden in the web UI by default (`UDP_CSI_UI_ENABLED = false`).
   - **Asset Cache-Busting**: Bump cache-bust query params (`?v=...`) in `internal/server/web/index.html` whenever changing `app.js` or `styles.css`.
5. **Security Invariants**:
   - Default to loopback binds (`127.0.0.1:8080` HTTP, `127.0.0.1:5500` UDP, and `deploy/wavemap.service`), warn on ANY non-loopback HTTP or UDP bind (including explicit LAN IPs), clamp `--hz` to `1..=60`, and validate `--udp-addr` at startup.
   - Enforce loopback DNS-rebinding `Host` checks on all routes (including `/api/stream`), Same-Origin `Origin` + `Sec-Fetch-Site` guards on mutating endpoints and sensitive reads (`/api/state`, `/api/stream`, `/api/recordings`, `/api/walls/config`, `/api/walls/context`), duplicate security header rejection, and strict security headers (CSP, nosniff, DENY, Referrer-Policy, CORP, COOP, Permissions-Policy) across all routes including `/llm-worker.js`.
   - Keep main page `/` and `/api/*` CSP strictly `script-src 'self'; connect-src 'self'` at all times; scope WebGPU/WebLLM CDN CSP exclusively to `/llm-worker.js` only when `mode == "browser_llm"`, enforce the 3-model Browser 3B allowlist, guard worker concurrency/timeouts/prompt sizes, and restrict Local LLM Server endpoints strictly to loopback (`127.0.0.1`, `localhost`, `[::1]`) with path allowlisting, zero redirects, exact chunked/CL checks, `HTTP/1.` status validation, wall-clock read deadlines, model-ID sanitization, and single-flight `429` concurrency protection on `/api/walls/llm/refine`.
   - Resolve Linux `iw`/`nmcli` strictly from non-writable system binaries inside non-writable parent directories (never `$PATH`), enforce 5s timeouts on MacOS `networksetup` calls, and keep `/usr/local/bin/wavemap` restricted to `root:wavemap` mode `0750` when granting Linux capabilities in `scripts/install-ubuntu.sh`.
   - Bound HTTP wire parsing (`1 MiB` body, `64` query params, `4096` chunks, `15s` request read deadline, strict UTF-8 & origin-form targets, digit-only `Content-Length`, exact single `Transfer-Encoding: chunked`, CL+TE rejection, trailing JSON token rejection, strict optional JSON `400`/`413` on baseline/recordings/LLM endpoints), RFC 8259 JSON strings (no raw `<0x20` control bytes, strict hex `\uXXXX`), JSON depth (`64`) & value count (`32_768`), scan beacon-flood (`512`) / MLO (`16`) / proc (`64`) / calibration map / frame timestamp caps, `Floorplan` fields (finite coordinates, hex colors, allowlisted materials), `Wi-Fi 1..8` allowlist normalization, CoreWLAN FFI `NSArray` sizes, and atomic `O_EXCL` `0600` + `O_NOFOLLOW` bounded-line symlink-safe storage.
6. **Writing Style**:
   - Never use em dashes (U+2014) anywhere in code, comments, UI copy, commit messages, or documentation.

## Closed-Loop Agent Workflow

1. **Preflight**: Run `./harness/run.sh preflight` to inspect host toolchains and OS.
2. **Consult Relevant Skill**: Load the matching skill in `.agents/skills/`:
   - `build-wavemap`: Building Rust/Go/Linux binaries and running unit/race tests.
   - `verify-wavemap`: Running the full harness, live API/SSE/security smoke tests, and browser UI checks.
   - `extend-wavemap`: Modifying RF drivers, RTI/wall/Mesh/trail engines, or the 2D/3D UI while preserving parity.
   - `security-audit-wavemap`: Auditing and hardening HTTP/SSE, capture drivers, storage, FFI, UI, and deployment security.
   - `deploy-ubuntu`: Installing and hardening WaveMap on Ubuntu Linux with `systemd`.
3. **Implement & Verify**: Make changes, then run `./harness/run.sh all` (or `make verify`).
4. **Evaluate Against Rubric**: Check `harness/eval_rubric.md` before committing.
