# Effects and plugins

Mico can run audio effects on your microphone before it reaches the call: a noise gate, noise
suppression, an equaliser, a compressor… Effects are ordinary Linux audio plugins in the three
standard formats:

| Format | Where Mico looks |
|---|---|
| **CLAP** | `$CLAP_PATH`, `~/.clap`, `/usr/lib/clap`, `/usr/local/lib/clap` |
| **LV2** | `$LV2_PATH`, `~/.lv2`, `/usr/lib/lv2`, `/usr/local/lib/lv2`, `/usr/lib/x86_64-linux-gnu/lv2` |
| **LADSPA** | `$LADSPA_PATH`, `~/.ladspa`, `/usr/lib/ladspa`, `/usr/local/lib/ladspa` |
| **VST3** | `$VST3_PATH`, `~/.vst3`, `/usr/lib/vst3`, `/usr/local/lib/vst3` |

On macOS each format has its own folder under `~/Library/Audio/Plug-Ins` and
`/Library/Audio/Plug-Ins` (`CLAP`, `LV2`, `LADSPA`, `VST3`); CLAP and VST3 plugins are bundles
whose binary sits in `Contents/MacOS`. Mico.app ships its own lilv (Homebrew's is the fallback)
and RNNoise's LADSPA build.

Plus any directory in `MICO_PLUGIN_PATH` (it may hold `.lv2` bundles next to other files). LV2 needs `liblilv` (installed on most desktops
because PipeWire uses it); without it, LV2 plugins are listed as unavailable and the other
formats keep working.

Mico ships **Input Sensitivity** (a Discord-style voice gate) and **Mico Delay**. Add either
from **Add** on the Patch. Mico Delay buffers
the audio and plays it once after the set time (250 ms by default). The slider covers
10–5000 ms; click **Time** to type any delay up to ten minutes, including decimals. Changing
the time clears the previous buffer and starts buffering at the new setting. When its input
falls silent, a delay still plays out what it holds: effects keep running for their *tail*
(CLAP `clap.tail`) before Mico lets an idle lane rest.

Presets from Mico Picks (such as Input Sensitivity's *Automatic threshold*) are settings,
not separate modules: the add menu lists each plugin once, and the module has the controls
(**Automatic** is a switch on Input Sensitivity). `mico fx add … --preset` still applies one.

## Using effects

In the window, **Add** (or right-click or type on the Patch) lists every installed plugin.
A plugin arrives as an unconnected module where you clicked; you can add as many instances
of the same plugin as you like, each with its own settings. To process your voice, drop it on
the **Microphone → Mico Mic** cable, or use **•••** → **Put on a cable**. Chain several by
dropping each on the cable after the previous one. Each module shows the plugin's controls;
its title light bypasses it, and its **•••** menu opens the controls in their own window or
the plugin's own editor, duplicates or deletes it. An unconnected plugin does nothing.
Turn on **Test mic** in the Microphone module to see your level and tune the effects before
a call (the mic stays open while it is on; nobody hears you unless an app is using Mico Mic).
A **Microphone → Headphones** cable lets you hear yourself; put effects before it to hear
your processed voice.

**Mico Picks**, the plugins in [Mico's registry](../plugins/README.md), come first in the list.
A missing pick says *not installed · how to install*; picks with a reviewed build install
with one click. **Plugin library** in the toolbar (or Settings) opens a window with every
plugin in the registry: search it, filter by kind, and install, update or remove plugins. It
reads the registry from GitHub through the `mico` command, so it shows the same list and
status as `mico plugin catalog`, and it falls back to the copy built into Mico when GitHub
cannot be reached. Presets, where available, are listed as *Plugin · Preset* and add the effect
with those settings.

To browse and install from a terminal (no daemon needed):

```sh
mico plugin catalog                 # every plugin in the registry and its status
mico plugin search noise
mico plugin info rnnoise-lv2
mico plugin install rnnoise-lv2     # the window's Install button does the same
mico plugin update                  # newer reviewed builds of what you installed
mico plugin remove rnnoise-lv2
```

The registry is a folder per plugin in Mico's repository. Its `index.json` and the builds
live on Mico's `plugins` GitHub release; there are no accounts or servers. `mico` fetches the
index at most once an hour (`--refresh` forces it, `--offline` uses the copy built into
Mico) and caches it in Mico's cache directory, where a running Mico reads it too. A download
comes from Mico's release, or from the publisher's identical original if that fails, and its
SHA-256 must match the index. Only the reviewed files are extracted, and the plugin replaces
the old one in one step. Everything runs inside `mico`, with no other tools needed. A
running Mico picks up the new plugin by itself. Plugins that cannot be redistributed, such
as LSP Compressor Mono, show their package command instead.

Linux CLAP, LV2, and LADSPA plugins you use with Carla can appear here too. Mico scans
the same plugin files in the standard directories. If Carla uses a custom plugin
directory, set `MICO_PLUGIN_PATH` when starting Mico to include it.

### Mico's managed plugin directory

```sh
mico plugin dir
mico plugin list
mico plugin install ~/Downloads/my-effect.clap
mico plugin remove my-effect.clap
```

The managed directory defaults to `$XDG_DATA_HOME/mico/plugins`, usually
`~/.local/share/mico/plugins`. Set an absolute `MICO_HOME` for a portable profile with
`plugins/`, `clips/`, `cache/`, `state/`, `run/`, and its own configuration and clip
library. Set it in the environment for both the daemon and clients. The manager accepts
trusted local CLAP files, LADSPA libraries, and complete LV2 bundles. When the managed
directory changes, the running daemon refreshes the picker automatically and reloads
affected effects. System package installs and custom Carla paths still need `mico plugins --rescan`.

From a terminal:

```sh
mico plugins                        # what is installed (--all also lists unusable ones)
mico plugins --rescan               # after installing new plugins
mico plugins --catalog              # Mico Picks, including effects you can install
mico fx add "Input Sensitivity"     # by name or reference (clap:…, lv2:…, ladspa:…)
mico fx add "Input Sensitivity" --preset automatic
mico fx                             # the chain, with every control and its key
mico fx set input-sensitivity threshold -45
mico fx set input-sensitivity automatic on
mico fx off input-sensitivity       # bypass; `on` to resume
mico fx move "Gate Mono" 1          # reorder (1 = first)
mico fx remove input-sensitivity
mico fx test                        # hold the mic open and print levels until Ctrl+C
```

Effects are saved with the rest of the patch in `~/.config/mico/routing.toml`.

## Using Vital as a voice vocoder

Install the native Linux Vital VST3 bundle in `~/.vst3/Vital.vst3`. Mico also scans
`/usr/local/lib/vst3`, `/usr/lib/vst3`, `/usr/lib64/vst3`, and paths in `VST3_PATH`
or `MICO_PLUGIN_PATH`. Mico supports native VST3 instruments and effects with one
mono or stereo output and one optional mono or stereo main input. Effects that expose an auxiliary input
get a **Sidechain** port on the Patch. The native editor uses X11 or XWayland.
Tempo-synced effects and LFOs follow the tempo and time signature set in **Settings** (120 BPM, 4/4 by default).

1. On the Patch, type **Vital** and press Enter (or pick it from **Add**). If you installed
   the bundle while Mico was open, run `mico plugins --rescan` first.
2. In the Vital module, choose **Set up voice vocoder**. A **Vocoder** module appears: the
   mic feeds **Voice**, Vital feeds **Carrier**, and the vocoded output goes to
   **Headphones**.
3. Choose a **Carrier note** in the Vital module and click **Play**. A microphone path to an
   enabled output opens the mic even before a call. **Open editor** in the module's **•••**
   menu opens the same Vital instance. Click **Release** to stop the held note.
4. Adjust **Bands**, **Low** and **High** in the Vocoder module; changes are live. The
   defaults are 18 bands, 140 Hz and 7.2 kHz. A harmonically rich carrier with an open
   filter gives the upper bands more to work with.
5. To send the vocoded voice to the call, connect **Vocoder → Mico Mic** and remove the
   **Microphone → Mico Mic** cable if you want to replace your dry voice.

You can also add and patch a **Vocoder** by hand. Its voice and carrier inputs must both
receive audio. Mico keeps each module's whole VST3 state (see *Saved state* below) and
restores it the next time that module loads. Save presets inside the plugin if you want to
reuse them in other modules or hosts.

## Adding an external plugin

1. **Get a Linux x86_64 build** in CLAP, LV2 or LADSPA for an effect. Your
   distribution's package is easiest; otherwise the author's release archive.
2. **Put it in your user folder** (or install the package):
   - CLAP: the `.clap` file in `~/.clap/`
   - LV2: the whole `<name>.lv2/` folder in `~/.lv2/`
   - LADSPA: the `.so` file in `~/.ladspa/`
3. **Rescan**: `mico plugins --rescan`. If the plugin
   is missing, `mico plugins --all` lists it with the reason Mico cannot use it.
4. **Try it before a call** (optional): run it over a recording without the daemon. This
   prints its delay and CPU cost:
   ```sh
   mico-fx-host --process "<reference from mico plugins>" "<file, empty for LV2>" in.wav out.wav
   ```
   (`mico-fx-host` sits next to `micod`; input must be a 48 kHz WAV.)
5. **Add and tune it**: `mico fx add "<name>"`, then `mico fx` to see its controls, or use the
   window with **Test mic** on.

If it misbehaves, `mico fx` and `mico doctor` show its status. A plugin that crashes three times
within a minute is turned off, with the reason; `mico logs` has the details. Your voice keeps
reaching the call unprocessed meanwhile.

## Plugins worth installing

| What | Plugin | How to get it |
|---|---|---|
| Voice gate | Input Sensitivity | ships with Mico |
| Noise suppression (RNNoise) | *noise-suppression-for-voice* (LV2/LADSPA) | `mico plugin install rnnoise-lv2` |
| Noise suppression (deep learning, Krisp-like) | *DeepFilterNet* LADSPA | `mico plugin install deepfilternet-ladspa` |
| Gates, compressors, EQs | LSP | `lsp-plugins-clap` or `lsp-plugins-lv2` (Debian/Ubuntu), `lsp-plugins` (Fedora, Arch) |
| EQ, compressor, de-esser | x42 | `x42-plugins` |
| Many classic effects | SWH (LADSPA) | `swh-plugins` |

Then run `mico plugins --rescan`.

## Tested plugins

Loaded **as published, unmodified**, measured by `cargo test` (offline: public-domain speech
plus white noise at 10 dB SNR; live: a fake microphone on a private PipeWire):

| Plugin | Format | Loads as-is | Added delay | Noise in pauses | Speech | CPU (one core) |
|---|---|---|---|---|---|---|
| RNNoise *noise-suppression-for-voice* 1.22 (mono) | LV2 | ✅ | 30 ms | −40 dB (live: silent) | −0.3 dB | 0.6 % |
| same | LADSPA | ✅ | 30 ms¹ | −40 dB | −0.3 dB | 0.6 % |

| Plugin | Format | Loads as-is | Added delay | Effect | CPU (one core) |
|---|---|---|---|---|---|
| LSP Compressor Mono (LSP Plugins 1.2.37, Debian `lsp-plugins-clap`) | CLAP | ✅² | 0 | live: a −9 dB tone to −40 dB (threshold −40 dB, ratio max) | 0.04 % |

² The whole bundle (198 plugins in one file) is listed. Many of its CLAP controls are plain
0–1 values without units (for example *Ratio*, *Attack time*), and about a dozen only
affect LSP's own window (*Show … overlay*); Mico shows them all as they are for now.

¹ With *Retroactive VAD Grace* at 0. Its LADSPA default (100 ms) adds 100 ms of look-ahead
delay; the LADSPA build also reports 130 ms of latency whatever that setting is (a quirk of the
plugin; Mico does not need the reported value). The LV2 build reports its real latency.

Plus Mico's plugin bridge: two audio blocks (about 11 ms at 256 frames).

Install and add RNNoise for your user:

```sh
mico plugin install rnnoise-lv2
mico fx add "RNNoise suppression for voice (Mono, LV2)"
```

Its controls: *VAD Threshold* (0–1, how sure it must be that you are talking; higher cuts more),
*VAD Grace Period* (in 10 ms units: how long it stays open after you stop), *Retroactive VAD
Grace Period* (look-ahead, adds delay) and *Mix* (1 = fully denoised).

To check any plugin without the daemon:

```sh
mico-fx-host --process "<reference>" "<file or empty for LV2>" in.wav out.wav --set key=value
```

prints its latency and CPU cost and writes the processed audio (48 kHz WAV in and out).

## What Mico supports (and what not)

- Instruments: VST3, CLAP and LV2 plugins with a note (or MIDI) input and no audio input are
  **Sources** on
  the Patch; their module plays notes (several at once). Cable an instrument into Mico Mic,
  Headphones, an effect or the Vocoder's carrier.
- Audio effects with 1–8 input and output channels, in stereo: a stereo plugin gets left and
  right on its own channels (more inputs alternate left, right) and its first two outputs are
  kept; a mono plugin gets the average of both sides and its output goes to both. Your mono
  mic reaches both sides equally.
- Controls: numbers, integers, on/off and choices, drawn by Mico in the module. VST3 and CLAP
  plugins with their own window open it from the module's **•••** menu (**Open editor**), on
  X11 or XWayland; LV2 plugin windows are not shown yet. Read-only plugin meters are reported (`mico fx --json`).
- LV2: provides `urid:map`, `urid:unmap`, `options` and `buf-size:boundedBlockLength`; atom and
  CV ports get empty buffers; notes go to the atom input that supports MIDI events, and the
  tempo (Settings) to the one that supports `time:Position`. **LV2 Parameters** (`patch:writable`, used by JUCE and DPF plugins
  such as RNNoise) are shown as controls and set with `patch:Set` messages; host-driven ports
  (`lv2:enabled`, `lv2:freeWheeling`, `notOnGUI`) are hidden. Plugins that use **LV2 Worker** (convolvers, sample loaders) get a worker thread of their
  own. Plugins that *require* other features show up as "cannot use: needs LV2 feature …".
- **Saved state**: VST3 plugins, CLAP plugins with the `state` extension and LV2 plugins
  with the State interface (most modern ones: Surge XT, LSP, JUCE and DPF builds…) keep
  their whole state (presets, loaded
  files, internal settings) per module in `~/.local/state/mico/plugins/`. Mico saves it after
  you change a control, when the plugin says it changed, every few seconds if it changed on
  its own, and when the module goes away; it is restored when the module loads again, even
  after a plugin crash. Other plugins (and all LADSPA ones) keep only their control values.
  Files a plugin refers to in its state (samples, impulse responses) are not copied yet:
  keep them where they are.
- Gates and compressors from other vendors whose "Threshold" control is in dB get the same
  level bar as Input Sensitivity.

## How it works

Plugins never run inside the daemon. `micod` starts a separate process, **`mico-fx-host`**,
that loads plugins and runs the graph’s plugin lanes on its own real-time thread when available:

```
micod (audio callback)                          mico-fx-host
  bus ─► BridgeLane ─────── shared memory ──►  [plugin] → [plugin] → … ─┐
           ▲  (never waits)                                             │
           └──────────────── shared memory ◄────────────────────────────┘
```

- The daemon's audio callback never waits for the host: it pushes each block and plays the
  processed audio two blocks later (about 11 ms at 256 frames). If the host is
  late, it plays that block unprocessed (de-clicked) and gives the host more room.
- If a plugin crashes or hangs, only the host process dies. Your mic keeps flowing to the call
  unprocessed, the host is restarted with the same effects, and an effect that crashes three
  times within a minute is turned off and reported.
- Plugin discovery runs each CLAP and LADSPA library in its own short-lived process (a broken
  plugin cannot spoil the scan) and is cached in `~/.cache/mico/plugins.json`.
- Native plugins run with your user account's permissions during scanning and playback.
  Install plugins from publishers or package repositories you trust.

## Writing a plugin

Any CLAP, LV2 or LADSPA effect works; use whatever language and framework you like. In Rust,
`crates/mico-clap` is a small framework (Input Sensitivity in `plugins/input-sensitivity` is a
complete example in ~200 lines of plugin code). A plugin with state beyond its controls sets
`HAS_STATE` and keeps it in the `StateCell` it is given; Mico saves and restores it. Name a gate's threshold control "Threshold"
(in dB) to get the level bar.

## Bridge protocol

The daemon ↔ host protocol is format-independent, so a future plugin type (for example a
standalone executable running a Python ML model) only has to speak it. `crates/mico-bridge`
is the reference:

- the daemon starts the process with `MICO_BRIDGE` set to its protocol version and three inherited file descriptors:
  **3** a stream socket with newline-delimited JSON messages (`hello`, `add`, `remove`, `lane`,
  `enable`, `set`, `shutdown` → `ready`, `loading`, `added`, `failed`, `removed`, `latency`),
  **4** a shared-memory region and **5** an eventfd the daemon writes once per block;
- shared memory contains up to 16 lanes. Each lane has a single-producer/single-consumer
  ring in each direction. Each input frame carries a stereo main input and a stereo
  sidechain, and each output frame is stereo. Both use 32-bit floats and 64-bit positions.
  The header also carries a heartbeat counter and per-plugin telemetry.
- output sample *p* must be the processed input sample *p* (on start the host calls the
  equivalent of `Region::host_start`), which is what keeps the delay exact.
