#!/usr/bin/env bash
set -euo pipefail

# WaveMap Build Script (Prefers Rust over Go automatically)
# Usage:
#   ./scripts/build.sh                 # Auto-detect (prefer Rust, fallback to Go) -> dist/wavemap
#   ./scripts/build.sh --backend rust  # Force Rust backend
#   ./scripts/build.sh --backend go    # Force Go backend
#   ./scripts/build.sh --linux         # Build Linux (Ubuntu) binaries (Rust if native/cross target exists, else Go)
#   ./scripts/build.sh --detect        # Print detected toolchains and selected backend

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DIST_DIR="$ROOT_DIR/dist"
BACKEND="auto"
BUILD_LINUX=0
DETECT_ONLY=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --backend)
      BACKEND="${2:-auto}"
      shift 2
      ;;
    --linux)
      BUILD_LINUX=1
      shift
      ;;
    --detect)
      DETECT_ONLY=1
      shift
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 1
      ;;
  esac
done

HAS_RUST=0
HAS_GO=0
RUST_VER=""
GO_VER=""

if command -v cargo >/dev/null 2>&1 && command -v rustc >/dev/null 2>&1; then
  HAS_RUST=1
  RUST_VER="$(rustc --version)"
fi

if command -v go >/dev/null 2>&1; then
  HAS_GO=1
  GO_VER="$(go version)"
fi

select_backend() {
  if [[ "$BACKEND" == "rust" ]]; then
    if [[ "$HAS_RUST" -ne 1 ]]; then
      echo "Error: --backend rust requested, but cargo/rustc were not found in PATH." >&2
      exit 1
    fi
    echo "rust"
    return
  fi
  if [[ "$BACKEND" == "go" ]]; then
    if [[ "$HAS_GO" -ne 1 ]]; then
      echo "Error: --backend go requested, but go was not found in PATH." >&2
      exit 1
    fi
    echo "go"
    return
  fi

  # Auto-detect: always prefer Rust over Go when Rust is installed.
  if [[ "$HAS_RUST" -eq 1 ]]; then
    echo "rust"
  elif [[ "$HAS_GO" -eq 1 ]]; then
    echo "go"
  else
    echo "Error: neither Rust (cargo/rustc) nor Go (go) is installed." >&2
    exit 1
  fi
}

SELECTED="$(select_backend)"

echo "Toolchain detection:"
if [[ "$HAS_RUST" -eq 1 ]]; then
  echo "  Rust : found ($RUST_VER)"
else
  echo "  Rust : not found"
fi
if [[ "$HAS_GO" -eq 1 ]]; then
  echo "  Go   : found ($GO_VER)"
else
  echo "  Go   : not found"
fi
echo "Selected backend: $SELECTED (policy: prefer Rust over Go)"

if [[ "$DETECT_ONLY" -eq 1 ]]; then
  exit 0
fi

mkdir -p "$DIST_DIR"

build_rust_native() {
  echo "Building Rust release backend..."
  cargo build --release --manifest-path "$ROOT_DIR/rust/Cargo.toml"
  # Atomic replace (unlink/rename) avoids macOS arm64 vnode code-signature SIGKILL (-9).
  cp "$ROOT_DIR/rust/target/release/wavemap" "$DIST_DIR/.wavemap-rust.tmp"
  chmod +x "$DIST_DIR/.wavemap-rust.tmp"
  mv -f "$DIST_DIR/.wavemap-rust.tmp" "$DIST_DIR/wavemap-rust"
  cp "$ROOT_DIR/rust/target/release/wavemap" "$DIST_DIR/.wavemap.tmp"
  chmod +x "$DIST_DIR/.wavemap.tmp"
  mv -f "$DIST_DIR/.wavemap.tmp" "$DIST_DIR/wavemap"
  echo "Built Rust backend: $DIST_DIR/wavemap (and $DIST_DIR/wavemap-rust)"
}

build_go_native() {
  echo "Building Go backend..."
  (cd "$ROOT_DIR" && CGO_ENABLED=0 go build -trimpath -ldflags="-s -w" -o "$DIST_DIR/.wavemap-go.tmp" ./cmd/wavemap)
  chmod +x "$DIST_DIR/.wavemap-go.tmp"
  mv -f "$DIST_DIR/.wavemap-go.tmp" "$DIST_DIR/wavemap-go"
  cp "$DIST_DIR/wavemap-go" "$DIST_DIR/.wavemap.tmp"
  chmod +x "$DIST_DIR/.wavemap.tmp"
  mv -f "$DIST_DIR/.wavemap.tmp" "$DIST_DIR/wavemap"
  echo "Built Go backend: $DIST_DIR/wavemap (and $DIST_DIR/wavemap-go)"
}

