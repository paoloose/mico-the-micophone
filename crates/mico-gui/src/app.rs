//! The Mico window.

use crate::icons::Icon;

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use egui::{Color32, RichText, Ui, Vec2};
use mico_ipc::{
    ClipInfo, ClipPatch, Device, Event, Meters, MuteTarget, Request, Response, RetriggerName,
    Status, Switch, Target,
};

use crate::link::{DaemonLink, Incoming, LinkState, is_audio, pick_audio_files};
use crate::theme;

const TOAST_SECS: f32 = 6.0;

/// Edit dialog state for one clip.
#[derive(Debug, Clone, PartialEq)]
pub struct ClipEditor {
    pub id: String,
    pub name: String,
    pub gain_db: f32,
    /// The Soundboard node it plays out of.
    pub board: String,
    pub retrigger: RetriggerName,
    pub hotkey: String,
    pub color: String,
    pub emoji: String,
    pub emoji_search: String,
    pub emoji_picker_open: bool,
    pub emoji_cursor: usize,
}

impl ClipEditor {
    fn from(c: &ClipInfo) -> Self {
        Self {
            id: c.id.clone(),
            name: c.name.clone(),
            gain_db: c.gain_db,
            board: c.board.clone(),
            retrigger: c.retrigger,
            hotkey: c.hotkey.clone().unwrap_or_default(),
            emoji: c.emoji.clone().unwrap_or_default(),
            emoji_search: String::new(),
            emoji_picker_open: false,
            emoji_cursor: 0,
            color: c.color.clone().unwrap_or_default(),
        }
    }
}

/// Everything the window shows; public so tests can inspect it.
pub struct MicoApp {
    pub link: Box<dyn DaemonLink>,
    pub status: Option<Status>,
    pub clips: Vec<ClipInfo>,
    board: crate::board::Board,
    pub(crate) now_playing: crate::now_playing::NowPlaying,
    pub(crate) patchbay: crate::patchbay::Patchbay,
    pub devices: Vec<Device>,
    pub meters: Meters,
    pub toasts: Vec<(String, Instant)>,
    pub editor: Option<ClipEditor>,
    pub confirm_remove: Option<String>,
    /// Effects on the microphone.
    pub fx: crate::effects::EffectsState,
    pub diag: crate::diagnostics::DiagnosticsState,
    /// "Mico Mic is in use" dialog shown when the window is closed during a call.
    pub quit_prompt: bool,
    /// Workspace or Routing.
    pub view: crate::shell::View,
    /// Layout, Arrange mode and `desktop.toml`.
    pub ws: crate::workspace::WorkspaceState,
    /// What can sit on the Workspace.
    pub sections: crate::sections::SectionRegistry,
    /// The Session details window is open.
    pub session_open: bool,
    /// The Routing view is in its own window.
    pub routing_detached: bool,
    allow_close: bool,
    picker: Option<mpsc::Receiver<Option<Vec<PathBuf>>>>,
    pub picker_missing: bool,
    /// Local copies of slider values so dragging feels immediate.
    levels: std::collections::HashMap<Target, f32>,
    logo: Option<egui::TextureHandle>,
}

impl std::fmt::Debug for MicoApp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MicoApp")
            .field("clips", &self.clips.len())
            .finish_non_exhaustive()
    }
}

fn db_to_bar(db: f32) -> f32 {
    if !db.is_finite() {
        0.0
    } else {
        ((db + 60.0) / 60.0).clamp(0.0, 1.0)
    }
}

fn zone_color(db: f32) -> Color32 {
    if db > -3.0 {
        theme::LIVE
    } else if db > -12.0 {
        theme::WARN
    } else {
        theme::OK
    }
}

/// A horizontal LED-segment level meter (−60…0 dBFS) with a peak marker.
pub fn meter(ui: &mut Ui, peak_db: f32, rms_db: f32, label: &str) {
    const SEG: f32 = 4.0;
    const GAP: f32 = 2.0;
    let width = ui.available_width().max(40.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 8.0), egui::Sense::hover());
    let n = ((rect.width() + GAP) / (SEG + GAP)).floor().max(1.0) as usize;
    let lit = db_to_bar(rms_db) * n as f32;
    let peak = (db_to_bar(peak_db) * n as f32).ceil() as usize;
    let p = ui.painter();
    for i in 0..n {
        let x = rect.left() + i as f32 * (SEG + GAP);
        let seg = egui::Rect::from_min_size(egui::pos2(x, rect.top()), Vec2::new(SEG, 8.0));
        let db = -60.0 + 60.0 * (i as f32 + 0.5) / n as f32;
        let zone = zone_color(db);
        let color = if (i as f32) < lit || (peak_db.is_finite() && i + 1 == peak) {
            zone
        } else {
            theme::LED_OFF.lerp_to_gamma(zone, 0.07)
        };
        p.rect_filled(seg, 1.0, color);
    }
    let shown = if peak_db.is_finite() {
        format!("{label}: peak {peak_db:.1} dBFS")
    } else {
        format!("{label}: silent")
    };
    resp.on_hover_text(shown);
}

