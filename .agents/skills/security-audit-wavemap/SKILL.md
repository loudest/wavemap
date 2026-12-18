---
name: security-audit-wavemap
description: >-
  Use this skill when auditing WaveMap for security vulnerabilities, reviewing
  HTTP/SSE defenses, checking subprocess or FFI safety, verifying storage
  permissions and symlink protection, or running automated security regression tests.
---

# Security Audit WaveMap

Follow this checklist whenever performing a security review or validating security-sensitive changes across both the Rust and Go backends, web UI, and deployment assets.

## Audit Surface Checklist

1. **HTTP Wire Parsing & Request Smuggling (`rust/src/server.rs`, `internal/server/server.go`)**:
   - Confirm bounded request line, header line, header count, query parameter count (`64`), chunk count (`4096`), total request read deadline (`15s` -> `408`), and `1 MiB` request body caps (`413 Payload Too Large`, `431 Header Too Large`).
   - Confirm strict origin-form request target (`/` prefix, no control bytes), UTF-8 request body validation, HTTP/1.0 or HTTP/1.1 version validation, ASCII-digit-only `Content-Length`, exact single `Transfer-Encoding: chunked` with ASCII-hex sizes, `Content-Length` + `Transfer-Encoding` and duplicate `Transfer-Encoding` smuggling rejection (`400`), trailing JSON token rejection (`400`), strict optional JSON decoding (`400`/`413`) on `/api/calibration/baseline`, `/api/recordings/start`, and `/api/walls/llm/*`, and duplicate `Host`, `Origin`, and `Sec-Fetch-Site` header rejection.
   - Confirm connection and SSE subscriber caps (`128` connections, `32` SSE streams) with immediate cleanup on disconnect (`SseGuard` in Rust, `defer delete` in Go), and `--hz` clamped to `1..=60`.
2. **DNS Rebinding, CSRF & Cross-Site Telemetry Reads**:
   - Confirm loopback listeners (`127.0.0.1`, `localhost`, `[::1]`) reject non-loopback `Host` headers (`403`) on every route including `GET /api/state` and `GET /api/stream`, while explicit LAN binds log a startup security warning for any non-loopback HTTP or UDP bind (including LAN IPs).
   - Confirm Same-Origin `Origin` and `Sec-Fetch-Site` checks apply to all mutating methods (`POST`, `PUT`, `DELETE`, `PATCH`) AND sensitive read endpoints (`/api/state`, `/api/stream`, `/api/recordings`, `/api/walls/config`, `/api/walls/context`).
   - Confirm response security headers: strict `Content-Security-Policy`, `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer`, `Cross-Origin-Resource-Policy: same-origin`, `Cross-Origin-Opener-Policy: same-origin`, and `Permissions-Policy`.
3. **Subprocess, Interface & FFI Safety (`capture.rs`, `macos_wifi.rs`, `internal/capture/`)**:
   - Confirm zero shell invocations (`sh -c`), zero untrusted `$PATH` binary lookups (`iw`/`nmcli` resolved only from symlink-canonicalized, root-or-euid-owned, non-writable regular binaries inside non-writable system directories; all external subprocess calls enforce wall-clock timeouts in both Rust and Go).
   - Confirm strict Wi-Fi-only interface validation (IFNAMSIZ <= 15, no traversal/flags/Ethernet), `udp_addr` syntax validation (at startup and API switch), and `500 pkt/s` UDP rate limiting.
   - Confirm CoreWLAN Objective-C FFI uses `respondsToSelector:` guards on macOS 13+/10.13+ selectors, fallible `CString::new` (no NUL-byte panic), balanced `objc_autoreleasePoolPop`, and bounded `NSArray` counts (`<= 64` interfaces, `<= 512` APs).
4. **Input Validation, DoS Caps & Memory Bounds (`json.rs`, `capture.rs`, `engine.rs`, `mapper.go`)**:
   - Confirm RFC 8259 JSON parser rejects raw `< 0x20` control bytes in strings, enforces strict number grammar and full UTF-16 surrogate pair decoding (rejecting lone surrogates), enforces nesting depth cap (`64`), total JSON value/node cap (`32_768`), and finite-number validation.
   - Confirm `Floorplan` sanitization rejects non-object JSON (`400`), drops non-finite coordinates, validates hex colors (`#rgb`/`#rrggbb`), allowlists wall materials, clamps attenuation/Tx power, and bounds array lengths.
   - Confirm scan parsers (`iw`, `nmcli`, `system_profiler`) cap beacon-flood results at `512` samples, MLO links at `16`, `/proc/net/wireless` entries at `64`, calibration maps at `512`, frame timestamps at `2048`, untrusted UDP/HTTP `wifi_gen` fields normalize against the canonical `Wi-Fi 1..8` + `Wi-Fi 6E` allowlist, and trail storage stays bounded (`<= 900` thinned points per target, `<= 8` archived trails, `<= 512` tracked signals).
