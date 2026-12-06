#!/usr/bin/env sh
# =============================================================================
# WhaleTown · Mingyue Cross-Platform Build Script (Linux / macOS / Android)
# =============================================================================
set -eu

REPO_ROOT="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
cd "$REPO_ROOT"

echo "[1/2] Running Rust workspace test suite..."
cargo test --workspace

echo "[2/2] Building stripped LTO release binaries..."
cargo build --release -p mingyue-server

ls -lh "$REPO_ROOT/target/release/mingyue"*
