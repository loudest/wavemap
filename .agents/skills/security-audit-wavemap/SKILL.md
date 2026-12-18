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
   - Confirm bounded request line, header line, header count, query parameter count (`64`), and `1 MiB` request body caps (`413 Payload Too Large`, `431 Header Too Large`).
   - Confirm strict origin-form request target (`/` prefix, no control bytes), HTTP/1.0 or HTTP/1.1 version validation, ASCII-digit-only `Content-Length`, ASCII-hex-only chunked sizes, `Content-Length` + `Transfer-Encoding` smuggling rejection (`400`), and duplicate `Host`, `Origin`, and `Sec-Fetch-Site` header rejection.
   - Confirm connection and SSE subscriber caps (`128` connections, `32` SSE streams) with immediate cleanup on disconnect (`SseGuard` in Rust, `defer delete` in Go).
2. **DNS Rebinding, CSRF & Cross-Site Telemetry Reads**:
   - Confirm loopback listeners (`127.0.0.1`, `localhost`, `[::1]`) reject non-loopback `Host` headers (`403`) on every route including `GET /api/state` and `GET /api/stream`, while explicit LAN binds allow LAN hosts.
   - Confirm Same-Origin `Origin` and `Sec-Fetch-Site` checks apply to all mutating methods (`POST`, `PUT`, `DELETE`, `PATCH`) AND sensitive read endpoints (`/api/state`, `/api/stream`, `/api/recordings`).
   - Confirm response security headers: strict `Content-Security-Policy`, `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer`, `Cross-Origin-Resource-Policy: same-origin`, `Cross-Origin-Opener-Policy: same-origin`, and `Permissions-Policy`.
3. **Subprocess, Interface & FFI Safety (`capture.rs`, `macos_wifi.rs`, `internal/capture/`)**:
   - Confirm zero shell invocations (`sh -c`), zero untrusted `$PATH` binary lookups (`iw`/`nmcli` resolved only from non-writable system paths; MacOS uses `/usr/sbin/networksetup`, `/usr/sbin/ipconfig`, `/usr/sbin/system_profiler`).
   - Confirm strict Wi-Fi-only interface validation (IFNAMSIZ <= 15, no traversal/flags/Ethernet) and `udp_addr` syntax validation.
   - Confirm CoreWLAN Objective-C FFI uses fallible `CString::new` (no NUL-byte panic) and bounds `NSArray` counts (`<= 64` interfaces, `<= 512` APs).
4. **Input Validation, DoS Caps & Memory Bounds (`json.rs`, `capture.rs`, `engine.rs`, `mapper.go`)**:
   - Confirm JSON parser nesting depth cap (`64`), total JSON value/node cap (`32_768`), and finite-number enforcement.
   - Confirm `Floorplan` sanitization drops non-finite coordinates, validates hex colors (`#rgb`/`#rrggbb`), allowlists wall materials, clamps attenuation/Tx power, and bounds array lengths.
   - Confirm scan parsers (`iw`, `nmcli`) cap beacon-flood results at `512` samples, untrusted UDP/HTTP `wifi_gen` fields normalize against the canonical `Wi-Fi 1..8` + `Wi-Fi 6E` allowlist, and trail storage stays bounded (`<= 900` thinned points per target, `<= 8` archived trails, `<= 512` tracked signals).
5. **Storage & Symlink Safety (`store.rs`, `store.go`)**:
   - Confirm `0700` data/recording directories, serialized atomic `O_EXCL` `0600` temp-and-rename floorplan saves, `O_EXCL` `0600` unique recording creation, regular-file `symlink_metadata`/`os.Lstat` checks, strict recording filename allowlist, and bounded replay/recording sizes.
6. **Frontend XSS & Deployment Hygiene (`internal/server/web/app.js`, `deploy/wavemap.service`)**:
   - Audit every `innerHTML` sink in `app.js` for `escapeHTML(...)`, class allowlists, and `Number.isFinite(...)` formatting.
   - Confirm `deploy/wavemap.service` defaults to `--listen 127.0.0.1:8080`, `UMask=0077`, and full systemd sandboxing.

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
