# ADR 0001: Desktop redesign contracts

Status: accepted (December 2026). Owner: integration.

Mico becomes a resizable desktop workspace with two views. **Workspace** is where you run a
call or a show. **Routing** decides what the call and headphones hear. Moving a section on
the Workspace never changes the sound; reconnecting a node in Routing does. This record
freezes the shared contracts so desktop, playback and routing work can proceed in parallel.
The code is the reference; this explains intent and the rules each part must keep.

## Shared types (owned by integration; change only through the integration owner)

| Contract | Where | Notes |
|---|---|---|
| Routing graph model, validation, default graph, v0.1 migration, mic-chain edits | `crates/mico-graph` | pure, no I/O; used by daemon, CLI and window |
| Protocol 1.2: playback instances, transport, routing requests/events, `conflict` / `invalid_graph` errors | `crates/mico-ipc` (`playback.rs`, `routing.rs`, `lib.rs`) | additive; 1.1 clients ignore new events |
| `routing.toml` (routing version 1), config version 3 | `crates/mico-config/src/routing.rs` | effects leave `config.toml` |
| `desktop.toml` (desktop version 1): Workspace grid and canvas positions | `crates/mico-gui/src/desktop.rs` | presentation only, written by the window |
| v0.1 profile fixture | `crates/mico-testkit/fixtures/profile-v0.1`, `mico_testkit::fixtures` | tone per clip, two gates (one off), a headphones-only clip |
| Private desktop sessions | `scripts/desktop-session.sh` | Xvfb + i3, weston nested in Xvfb |

## Playback instances

- **Ids.** The daemon assigns a `PlaybackId` (u64, never reused while it runs) to every
  instance it starts and sends it to the engine with `Command::Play`. The engine's `VoiceKey`
  stays the per-clip group for restart, toggle and stop-by-clip. `play` replies
  `played { playback }` (`None` when a toggle stopped the clip).
- **Transport.** `transport { playback, action }`: pause, resume, seek, loop, gain, route,
  stop. These change one instance. `update_clip` changes the defaults for future plays only.
  The engine applies pause and resume with a short fade (no clicks) and seeks with a
  crossfade (fade out, jump, fade in). A looping instance wraps without a gap.
- **State and events.** The daemon owns transport state. It broadcasts `playbacks` (a full
  snapshot) on Topic::Voices after any start, end or change, and `positions` at about 4 Hz
  while something plays. Position comes from the engine (frames played per instance), not
  from the daemon's clock. `ClipStarted` / `ClipEnded` stay for 1.1 clients.
- **Window.** It interpolates a playing instance's playhead from the last update. A seek
  snaps to the reply, and a reconnect snaps to the first snapshot. Closing an editor,
  switching banks or reconnecting never touches playback (it lives in the daemon).
- **Long files.** Clips up to a threshold (default 60 s) stay preloaded in memory for instant
  triggering. Longer clips are *streamed*:
  - **Import.** The file is decoded and resampled incrementally into a seekable cache file
    (48 kHz f32 planar or interleaved, with a small header) using bounded buffers. Loudness
    is measured in the same pass. Import reports `import_progress`, can be cancelled with
    `cancel_import`, and reports disk-full and other errors as `import_failed`. The
    five-minute ceiling goes away.
  - **Playback.** Each streamed instance owns a bounded single-producer/single-consumer ring
    (for example 2 s) filled by a reader thread. The audio callback only pops from it. On an
    empty ring it plays silence, counts an underrun, and the state shows `buffering`; it
    never blocks. Seek is a request to the reader: it refills from the new position under a
    new generation number, and the voice discards older samples.
  - **Off the callback.** Disk I/O, seeking, loudness analysis and cache cleanup all happen
    on other threads. Two instances of one hour-long file read independently.

## Routing graph

Model and rules: see the `mico-graph` crate docs. Key semantics:

- Fixed nodes: `mic` (mono out), `board` (stereo `call` and `headphones` outs), `call` (Mico
  Mic) and `headphones`. Plugins and Mixes can be added. Outputs may split. An input takes
  one cable, except a Mix input, which sums any number, each with its own gain.
- **Levels and mutes** stay where they act today, independent of wiring:
  - mic level and mute at `mic`;
  - clip levels at the `board` ports (call and headphones), clip mute on both;
  - master level and limiter at `call`; monitor level, mute and limiter at `headphones`;
  - "hear myself" on the cable that carries `level = "mic_to_monitor"`.
  The per-clip route still picks the `board` port(s). The default graph keeps
  headphones-only clips private; a path from `board:headphones` to `call` is a warning
  (`private_to_call`), applied only with `accept_warnings`.
- **Revisions.** The graph's `revision` changes with every structural edit (nodes, cables,
  cable gains), including the legacy `mico fx add/remove/move`. Live control changes (plugin
  params, bypass) update the stored node without a new revision. `apply_graph` carries
  `base_revision`; a mismatch is `conflict`, and the active graph keeps playing. The window
  then reloads and reapplies its draft on top, telling the user. Nothing silently overwrites.
- **Legacy commands.** `mico fx add/remove/move` edit the default mic chain (`mic_chain`).
  If it splits, they fail with the message from `ChainError::Ambiguous`, which points to
  `mico route insert <plugin> --on <cable>`.