fn fmt_db(db: f32, min: f32) -> String {
    if !db.is_finite() || db <= min + 0.05 {
        "off".into()
    } else {
        format!("{db:+.1} dB")
    }
}

/// The name of Soundboard `id` in `graph` (its id when it is not in the patch).
pub(crate) fn board_label(graph: Option<&mico_graph::Graph>, id: &str) -> String {
    graph
        .and_then(|g| g.node(id))
        .map_or_else(|| id.to_string(), |n| n.title().to_string())
}

fn retrigger_label(r: RetriggerName) -> &'static str {
    match r {
        RetriggerName::Restart => "Restart",
        RetriggerName::Overlap => "Play another instance",
        RetriggerName::Toggle => "Start / stop",
    }
}

/// A left-aligned label in a fixed-width column, so faders and meters line up.
pub(crate) fn field_label(ui: &mut Ui, text: RichText) {
    ui.allocate_ui_with_layout(
        Vec2::new(130.0, 20.0),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_min_width(130.0);
            ui.add(egui::Label::new(text).truncate());
        },
    );
}

impl MicoApp {
    pub fn new(link: Box<dyn DaemonLink>) -> Self {
        Self {
            link,
            status: None,
            clips: Vec::new(),
            board: Default::default(),
            now_playing: Default::default(),
            patchbay: Default::default(),
            devices: Vec::new(),
            meters: Meters::default(),
            toasts: Vec::new(),
            editor: None,
            confirm_remove: None,
            fx: Default::default(),
            diag: Default::default(),
            quit_prompt: false,
            view: Default::default(),
            ws: Default::default(),
            sections: Default::default(),
            session_open: false,
            routing_detached: false,
            allow_close: false,
            picker: None,
            picker_missing: false,
            levels: Default::default(),
            logo: None,
        }
    }

    /// Loads and saves the Workspace layout in `desktop.toml` at `path` (without one, the
    /// layout lives in memory only).
    pub fn with_desktop_file(mut self, path: PathBuf) -> Self {
        self.ws.desktop = crate::desktop::Desktop::load(&path);
        self.ws.path = Some(path);
        self
    }

    /// Opens the pad editor for a clip.
    pub fn edit_clip(&mut self, id: &str) {
        if let Some(c) = self.clips.iter().find(|c| c.id == id) {
            self.editor = Some(ClipEditor::from(c));
        }
    }

    pub(crate) fn toast(&mut self, msg: impl Into<String>) {
        self.toasts.push((msg.into(), Instant::now()));
    }

    pub(crate) fn running(&self) -> bool {
        matches!(self.link.state(), LinkState::Connected { .. })
    }

    pub(crate) fn consumers(&self) -> u32 {
        self.status.as_ref().map_or(0, |s| s.consumers)
    }

    /// Turns Mico off; the window keeps showing the "off" screen.
    pub fn power_off(&mut self) {
        self.link.set_power(false);
        self.status = None;
        self.meters = Meters::default();
        self.fx.testing = false;
        for c in &mut self.clips {
            c.playing = false;
        }
    }

