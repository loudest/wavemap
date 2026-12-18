#!/usr/bin/env bash
set -euo pipefail

# Ubuntu installation script for WaveMap (Wi-Fi Room Mapper & Movement Tracker)
# Installs a pre-built Linux binary cleanly without running compilers as root.
# Build as your regular (unprivileged) user first:
#   ./scripts/build.sh            # native Linux build (prefers Rust over Go)
#   ./scripts/build.sh --linux    # cross/Linux targets into dist/
# Then install:
#   sudo ./scripts/install-ubuntu.sh [optional-path-to-prebuilt-wavemap-binary]

if [[ "${EUID:-$(id -u)}" -ne 0 ]]; then
  echo "This installer must be run as root (e.g. sudo ./scripts/install-ubuntu.sh)." >&2
  exit 1
fi

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ARCH="$(uname -m)"
LINUX_ARCH="amd64"
if [[ "$ARCH" == "aarch64" || "$ARCH" == "arm64" ]]; then
  LINUX_ARCH="arm64"
fi

BIN_PATH="${1:-}"

if [[ -z "$BIN_PATH" ]]; then
  # Prefer pre-built Rust Linux binary, then generic Linux binary, then native dist/wavemap.
  # Never invoke cargo/rustc/go compilers as root inside this installer.
  if [[ -f "$ROOT_DIR/dist/wavemap-rust-linux-$LINUX_ARCH" && ! -L "$ROOT_DIR/dist/wavemap-rust-linux-$LINUX_ARCH" ]]; then
    echo "Using pre-built Rust Linux binary..."
    BIN_PATH="$ROOT_DIR/dist/wavemap-rust-linux-$LINUX_ARCH"
  elif [[ -f "$ROOT_DIR/dist/wavemap-linux-$LINUX_ARCH" && ! -L "$ROOT_DIR/dist/wavemap-linux-$LINUX_ARCH" ]]; then
    echo "Using pre-built Linux binary..."
    BIN_PATH="$ROOT_DIR/dist/wavemap-linux-$LINUX_ARCH"
  elif [[ -f "$ROOT_DIR/dist/wavemap" && ! -L "$ROOT_DIR/dist/wavemap" ]]; then
    echo "Using pre-built dist/wavemap binary..."
    BIN_PATH="$ROOT_DIR/dist/wavemap"
  else
    echo "No pre-built WaveMap Linux binary found in $ROOT_DIR/dist/." >&2
    echo "For security, this installer does not run cargo or go build as root." >&2
    echo "Build as your regular unprivileged user first:" >&2
    echo "  ./scripts/build.sh && sudo ./scripts/install-ubuntu.sh ./dist/wavemap" >&2
    exit 1
  fi
fi

# Reject symlinks on the source binary and its immediate parent directory before staging.
if [[ -L "$BIN_PATH" || ! -f "$BIN_PATH" ]]; then
  echo "Binary must be a regular non-symlink file: $BIN_PATH" >&2
  exit 1
fi
BIN_DIR="$(dirname -- "$BIN_PATH")"
if [[ -L "$BIN_DIR" ]]; then
  echo "Binary parent directory must not be a symlink: $BIN_DIR" >&2
  exit 1
fi

UNIT_SRC="$ROOT_DIR/deploy/wavemap.service"
HAS_UNIT=0
if [[ -e "$UNIT_SRC" || -L "$UNIT_SRC" ]]; then
  if [[ -L "$ROOT_DIR/deploy" || -L "$UNIT_SRC" || ! -f "$UNIT_SRC" ]]; then
    echo "Systemd unit path must be a regular non-symlink file: $UNIT_SRC" >&2
    exit 1
  fi
  HAS_UNIT=1
fi

# Stage verified files immediately into a root-owned 0700 temp directory BEFORE running apt-get
# to close the TOCTOU window against unprivileged repo modifications during installation.
STAGE_DIR="$(mktemp -d /tmp/wavemap-install.XXXXXX)"
trap 'rm -rf "$STAGE_DIR"' EXIT
chmod 0700 "$STAGE_DIR"

STAGE_BIN="$STAGE_DIR/wavemap"
install -o root -g root -m 0700 -- "$BIN_PATH" "$STAGE_BIN"

# Verify staged binary is a valid Linux ELF executable (rejects scripts, symlinks, or macOS Mach-O binaries).
ELF_MAGIC="$(od -An -tx1 -N4 -- "$STAGE_BIN" | tr -d ' \n\r\t')"
if [[ "$ELF_MAGIC" != "7f454c46" ]]; then
  echo "Refusing to install non-ELF binary (magic=$ELF_MAGIC): $BIN_PATH" >&2
  exit 1
fi

STAGE_UNIT="$STAGE_DIR/wavemap.service"
if [[ "$HAS_UNIT" -eq 1 ]]; then
  install -o root -g root -m 0644 -- "$UNIT_SRC" "$STAGE_UNIT"
fi

echo "Installing wireless utility package (iw)..."
DEBIAN_FRONTEND=noninteractive apt-get update -qq
DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends iw

if ! id -u wavemap >/dev/null 2>&1; then
  useradd --system --no-create-home --shell /usr/sbin/nologin wavemap
fi

echo "Installing WaveMap binary ($BIN_PATH) to /usr/local/bin/wavemap (root:wavemap 0750)..."
install -o root -g wavemap -m 0750 -- "$STAGE_BIN" /usr/local/bin/wavemap
# Note: Do NOT stamp file capabilities (`setcap`) onto /usr/local/bin/wavemap.
# Linux kernel security/commoncap.c clears AmbientCapabilities when a binary has
# file capabilities under NoNewPrivileges=true. Instead, deploy/wavemap.service
# grants AmbientCapabilities=CAP_NET_ADMIN cleanly to the service.

if [[ -L /var/lib/wavemap ]]; then
  echo "Refusing to modify /var/lib/wavemap because it is a symlink." >&2
  exit 1
fi
install -d -m 0700 -o wavemap -g wavemap -- /var/lib/wavemap
chmod 0700 /var/lib/wavemap

if [[ "$HAS_UNIT" -eq 1 ]]; then
  echo "Installing hardened systemd unit..."
  install -o root -g root -m 0644 -- "$STAGE_UNIT" /etc/systemd/system/wavemap.service
  systemctl daemon-reload
  systemctl enable wavemap.service
  systemctl restart wavemap.service
  echo "WaveMap service active on http://127.0.0.1:8080 (for remote access, tunnel via: ssh -L 8080:127.0.0.1:8080 user@host)"
else
  echo "Installed /usr/local/bin/wavemap. Start via systemd AmbientCapabilities or run with sudo."
fi
