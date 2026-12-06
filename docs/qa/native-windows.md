# Native secondary windows (proof, December 2026)

Mico's picker, inspector, pad editor, session details and detached Routing view are meant to
be real OS windows, not `egui::Window`s clipped to the main window. eframe 0.38 (glow,
winit 0.30) opens them with `Context::show_viewport_immediate`. Proved with
`crates/mico-gui/examples/native_windows.rs` (debug build) in the sessions from
`scripts/desktop-session.sh`:

| Check | X11 (Xvfb + i3 4.x) | Wayland (weston 16, desktop-shell) |
|---|---|---|
| Inspector opens as its own toplevel | ✅ floats as a dialog (`X11WindowType::Dialog`) | ✅ placed by the compositor |
| Moved beyond the main window | ✅ `i3-msg move position`, to the far corner | ✅ dragged by its title bar |
| Both windows take input | ✅ clicks alternate between windows | ✅ same |
| Closed through the window manager | ✅ `i3-msg kill` → `close_requested` | ✅ decoration close button |
| Main window keeps running (stands in for playback) | ✅ ticks continue, clicks still work | ✅ same |

![X11](native-windows-x11.png) ![Wayland](native-windows-wayland.png)

Findings that shape the implementation:

- **Placement.** On Wayland the compositor places new toplevels; do not try to position them
  (`with_position` is ignored). On X11, mark secondary windows as `Dialog` so tiling window
  managers float them.
- **Decorations.** Weston has no server-side decorations, so winit draws its own (no title
  text in this build). KDE and sway decorate server-side; GNOME uses winit's. Keep
  `with_decorations(true)` and do not draw a custom title bar.
- **State.** An immediate viewport is drawn from the main app's `ui` call each frame, so it
  can read and change app state directly; closing it only drops the window. Playback lives in
  the daemon and is never affected by a window closing.
