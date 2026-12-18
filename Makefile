APP_NAME := wavemap
DIST_DIR := dist

HAS_RUST := $(shell command -v cargo >/dev/null 2>&1 && command -v rustc >/dev/null 2>&1 && echo 1 || echo 0)
HAS_GO   := $(shell command -v go >/dev/null 2>&1 && echo 1 || echo 0)

.PHONY: all detect lint test test-rust test-go build build-rust build-go build-linux smoke harness verify run clean

all: detect test build build-linux

detect:
	@./scripts/build.sh --detect

lint:
	@./harness/run.sh lint

smoke: build
	@./harness/run.sh smoke

harness:
	@./harness/run.sh all

verify: harness

test:
ifeq ($(HAS_RUST),1)
	@$(MAKE) test-rust
endif
ifeq ($(HAS_GO),1)
	@$(MAKE) test-go
endif

test-rust:
	cargo test --manifest-path rust/Cargo.toml

test-go:
	go test -v -race ./...

# Default build automatically detects Rust and prefers Rust over Go.
build:
	@./scripts/build.sh

build-rust:
	@./scripts/build.sh --backend rust

build-go:
	@./scripts/build.sh --backend go

build-linux:
	@./scripts/build.sh --linux

run: build
	./$(DIST_DIR)/$(APP_NAME) --listen 127.0.0.1:8080 --mode auto

clean:
	rm -rf $(DIST_DIR) rust/target
