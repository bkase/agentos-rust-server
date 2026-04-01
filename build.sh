#!/bin/bash
# build.sh — Build the Rust WASM fibonacci binary
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")" && pwd)"

cd "$ROOT_DIR/fib-server"

# Patch Rust std's wasip1 net implementation (for future HTTP server use)
RUST_SRC="$(rustc +nightly --print sysroot)/lib/rustlib/src/rust/library"
if [ -f "$ROOT_DIR/patches/wasip1.rs" ]; then
    cp "$ROOT_DIR/patches/wasip1.rs" "$RUST_SRC/std/src/sys/net/connection/wasip1.rs"
fi

cargo +nightly build \
    -Z build-std=std,panic_abort \
    --target wasm32-wasip1 \
    --release

mkdir -p "$ROOT_DIR/wasm"
cp target/wasm32-wasip1/release/fib-server.wasm "$ROOT_DIR/wasm/fib"

echo "Built: $(ls -lh "$ROOT_DIR/wasm/fib" | awk '{print $5}') → wasm/fib"
