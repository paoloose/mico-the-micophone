# ADR 0002: One patch, modules, dedicated views

Status: accepted (December 2026). Supersedes the *Routing graph* and *Desktop* sections of
[ADR 0001](0001-desktop-redesign.md); its playback contracts stay.

## Why

Mico had two editors that disagreed. The Studio grid held levels, mutes, "hear myself", the
soundboard and plugin sections, and added plugins only on the mic chain. The Routing canvas
held the graph, with every control in a side inspector and a Draft / Apply step. Many
global settings (clips in the call, clips in headphones, hear myself, headphones enabled)
were cables in disguise. From now on **the patch is the single source of truth**: what you
hear is what the cables say, and every setting lives on the node it affects.

## Patch model (routing version 2)

- **Fan-out everywhere.** Any output feeds any number of inputs, and every input sums any
  number of cables, each with its own cable gain. Mixer, Adder and the outputs (Mico Mic,
  Output) sum by themselves; for any other input with several cables the engine puts a
  hidden mixer in front (`mico_graph::summed`), so a plugin run splits there. There are no
  default mix nodes. (Amended: inputs first took one cable each.)
- **Every node has `enabled`.** On a source, Mixer, Adder or output it mutes; on an effect,
  Vocoder (its voice passes), Gain or Pan it bypasses (audio passes through). (Amended:
  Vocoder, Gain and Pan first muted.) Live setting changes (enabled, gains, plugin params) do not bump
  the graph `revision`; structural edits (nodes, cables, cable gains) do.
- **Node settings live on the node**:

  | Kind | Ports | Settings |
  |---|---|---|
  | Microphone | out (mono) | device, gain_db |
  | Application | out | application |
  | Soundboard | out | gain_db (clips belong to one board) |
  | Plugin | in (+ sidechain) / out | plugin, params |
  | Vocoder | voice, carrier / out | bands, low_hz, high_hz |
  | Mixer | in (many) / out | — |
  | Adder | in (many) / out | — (an element: drawn as a round +, no controls) |
  | Gain | in / out | gain_db |
  | Pan | in / out | pan, width |
  | Meter | in | — |
  | Note | — | text |
  | Mico Mic | in (many) | gain_db, limiter |
  | Output | in (many) | device, gain_db, limiter |

- **Default patch**: `Microphone → Mico Mic`, `Soundboard → Mico Mic`,
  `Soundboard → Headphones` (an Output node). Hear myself is an ordinary
  `Microphone → Headphones` cable with a cable gain.
- **No per-clip route.** A clip plays out of the Soundboard it belongs to. Private clips live
  on a second Soundboard wired only to an Output. The `board:headphones` port, the
  `private_to_call` warning and the engine's private-lane hard cut are removed.
- **Singletons**: only Mico Mic. Several Microphones, Soundboards and Outputs are allowed; the
  backend may enforce a lower limit until it opens one stream per device node (validation
  reports it).

### Migration (routing v1 → v2, config v3 → v4, library v3 → v4)

The daemon migrates once, reading `routing.toml`, `config.toml` and `library.toml` together:

- `call-mix` and `headphones-mix` fold into the multi-input Mico Mic and Headphones nodes when
  they are plain sums; custom mixes stay as Mixer nodes.
- `MixConfig` becomes node settings and cable gains: mic level/mute → Microphone,
  clips→call / clips→monitor → the Soundboard's cables, master → Mico Mic, monitor
  level/mute → Headphones, `mic_to_monitor_db` → the hear-myself cable's gain.
- Clips routed `monitor` move to a new "Private" Soundboard wired only to Headphones; clips
  routed `mic` move to a board wired only to Mico Mic. `both` stays on the default board.
- The old files are kept as `.bak`. The result must sound the same (tested by recording both).

## Protocol 2.0

- `apply_graph { base_revision, graph }` stays, without `accept_warnings`.
- New: `add_node { kind } → { id }` (unconnected), `set_node { id, patch }` (live).
- Kept as shims for the CLI and scripts: `set_level`, `set_mute`, `set_mic`, `set_monitor` map
  to the first Microphone, the default Soundboard, Mico Mic and the first Output.
- `play` / `update_clip` lose `route`; clips gain `board`.

## Window

- **No editable grid.** The Studio workspace (sections, drag, resize, hide, layout file) is
  removed. Views have few items and a fixed, purpose-built layout.
- **Tabs**: *Patch* (always), one *Soundboard* view per Soundboard node (opened from the
  module), *Settings* (global configuration). A view registry lets later Mico-only nodes
  claim a view.
- **Patch canvas** (Bespoke-like): modules with controls inside them and an enable light in
  the title bar; collapse, rename, duplicate, pop out; spawn by right-click, by typing, from
  the top-bar category menus, or by dragging a cable into empty space; drop a module on a
  cable to insert it; pan with the middle mouse or Space+drag; wheel zoom; lasso selection.
- **Always live**: every edit applies immediately; undo/redo replaces Draft / Apply. A
  revision conflict reloads the graph and replays the local edit.
- `desktop.toml` version 3: module positions, sizes and collapsed state, viewport, open tabs.

## Visual system

Flat and dark, Bespoke modules with GarageBand's charcoal: no gradients or shadows, 3 px
corners, 1 px lines. Tokens live in `crates/mico-gui/src/theme.rs`; one warm accent
(yellow) for selection and focus, green meters, and one hue per node category, used only on
module title bars, outlines and cables.
