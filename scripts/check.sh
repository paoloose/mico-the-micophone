#!/bin/sh
# The full gate: formatting, lints, all tests, and the integration tests with the real-time
# allocation check. Plugin tests are skipped unless scripts/fetch-test-plugins.sh ran.
set -eu
cd "$(dirname "$0")/.."
cargo fmt --all --check
cargo clippy --workspace --all-targets -q -- -D warnings
cargo test --workspace -q
cargo test -p mico-daemon --features rt-check --test pipewire --test routing_audio -q
echo "all checks passed"
