# Plugin ecosystem: Mico Picks and Mico's own plugins

Status: planning (December 2026). Like the other reports, this is research, not a spec.

Mico hosts the same LV2, LADSPA and CLAP plugins that Carla does (not VST2/VST3), so any
community plugin that works in Carla is a candidate. The plan has two tiers:

1. **Mico Picks**: a few community plugins that Mico has tested, wrapped so they are ready to
   use for a voice on a call: install help, a short list of controls, voice presets, and
   measured delay and CPU.
2. **Mico plugins**: Mico's own CLAP plugins (built with `mico-clap`) for what no community
   plugin does simply enough. Input Sensitivity is the first.

## Survey (what was measured)

The Debian sid packages were downloaded (not installed) into `target/plugin-survey/`, scanned
with `mico-fx-host --scan` and run over the 20 s test speech recording with `mico-fx-host --process`:

| Plugin | Format | Loads as-is | Delay | CPU (one core) | Licence |
|---|---|---|---|---|---|
| LSP Compressor Mono (lsp-plugins 1.2.37) | CLAP | ✅ after the scan fix below | 0 | 0.04 % | LGPL-3+ |
| x42-eq Parametric Equalizer Mono (x42-plugins 20260908) | LV2 | ✅ | 0 | 0.16 % | GPL-2+ |
| Rubber Band Live Mono Pitch Shifter (rubberband 4.0.0) | LV2 | ✅ | 2892 samples (60 ms) | 2.7 % | GPL-2+ |
| x42-comp Dynamic Compressor Mono | LV2 | ✅ | 0 | 0.07 % | GPL-2+ |
| x42-Autotune (fat1) | LV2 | ✅ | 1056 samples (22 ms) | 0.27 % | GPL-2+ |

All the licences are compatible with Mico's GPL-3.0-or-later.

**Found a bug in Mico while doing this.** `scan_in_child` (`crates/mico-fx-host/src/scan.rs`)
waits for the child process to exit and only then reads its output. LSP's single `.clap` file
holds 198 plugins and prints 10 MB of plugin info, which fills the pipe. The child then blocks,
and after 10 s the scan reports "plugin hung while being scanned". So the whole LSP CLAP suite
is invisible to Mico today. The fix is to read stdout while waiting (a reader thread). The
scanner itself takes 0.6 s.

**Fixed since, with end-to-end tests** (`lsp_*` in `crates/mico-daemon/tests/pipewire.rs`,
`crates/mico-gui/tests/e2e.rs`):

- the scanner now reads the output while the scan runs;
- a second bug appeared only end to end: the plugin list carried every plugin's controls, about
  10 MB with LSP, over the 1 MiB protocol line limit, so `mico plugins` and the picker failed.
  The list no longer carries controls (added effects still do), and the limit for replies is
  now 64 MiB (requests stay at 1 MiB).

Also seen end to end, still open:

- **LSP's CLAP controls are raw**: many are 0–1 values without units (*Ratio* defaults to
  0.301, *Attack time*, filter frequencies), and about a dozen only affect LSP's own window
  (*Show … overlay*). The basic-controls list must hide those and show the real values, for
  example through CLAP's `value_to_text`.
- **The picker buries Mico's own plugin**: with LSP installed, Input Sensitivity comes after
  198 LSP plugins, so you have to search for it. Picks and Mico plugins go first.

## The three new Mico Picks

These cover the classic voice chain (gate → noise → **EQ → compressor**) plus the fun part
(**voice changer**), and they exercise all three of Mico's plugin loaders:

1. **LSP Compressor Mono (CLAP)**. Evens out your volume, so you are not too quiet when you
   lean back or too loud when you laugh. It is LSP's best-maintained, distro-packaged CLAP
   compressor and the first third-party CLAP plugin Mico would test. It has 40 controls, so it
   needs the short control list. LSP also brings a limiter, an expander and a multiband
   compressor for later.
2. **x42-eq (fil4) Mono (LV2)**. A high-pass to cut rumble and desk bumps, plus "presence" and
   "warmth" shelves. It has no delay and is the reference EQ on Linux. It has 32 controls, so
   it also needs the short list and presets.
3. **Rubber Band Live Mono Pitch Shifter (LV2)**. A voice changer (deep voice, chipmunk) with
   formant preservation. It adds 60 ms of delay, so it suits the call but not monitoring
   ("send wet, monitor dry", as in the first report).

Runners-up: x42-comp (a simpler compressor with 5 controls), x42-Autotune, x42-dpl (limiter),
and DeepFilterNet (stronger noise removal; LADSPA from upstream releases, not packaged).

