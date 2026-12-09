#!/bin/sh
# The full gate: formatting, lints, all tests, and the integration tests with the real-time
# allocation check, and macOS and Windows compile checks when those targets are installed. Plugin tests are skipped unless scripts/fetch-test-plugins.sh ran.
set -eu
cd "$(dirname "$0")/.."
cargo fmt --all --check
cargo clippy --workspace --all-targets -q -- -D warnings
cargo test --workspace -q
cargo test -p mico-daemon --features rt-check --test pipewire --test routing_audio -q
if rustup target list --installed 2>/dev/null | grep -q aarch64-apple-darwin; then
    sh scripts/check-macos.sh
else
    echo "skipping the macOS check: rustup target add aarch64-apple-darwin"
fi
if rustup target list --installed 2>/dev/null | grep -q x86_64-pc-windows-msvc; then
    sh scripts/check-windows.sh
else
    echo "skipping the Windows check: rustup target add x86_64-pc-windows-msvc"
fi
if rustup target list --installed 2>/dev/null | grep -q aarch64-pc-windows-msvc; then
    sh scripts/check-windows.sh aarch64-pc-windows-msvc
fi
echo "all checks passed"