    /// Applies everything received from the daemon.
    pub fn pump(&mut self) {
        let incoming = self.link.poll();
        if !self.running() {
            self.patchbay.clear();
            self.now_playing.clear();
        }
        for inc in incoming {
            match inc {
                Incoming::Event(Event::Status(s)) => {
                    for l in &s.levels {
                        self.levels.insert(l.target, l.db);
                    }
                    self.status = Some(s);
                }
                Incoming::Event(Event::Clips { clips }) => {
                    self.board
                        .progress
                        .retain(|id, _| clips.iter().any(|c| &c.id == id && !c.loaded));
                    self.clips = clips;
                }
                Incoming::Event(Event::Banks { names }) => self.board.names = names,
                Incoming::Event(Event::Playbacks { playbacks })
                | Incoming::Reply(Response::Playbacks { playbacks }) => {
                    self.now_playing.snapshot(playbacks)
                }
                Incoming::Event(Event::Positions { positions }) => {
                    self.now_playing.positions(positions)
                }
                Incoming::Event(Event::ImportProgress { clip, progress }) => {
                    self.board.progress.insert(clip, progress);
                }
                Incoming::Event(Event::Graph(info)) => self.patchbay.snapshot(info, false),
                Incoming::Reply(Response::Graph(info)) => self.patchbay.snapshot(info, false),
                Incoming::GraphApplied(Ok(info)) => self.patchbay.snapshot(info, true),
                Incoming::GraphApplied(Err(error)) => {
                    self.patchbay.failed();
                    self.link.send(Request::GetGraph);
                    self.toast(error);
                }
                Incoming::Event(Event::Devices { devices }) => self.devices = devices,
                Incoming::Event(Event::Meters(m)) => self.meters = m,
                Incoming::Event(Event::ClipStarted { clip }) => {
                    if let Some(c) = self.clips.iter_mut().find(|c| c.id == clip) {
                        c.playing = true;
                    }
                }
                Incoming::Event(Event::ClipEnded { clip }) => {
                    if let Some(c) = self.clips.iter_mut().find(|c| c.id == clip) {
                        c.playing = false;
                    }
                }
                Incoming::Event(Event::ImportFailed { path, error }) => {
                    self.toast(format!("Could not add {path}: {error}"))
                }
                Incoming::Event(Event::Effects { effects }) => {
                    self.fx.effects = effects;
                    self.ws.fx_known = true;
                }
                Incoming::Event(Event::PluginEditorFailed { plugin, error }) => {
                    self.toast(format!("Could not open {plugin}: {error}"));
                }
                Incoming::Event(Event::PluginsScanned) => {
                    if self.fx.picker_open {
                        self.link.send(Request::ListPlugins);
                    }
                }
                Incoming::Event(_) => {}
                Incoming::Reply(Response::Plugins(l)) => self.fx.plugins = Some(l),
                Incoming::Reply(Response::Effects { effects }) => {
                    self.fx.effects = effects;
                    self.ws.fx_known = true;
                }
                Incoming::Reply(Response::Effect(e)) => {
                    match self.fx.effects.iter_mut().find(|x| x.id == e.id) {
                        Some(x) => *x = e,
                        None => self.fx.effects.push(e),
                    }
                }
                Incoming::Reply(Response::Clip(info)) => {
                    if let Some(c) = self.clips.iter_mut().find(|c| c.id == info.id) {
                        *c = info;
                    } else {
                        self.toast(format!("Added '{}'", info.name));
                        self.clips.push(info);
                    }
                }
                Incoming::Reply(Response::Doctor { report }) => self.diag.report = Some(report),
                Incoming::Reply(_) => {}
                Incoming::Error(e) => self.toast(e),
            }
        }
        if let Some(rx) = &self.picker
            && let Ok(result) = rx.try_recv()
        {
            self.picker = None;
            match result {
                Some(files) => self.import(files),
                None => self.picker_missing = true,
            }
        }
        self.toasts
            .retain(|(_, t)| t.elapsed().as_secs_f32() < TOAST_SECS);
        self.fx
            .inspectors
            .retain(|id| self.fx.effects.iter().any(|e| &e.id == id));
        self.sync_plugin_sections(false);
    }

    pub fn import(&mut self, files: Vec<PathBuf>) {
        for f in files {
            if !is_audio(&f) {
                self.toast(format!(
                    "{} is not a supported audio file (WAV, MP3, OGG, FLAC)",
                    f.display()
                ));
                continue;
            }
            let path = f.display().to_string();
            self.link.send(if self.board.active.is_empty() {
                Request::ImportClip { path, name: None }
            } else {
                Request::ImportToBank {
                    path,
                    bank: self.board.active.clone(),
                }
            });
        }
    }

    fn set_level(&mut self, t: Target, db: f32) {
        self.levels.insert(t, db);
        self.link.send(Request::SetLevel { target: t, db });
    }

    fn level(&self, t: Target) -> f32 {
        self.levels
            .get(&t)
            .copied()
            .or_else(|| self.status.as_ref().map(|s| s.level(t)))
            .unwrap_or(0.0)
    }

