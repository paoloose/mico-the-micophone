#!/bin/sh
# Compile-checks and lints the workspace for Windows from Linux (nothing is linked, so no
# Windows SDK is needed). Install the selected target with rustup first.
#
# CARGO_FEATURE_PURE makes blake3 skip its C code, which needs a Windows C compiler; on
# Windows it builds normally.
set -eu
cd "$(dirname "$0")/.."
target=${1:-x86_64-pc-windows-msvc}
CARGO_FEATURE_PURE=1 CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-target}/windows-check" \
    cargo clippy --workspace --all-targets --target "$target" -q -- -D warnings
echo "Windows check passed ($target)"