5. **Storage & Symlink Safety (`store.rs`, `store.go`)**:
   - Confirm symlink-verified `0700` data/recording directories, serialized atomic `O_EXCL` `0600` + `fsync` temp-and-rename floorplan saves, `O_EXCL` `0600` unique recording creation, architecture-correct `O_NOFOLLOW` (`0x8000` on Linux ARM/ARM64/PowerPC) regular-file opens with bounded reads (`MAX_FLOORPLAN_BYTES` / `MAX_RECORDING_BYTES` / `256 KiB` bounded JSONL lines without unbounded line allocation), symlink-filtered `list_recordings` (`<= 256`), and strict recording filename allowlist.
6. **Frontend XSS & Deployment Hygiene (`internal/server/web/app.js`, `llm-worker.js`, `deploy/wavemap.service`, `scripts/install-ubuntu.sh`)**:
   - Audit every `innerHTML` sink in `app.js` for `escapeHTML(...)`, class allowlists, and `Number.isFinite(...)` formatting, and confirm `styles.css` contains zero external `url(...)` / `@import`.
   - Confirm `scripts/install-ubuntu.sh` requires root, rejects symlink binaries, creates `wavemap` first, installs `/usr/local/bin/wavemap` as `root:wavemap` mode `0750` WITHOUT conflicting file `setcap` bits, and uses `chown -hR`.
   - Confirm `deploy/wavemap.service` defaults to `--listen 127.0.0.1:8080`, `AmbientCapabilities=CAP_NET_ADMIN CAP_NET_RAW`, `NoNewPrivileges=true`, `UMask=0077`, `RestrictRealtime=true`, and full systemd sandboxing.
7. **Wall Inference LLM, Loopback SSRF & Worker CSP (`rust/src/llm.rs`, `internal/server/llm.go`, `server.rs`, `server.go`, `llm-worker.js`)**:
   - Confirm default wall inference mode is `"edge"` (no LLM) and main page `/` + `/api/*` keep strict `script-src 'self'; connect-src 'self'` CSP in all modes.
   - Confirm `/llm-worker.js` returns strict default CSP unless `mode == "browser_llm"`, and when in `browser_llm` mode sets `default-src 'none'` and omits `'self'` from `connect-src`, while always including `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer`, `Cross-Origin-Resource-Policy: same-origin`, `Cross-Origin-Opener-Policy: same-origin`, and `Permissions-Policy`.
   - Confirm `browser_model` is enforced against the 3-model WebLLM allowlist in Rust, Go, and `llm-worker.js` (returning `400` on invalid API input and falling back to default on disk load), `@mlc-ai/web-llm` CDN import is version-pinned, `shader-f16` is verified, and worker concurrency, prompt/output caps, and 180s abortable timeout are active.
   - Confirm Local LLM endpoints strictly allow `http://` on `127.0.0.1`, `localhost`, or `[::1]` only (on both API mutations and persisted `floorplan.json` load), with port `1..65535`, path allowlist (`""`, `"/v1"`, `"/v1/models"`, `"/v1/chat/completions"`), direct loopback socket dial, redirect blocking, `256 KiB` response cap, `4096` chunk cap, wall-clock read deadline, strict `HTTP/1.` status line and exact single `Transfer-Encoding: chunked` / ASCII-hex decoding, sanitized/capped `/v1/models` IDs, strict `400`/`413` body decoding, and single-flight `429` concurrency protection on `POST /api/walls/llm/refine`.
   - Confirm `apply_llm_refined_walls` / `ApplyLLMRefinedWalls` rejects non-finite coordinates, out-of-range lengths, and hallucinated walls crossing heavily walked cells.

## Verification Commands

1. Run static lint, Rust tests, Go `vet`, and Go `-race` tests:
   ```bash
   ./harness/run.sh lint
   ./harness/run.sh test
   ```
2. Run live security smoke probes against both Rust and Go binaries:
   ```bash
   ./harness/run.sh build
   ./harness/run.sh smoke
   go build -o /tmp/wavemap-go-sec ./cmd/wavemap && ./harness/smoke_test.sh /tmp/wavemap-go-sec && rm -f /tmp/wavemap-go-sec
   ```
