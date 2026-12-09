# To do

The working list after the patch redesign ([ADR 0002](adr/0002-patch-model.md)), in the order
we intend to do it. Strike items as they land; the code wins over this list.

## 1. Finish the new window

- [x] **Soundboard view**: a deck of Now Playing cards (waveform with seek playhead, elapsed /
      remaining, gain, loop, pause, stop, fade out), a top strip (board level, next-play
      level, fade time, fade all, stop all), banks as tiles, large pads with a progress fill.
- [x] **Settings view**: mic open policy and stereo channel, plugins per format with the
      folders searched and **Rescan**, Mico Picks, session and diagnostics with the log level
      and report, reset patch layout. (Devices stay in their modules.)
- [x] Value bars: double-click or Enter to type a value; Ctrl+click resets.
- [x] Alt+drag carries copies of the grabbed module or selection.
- [x] Cable width and brightness follow what each cable carries (after its gain).
- [x] The Meter module shows the last few seconds of level (RMS and peak).
- [x] A minimap in the corner while modules are out of view; click or drag it to look there.
- [x] Plugin, Meter, Note and Vocoder modules resize from a grip in their corner.
- [x] **Edit conflicts**: the window rebases its edits onto the daemon's newer patch (and
      retries a refused stale edit), so changes from another client are never overwritten.
      Undo still restores whole graphs, which can undo another client's change.

## 2. Plugins: keep what users set

- [x] VST3: whole state saved on changes (it already was: after control changes, while the
      editor is open, on close), restored after a crash.
- [x] CLAP: the `state` extension (save and restore whole plugin state), also in
      `mico-clap` for Mico's own plugins.
- [x] LV2: the State interface, through lilv (restored at load, saved every few seconds when
      changed and on unload).
- [ ] LV2/CLAP: copy files a plugin's state refers to (`state:mapPath`, `makePath`).

## 3. Plugins: audio and instruments

- [x] Stereo end to end (it already was: lanes are stereo, stereo plugins keep left and right
      apart; the docs said otherwise and are fixed). Outputs beyond the first two are not used.
- [x] Notes on the patch: a **Keyboard** module (on-screen piano, computer keys) with dashed
      notes cables to instruments' notes inputs; polyphonic.
- [ ] MIDI devices: a module per MIDI input (PipeWire / ALSA sequencer) feeding the same notes
      cables; pitch bend, CC. Needs a MIDI device (or `snd-virmidi`) to verify.
- [x] CLAP instruments (note ports, polyphonic notes; also in `mico-clap`).
- [x] LV2 instruments (notes as MIDI events on the atom input that supports them).
- [x] Transport: a tempo / time signature setting (Settings, `mico settings --tempo`), sent
      to VST3 and CLAP plugins, and to LV2 plugins as `time:Position` on every block.

## 4. Plugins: reach

- [x] CLAP plugin windows (`gui` extension, embedded in an X11 window; timer and fd support).
      An X error in a plugin window no longer ends the effects host.
- [ ] LV2 plugin windows (UI via suil or X11 embedding).
- [ ] One X11 host window for VST3 and CLAP editors (`vst3::editor` still has its own).
- [x] LV2 `worker` extension (convolvers, sample loaders): a worker thread per instance.
- [x] Latency alignment between parallel paths that meet in a Mixer or output (it already
      was: every summing input gets a delay line; `split_and_merge_is_time_aligned`).
- [x] Modulation: **LFO** and **Envelope Follower** modules move a plugin control at control
      rate (about 30 times a second, from the daemon); not saved as the control's value.
- [ ] MIDI learn (with MIDI devices).
- [ ] A tested "main plugins" set with end-to-end tests: Vital, Surge XT, LSP, x42,
      Dragonfly, DeepFilterNet, RNNoise; check yabridge-bridged Windows plugins.

## 5. Devices and system

- [ ] Several Microphone and Output modules: one capture / playback stream per module.
- [ ] Global hotkeys inside the app.
- [ ] PulseAudio-only systems.

## 6. macOS

Written on Linux (every step passes `scripts/check-macos.sh`) and run on an M4 MacBook Pro
with macOS 26: Mico Mic loads, apps recording it hear the mic and the clips, and they are
counted. See `docs/development.md` for checking it on a Mac.

- [x] The workspace builds for macOS: portable wake-up (pipe), shared memory (`shm_open`),
      peer checks (`getpeereid`), bundle swaps (`renamex_np`), real-time threads (Mach
      time-constraint policy); PipeWire is Linux-only. Checked by the gate.
- [x] Core Audio backend (`micod-coreaudio`): one private aggregate
      device clocked by Mico Mic, with the mic and headphones drift-corrected, runs the engine
      in one callback; devices polled for hot-plug; the launcher picks it on macOS. The plan
      (device choice, aggregate layout) is unit-tested.
- [x] Files on macOS: `~/Library/Application Support/mico`, `~/Library/Caches/mico`, the
      socket in `$TMPDIR`.