## Tier 1: what "ready to use" means

A **picks catalogue** in the repository (for example `plugins/picks.toml`), one entry per
plugin:

- `reference` (for example `clap:in.lsp-plug.compressor_mono`), a friendly name and a
  category (dynamics, EQ, noise, voice changer);
- **where to get it**: the distro package names (Debian/Ubuntu, Fedora, Arch) and, where
  upstream publishes Linux builds, a pinned URL and sha256 (like RNNoise in
  `scripts/fetch-test-plugins.sh`);
- **basic controls**: the 3–5 controls shown by default, renamed in plain words, with a voice
  range ("Amount", "Speed"). Everything else goes under *Advanced*. This generalises
  `crates/mico-fx/src/hints.rs`, which today only marks gate thresholds;
- **presets** for a voice: for example "Gentle leveling" and "Podcast" (compressor), "Cut
  rumble", "Clearer voice" and "Warmer" (EQ), "Deep voice" and "Chipmunk" (pitch). A preset is
  a set of `key = value` controls, applied with the existing `set` path;
- **measured numbers** (delay, CPU) and the tested version, shown in the picker.

What users see:

- `mico plugins` and the *Add effect* picker list Mico Picks first, with "Installed" or "How
  to install" (the package command for their distro). The full list of everything installed
  stays available.
- `mico fx add "Compressor"` adds a pick by its friendly name; `mico fx preset <effect>
  <preset>` applies a preset; the window has a preset menu on each effect.

Tests: each pick gets the "Adding a tested third-party plugin" treatment from
`docs/development.md`: a pinned download in `fetch-test-plugins.sh`, an offline test that
measures delay, effect and CPU, a live test on a private PipeWire, and a row in
`docs/plugins.md`. Debian `.deb` files can be pinned through snapshot.debian.org with their
sha256.

## Tier 2: Mico's own plugins

Rules: CLAP via `mico-clap`, mono, no delay unless unavoidable, 1–3 controls, plain words,
and DSP that is unit-tested without a host (as `Gate` is in Input Sensitivity). Candidates,
in order:

1. **Voice Leveler**: one knob ("Target loudness"), a slow automatic gain to about −18 LUFS
   short-term, with a gate-aware hold so it does not pump up background noise in pauses. It is
   the one-knob version of a compressor, and what most call apps call "automatic gain".
2. **Voice FX**: preset sounds for soundboard users: Radio, Telephone, Megaphone, Robot,
   Underwater. These are filters, saturation and ring modulation, with no delay and no pitch
   change (Rubber Band covers pitch). It has one "Style" choice and an "Amount" control.
3. **De-esser**: one "Sharpness" control that tames harsh "s" sounds, which a compressor and a
   bright EQ make worse.

Not a plugin: **ducking clips while you speak** needs both the mic and the clips. It belongs
in the engine (the `MicBus` chain, whose `ProcessContext` already carries the dry mic as a
sidechain), not in the mono `MicPre` effects host.

## Platform work this needs (in order)

1. **Fix the scan pipe deadlock** (above), with a test plugin that prints a large scan.
2. **Picks catalogue and basic controls**: the data file, a `mico-fx` loader that merges it
   into `PluginInfo` (like `hints::apply`), and a `basic` flag on `ParamInfo` in `mico-ipc`.
3. **Presets**: protocol request plus CLI and window menu; presets live in the catalogue
   (built in) and later in `~/.config/mico/presets/` (user presets).
4. **Picker**: picks first and installation hints. Large suites (LSP has 198 plugins: stereo,
   mid/side, left/right and sidechain variants) are collapsed to their mono version by
   default.
5. **The three picks**: tests, presets and docs, one commit each.
6. **Mico plugins**: Voice Leveler, Voice FX, De-esser, one at a time.
7. **Packaging** (already planned): ship `libmico_*.clap` in a system CLAP folder, and
   recommend the picks' distro packages in the .deb/.rpm metadata.

## Open questions

- **Installing picks**: only show the distro command (no downloads by Mico), or also let Mico
  download pinned upstream builds into `~/.local/share/mico/plugins/` after asking?
- **Sidechain variants** (LSP "Sidechain … Mono"): Mico copies the mic into every input, so
  the sidechain gets the mic too. Hide them, or later feed them the clips bus?
- **Monitoring with delay-heavy effects**: *Hear myself* plays the processed voice, so with
  the pitch shifter you hear yourself 60 ms late. Offer "hear myself dry" when an effect adds
  more than about 20 ms?
