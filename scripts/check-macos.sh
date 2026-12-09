#!/bin/sh
# Compile-checks and lints the workspace for macOS from Linux (no macOS SDK needed: nothing is
# linked). Needs the target: `rustup target add aarch64-apple-darwin`.
#
# CARGO_FEATURE_PURE makes blake3 skip its C (NEON) code, which needs a macOS C compiler; on a
# Mac it builds normally.
set -eu
cd "$(dirname "$0")/.."
CARGO_FEATURE_PURE=1 CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-target}/macos-check" \
    cargo clippy --workspace --all-targets --target aarch64-apple-darwin -q -- -D warnings
echo "macOS check passed"