    /// One fader row: name, slider, value. The slider's minimum means "off" (silence).
    pub(crate) fn level_slider(
        &mut self,
        ui: &mut Ui,
        t: Target,
        label: &str,
        range: std::ops::RangeInclusive<f32>,
    ) {
        let min = *range.start();
        let mut v = self.level(t);
        if !v.is_finite() || v < min {
            v = min;
        }
        let mut changed = false;
        let compact = ui.available_width() < 270.0;
        let caption = RichText::new(label).color(theme::DIM);
        if compact {
            ui.label(caption.clone());
        }
        ui.horizontal(|ui| {
            if !compact {
                field_label(ui, caption);
            }
            let value_w = 64.0;
            ui.spacing_mut().slider_width =
                (ui.available_width() - value_w - ui.spacing().item_spacing.x).max(60.0);
            let r = ui.add(
                egui::Slider::new(&mut v, range.clone())
                    .show_value(false)
                    .trailing_fill(true),
            );
            let r = r.on_hover_text(format!("{label}: {}", fmt_db(v, min)));
            changed = r.changed();
            ui.add_sized(
                Vec2::new(value_w, 20.0),
                egui::Label::new(RichText::new(fmt_db(v, min)).monospace().color(theme::TEXT)),
            );
        });
        if changed {
            let db = if v <= min + 0.05 {
                f32::NEG_INFINITY
            } else {
                v
            };
            self.set_level(t, db);
        }
    }

    // ------------------------------------------------------------------ sections

    /// The Mico logo as a texture (loaded once).
    pub(crate) fn logo(&mut self, ctx: &egui::Context) -> egui::load::SizedTexture {
        let logo = self.logo.get_or_insert_with(|| {
            let png = include_bytes!("../assets/mico-logo.png");
            let icon = eframe::icon_data::from_png_bytes(png).expect("valid embedded Mico logo");
            let image = egui::ColorImage::from_rgba_unmultiplied(
                [icon.width as usize, icon.height as usize],
                &icon.rgba,
            );
            ctx.load_texture(
                "Mico logo",
                image,
                egui::TextureOptions::LINEAR.with_mipmap_mode(Some(egui::TextureFilter::Linear)),
            )
        });
        egui::load::SizedTexture::from_handle(logo)
    }

    /// What the window shows instead of the controls while Mico is not running.
    fn not_running(&mut self, ui: &mut Ui) {
        ui.add_space(40.0);
        ui.vertical_centered(|ui| {
            ui.set_max_width(380.0);
            let (title, body) = match self.link.state() {
                LinkState::Off => (
                    "Mico is off",
                    "Mico Mic is not available to other apps right now. Apps that were using it \
                     have switched to another microphone.",
                ),
                LinkState::Connecting => ("Starting Mico…", ""),
                _ => (
                    "Can't reach Mico",
                    "The Mico service is not running or stopped unexpectedly. Run `mico doctor` \
                     in a terminal for details.",
                ),
            };
            ui.label(RichText::new(title).size(20.0).strong());
            if !body.is_empty() {
                ui.add_space(4.0);
                ui.label(RichText::new(body).color(theme::DIM));
            }
            if let LinkState::Disconnected(why) = self.link.state() {
                ui.label(RichText::new(why).monospace().size(11.0).color(theme::DIM));
            }
            ui.add_space(14.0);
            if !matches!(self.link.state(), LinkState::Connecting) {
                let b =
                    egui::Button::new(RichText::new("Turn on").strong().color(theme::ON_ACCENT))
                        .fill(theme::ACCENT)
                        .min_size(Vec2::new(140.0, 36.0));
                if ui.add(b).clicked() {
                    self.link.set_power(true);
                }
            }
        });
    }

