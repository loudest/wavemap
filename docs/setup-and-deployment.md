# Setup, Building & Deployment

[Back to README](../README.md)

## Backend Auto-Detection (Rust Preferred over Go)

WaveMap ships with feature-parity **Rust** and **Go** backends (zero external dependencies, zero Swift). Whenever `cargo` and `rustc` are installed, the build scripts and Linux installer select **Rust**, falling back to **Go** only when Rust is unavailable.

Check which toolchain will be selected on your machine:

```bash
./scripts/build.sh --detect
# or
make detect
```

Build the preferred backend (`dist/wavemap`):

```bash
make build
```

Target either backend explicitly:

```bash
make build-rust   # Builds rust/ -> dist/wavemap (and dist/wavemap-rust)
make build-go     # Builds cmd/wavemap -> dist/wavemap (and dist/wavemap-go)
```

Both backends embed the exact same zero-build HTML5/Canvas/SSE frontend (`internal/server/web/*`) and share identical REST/SSE APIs, signal/wall/tracking engines, security controls, floorplan JSON format, and CLI flags. The active backend (`rust` or `go`) is returned by `GET /api/health` and displayed in Settings.

## Running Locally

```bash
make run
```

Open `http://127.0.0.1:8080` in your browser. `--mode auto` selects `macos_wifi` on **MacOS**, `linux_iw` on **Linux** when a verified Wi-Fi NIC is present, and falls back to **RF Physics Simulator** when no Wi-Fi interface is available.

### Run on MacOS

```bash
make build
./dist/wavemap --listen 127.0.0.1:8080 --mode auto
```

On MacOS, `--mode auto` selects the CoreWLAN Wi-Fi interface (e.g., `en0`) and scans 2.4 GHz, 5 GHz, and 6 GHz APs across Wi-Fi 1 through Wi-Fi 8.

### Test Both Backends

```bash
make test
```

## Deploying on Linux (Ubuntu / Debian)

Copy the repository to your Ubuntu machine and run the automated installer:

```bash
chmod +x scripts/build.sh scripts/install-ubuntu.sh
sudo ./scripts/install-ubuntu.sh
```

The installer automatically:

1. Verifies root execution and rejects symlink binary arguments.
2. Detects Rust (`cargo` + `rustc`) and compiles the native Rust release binary if present, otherwise uses a pre-built Rust Linux binary, or falls back to Go / pre-built static Go Linux binaries (`dist/wavemap-linux-amd64` or `dist/wavemap-linux-arm64`).
3. Installs `iw` and `libcap2-bin`, creates the `wavemap` system user/group, installs `/usr/local/bin/wavemap` as `root:wavemap` mode `0750`, grants `CAP_NET_ADMIN` + `CAP_NET_RAW` for non-root scanning (blocked from other local users), provisions `0700` `/var/lib/wavemap`, and installs the hardened `deploy/wavemap.service` systemd unit bound to `127.0.0.1:8080`.

### Remote Access via SSH Tunnel

WaveMap binds to loopback (`127.0.0.1:8080`) by default so the unauthenticated API is never exposed on untrusted networks. For remote browser access from another workstation, tunnel over SSH:

```bash
ssh -L 8080:127.0.0.1:8080 user@ubuntu-host
```

Then open `http://127.0.0.1:8080` locally.

### Running Manually on Ubuntu

For single-user testing (on multi-user machines, prefer `sudo ./scripts/install-ubuntu.sh` so the capability-bearing binary is restricted to `root:wavemap` mode `0750`):

```bash
sudo apt install iw
chmod 0750 ./dist/wavemap
sudo setcap cap_net_admin,cap_net_raw+eip ./dist/wavemap
./dist/wavemap --listen 127.0.0.1:8080 --mode linux_iw --iface wlan0
```
