# Development

Build requirements are in the [README](../README.md#building).

## Checks

```sh
sh scripts/check.sh        # fmt, clippy -D warnings, all tests, integration tests with rt-check
```

What the tests cover, cheapest first:

| Where | What | Needs |
|---|---|---|
| `crates/mico-core/tests` | engine: unit, property (block-size invariance, limiter), golden audio (`MICO_BLESS=1` regenerates) | nothing |
| `crates/mico-soundboard/tests` | soundboard against a real engine: import, load, play, routes, rename, remove | nothing |
| `crates/mico-fx-host/tests`, `crates/mico-fx/tests` | plugin formats, effects chain, bridge, crash/hang recovery | nothing (builds test plugins) |
| `crates/mico-daemon/tests/pipewire.rs` | the real daemon against a **private** PipeWire with a fake mic | PipeWire tools (`pipewire`, `wireplumber`, `pw-cat`); skipped otherwise |
| `crates/mico-gui/tests/ui.rs` | the window against a mock daemon (fast, every widget) | nothing |
| `crates/mico-gui/tests/e2e.rs` | **end to end**: the real window, driven through AccessKit (clicks, typing, a file drop), against the real `micod` on a private PipeWire: import and play a clip (checked in the audio on Mico Mic), add effects through the picker (checked in the daemon) | PipeWire tools; the LSP part needs `fetch-test-plugins.sh` |
| `crates/mico-daemon/tests/browser.rs` | Chrome captures Mico Mic as Meet would | `npm install` in `e2e/browser` |
| `*/tests/rnnoise.rs`, `rnnoise_*` and `lsp_*` in `pipewire.rs` | real third-party plugins (RNNoise; LSP's 198-plugin CLAP bundle) | `sh scripts/fetch-test-plugins.sh` |
| `crates/mico-cli/tests/documented_commands.rs` | every `mico …` line in the docs still parses | nothing |

`--features mico-daemon/rt-check` aborts on any allocation in an audio callback.
`MICO_BIN_DIR` runs the end-to-end tests against other binaries (for example an installed
package) instead of building them.

### End to end first

A feature is done when it works end to end: the real binaries (debug build), the real
window, real plugins, on a private PipeWire. Unit tests and the mock-daemon UI tests are
not enough; two bugs found by the plugin survey (a scanner deadlock on big plugin bundles, and
a plugin list too long for the protocol) passed every one of them. When something cannot be
tested end to end yet, add what the tests are missing (to `mico-testkit`) rather than skipping
it.

In the window tests (`crates/mico-gui/tests/e2e.rs`):

- find widgets the way a screen reader does (role and label), and type into fields rather
  than setting the app's state;
- call `settle` before a click: a click is three frames, and the window takes in what the
  daemon sent before each frame, so a layout change in between moves the target;
- check the result where it matters (the daemon's state, the audio on Mico Mic), not only
  on screen.
`MICO_KEEP_STACK=1` keeps a private stack's folder (logs, recordings) for inspection.

## Testing on your real audio session

The automated tests never touch it. To try a build for real:

```sh
cargo build --release
target/release/mico daemon start
target/release/mico doctor
target/release/mico debug record --secs 5     # what the call hears
target/release/mico daemon stop
```

Leave the session as you found it: remove effects or settings you added for the test, stop
only processes you started (by PID; `crates/mico-testkit/tests/repo_rules.rs` rejects
killing by name), and never restart PipeWire or WirePlumber.

## Adding a tested third-party plugin

1. Add the pinned download (URL and sha256) to `scripts/fetch-test-plugins.sh`.
2. Inspect it before loading: `ldd`, `nm -D`, and the `.ttl` files for LV2 (required features,
   port types, `patch:writable` parameters).
3. Copy `crates/mico-fx-host/tests/rnnoise.rs`: measure delay, effect, speech kept and CPU
   with `offline::process`; skip when not fetched.
4. Add a live test next to `rnnoise_lv2_denoises_the_live_mic` in `pipewire.rs`.
5. Add a row to *Tested plugins* in `docs/plugins.md`.

If it does not load as-is, the scan says why (`mico-fx-host --scan`, or
`mico plugins --all`). Add the missing host feature in `crates/mico-fx-host/src/` rather than
patching the plugin.

## Debugging

- `mico doctor`, `mico logs -f`, `mico debug level debug`; `MICO_LOG=debug` from the start.
- `mico-fx-host --process …` runs a plugin without the daemon.
- `cargo run -p mico-gui --example preview [live|muted|off|picker]` shows the window with
  made-up data (no daemon); screenshots under Xvfb: `xvfb-run` + `import -window root`.