if [[ "$BUILD_LINUX" -eq 1 ]]; then
  HOST_OS="$(uname -s)"
  HOST_ARCH="$(uname -m)"

  if [[ "$SELECTED" == "rust" && "$HOST_OS" == "Linux" ]]; then
    echo "Host is Linux with Rust installed; building native Rust Linux binary..."
    cargo build --release --manifest-path "$ROOT_DIR/rust/Cargo.toml"
    LINUX_ARCH="amd64"
    if [[ "$HOST_ARCH" == "aarch64" || "$HOST_ARCH" == "arm64" ]]; then
      LINUX_ARCH="arm64"
    fi
    cp "$ROOT_DIR/rust/target/release/wavemap" "$DIST_DIR/wavemap-rust-linux-$LINUX_ARCH"
    cp "$ROOT_DIR/rust/target/release/wavemap" "$DIST_DIR/wavemap-linux-$LINUX_ARCH"
    echo "Built Rust Linux binary: $DIST_DIR/wavemap-linux-$LINUX_ARCH"
  elif [[ "$SELECTED" == "rust" ]]; then
    echo "Checking Rust Linux cross-compilation targets on $HOST_OS..."
    BUILT_RUST_CROSS=0
    if command -v rustup >/dev/null 2>&1; then
      if rustup target list --installed | grep -q "x86_64-unknown-linux-musl"; then
        cargo build --release --target x86_64-unknown-linux-musl --manifest-path "$ROOT_DIR/rust/Cargo.toml"
        cp "$ROOT_DIR/rust/target/x86_64-unknown-linux-musl/release/wavemap" "$DIST_DIR/wavemap-rust-linux-amd64"
        cp "$DIST_DIR/wavemap-rust-linux-amd64" "$DIST_DIR/wavemap-linux-amd64"
        BUILT_RUST_CROSS=1
      fi
      if rustup target list --installed | grep -q "aarch64-unknown-linux-musl"; then
        cargo build --release --target aarch64-unknown-linux-musl --manifest-path "$ROOT_DIR/rust/Cargo.toml"
        cp "$ROOT_DIR/rust/target/aarch64-unknown-linux-musl/release/wavemap" "$DIST_DIR/wavemap-rust-linux-arm64"
        cp "$DIST_DIR/wavemap-rust-linux-arm64" "$DIST_DIR/wavemap-linux-arm64"
        BUILT_RUST_CROSS=1
      fi
    fi

    if [[ "$BUILT_RUST_CROSS" -eq 0 ]]; then
      echo "Note: Rust Linux musl cross-targets are not installed on this $HOST_OS host."
      echo "      On Ubuntu, run ./scripts/build.sh to compile the native Rust Linux binary directly."
      if [[ "$HAS_GO" -eq 1 ]]; then
        echo "Falling back to Go cross-compilation for static Linux binaries..."
        (cd "$ROOT_DIR" && CGO_ENABLED=0 GOOS=linux GOARCH=amd64 go build -trimpath -ldflags="-s -w" -o "$DIST_DIR/wavemap-linux-amd64" ./cmd/wavemap)
        (cd "$ROOT_DIR" && CGO_ENABLED=0 GOOS=linux GOARCH=arm64 go build -trimpath -ldflags="-s -w" -o "$DIST_DIR/wavemap-linux-arm64" ./cmd/wavemap)
        echo "Built Go Linux fallback binaries: $DIST_DIR/wavemap-linux-amd64 and $DIST_DIR/wavemap-linux-arm64"
      fi
    fi
  elif [[ "$HAS_GO" -eq 1 ]]; then
    (cd "$ROOT_DIR" && CGO_ENABLED=0 GOOS=linux GOARCH=amd64 go build -trimpath -ldflags="-s -w" -o "$DIST_DIR/wavemap-linux-amd64" ./cmd/wavemap)
    (cd "$ROOT_DIR" && CGO_ENABLED=0 GOOS=linux GOARCH=arm64 go build -trimpath -ldflags="-s -w" -o "$DIST_DIR/wavemap-linux-arm64" ./cmd/wavemap)
    echo "Built Go Linux binaries: $DIST_DIR/wavemap-linux-amd64 and $DIST_DIR/wavemap-linux-arm64"
  fi
  exit 0
fi

if [[ "$SELECTED" == "rust" ]]; then
  build_rust_native
else
  build_go_native
fi