- [x] The virtual microphone (`mico-mic-driver`): an AudioServerPlugIn
      loopback device "Mico Mic"; the daemon plays to its output, apps record its input. It
      reports the apps recording; the daemon counts them from Core Audio's process objects
      (macOS 14+), since the driver only hears of the client that starts the device. Ring,
      clock, client counting and the property table are unit-tested; the property codes are
      checked against Apple's constants at compile time.
- [x] Application capture through Core Audio process taps (macOS 14.2+), with Only to Mico
  (muted taps).
- [x] Plugins: macOS folders and bundles for VST3, CLAP, LV2 and LADSPA (`bundle.rs`, tested
      with bundle folders); VST3 `bundleEntry` with a `CFBundleRef`; lilv built into
      Mico.app (`scripts/macos/build-lilv.sh`); RNNoise bundled; picks download per platform.
- [ ] Audio Unit hosting.
- [ ] Plugin windows in Cocoa (`NSView`) for VST3, CLAP and Audio Units.
- [x] A `.dmg` (`scripts/package-macos.sh`, a macOS job in the release workflow) with one
      installer (`Install Mico.pkg`: universal `Mico.app` and the driver; it opens Mico when
      done), ad hoc signing or Developer ID and notarization when configured.
- [ ] Notarize releases (needs a Developer ID): today the installer needs "Open Anyway" once.
- [ ] Start the daemon at login (a launch agent), like the systemd user unit on Linux.
- [ ] File chooser: `osascript` on macOS (done); native menus and Dock behaviour.
- [ ] Automated audio tests on macOS (today `scripts/macos/e2e.sh`, by hand, since recording
      needs microphone access granted in the GUI).
- [ ] Changing the aggregate (the mic opening when an app starts recording) restarts its
      I/O: a short gap. Keep the mic in the aggregate and only gate it, or reuse the device.
- [ ] If the aggregate cannot be built at start-up (a headphone device refusing to join),
      the daemon exits; it should run without that device and say so.

## 7. Windows

Written on Linux and run on GitHub's native Windows Server 2025 x64 and Windows 11 ARM64
runners (`.github/workflows/windows.yml`). A physical PC test pass is pending. Mico Mic is a USB
audio device served over USB/IP and attached by the Microsoft-signed usbip-win2
([ADR 0003](adr/0003-windows-virtual-mic.md)): no driver of Mico's own, no signing.

- [x] The workspace builds for Windows: Unix sockets (`uds_windows`), `%APPDATA%` /
      `%LOCALAPPDATA%` / `%TEMP%`, the effects bridge with inherited handles (pipes, a file
      mapping, an event) and a kill-on-close job, `try_lock`, console control events, the
      launcher waiting for its variant, `.exe` helpers.
- [x] Mico Mic (`mico-usbip-mic`): USB Audio Class 1 descriptors, the USB/IP protocol, URBs
      paced in real time; checked against Linux's own client and on Windows (a tone records
      exactly).
- [x] WASAPI backend (`micod-wasapi`): the engine on its own clock, the mic and headphones as
      event-driven streams with drift correction (`mico_backend::drift`), the mic open while an
      app records Mico Mic, and automatic reconnection after the USB device detaches.
- [x] Application capture through process loopback, sharing `mico_backend::apps` with macOS;
      Only to Mico through the per-app output setting, undone on stop and after a crash.
- [x] Plugins: Windows folders for VST3, CLAP, LV2, LADSPA; VST3 modules; CLAP editors in a
      Win32 window; Mico Picks for `windows-x86_64` (RNNoise LV2).
- [x] Installer (Inno Setup): Mico, usbip-win2 when missing, Start menu, start at sign-in.
- [ ] A test pass on a real PC: microphone, headphones, latency, plugin windows, the
      installer's screens, SmartScreen, and an app's level through process loopback with a
      player of known level (on the runners PowerShell's player arrives at -34 dBFS from a
      -18 dBFS file, through Windows' old sound API).
- [x] LV2 on Windows: lilv built with Visual C++ (`scripts/windows/build-lilv.ps1`) and
      shipped as `lilv-0.dll` next to the host; the Windows CI runs the LV2 tests with it.
- [x] VST3 plugin windows: the view attached to the same Win32 window as CLAP's (written;
      plugin windows are checked in the PC test pass, the runners cannot show them).
- [ ] A pid.codes product id for the device (it uses the test id `1209:0001`).
- [x] `mico debug record` uses raw WASAPI to measure Mico Mic before Windows stream effects.
- [x] Device changes by notification (`IMMNotificationClient`), with polling as a fallback
      if Windows cannot register the callback. Application sessions still need polling.
- [x] Native Windows on ARM64, including USB reattachment, raw recording, LV2, and the
      installer. The physical PC test pass still applies.

## 8. Housekeeping

- [ ] Screen-reader bounds on the canvas (egui reports AccessKit bounds without the Scene
      transform; fix upstream or work around).
- [x] RNNoise / LSP tests: under full-suite load the host can miss one block; the tests now
      accept that one underrun and check the bridge's grown cushion holds afterwards.
- [ ] Screenshots on Wayland and at 1920×1080 for the new window.
- [ ] Close the superseded `codex/*` and `redesign/{shell,routing,playback}` branches.
