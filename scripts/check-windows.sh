#!/bin/sh
# Compile-checks and lints the workspace for Windows from Linux (nothing is linked, so no
# Windows SDK is needed). Needs the target: `rustup target add x86_64-pc-windows-msvc`.
#
# CARGO_FEATURE_PURE makes blake3 skip its C code, which needs a Windows C compiler; on
# Windows it builds normally.
set -eu
cd "$(dirname "$0")/.."
CARGO_FEATURE_PURE=1 CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-target}/windows-check" \
    cargo clippy --workspace --all-targets --target x86_64-pc-windows-msvc -q -- -D warnings
echo "Windows check passed"
