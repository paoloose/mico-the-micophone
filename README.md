# Mico the Micophone

A virtual microphone for Linux that mixes **your real mic** with **soundboard clips**.
Pick **"Mico Mic"** as your microphone in Google Meet, Discord, Zoom, OBS or any other app.
The people on the call hear your voice plus any clip you trigger, and you can hear the clips in
your own headphones too.

```
 your mic ──┐
            ├──► Mico Mic ──► Meet / Discord / Zoom / OBS
 clips ─────┤
            └──► your headphones (clips only, optional)
```

## Quick start

Download the [latest Linux release](https://github.com/paoloose/mico-the-micophone/releases/latest) for x86-64. You need a desktop running PipeWire.
Or install it with one line, which picks the right package and checks its checksum:

```sh
curl -fsSL https://raw.githubusercontent.com/paoloose/mico-the-micophone/main/scripts/install/install.sh | sh
```

| Format | Install and launch |
|---|---|
| [Debian / Ubuntu](https://github.com/paoloose/mico-the-micophone/releases/latest/download/mico-linux-amd64.deb) | `sudo apt install ./mico-linux-amd64.deb`, then open **Mico** from your applications |
| [Fedora / RPM](https://github.com/paoloose/mico-the-micophone/releases/latest/download/mico-linux-x86_64.rpm) | `sudo dnf install ./mico-linux-x86_64.rpm`, then open **Mico** from your applications |
| [Portable tarball](https://github.com/paoloose/mico-the-micophone/releases/latest/download/mico-linux-x86_64.tar.gz) | `tar -xzf mico-linux-x86_64.tar.gz`, then `./mico/mico-gui` |

Published binaries are built on Debian 12 (glibc 2.36). The portable directory also contains
the CLI, helpers, bundled effects and file checksums. Keep its contents together. The native
packages put both `mico` and `mico-gui` on your PATH. To build from source, see [Building](#building).

**Windows (preview, Windows 11)**: for testing, download the `mico-windows-x86_64` or
`mico-windows-arm64` artifact for your PC from a passing
[Windows CI run](https://github.com/paoloose/mico-the-micophone/actions/workflows/windows.yml),
then run the setup executable in it.
It installs Mico and, if needed, the free
[usbip-win2](https://github.com/vadimgrn/usbip-win2) driver package, which Microsoft signed:
Mico Mic appears as a USB microphone, with no driver of Mico's own and nothing to turn off in
Windows' security settings. Installing needs an administrator once, and USB devices pause for
a moment while the driver installs. Windows may warn about or block the unsigned preview
installer, depending on the PC's security settings.

Then open Google Meet or Discord, go to the audio settings and choose **Mico Mic** as the
microphone.

## Using it

### The window (`mico-gui`)

Opening the window turns Mico on: **Mico Mic** appears in your apps' microphone lists. The
status at the bottom left shows *Ready* or *On air*. Click it for **Session details**, which
shows the devices, connection, latency, active consumer count, warnings and diagnostics.

The window has three tabs: **Patch**, one tab per open **Soundboard**, and **Settings**.

**Patch** is where sound goes. Every box is a *module*, and cables carry audio from an
output port (right) to an input port (left). A fresh profile has three cables:

```
Microphone ──▶ Mico Mic
Soundboard ──▶ Mico Mic
Soundboard ──▶ Headphones
```

Everything else is a cable or a module setting, not a separate option:

- *Hear yourself*: connect **Microphone → Headphones**.
- *Clips only you hear*: add a second **Soundboard** and connect it only to **Headphones**.
  Pick a clip's board in the pad editor.
- *Quieter clips in the call*: select the **Soundboard → Mico Mic** cable and drag its gain.
- *Share an app*: add its **Application** module and connect it to **Mico Mic**.

An output can feed any number of inputs, and every input sums any number of cables, each with
its own gain. The **Adder**, a small round **+**, groups cables into one: connect several
cables into it and take one out. Each module has its controls inside (device, level,
meter, plugin parameters), a light in its title bar that turns it on or off (off silences a
source, Mixer or output and lets sound pass unchanged through an effect, Vocoder, Gain or
Pan), a caret to collapse it, and a **•••** menu to rename, duplicate, put it on a cable,
disconnect, delete, or open its own view or editor.

**Add** a module from the **Add** button, by right-clicking empty space, or by just typing. The
list covers inputs, soundboards, every installed plugin (as many instances as you like),
utilities (**Adder**, **Mixer** with a level per cable, **Gain**, **Pan**, **Meter**, **Note**, **Vocoder**, **LFO**,
**Envelope Follower**) and outputs. New
modules arrive unconnected where you clicked. Drop a cable on empty space to add a module
already connected to it, or drop a module onto a cable to insert it there.

A **Meter** shows what is cabled into it four ways: **Levels** (a bar, its recent history and
the numbers), **Scope** (the waveform, held still on a steady tone), **Spectrum** (the level
from 20 Hz to 20 kHz with peak marks) and **Stereo** (a vectorscope, where mono is a vertical
line, with the left/right correlation and levels). Switching views never touches the sound.

**Instruments** (VST3, CLAP and LV2 plugins that play notes) are Sources. Add a **Keyboard** and
connect its square notes output to an instrument's notes input (notes cables are dashed); then
click its keys, or select it and play on your computer keyboard (A W S E D F T G Y H U J K O
L; Z / X change the octave). Several notes play at once.

An **LFO** or **Envelope Follower** moves one plugin control: pick the plugin and the control
in the module (the module you hover in the list is ringed on the canvas), then the range it
moves over (**From**, **To**). The LFO sweeps it at its **Rate**, shape, **Phase** and
**Skew**; the Follower follows the level of the sound cabled into it, with its **Attack** and
**Release**. The curve shows one cycle and where it is now: drag the To or From line, drag
the white point sideways to skew the wave, Shift+drag to shift its phase. A dotted line shows
the module it moves, and the control itself is locked there ("moved by LFO") and shows the
moving value; turned off, the control goes back to its own value.

To connect, drag from a port to another or click one and then the other. Right-click a port
to disconnect it. Click a cable to select it and set its gain. Every change applies live:
**Ctrl+Z** undoes and **Ctrl+Y** (or **Ctrl+Shift+Z**) redoes.

| On the patch | |
|---|---|
| Pan | middle-drag, or hold **Space** and drag |
| Zoom | **Ctrl**+scroll |
| Show everything | **Home** |
| Go somewhere | click or drag on the minimap (bottom right, while modules are out of view) |
| Select several | drag a box on empty space; **Shift** adds to the selection |
| Move selected | drag, or arrows (**Shift** for bigger steps) |
| Resize | drag the grip in the corner of a plugin, Meter, Note or Vocoder module; double-click it for the usual width |
| Duplicate / delete | **Ctrl+D**, or **Alt**+drag to carry a copy / **Delete** |
| Value bars | drag (**Shift** for fine steps), double-click or **Enter** to type a value, **Ctrl**+click to reset, arrows when focused |

Module positions, widths, collapsed modules and the view are saved in `desktop.toml` next to
`config.toml`.

**Soundboard** tabs open from a Soundboard module (**Open pads**). Click a pad to play it;
while it plays, its pad fills up as it goes. Open its actions with right-click or Shift+F10 to
edit its emoji, color, level or board. Banks are the tiles above the pads: organize clips in
named banks and drag pads within or between banks. Add WAV, MP3, OGG, or FLAC files to the
active bank with **Add clips…** or by dropping them onto the window. Repeated presses start
independent instances by default; set **Pressing again** in the pad editor to restart or
toggle instead.

The **star** in a pad's corner (shown on hover, and always once set) makes it a favorite. The
Soundboard module on the Patch lists everything playing out of that board, one compact row
each (name, times, level, pause, loop, stop, and a waveform to click or drag to seek), and its
favorites as emoji tiles: click one to play it, drag it to reorder (the tiles show the order
they would end in while you drag).

The strip at the top sets the board's **Level** (the same as its module on the Patch), a
**Next play** level added to the pads you play next, and the **Fade time** used by **Fade**
and **Fade all**. **Now playing** on the left has a card per instance: click or drag on its
waveform to seek, and pause, loop, fade, stop or set its level. Drag the edge between Now
playing and the pads to resize it. Long files stream from disk, so you can play from two
positions in the same file.

A **Player** (Add → Sources) plays a playlist, one track after another, for music under a
stream or a call. Its module has previous, play/pause, stop and next, the track playing with a
waveform to seek on, **Repeat** (off, all, one), **Shuffle** and a **Crossfade** (the next
track starts that long before the end while the current one fades out). **Open playlist**
opens its tab: add tracks with **Add tracks…** or by dropping files, click one to play it,
drag one to move it, right-click to edit or remove it. Its tracks are clips like a
Soundboard's, so the same files, levels and streaming apply.

**Settings** holds what is not part of the patch: when your microphone opens (only while
needed, or always) and which channel of a stereo mic Mico uses; the tempo and time signature
tempo-synced plugins follow; the installed plugins per
format, the folders searched and **Rescan**; Mico Picks and how to install the missing ones;
the session (devices, connection, latency, apps, warnings) with diagnostics, the log level
and a copyable report; and **Reset patch layout**.

An **Application** module goes silent when its app stops playing and reconnects when it
starts again; the app keeps playing through its normal output too, unless you check **Only
to Mico**: then you no longer hear it in your speakers or headphones, and it plays only into
Mico. Unchecked, or when Mico stops (even if it crashes), the app plays normally again. Mico
prefers the saved window or stream title when the app publishes one.

On macOS (14.2 or later) Mico records apps through Core Audio process taps; the first time,
macOS asks to allow Mico to record **System Audio** (Privacy & Security). An app counts with
its helpers (a browser's tabs play from helper processes), and is listed while it plays.

On Windows Mico records apps and their helper processes with process loopback (Windows build
20348 or later). **Only to Mico** sends an app to **Speakers (Mico)** while capture is running.
Mico restores the app's Windows Volume Mixer settings when capture stops or you uncheck the
option. After a crash, Mico retries restoration when it next sees the app.

**Turning it off.** Use **Turn off** in the bottom-right corner, or close the window. Either way
Mico stops and Mico Mic disappears; apps that were using it fall back to another microphone.
If a call is using Mico Mic when you close the window, Mico asks first and lets you
*keep it running* in the background instead. From a terminal: `mico daemon stop`.

### Effects

**Add** a plugin on the Patch and put it on the **Microphone → Mico Mic** cable (drop it
on the cable, or **•••** → **Put on a cable**) to process your voice before it reaches the call. Mico ships **Input Sensitivity**, a voice gate like Discord's: drag the threshold on the
level bar so your voice is green and the background noise stays yellow (silenced). Press
**Test mic** to tune it before a call.

Any installed **CLAP, LV2 or LADSPA** effect works too: noise suppression (RNNoise,
DeepFilterNet), gates, compressors, equalisers. Reviewed plugins install in one click from
**Add** or the **Plugin library** window (toolbar), or with `mico plugin install rnnoise-lv2`; they come from Mico's
[plugin registry](plugins/README.md), a folder per plugin in this repository. Plugins run in a separate process, so a
crashing plugin never takes Mico Mic down: your voice keeps flowing unprocessed while the
effects restart. See [docs/plugins.md](docs/plugins.md) for which plugins to install and how it
works.

You can also add the native Linux **Vital VST3** instrument and use it as the carrier
for a **voice vocoder** on the Patch. See [Using Vital as a voice vocoder](docs/plugins.md#using-vital-as-a-voice-vocoder).

### The command line (`mico`)

```sh
mico import file1.mp3 file2.wav      # add clips (copied into the library)
mico list                            # list clips
mico play airhorn                    # play by name, id or unique prefix ("air")
mico stop                            # stop all clips (or: mico stop airhorn)
mico playing                         # sounds playing now, with their IDs
mico transport 3 fade 2              # fade one of them out over 2 s (also: pause, seek…)
mico mute mic                        # toggle mic mute (also: on / off; clips; monitor)
mico level clips -6                  # clip volume in the call, in dB
mico level                           # show all levels
mico devices                         # list microphones and outputs
mico mic <device-name>               # choose the real mic ("default" or "none" also work)
mico monitor <device-name>           # where you hear clips
mico set airhorn --gain -3 --board board-private --retrigger toggle
mico node                            # the patch: nodes, levels and cables
mico node set board --gain -6        # a node's level in dB (also: on / off; --pan, --name)
mico status                          # what's going on
mico settings --mic-open always      # keep the real mic open (default: on-demand)
mico settings --tempo 90 --meter 3/4 # the clock tempo-synced plugins follow
mico plugins                         # installed effect plugins
mico fx add "Input Sensitivity"      # add an effect (mico fx: list them with their controls)
mico fx set input-sensitivity threshold -45
mico doctor                          # diagnose problems
mico daemon start|stop|restart
```

Add `--json` to any command for machine-readable output.

### Keyboard shortcuts

Global shortcuts inside Mico are not implemented yet. Until then, bind keys in your desktop's
keyboard settings (GNOME, KDE, Hyprland, sway…) to commands like:

```sh
mico play airhorn
mico stop
mico mute mic
```

`mico` starts Mico if it isn't running and returns in a few milliseconds.

## Tips

- **Use wired headphones for monitoring.** Bluetooth adds about 150–250 ms of delay, so you
  hear clips later than the call does. Mico shows a warning when the monitor is Bluetooth.
- **Discord**: if clips sound choppy or get cut, set *Noise Suppression* (Krisp) to *Standard*
  or off; it treats sound effects as noise.
- **OBS**: capture *either* desktop audio *or* Mico Mic. Capturing both records clips twice.
- Mico never becomes your system default microphone on its own, and it only opens your real
  mic while some app is actually recording Mico Mic.

## Troubleshooting

```sh
mico doctor                  # a checklist: sound server, mics, headphones, plugins, effects
mico logs -f                 # the daemon's log (~/.local/state/mico/micod.log)
mico debug level debug       # log more while it runs (error, warn, info, debug, trace)
mico debug record --secs 5   # record exactly what the call hears, with levels and gaps
mico doctor --report         # everything above in one file, to attach to a bug report
```

The window has the same in **Session details** (click the status at the bottom; checklist, log level, open log,
copy report). Set `MICO_LOG=debug` before starting `micod` to log more from the start.

- **"No real-time priority" for effects**: Mico asks rtkit (like PipeWire does); if that fails,
  allow real-time priority for your user (for example by joining the `pipewire` or `audio`
  group). Without it, effects may crackle when the computer is very busy.
- **A short silence when an app starts using Mico Mic** is normal: your real mic is only opened
  while an app is listening (turn on **Test mic** to keep it open).

## What works

| | |
|---|---|
| PipeWire backend (virtual mic, mic capture, headphone monitor) | ✅ |
| Soundboard: import, play, stop, per-clip volume / board / retrigger | ✅ |
| Loudness normalisation of clips, output limiter (no clipping) | ✅ |
| Survives mic unplug/replug and PipeWire restarts | ✅ |
| CLI (`mico`) and window (`mico-gui`) | ✅ |
| Verified in Chrome via automated test (raw, Meet-style processing, WebRTC) | ✅ |
| PulseAudio-only systems (e.g. stock Ubuntu 22.04) | ⏳ planned |
| Global shortcuts inside the app | ⏳ planned |
| macOS: Core Audio backend, Mico Mic driver, `.dmg` (runs on Apple silicon; no app capture or plugin windows yet) | 🧪 preview |
| Windows: WASAPI backend, Mico Mic over usbip-win2, app capture, Only to Mico, installer, CLAP / VST3 / LV2 / LADSPA (tested on Windows CI; not yet on a PC) | 🧪 preview |
| Linux x86-64 release packages (.deb, .rpm, portable tar.gz) | ✅ |
| Effects: Input Sensitivity gate, any CLAP / LV2 / LADSPA plugin, crash-isolated | ✅ |

## Building

You need Rust (the exact version is pinned in `rust-toolchain.toml` and installed automatically
by rustup), plus the PipeWire development files. **Install these first**: without them the build
stops with `The system library libpipewire-0.3 required by crate libspa-sys was not found`.

```sh
# Debian / Ubuntu
sudo apt install libpipewire-0.3-dev libclang-dev pkg-config
# Fedora
sudo dnf install pipewire-devel clang-devel pkgconf-pkg-config
# Arch
sudo pacman -S pipewire clang pkgconf
```

```sh
cargo build --release
```

Binaries end up in `target/release/`: `mico-gui`, `mico`, `micod`, `micod-pipewire`,
`mico-fx-host` and the Input Sensitivity plugin (`libmico_input_sensitivity.so`). Keep them in
the same directory: `micod` looks for its helpers next to itself. LV2 support uses `liblilv`
at run time if it is installed (no build dependency).

**macOS (preview)**: Rust and the Xcode command line tools are enough
(`xcode-select --install`); `cargo build --release` builds `micod-coreaudio` instead of
`micod-pipewire`, and the Mico Mic driver (`libmico_mic_driver.dylib`). The driver only works
inside its bundle: `sh scripts/package-macos.sh` makes the `.dmg` with one installer for the
app and the driver. The app ships lilv, so LV2 plugins need no Homebrew.

**Windows (preview)**: Rust with the MSVC toolchain (Visual Studio Build Tools) is enough;
`cargo build --release` builds `micod-wasapi`. Mico Mic needs usbip-win2 installed. On Windows
`powershell scripts/package-windows.ps1` makes the installer (it needs Inno Setup 6). From
Linux, `sh scripts/check-windows.sh` lints the whole workspace for Windows.

**No sudo?** On Debian-based systems, `. scripts/devroot-env.sh` downloads the PipeWire headers
into `target/devroot` and sets up the environment for the current shell only (run it again in
every new terminal), so `cargo build` works without installing anything system-wide.

## Testing

```sh
sh scripts/check.sh
```

Every test runs against a *private* PipeWire with fake devices; your audio session is never
touched. See [docs/development.md](docs/development.md) for what is tested, the optional
real-plugin tests, and debugging.

## How it works

`micod` (the daemon) creates the **Mico Mic** source in PipeWire. Its audio callback runs the
mixing engine: it takes your mic, adds the clips, applies the levels and a safety limiter, and
writes the result. A second output plays the clips to your headphones. The window and the CLI
are thin clients that talk to the daemon over a Unix socket (`$XDG_RUNTIME_DIR/mico/micod.sock`).

| Crate | What it is |
|---|---|
| `mico-core` | real-time mixing engine (no I/O): voices, gains, limiter, effect slots |
| `mico-clip` | decoding, resampling to 48 kHz, loudness measurement |
| `mico-backend`, `mico-backend-pipewire` | sound-server integration |
| `mico-backend-coreaudio`, `mico-mic-driver` | macOS: Core Audio backend and the Mico Mic driver (preview) |
| `mico-backend-wasapi`, `mico-usbip-mic` | Windows: WASAPI backend, and Mico Mic as a USB audio device over USB/IP (preview) |
| `mico-soundboard` | the clip library: import, background loading, play / stop through the engine |
| `mico-daemon` | `micod`: state, settings, socket server |
| `mico-ipc` | the socket protocol (JSON lines) |
| `mico-config` | settings and clip library files |
| `mico-cli`, `mico-gui` | `mico` and `mico-gui` |
| `mico-bridge`, `mico-fx`, `mico-fx-host` | effects: shared-memory protocol, daemon side, plugin host process |
| `mico-clap`, `plugins/input-sensitivity`, `plugins/mico-delay` | a tiny CLAP framework and Mico's own plugins |
| `mico-registry`, `plugins/` | the plugin registry: one folder per plugin, the index `mico plugin install` reads |
| `site/` | the website (static Astro), built from `plugins/` too |
| `mico-testkit` | private sound servers and signal analysis for tests |

Files:

- settings: `~/.config/mico/config.toml`
- clip library: `~/.local/share/mico/library.toml`, with the clips in
  `~/.local/share/mico/clips/`
- decoded-audio and plugin-scan cache: `~/.cache/mico/` (safe to delete)

On macOS the same files live in `~/Library/Application Support/mico/` and
`~/Library/Caches/mico/`, and the socket in `$TMPDIR/mico/`. On Windows settings live in
`%APPDATA%\mico\`, the clip library and caches in `%LOCALAPPDATA%\mico\`, and the socket in
`%TEMP%\mico\`.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
