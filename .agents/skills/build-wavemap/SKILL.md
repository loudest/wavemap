---
name: build-wavemap
description: >-
  Use this skill when detecting toolchains, compiling WaveMap release binaries
  for MacOS and Linux (preferring Rust over Go), cross-compiling Linux binaries,
  or running the dual-backend lint, vet, and unit/race test suites.
---

# Build WaveMap

Follow this procedure to detect toolchains, verify repository invariants, run Rust and Go test suites, and build release artifacts.

## Steps

1. Run preflight and invariant lint checks:
   ```bash
   ./harness/run.sh preflight
   ./harness/run.sh lint
   ```
2. Run both backend test suites (Rust unit tests + `go vet` + Go `-race` tests):
   ```bash
   ./harness/run.sh test
   ```
3. Build the native release binary (automatically prefers Rust over Go) and Linux targets:
   ```bash
   ./harness/run.sh build
   ```
   Or build a specific backend directly:
   - Rust only: `./scripts/build.sh --backend rust`
   - Go only: `./scripts/build.sh --backend go`
   - Linux targets: `./scripts/build.sh --linux`

## Validation

- Confirm `dist/wavemap` exists and is executable (Rust release build is ~1.3 MB; Go fallback is ~7.4-8.1 MB).
- Confirm zero compiler warnings in `cargo test` and `cargo build --release`, and zero issues from `go vet ./...` and `go test -race ./...`.
- Confirm zero external dependencies in `rust/Cargo.toml` and `go.mod`, zero `.swift` files, valid `.agents/hooks.json` and `SKILL.md` frontmatter, and zero em dashes (U+2014).
