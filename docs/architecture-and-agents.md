# Architecture, Project Structure & Agentic Harness

[Back to README](../README.md)

## Project Structure

- `rust/`: Preferred zero-dependency Rust backend (`Cargo.toml` + `src/{main,json,model,rfmath,capture,macos_wifi,engine,llm,store,server}.rs`), embedding `internal/server/web/*`.
- `cmd/wavemap/` & `internal/`: Fallback zero-dependency Go backend (`model`, `rfmath`, `capture`, `engine`, `store` including `open_{unix,other}.go`, `server` including `llm.go`) and shared embedded web UI (`internal/server/web/`).
- `docs/`: Modular documentation guides (including [API & CLI Reference](api-reference.md)) and anonymized 1080p demo previews (`wavemap-demo-2d.png`, `wavemap-demo-side.png`).
- `harness/` & `.agents/`: Executable agent verification harness, evaluation rubric, 5 workspace skills, and lifecycle hooks.
- `scripts/build.sh` & `Makefile`: Rust-first toolchain detection and build automation.
- `deploy/wavemap.service` & `scripts/install-ubuntu.sh`: Hardened Ubuntu systemd deployment assets with Rust-first detection.

## Dual-Backend Parity & Constraints

- **Rust Preferred over Go**: Build and install scripts detect `cargo`/`rustc` first and fall back to Go only if Rust is unavailable.
- **Zero External Dependencies**: Both `rust/Cargo.toml` and `go.mod` use standard libraries only, and `internal/server/web/` requires zero Node/npm build steps.
- **Zero Swift**: MacOS CoreWLAN capture is implemented via native Objective-C runtime FFI in Rust and `system_profiler`/`networksetup` in Go.
- **Strict Parity**: REST routes, SSE telemetry schemas, RF math, RF DensePose person Re-ID, wall inference, static Mesh locking, person identity retention, trail bounds, and security controls stay synchronized across both backends.

## Agentic Harness & Skills

This repository is packaged as an agent-ready codebase with an executable verification harness, auto-discovered workspace skills, and lifecycle hooks:

- `AGENTS.md`: Root agent rules, architecture map, security invariants, and engineering checklist.
- `.agents/skills/`: Auto-discovered skills:
  - `build-wavemap`: Rust-first toolchain detection, unit/race tests, and release/Linux builds.
  - `verify-wavemap`: Full harness, live API/SSE/security smoke probes, and browser UI verification.
  - `extend-wavemap`: Dual-backend Rust/Go feature parity and frontend asset hygiene.
  - `security-audit-wavemap`: Repeatable security and vulnerability audit checklist and verification workflow.
  - `deploy-ubuntu`: Hardened Ubuntu Linux systemd installation and troubleshooting.
- `.agents/hooks.json`: `SessionStart` bootstrap hook pointing coding agents at `AGENTS.md`, skills, and the harness.
- `harness/run.sh`: Deterministic multi-stage verification harness (`preflight`, `lint`, `test`, `build`, `smoke`, `all`, with `--json` support).
- `harness/smoke_test.sh` & `harness/eval_rubric.md`: Live HTTP/SSE/Mesh-OFF/person-persistence/1-60m-trail/security smoke assertions and acceptance rubric.

Run the full verification harness locally:

```bash
make verify
# or
./harness/run.sh all --json
```
