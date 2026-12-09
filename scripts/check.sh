#!/bin/sh
# The full gate: formatting, lints, all tests, and the integration tests with the real-time
# allocation check, and a macOS compile check when that target is installed. Plugin tests are skipped unless scripts/fetch-test-plugins.sh ran.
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
echo "all checks passed"
