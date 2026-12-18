---
name: verify-wavemap
description: >-
  Use this skill when verifying WaveMap end-to-end via the automated agent
  harness, live HTTP/SSE/security smoke tests (on both Rust and Go binaries),
  and interactive browser UI checks covering 2D/Side/3D Orbit views, Auto Orbit,
  2D click-to-center/pan, inferred walls, persistent target identity, and 1-60m trails.
---

# Verify WaveMap

Run deterministic backend, API/SSE/security, and live browser UI verification before finishing any change.

## Steps

1. Run the complete automated harness (preflight, lint, Rust+Go vet/race tests, release build, and live API/SSE/security smoke suite):
   ```bash
   ./harness/run.sh all
   ```
   For machine-readable results in an automated agent loop, pass `--json`:
   ```bash
   ./harness/run.sh all --json
   ```
2. When server, engine, or security code changed, also run `harness/smoke_test.sh` against a native Go binary to verify full live parity across both backends:
   ```bash
   go build -o /tmp/wavemap-go-smoke ./cmd/wavemap
   ./harness/smoke_test.sh /tmp/wavemap-go-smoke
   rm -f /tmp/wavemap-go-smoke
   ```
3. Review every section of [eval_rubric.md](../../../harness/eval_rubric.md).
4. When UI files (`internal/server/web/*`) or capture drivers changed, perform live browser verification:
   - Launch `./dist/wavemap --listen 127.0.0.1:8090 --mode auto` (on MacOS, live CoreWLAN scanning requires running outside restrictive Mach IPC sandboxes; on Linux, `iw` uses `CAP_NET_ADMIN`).
   - Open `http://127.0.0.1:8090` at `1440x900` and verify zero console, page, or HTTP errors.
   - Verify camera buttons are ordered **`2D` -> `Side` -> `3D Orbit`**, with **`2D`** active by default and `Above (+Z)` / `Below (-Z)` disabled (`Center` = red dot, Wi-Fi/Mesh = flat Squares, People = multi-color Circles, `PEOPLE` header chip, 2D legend visible).
   - In `2D` mode, click and drag to verify click-to-center and pan, then click **`Center`** (or press `C` / double-click) to re-center on `Center`.
   - Click **`Side`** or **`3D Orbit`** (or enable `Above (+Z)`) to confirm 3D Center red dot / Cubes / Orbs, 3D legend, and working **`Auto Orbit`** toggle (`O`).
   - Open the **Settings** drawer and verify:
     - Clean movement-first UI (no removed room preset selector, import/export JSON, Survey Pt, Pin AP, or Erase buttons).
     - Server-OS-first source filtering (with browser-OS fallback): Apple servers show only `macOS CoreWLAN / AirPort Scanner` and `Live RF Simulator (Movement Demo)`; Linux servers show only `Linux iw / nmcli Scanner`, `Linux /proc/net/wireless`, and `Live RF Simulator (Movement Demo)` (even when tunneled from a Mac/iOS browser).
     - **Wall Inference** 3-mode toggle defaults to `Edge (No LLM)` with AI sub-controls hidden; selecting `Browser 3B` shows WebGPU status, 3-model selector, auto-refine interval, and `Load & Refine` / `Unload`; selecting `Local Server` shows LM Studio (`:1234`) and Ollama (`:11434`) loopback presets, `Test Server`, and `Refine Walls`; switching back to `Edge (No LLM)` hides both AI sub-panels.
     - **Visible Dotted Trails** slider (under *Mesh & RF Calibration*) defaults to `10m` and adjusts cleanly from `1m` to `60m` (persisted via `POST /api/source` `trail_retention_min`).
     - Turning Mesh `AUTO: OFF` hides satellites and highlights the single connected Router (`ROUTER LOCATION (FROM CENTER)`, `ROUTER:` badge, `[ROUTER]` card).
     - Detected **Wi-Fi Signals** tab renders clean generation badges across legacy Wi-Fi 1-3 through Wi-Fi 8.
   - Switch to `simulator`, walk 2 targets to verify movement-inferred walls (`Walls` overlay + `WALLS` header counter) and colored dotted trails; drop walkers to `0` and confirm trails persist; resume walkers to `1` and confirm the original target ID is retained instead of minting a new target.
   - Switch back to native Wi-Fi mode and confirm zero stale simulator signals remain.

## Validation

- `./harness/run.sh all` exits `0` with all stages marked `PASS`.
- Live security smoke probes verify CSP, nosniff, X-Frame-Options, Referrer-Policy, CORP, COOP, Permissions-Policy (including on `/llm-worker.js`), `403` on `/llm-worker.js` when disabled, DNS rebinding `403` on `/api/state` and `/api/stream`, cross-site `GET`/`HEAD`/CSRF `403` across `/api/*` (including `/api/health`, `/api/walls/config`, `/api/walls/context`), SSRF `400` on non-loopback/path-injected/own-port LLM endpoints, active-mode `409` on `/api/walls/refined` and `/api/walls/llm/*`, non-ASCII BSSID `/api/ingest` safety, invalid `browser_model` `400`, malformed JSON & trailing JSON smuggling `400`, duplicate `Transfer-Encoding` `400`, interface traversal `400`, trail bounds `400`, deep JSON `400`, and `1 MiB` body cap `413`.
- Live browser session reports `0` console errors, `0` page errors, and `0` HTTP 4xx/5xx responses.