    fn device_combo(
        &mut self,
        ui: &mut Ui,
        id: &str,
        class: &str,
        current: &str,
        label: &str,
    ) -> Option<String> {
        let mut choice = None;
        let shown = match current {
            "default" | "" => "System default".to_string(),
            "none" => "None".to_string(),
            name => self
                .devices
                .iter()
                .find(|d| d.name == name)
                .map_or(name.to_string(), |d| d.description.clone()),
        };
        egui::ComboBox::from_id_salt(id)
            .selected_text(&shown)
            .width((ui.available_width() - 14.0).clamp(86.0, 300.0))
            .truncate()
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(current == "default", "System default")
                    .clicked()
                {
                    choice = Some("default".to_string());
                }
                for d in self.devices.iter().filter(|d| d.class == class) {
                    let txt = if d.is_bluetooth() {
                        format!("{} (Bluetooth)", d.description)
                    } else {
                        d.description.clone()
                    };
                    if ui.selectable_label(current == d.name, txt).clicked() {
                        choice = Some(d.name.clone());
                    }
                }
                if ui.selectable_label(current == "none", "None").clicked() {
                    choice = Some("none".to_string());
                }
            })
            .response
            .on_hover_text(format!("{label} · {shown}"));
        choice
    }

    pub(crate) fn mic_section(&mut self, ui: &mut Ui) {
        let current = self
            .status
            .as_ref()
            .and_then(|s| s.mic.as_ref().map(|d| d.name.clone()))
            .unwrap_or_else(|| "default".into());
        let muted = self.status.as_ref().is_some_and(|s| s.mic_muted);
        ui.horizontal(|ui| {
            let (icon, label, color) = if muted {
                (Icon::MicOff, "Unmute mic", theme::LIVE)
            } else {
                (Icon::Mic, "Mute mic", theme::TEXT)
            };
            if icon.toggle(ui, label, muted, color).clicked() {
                self.link.send(Request::SetMute {
                    target: MuteTarget::Mic,
                    state: Switch::Toggle,
                });
            }
            if let Some(dev) = self.device_combo(
                ui,
                "mic-device",
                "source",
                &current,
                "Real microphone mixed into Mico Mic",
            ) {
                self.link.send(Request::SetMic { device: dev });
            }
        });
        self.level_slider(ui, Target::Mic, "Volume", -60.0..=20.0);
        ui.horizontal(|ui| {
            field_label(
                ui,
                RichText::new(if muted { "Input (muted)" } else { "Input" }).color(theme::DIM),
            );
            meter(ui, self.meters.mic.peak, self.meters.mic.rms, "Microphone");
        });
        self.mic_test_button(ui);
    }

    pub(crate) fn pads(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            if Icon::Import.button(ui, "Add clips…").clicked() && self.picker.is_none() {
                let (tx, rx) = mpsc::channel();
                let ctx = ui.ctx().clone();
                std::thread::spawn(move || {
                    let _ = tx.send(pick_audio_files());
                    ctx.request_repaint();
                });
                self.picker = Some(rx);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let any = self.clips.iter().any(|c| c.playing);
                if Icon::Stop
                    .toggle(
                        ui,
                        "Stop all",
                        false,
                        if any { theme::TEXT } else { theme::DIM },
                    )
                    .clicked()
                {
                    self.link.send(Request::StopAll);
                }
            });
        });
        if self.picker_missing {
            ui.label(RichText::new("No file chooser found (zenity/kdialog). Drag audio files onto this window instead.").color(theme::DIM));
        }
        let mut actions = Vec::new();
        self.board.tabs(ui, &mut actions);
        if self.clips.is_empty() {
            for request in actions {
                self.link.send(request);
            }
            egui::Frame::new()
                .stroke(egui::Stroke::new(1.0, theme::LINE))
                .corner_radius(8)
                .inner_margin(20)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new(
                                "No clips yet. Click “Add clips…” or drop WAV / MP3 / OGG / FLAC files here.",
                            )
                            .color(theme::DIM),
                        );
                    });
                });
            return;
        }
        self.board.preparation(ui, &self.clips, &mut actions);
        let clips = self.clips.clone();
        let visible = self.board.visible(&clips);
        let bank_clips: Vec<_> = clips
            .iter()
            .filter(|c| c.bank == self.board.active)
            .collect();
        if visible.is_empty() {
            ui.label(RichText::new("No matching clips in this bank.").color(theme::DIM));
        }
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            let gap = 6.0;
            ui.spacing_mut().item_spacing = Vec2::splat(gap);
            let width = ui.available_width();
            let columns = ((width + gap) / (110.0 + gap)).floor().clamp(1.0, 9.0);
            let pad_width = ((width - gap * (columns - 1.0)) / columns).floor();
            for c in visible {
                let r = ui.push_id(&c.id, |ui| pad(ui, c, pad_width)).inner;
                self.board.configure_pad(ui, &r, c, &mut actions);
                let mut tip = format!(
                    "{:.1} s — {}",
                    c.duration_secs,
                    board_label(self.patchbay.graph(), &c.board)
                );
                if let Some(h) = &c.hotkey {
                    tip.push_str(&format!("\nShortcut: {h}"));
                }
                if let Some(e) = &c.error {
                    tip.push_str(&format!("\nProblem: {e}"));
                }
                tip.push_str("\nRight-click or press Shift+F10 for pad actions");
                let r = r.on_hover_text(tip);
                if r.clicked() {
                    self.link.send(Request::Play {
                        clip: c.id.clone(),
                        gain_db: None,
                        board: None,
                    });
                }
                crate::board::context_menu(&r, |ui| {
                    if ui.button("Edit…").clicked() {
                        self.editor = Some(ClipEditor::from(c));
                        ui.close();
                    }
                    if ui.button("Stop").clicked() {
                        self.link.send(Request::Stop { clip: c.id.clone() });
                        ui.close();
                    }
                    self.board.pad_menu(ui, c, &bank_clips, &mut actions);
                    if ui.button("Remove clip…").clicked() {
                        self.confirm_remove = Some(c.id.clone());
                        ui.close();
                    }
                });
            }
        });
        for request in actions {
            self.link.send(request);
        }
    }

    /// Output: clip volume in the call and headphones, hearing yourself, the output levels
    /// and what the call receives.
    pub(crate) fn output_section(&mut self, ui: &mut Ui) {
        ui.spacing_mut().item_spacing.y = 4.0;
        self.output_meter(ui);
        self.level_slider(ui, Target::ClipsToMic, "Clips in the call", -60.0..=12.0);
        self.level_slider(
            ui,
            Target::ClipsToMonitor,
            "Clips in headphones",
            -60.0..=12.0,
        );
        self.headphones_device(ui);
        self.level_slider(ui, Target::MicToMonitor, "Hear myself", -60.0..=6.0);
        self.level_slider(ui, Target::Master, "Mico Mic output", -60.0..=12.0);
        self.level_slider(ui, Target::Monitor, "Headphones output", -60.0..=12.0);
    }

    pub(crate) fn headphones_device(&mut self, ui: &mut Ui) {
        let hear = !self.status.as_ref().is_some_and(|s| s.monitor_muted);
        ui.horizontal_wrapped(|ui| {
            let mut h = hear;
            if ui.checkbox(&mut h, "Headphones enabled").changed() {
                self.link.send(Request::SetMute {
                    target: MuteTarget::Monitor,
                    state: if h { Switch::Off } else { Switch::On },
                });
            }
            let current = self
                .status
                .as_ref()
                .and_then(|s| s.monitor.as_ref().map(|d| d.name.clone()))
                .unwrap_or_else(|| "No headphones connected".into());
            ui.horizontal(|ui| {
                ui.add(Icon::Headphones.image(ui, theme::DIM, 14.0));
                if let Some(dev) =
                    self.device_combo(ui, "monitor-device", "sink", &current, "Headphones device")
                {
                    self.link.send(Request::SetMonitor { device: dev });
                }
            });
        });
    }

    fn output_meter(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.add(Icon::Output.image(ui, theme::DIM, 14.0));
            field_label(ui, theme::caption("To the call"));
            let limiting = self.meters.limiter_gr_db < -0.5;
            if limiting {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("limiting {:.0} dB", self.meters.limiter_gr_db))
                            .monospace()
                            .size(11.0)
                            .color(theme::WARN),
                    )
                    .on_hover_text("Your mix is very loud; the limiter keeps it from distorting.");
                    meter(
                        ui,
                        self.meters.output.peak,
                        self.meters.output.rms,
                        "Mico Mic output",
                    );
                });
            } else {
                meter(
                    ui,
                    self.meters.output.peak,
                    self.meters.output.rms,
                    "Mico Mic output",
                );
            }
        });
    }

    /// Closing the window turns Mico off, but asks first when a call is using Mico Mic.
    fn handle_close(&mut self, ctx: &egui::Context) {
        if self.allow_close || !ctx.input(|i| i.viewport().close_requested()) {
            return;
        }
        if !self.running() {
            return;
        }
        if self.consumers() == 0 {
            self.power_off();
            return;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        self.quit_prompt = true;
    }

    fn quit_dialog(&mut self, ctx: &egui::Context) {
        if !self.quit_prompt {
            return;
        }
        let n = self.consumers();
        let r = egui::Modal::new(egui::Id::unique("quit-mico")).show(ctx, |ui| {
            ui.set_max_width(360.0);
            ui.label(RichText::new("Mico Mic is in use").size(17.0).strong());
            ui.add_space(4.0);
            ui.label(
                RichText::new(format!(
                    "{} using Mico Mic. Turning Mico off cuts your microphone there.",
                    if n == 1 {
                        "An app is".to_string()
                    } else {
                        format!("{n} apps are")
                    }
                ))
                .color(theme::DIM),
            );
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if ui.button("Turn off and quit").clicked() {
                    self.power_off();
                    self.allow_close = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                if ui
                    .button("Keep running")
                    .on_hover_text(
                        "Close the window but keep Mico Mic working. Open Mico again or run \
                         `mico daemon stop` to turn it off.",
                    )
                    .clicked()
                {
                    self.allow_close = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                if ui.button("Cancel").clicked() {
                    self.quit_prompt = false;
                }
            });
        });
        if r.should_close() {
            self.quit_prompt = false;
        }
    }

    /// The pad editor, in its own window.
    pub(crate) fn editor_window(&mut self, ctx: &egui::Context) {
        let boards: Vec<(String, String)> = self
            .patchbay
            .graph()
            .map(|g| {
                g.boards()
                    .map(|b| (b.id.clone(), b.title().to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let Some(ed) = self.editor.as_mut() else {
            return;
        };
        let mut open = true;
        let mut save = false;
        let title = format!("Edit {} — Mico", ed.name);
        let closed = crate::shell::native_window(ctx, "pad-editor", &title, [460.0, 570.0], |ui| {
            ui.heading("Edit clip");
            egui::Panel::bottom("clip-editor-actions")
                .frame(egui::Frame::new().inner_margin(egui::Margin::symmetric(4, 6)))
                .show(ui, |ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(egui::Button::new("Save").selected(true)).clicked() {
                            save = true;
                        }
                        if ui.button("Cancel").clicked() {
                            open = false;
                        }
                    });
                });
            egui::ScrollArea::vertical()
                .id_salt("clip-editor-fields")
                .show(ui, |ui| {
                    egui::Grid::new("clip-edit")
                        .num_columns(2)
                        .spacing([12.0, 8.0])
                        .show(ui, |ui| {
                            ui.label("Name");
                            ui.add(egui::TextEdit::singleline(&mut ed.name).desired_width(146.0));
                            ui.end_row();
                            ui.label("Volume");
                            ui.add(egui::Slider::new(&mut ed.gain_db, -30.0..=12.0).suffix(" dB"));
                            ui.end_row();
                            ui.label("Plays in");
                            let current = boards
                                .iter()
                                .find(|(id, _)| *id == ed.board)
                                .map_or(ed.board.clone(), |(_, name)| name.clone());
                            egui::ComboBox::from_id_salt("edit-board")
                                .selected_text(current)
                                .show_ui(ui, |ui| {
                                    for (id, name) in &boards {
                                        ui.selectable_value(&mut ed.board, id.clone(), name);
                                    }
                                });
                            ui.end_row();
                            ui.label("Pressing again");
                            egui::ComboBox::from_id_salt("edit-retrigger")
                                .selected_text(retrigger_label(ed.retrigger))
                                .show_ui(ui, |ui| {
                                    for r in [
                                        RetriggerName::Restart,
                                        RetriggerName::Overlap,
                                        RetriggerName::Toggle,
                                    ] {
                                        ui.selectable_value(
                                            &mut ed.retrigger,
                                            r,
                                            retrigger_label(r),
                                        );
                                    }
                                });
                            ui.end_row();
                            ui.label("Shortcut");
                            ui.add(
                                egui::TextEdit::singleline(&mut ed.hotkey)
                                    .hint_text("e.g. Ctrl+Alt+1")
                                    .desired_width(130.0),
                            );
                            ui.end_row();
                            ui.label("Colour");
                            ui.horizontal(|ui| {
                                crate::board::edit_color(ui, &mut ed.color);
                                ui.add(
                                    egui::TextEdit::singleline(&mut ed.color)
                                        .hint_text("#3984d6")
                                        .desired_width(84.0),
                                );
                            });
                            ui.end_row();
                        });
                    crate::emoji::editor(ui, ed);
                });
        });
        if closed {
            open = false;
        }
        if save {
            let ed = self.editor.take().expect("open");
            let opt = |s: &str| {
                if s.trim().is_empty() {
                    None
                } else {
                    Some(s.trim().to_string())
                }
            };
            self.link.send(Request::UpdateClip {
                clip: ed.id.clone(),
                patch: ClipPatch {
                    name: Some(ed.name.clone()),
                    gain_db: Some(ed.gain_db),
                    board: Some(ed.board.clone()),
                    retrigger: Some(ed.retrigger),
                    hotkey: Some(opt(&ed.hotkey)),
                    color: Some(opt(&ed.color)),
                    emoji: Some(opt(&ed.emoji)),
                },
            });
        } else if !open {
            self.editor = None;
        }
    }

    fn remove_dialog(&mut self, ctx: &egui::Context) {
        let Some(id) = self.confirm_remove.clone() else {
            return;
        };
        let name = self
            .clips
            .iter()
            .find(|c| c.id == id)
            .map_or(id.clone(), |c| c.name.clone());
        egui::Window::new("Remove clip?")
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.label(format!("Remove “{name}” from the soundboard?"));
                ui.horizontal(|ui| {
                    if ui.button("Remove").clicked() {
                        self.link.send(Request::RemoveClip { clip: id.clone() });
                        self.clips.retain(|c| c.id != id);
                        self.confirm_remove = None;
                    }
                    if ui.button("Cancel").clicked() {
                        self.confirm_remove = None;
                    }
                });
            });
    }

    /// Draws the whole window.
    pub fn draw(&mut self, ui: &mut Ui) {
        self.pump();
        let ctx = ui.ctx().clone();
        self.handle_close(&ctx);
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .filter(|p| !p.as_os_str().is_empty())
                .collect()
        });
        if !dropped.is_empty() {
            self.import(dropped);
        }
        let running = self.running();
        if !running {
            // a new daemon knows nothing about our test
            self.fx.testing = false;
        }
        egui::Panel::top("toolbar")
            .frame(
                egui::Frame::new()
                    .fill(theme::BG)
                    .stroke(egui::Stroke::new(1.0, theme::LINE))
                    .inner_margin(egui::Margin::symmetric(14, 7)),
            )
            .show(ui, |ui| self.toolbar(ui));
        egui::Panel::bottom("footer")
            .frame(
                egui::Frame::new()
                    .fill(theme::BG)
                    .stroke(egui::Stroke::new(1.0, theme::LINE))
                    .inner_margin(egui::Margin::symmetric(12, 4)),
            )
            .show(ui, |ui| self.footer(ui));
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(theme::BG)
                    .inner_margin(egui::Margin::same(12)),
            )
            .show(ui, |ui| match self.view {
                crate::shell::View::Routing => self.routing_slot(ui),
                crate::shell::View::Workspace if !running => self.not_running(ui),
                crate::shell::View::Workspace => self.workspace(ui),
            });
        self.secondary_windows(&ctx);
        self.remove_dialog(&ctx);
        self.quit_dialog(&ctx);
        // meters arrive ~30×/s; keep the window fresh while connected
        ctx.request_repaint_after(Duration::from_millis(if running { 33 } else { 250 }));
    }
}

