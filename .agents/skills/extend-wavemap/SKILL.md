---
name: extend-wavemap
description: >-
  Use this skill when modifying WaveMap RF capture drivers, Kalman/RTI/wall
  inference/Mesh/trail engines, REST/SSE APIs, storage, or the responsive 2D/3D
  HTML5 Canvas UI while preserving strict Rust and Go parity and security invariants.
---

# Extend WaveMap

Use this checklist whenever adding features or fixing bugs in either backend or the shared frontend.

## Architecture Map

- **Domain & JSON Models**: `rust/src/model.rs` <-> `internal/model/types.go`
- **RF Propagation & Wall Raycasting**: `rust/src/rfmath.rs` <-> `internal/rfmath/rfmath.go`
- **Capture Drivers**:
  - Linux trusted `iw`/`nmcli` (Wi-Fi 1-8 + MLO, Wi-Fi-only sysfs check), `/proc/net/wireless`, UDP CSI, Simulator: `rust/src/capture.rs` <-> `internal/capture/{source,linux_iw,linux_proc,udp_csi,simulator}.go`
  - MacOS CoreWLAN FFI & AirPort fallback (2.4 / 5 / 6 GHz, Wi-Fi 1-8, Wi-Fi-only hardware port check): `rust/src/macos_wifi.rs` <-> `internal/capture/macos_wifi.go`
- **RF Engine (Kalman, RTI, Movement-Inferred Walls & LLM Guardrails, Static Mesh Locking, Persistent Target Identity, 1-60m Thinned Trails, Floorplan Sanitization)**: `rust/src/engine.rs` <-> `internal/engine/mapper.go`
- **Local Loopback LLM Client & Wall Response Parser (SSRF-Safe)**: `rust/src/llm.rs` <-> `internal/server/llm.go`
- **Persistence & Recordings (Atomic `O_EXCL` `0600`, Symlink Rejection)**: `rust/src/store.rs` <-> `internal/store/store.go`
- **HTTP & SSE Server (Loopback DNS-Rebinding Guard, Same-Origin/Cross-Site Guards, Scoped Worker CSP, Security Headers, Wire Limits)**: `rust/src/server.rs` <-> `internal/server/server.go`
- **Shared Frontend**: `internal/server/web/{index.html,styles.css,app.js,llm-worker.js}`

## Steps

1. Update both `rust/` and `internal/` whenever changing telemetry fields, API routes, tracking/wall/trail behavior, capture validation, or security guards.
2. Preserve all security invariants: sanitize untrusted strings and coordinates, escape all untrusted text rendered into DOM templates (`escapeHTML`), enforce finite numeric checks, and never use untrusted `$PATH` lookups for privileged binaries.
3. Add or update unit tests in both `rust/src/*.rs` (`#[cfg(test)]`) and `internal/*/*_test.go`.
4. If editing `internal/server/web/app.js` or `styles.css`, bump the `?v=` query parameter in `internal/server/web/index.html` so browsers never load stale cached assets.
5. Ensure zero external dependencies are added to `rust/Cargo.toml` or `go.mod`, zero Swift files are introduced, and zero em dashes (U+2014) appear anywhere.
6. Run `./harness/run.sh all` to verify lint, tests, release builds, and live API/SSE/security smoke checks pass.