- **CLI.** Advanced use: `mico route` (show), `mico route check FILE`, `mico route apply FILE
  [--accept-warnings]` (revision-checked; the file carries `revision`) and `mico route insert
  PLUGIN --on CABLE`.

### Runtime

- **Compilation.** The daemon compiles the validated graph off the audio thread into a
  `CompiledGraph`:
  - node order, buffer assignments, channel adapters (mono→stereo duplicate);
  - per-cable gains and the bound levels;
  - delay compensation, so every Mix input is time-aligned (a dry branch is delayed by the
    plugin branch's latency);
  - one bridge **lane** per maximal serial run of plugin nodes.
  It ships the result to the engine in one command and gets the old one back as garbage.
- **Switching.** At a block boundary the engine runs the old and new graph side by side for
  a short crossfade (about 10 ms) when both routes can be mixed safely. Retained instances
  keep their state when lanes can be reused safely. Mico replaces the host and discards
  stale buffers if a formerly private plugin lane would feed the call.
- **Bridge v2.** The shared memory carries up to 16 stereo lanes, each with its own input and
  output ring. The control protocol adds lanes (an ordered plugin list per lane). The host
  runs every lane on its audio thread with the existing `Chain`. `API_VERSION` and
  `LAYOUT_VERSION` become 2, and a v1 host is refused.
- **Fallback.** On a host crash, hang or late block, each lane passes its input through
  unprocessed, de-clicked as today. That *is* the configured dry destination: the topology
  stays, so mutes, levels and call/headphone isolation hold. The output limiters always run.
- **Real-time rules.** None of this allocates on the audio thread. `rt-check` covers graph
  swaps, lanes and streaming voices.

### Persistence

`routing.toml` holds the graph (version 1). On first start without it, the daemon builds it
from `config.toml`'s `[[effects.mic]]` with `load_routing`: same order, params, on/off states,
and "hear myself" after the effects as in v0.1. It then saves `routing.toml` and clears
`effects.mic`, which moves `config.toml` to version 3.

## Desktop (window)

- **Shell.** The decorated window opens at 1200 × 800, capped to the display. A toolbar holds
  **Workspace**, **Routing**, and **Add section**. A footer holds a quiet,
  clickable status (*Ready* / *On air*, with the tooltip "Select Mico Mic in your call
  app"). System decorations; the logo and title are vertically centred.
- **Grid.** Sections sit on the Workspace grid (`desktop.rs`: 12 × 18 cells spanning the area
  between toolbar and footer). Drag a section by its title and resize it from its edge.
  Moves and sizes snap to the grid and show a preview before committing. Arrow keys move
  and Shift+arrows resize. Layout is saved per profile (`desktop.toml` next to `config.toml`)
  and can be reset. When the window is narrow, sections stack in reading order and the stored
  layout is untouched.
- **Section registry.** Each section declares an id, a title, a minimum size in cells and a
  draw function. Plugin sections are created per plugin node. **Hide section** (layout
  only), **Bypass plugin** (`set_effect_enabled`) and **Remove plugin** (graph edit) are
  separate actions.
- **Native windows** (proved in `docs/qa/native-windows.md`): the plugin picker, plugin
  inspector, pad editor, Session details and the detached Routing view are immediate
  viewports. On X11 they use `X11WindowType::Dialog`; on Wayland the compositor places them.
  Tooltips and short menus stay anchored.
- **Session details.** Shows input, outputs, connection status, consumer count and audio
  diagnostics. App names appear only when PipeWire gives reliable identities; today the
  protocol has only the count.

## Ownership and order

| Order | Owner | Owns (edit only these, plus additive arms in shared match statements) | Gate |
|---|---|---|---|
| 1 | Integration | this record, the shared types above | contracts compile, fixtures load |
| 2A | Desktop | `mico-gui` shell, theme, toolbar, footer, grid, section registry, viewports, `desktop.toml` | shell with fixture-backed sections in `examples/preview.rs`, X11 + Wayland screenshots |
| 2B | Playback | `mico-core` voices and playback commands, `mico-clip` streaming, `mico-soundboard`, daemon playback handling, `mico playing` / transport CLI | overlap, pause, seek, loop, stop through the CLI; two positions in one hour-long file |
| 2C | Routing | `mico-core` graph runtime, `mico-bridge` v2, `mico-fx-host` lanes, `mico-fx`, daemon routing and migration, `mico route` CLI | split/merge, stereo, atomic apply, private isolation, host-crash fallback in recorded signals |
| 3 | Soundboard UI, Routing UI | banks, emoji pads, Now Playing; canvas and plugin sections | against the contracts above |
| 4 | Integration + QA | merges, real-profile migration, GUI + CLI together, full gate, screenshots | release acceptance (plan) |

2B and 2C both touch `mico-core/src/engine/mod.rs` and `mico-daemon/src/controller.rs`. 2C
owns the engine's processing order (`process_chunk`). 2B owns `voice.rs` and the voice
commands; the soundboard still renders into the `call` and `headphones` buffers through
`Voice::render`. In the controller, each adds its own `Request` arms and helper modules
(`playback.rs`, `routing.rs`) rather than growing `controller.rs`.