/// One soundboard tile, with distinct areas for the artwork, name, and playback state.
fn pad(ui: &mut Ui, clip: &ClipInfo, width: f32) -> egui::Response {
    let color = clip
        .color
        .as_deref()
        .and_then(|hex| Color32::from_hex(hex).ok())
        .unwrap_or(theme::ACCENT);
    let size = Vec2::new(width, 70.0);
    let fill = theme::CONTROL.lerp_to_gamma(color, if clip.playing { 0.38 } else { 0.16 });
    let stroke = if clip.playing { theme::OK } else { theme::LINE };
    let r = ui.add_sized(
        size,
        egui::Button::new("")
            .sense(egui::Sense::click_and_drag())
            .fill(fill)
            .stroke(egui::Stroke::new(
                if clip.playing { 1.5 } else { 1.0 },
                stroke,
            ))
            .corner_radius(6),
    );
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, clip.loaded, &clip.name));
    let icon_rect = egui::Rect::from_min_size(r.rect.min + Vec2::new(9.0, 8.0), Vec2::splat(22.0));
    let painter = ui
        .painter()
        .with_clip_rect(r.rect.intersect(ui.clip_rect()));
    if !clip
        .emoji
        .as_deref()
        .is_some_and(|emoji| crate::emoji::glyph(ui, icon_rect, emoji))
    {
        Icon::Signal
            .image(ui, theme::TEXT, 18.0)
            .paint_at(ui, icon_rect.shrink(2.0));
    }
    if clip.playing {
        painter.circle_filled(r.rect.right_top() + Vec2::new(-12.0, 13.0), 3.5, theme::OK);
    }
    painter.text(
        r.rect.right_top() + Vec2::new(-23.0, 12.0),
        egui::Align2::RIGHT_TOP,
        format!("{:.1}s", clip.duration_secs),
        egui::FontId::monospace(10.0),
        theme::TEXT,
    );
    let mut job = egui::text::LayoutJob::simple(
        clip.name.clone(),
        egui::FontId::proportional(12.0),
        if clip.loaded { theme::TEXT } else { theme::DIM },
        (r.rect.width() - 18.0).max(1.0),
    );
    job.wrap.max_rows = 2;
    let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
    painter.galley(
        r.rect.left_bottom() + Vec2::new(9.0, -7.0 - galley.size().y),
        galley,
        theme::TEXT,
    );
    r
}

impl eframe::App for MicoApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.draw(ui);
    }
}
