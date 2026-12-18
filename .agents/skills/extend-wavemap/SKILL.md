---
name: extend-wavemap
description: >-
  Use this skill when modifying WaveMap 3D RF capture drivers, Kalman/RTI/Mesh
  mapping algorithms, REST/SSE APIs, or the 3D/2D HTML5 Canvas UI while keeping
  Rust and Go backends in strict feature parity.
---

# Extend WaveMap 3D

Use this checklist whenever adding features or fixing bugs in the backends or frontend.

## Architecture Map

- **Domain & JSON Models**: `rust/src/model.rs` <-> `internal/model/types.go`
- **RF Propagation & Wall Raycasting**: `rust/src/rfmath.rs` <-> `internal/rfmath/rfmath.go`
- **Capture Drivers**:
  - Linux `iw`/`nmcli` (Wi-Fi 4-7 + MLO), `/proc/net/wireless`, UDP CSI, Simulator: `rust/src/capture.rs` <-> `internal/capture/`
  - MacOS CoreWLAN FFI & AirPort fallback (2.4 / 5 / 6 GHz, Wi-Fi 4-7): `rust/src/macos_wifi.rs` <-> `internal/capture/macos_wifi.go`
- **RF Engine (Kalman, RTI, Static Mesh Locking, 10m Trails)**: `rust/src/engine.rs` <-> `internal/engine/mapper.go`
- **Persistence & Recordings**: `rust/src/store.rs` <-> `internal/store/store.go`
- **HTTP & SSE Server**: `rust/src/server.rs` <-> `internal/server/server.go`
- **Shared Frontend**: `internal/server/web/{index.html,styles.css,app.js}`

## Steps

1. Update both `rust/` and `internal/` whenever changing telemetry fields, API routes, or tracking behavior.
2. Add or update unit tests in both `rust/src/*.rs` (`#[cfg(test)]`) and `internal/*/*_test.go`.
3. If editing `internal/server/web/app.js` or `styles.css`, bump the `?v=` query parameter in `internal/server/web/index.html` so browsers never load stale cached assets.
4. Ensure zero external dependencies are added to `rust/Cargo.toml` or `go.mod`, zero Swift files are introduced, and zero em dashes (U+2014) appear anywhere.
5. Run `./harness/run.sh all` to verify tests, release builds, and live API/SSE smoke checks pass.
