//! Plugin sections and generic
//! controls built from each plugin's description (and the Discord-style threshold bar), the
//! plugin inspector windows, "Test mic" and the plugin picker.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::{Duration, Instant};

use egui::{Color32, RichText, Ui, Vec2};
use mico_ipc::{
    EffectInfo, EffectStatus, ParamInfo, ParamKind, PluginFormat, PluginList, PluginPick, Request,
    Widget,
};

use crate::app::MicoApp;
use crate::{icons::Icon, theme};

/// How often a dragged control is sent to the daemon.
const SEND_EVERY: Duration = Duration::from_millis(30);

/// Effects state kept by the window.
#[derive(Debug, Default)]
pub struct EffectsState {
    pub effects: Vec<EffectInfo>,
    pub plugins: Option<PluginList>,
    pub picker_open: bool,
    pub query: String,
    format: Option<PluginFormat>,
    focus_search: bool,
    /// "Test mic" is on (this window holds the mic open).
    pub testing: bool,
    /// Effects whose controls are open in their own window.
    pub inspectors: BTreeSet<String>,
    last_sent: HashMap<(String, String), Instant>,
    instrument_notes: HashMap<String, u8>,
    instrument_pitches: HashMap<String, u8>,
}

/// A level bar with a draggable threshold, like Discord's input sensitivity: the live level is
/// yellow below the threshold (what gets silenced) and green above it (what gets through).
/// Returns `(changed, released)`.
pub fn threshold_bar(
    ui: &mut Ui,
    value: &mut f32,
    min: f32,
    max: f32,
    level_db: f32,
    label: &str,
) -> (bool, bool) {
    const SEG: f32 = 4.0;
    const GAP: f32 = 2.0;
    let width = ui.available_width().max(80.0);
    let (rect, resp) =
        ui.allocate_exact_size(Vec2::new(width, 22.0), egui::Sense::click_and_drag());
    let span = (max - min).max(1e-6);
    let x_of = |db: f32| rect.left() + ((db - min) / span).clamp(0.0, 1.0) * rect.width();
    let mut changed = false;
    if let Some(pos) = resp.interact_pointer_pos()
        && (resp.dragged() || resp.clicked())
    {
        let v = min + ((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0) * span;
        let v = (v * 2.0).round() / 2.0; // 0.5 dB steps
        if v != *value {
            *value = v;
            changed = true;
        }
    }
    let thr_x = x_of(*value);
    let p = ui.painter();
    p.rect_filled(rect, 4.0, theme::LED_OFF);
    let bar = rect.shrink2(Vec2::new(0.0, 5.0));
    let n = ((bar.width() + GAP) / (SEG + GAP)).floor().max(1.0) as usize;
    let lit_x = if level_db.is_finite() {
        x_of(level_db)
    } else {
        rect.left()
    };
    for i in 0..n {
        let x = bar.left() + i as f32 * (SEG + GAP);
        let seg = egui::Rect::from_min_size(egui::pos2(x, bar.top()), Vec2::new(SEG, bar.height()));
        let zone = if x + SEG / 2.0 < thr_x {
            theme::WARN
        } else {
            theme::OK
        };
        let c = if x + SEG / 2.0 <= lit_x {
            zone
        } else {
            theme::LED_OFF.lerp_to_gamma(zone, 0.12)
        };
        p.rect_filled(seg, 1.0, c);
    }
    // threshold handle
    let handle = egui::Rect::from_center_size(
        egui::pos2(thr_x, rect.center().y),
        Vec2::new(4.0, rect.height() + 4.0),
    );
    p.rect_filled(handle, 2.0, theme::TEXT);
    let resp = resp.on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
    resp.widget_info(|| egui::WidgetInfo::slider(true, *value as f64, label));
    (changed, resp.drag_stopped() || resp.clicked())
}

fn status_line(e: &EffectInfo) -> Option<(String, Color32)> {
    match &e.status {
        EffectStatus::Running => None,
        EffectStatus::Starting => Some(("starting…".into(), theme::DIM)),
        EffectStatus::Restarting => Some((
            "restarting — your mic passes through unprocessed".into(),
            theme::WARN,
        )),
        EffectStatus::Failed { reason } => Some((format!("failed: {reason}"), theme::LIVE)),
        EffectStatus::Missing => Some(("plugin not installed".into(), theme::LIVE)),
    }
}

fn pick_row(
    ui: &mut Ui,
    list: &PluginList,
    pick: &PluginPick,
    chosen: &mut Option<Request>,
    install_url: &mut Option<String>,
) {
    let installed = list.installed(&pick.reference);
    ui.push_id(&pick.reference, |ui| {
        egui::Frame::new()
            .fill(theme::CONTROL.gamma_multiply(0.6))
            .corner_radius(8)
            .inner_margin(egui::Margin::same(9))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| match installed {
                    Some(plugin) if plugin.unsupported.is_none() => {
                        if ui
                            .add(egui::Button::new(&pick.name).right_text("Add"))
                            .on_hover_text(&pick.reference)
                            .clicked()
                        {
                            *chosen = Some(Request::AddEffect {
                                plugin: pick.reference.clone(),
                            });
                        }
                        if !pick.presets.is_empty() {
                            ui.menu_button("Presets", |ui| {
                                for preset in &pick.presets {
                                    if ui.button(&preset.name).clicked() {
                                        *chosen = Some(Request::AddEffectWithPreset {
                                            plugin: pick.reference.clone(),
                                            preset: preset.id.clone(),
                                        });
                                        ui.close();
                                    }
                                }
                            });
                        }
                    }
                    _ => {
                        ui.label(RichText::new(&pick.name).strong());
                        if installed.is_none() && !list.scanning && !pick.sources.is_empty() {
                            ui.menu_button("How to install", |ui| {
                                for source in &pick.sources {
                                    if let Some(url) = source.https_url()
                                        && ui
                                            .button(&source.label)
                                            .on_hover_text(url.as_str())
                                            .clicked()
                                    {
                                        *install_url = Some(url.into());
                                        ui.close();
                                    }
                                }
                            });
                        }
                    }
                });
                ui.label(&pick.description);
                let detail = format!("{} · tested {}", pick.publisher, pick.tested_version);
                ui.label(RichText::new(detail).small().color(theme::DIM));
                if let Some(reason) = installed.and_then(|plugin| plugin.unsupported.as_deref()) {
                    ui.label(RichText::new(reason).small().color(theme::WARN));
                } else if installed.is_none() && !list.scanning {
                    let message = if pick.bundled {
                        "Install the bundled effect with Mico, then rescan."
                    } else {
                        "Rescan after installing."
                    };
                    ui.label(RichText::new(message).small().color(theme::DIM));
                }
            });
    });
}

impl MicoApp {
    fn send_param(&mut self, id: &str, key: &str, value: f32, force: bool) {
        let k = (id.to_string(), key.to_string());
        let due = self
            .fx
            .last_sent
            .get(&k)
            .is_none_or(|t| t.elapsed() >= SEND_EVERY);
        if force || due {
            self.fx.last_sent.insert(k, Instant::now());
            self.link.send(Request::SetEffectParam {
                effect: id.to_string(),
                key: key.to_string(),
                value,
            });
        }
    }

    fn effect_input_level(&self, id: &str) -> f32 {
        self.meters
            .effects
            .iter()
            .find(|m| m.id == id)
            .map_or(f32::NEG_INFINITY, |m| m.input_rms)
    }

    fn param_row(&mut self, ui: &mut Ui, e_idx: usize, p_idx: usize) {
        let e = &self.fx.effects[e_idx];
        let id = e.id.clone();
        let p: ParamInfo = e.params[p_idx].clone();
        let mut v = e.values.get(p_idx).copied().unwrap_or(p.default);
        let level = self.effect_input_level(&id);
        let mut changed = false;
        let mut release = false;
        let compact = ui.available_width() < 280.0;
        let label = RichText::new(&p.name).color(theme::DIM);
        if compact {
            ui.label(label.clone());
        }
        ui.horizontal(|ui| {
            if !compact {
                crate::app::field_label(ui, label);
            }
            match (&p.widget, p.kind) {
                (Some(Widget::Threshold), _) => {
                    let value_w = 64.0;
                    let w = (ui.available_width() - value_w - 8.0).max(80.0);
                    ui.allocate_ui(Vec2::new(w, 22.0), |ui| {
                        (changed, release) =
                            threshold_bar(ui, &mut v, p.min, p.max, level, &p.name);
                    });
                    ui.label(RichText::new(format!("{v:+.1} dB")).monospace());
                }
                (_, ParamKind::Toggle) => {
                    let mut on = v >= 0.5;
                    let r = ui.checkbox(&mut on, "");
                    r.widget_info(|| {
                        egui::WidgetInfo::selected(egui::Role::CheckBox, true, on, &p.name)
                    });
                    if r.changed() {
                        v = if on { 1.0 } else { 0.0 };
                        changed = true;
                        release = true;
                    }
                }
                (_, ParamKind::Enum) if !p.choices.is_empty() => {
                    let cur = (v - p.min).round().max(0.0) as usize;
                    egui::ComboBox::from_id_salt(("fx-enum", &id, &p.key))
                        .selected_text(p.choices.get(cur).cloned().unwrap_or_default())
                        .show_ui(ui, |ui| {
                            for (i, c) in p.choices.iter().enumerate() {
                                if ui.selectable_label(i == cur, c).clicked() {
                                    v = p.min + i as f32;
                                    changed = true;
                                    release = true;
                                }
                            }
                        });
                }
                (_, kind) => {
                    ui.spacing_mut().slider_width = (ui.available_width() - 90.0).max(60.0);
                    let mut s = egui::Slider::new(&mut v, p.min..=p.max).trailing_fill(true);
                    if kind == ParamKind::Int || kind == ParamKind::Enum {
                        s = s.integer();
                    }
                    if p.log && p.min > 0.0 {
                        s = s.logarithmic(true);
                    }
                    if !p.unit.is_empty() {
                        s = s.suffix(format!(" {}", p.unit));
                    }
                    let editable_time = p.unit == "ms" && kind == ParamKind::Float;
                    if editable_time {
                        s = s
                            .custom_formatter(|value, _| (value as f32).to_string())
                            .custom_parser(|text| {
                                let text = text.trim();
                                let value: f64 = text
                                    .strip_suffix("ms")
                                    .unwrap_or(text)
                                    .trim()
                                    .parse()
                                    .ok()?;
                                value.is_finite().then_some(value)
                            })
                            .update_while_editing(false);
                    }
                    let mut r = ui.add(s);
                    if editable_time {
                        r = r.on_hover_text("Click the value to type a time in milliseconds");
                    }
                    changed = r.changed();
                    release = r.drag_stopped() || (r.changed() && !r.dragged());
                }
            }
        });
        if changed || release {
            if let Some(x) = self.fx.effects[e_idx].values.get_mut(p_idx) {
                *x = v;
            }
            self.send_param(&id, &p.key, v, release);
        }
    }

    /// Opens the plugin picker (adds to the end of the mic path).
    pub fn open_picker(&mut self) {
        self.fx.picker_open = true;
        self.fx.query.clear();
        self.fx.format = None;
        self.fx.focus_search = true;
        self.link.send(Request::ListPlugins);
    }

    pub(crate) fn set_effect_enabled(&mut self, id: &str, on: bool) {
        if let Some(e) = self.fx.effects.iter_mut().find(|x| x.id == id) {
            e.enabled = on;
        }
        self.link.send(Request::SetEffectEnabled {
            effect: id.to_string(),
            on,
        });
    }

    pub(crate) fn remove_effect(&mut self, id: &str) {
        self.link.send(Request::RemoveEffect {
            effect: id.to_string(),
        });
    }

    /// Where a plugin added from the Workspace goes: the end of the mic path.
    pub fn add_destination(&self) -> String {
        if let Some(cable) = &self.patchbay.insert_on {
            return self.patchbay.destination(cable).map_or_else(
                || "Cable no longer exists".into(),
                |name| format!("Insert on {name}"),
            );
        }
        if let Some(destination) = self.patchbay.workspace_destination() {
            return destination;
        }
        match self.fx.effects.last() {
            Some(e) => format!(
                "Adds after {}, before Mico Mic",
                self.section_title(&crate::desktop::SectionId::Plugin(e.id.clone()))
            ),
            None => "Effects go on your mic. Instruments play in headphones.".to_string(),
        }
    }

    /// Keep the input active while tuning plugins before a call.
    pub(crate) fn mic_test_button(&mut self, ui: &mut Ui) {
        let label = if self.fx.testing {
            "Stop test"
        } else {
            "Test mic"
        };
        if ui
            .add(egui::Button::new(label).selected(self.fx.testing))
            .on_hover_text(
                "Keep the microphone open while you check its level and tune your plugins.",
            )
            .clicked()
        {
            self.fx.testing = !self.fx.testing;
            self.link.send(Request::HoldMic {
                on: self.fx.testing,
            });
        }
    }

    /// A plugin section's body: status, bypass note and the plugin's controls.
    pub(crate) fn plugin_section(&mut self, ui: &mut Ui, effect: &str) {
        self.plugin_controls(ui, effect);
    }

    pub(crate) fn plugin_controls(&mut self, ui: &mut Ui, effect: &str) {
        let Some(i) = self.fx.effects.iter().position(|e| e.id == effect) else {
            ui.label(RichText::new("This plugin was removed.").color(theme::DIM));
            return;
        };
        let e = self.fx.effects[i].clone();
        if let Some((s, c)) = status_line(&e) {
            ui.label(RichText::new(s).size(11.0).color(c));
        }
        if e.native_editor && ui.button("Open editor").clicked() {
            self.link.send(Request::OpenPluginEditor {
                effect: e.id.clone(),
            });
        }
        if e.note_input {
            self.instrument_controls(ui, &e);
        }
        if e.params.is_empty() && !e.native_editor {
            ui.label(RichText::new("This plugin has no controls.").color(theme::DIM));
        }
        ui.push_id(("fx-controls", &e.id), |ui| {
            let mut rows = |ui: &mut Ui| {
                for k in 0..e.params.len() {
                    if i < self.fx.effects.len() {
                        self.param_row(ui, i, k);
                    }
                }
            };
            if e.native_editor && !e.params.is_empty() {
                ui.collapsing("Plugin parameters", rows);
            } else {
                rows(ui);
            }
        });
    }

    fn instrument_controls(&mut self, ui: &mut Ui, effect: &EffectInfo) {
        let running = effect.enabled && effect.status == EffectStatus::Running;
        if !running {
            self.fx.instrument_notes.remove(&effect.id);
        }
        let graph = self.patchbay.graph();
        let source = graph
            .and_then(|graph| graph.node(&effect.id))
            .is_some_and(|node| node.kind.is_plugin_source());
        let has_vocoder = graph.is_some_and(|graph| {
            graph.links_from(&effect.id).any(|link| {
                link.to.port == "carrier"
                    && graph.node(&link.to.node).is_some_and(|node| {
                        matches!(node.kind, mico_graph::NodeKind::Vocoder { .. })
                    })
            })
        });
        if source && !has_vocoder && ui.button("Set up voice vocoder").clicked() {
            self.patchbay.select_vocoder_for = Some(effect.id.clone());
            self.link.send(Request::AddVoiceVocoder {
                effect: effect.id.clone(),
            });
            self.view = crate::shell::View::Routing;
        }
        ui.add_enabled_ui(running, |ui| {
            ui.horizontal(|ui| {
                ui.label(if source { "Carrier note" } else { "MIDI note" });
                let pitch = self
                    .fx
                    .instrument_pitches
                    .entry(effect.id.clone())
                    .or_insert(48);
                let previous = self.fx.instrument_notes.get(&effect.id).copied();
                let note_changed =
                    ui.add(egui::DragValue::new(pitch).range(0..=127).custom_formatter(
                        |value, _| {
                            let names = [
                                "C", "C♯", "D", "D♯", "E", "F", "F♯", "G", "G♯", "A", "A♯", "B",
                            ];
                            let note = value as usize;
                            format!("{}{}", names[note % 12], note as i32 / 12 - 1)
                        },
                    ))
                    .on_hover_text("Drag or use the arrow keys to choose a chromatic note")
                    .changed();
                let play = ui
                    .button(if previous.is_some() {
                        "Release"
                    } else {
                        "Play"
                    })
                    .clicked();
                if (play || note_changed)
                    && let Some(previous) = previous
                {
                    self.fx.instrument_notes.remove(&effect.id);
                    self.link.send(Request::InstrumentNote {
                        effect: effect.id.clone(),
                        pitch: previous,
                        velocity: 0,
                    });
                }
                if (play && previous.is_none()) || (note_changed && previous.is_some() && !play) {
                    self.fx.instrument_notes.insert(effect.id.clone(), *pitch);
                    self.link.send(Request::InstrumentNote {
                        effect: effect.id.clone(),
                        pitch: *pitch,
                        velocity: 100,
                    });
                }
            });
        });
    }

    /// Plugin inspectors: a plugin's controls in their own window.
    pub(crate) fn inspector_windows(&mut self, ctx: &egui::Context) {
        let open: Vec<String> = self.fx.inspectors.iter().cloned().collect();
        for id in open {
            let title = self.section_title(&crate::desktop::SectionId::Plugin(id.clone()));
            let mut close = false;
            let closed = crate::shell::native_window(
                ctx,
                &format!("inspector-{id}"),
                &format!("{title} — Mico"),
                [460.0, 320.0],
                |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&title).size(17.0).strong());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if Icon::Close.button(ui, "Close").clicked() {
                                close = true;
                            }
                        });
                    });
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, true])
                        .show(ui, |ui| self.plugin_controls(ui, &id));
                },
            );
            if closed || close {
                self.fx.inspectors.remove(&id);
            }
        }
    }

    pub(crate) fn plugin_picker(&mut self, ctx: &egui::Context) {
        if !self.fx.picker_open {
            return;
        }
        let mut open = true;
        let mut chosen = None;
        let mut install_url = None;
        let destination = self.add_destination();
        let closed = crate::shell::native_window(
            ctx,
            "picker",
            "Add plugin — Mico",
            [480.0, 560.0],
            |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Add plugin").size(17.0).strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if Icon::Close.button(ui, "Close").clicked() {
                            open = false;
                        }
                    });
                });
                egui::Frame::new()
                    .fill(theme::ACCENT.gamma_multiply(0.10))
                    .stroke(egui::Stroke::new(1.0, theme::ACCENT.gamma_multiply(0.4)))
                    .corner_radius(6)
                    .inner_margin(egui::Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new(&destination).color(theme::TEXT))
                            .on_hover_text(
                                "Choose the plugin to add at this point in the signal path",
                            );
                    });
                ui.horizontal_wrapped(|ui| {
                    ui.add(Icon::Search.image(ui, theme::DIM, 14.0));
                    let search = ui.add(
                        egui::TextEdit::singleline(&mut self.fx.query)
                            .hint_text("Search plugins")
                            .desired_width((ui.available_width() - 148.0).max(86.0)),
                    );
                    search.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::TextInput, true, "Search plugins")
                    });
                    if std::mem::take(&mut self.fx.focus_search) {
                        search.request_focus();
                    }
                    egui::ComboBox::from_id_salt("plugin-format")
                        .selected_text(self.fx.format.map_or("All formats", PluginFormat::label))
                        .width(87.0)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.fx.format, None, "All formats");
                            for format in [
                                PluginFormat::Clap,
                                PluginFormat::Lv2,
                                PluginFormat::Ladspa,
                                PluginFormat::Vst3,
                            ] {
                                ui.selectable_value(
                                    &mut self.fx.format,
                                    Some(format),
                                    format.label(),
                                );
                            }
                        });
                    if Icon::Redo.button(ui, "Rescan").clicked() {
                        self.link.send(Request::RescanPlugins);
                        if let Some(l) = self.fx.plugins.as_mut() {
                            l.scanning = true;
                        }
                    }
                });
                let Some(list) = &self.fx.plugins else {
                    ui.spinner();
                    return;
                };
                if list.scanning {
                    ui.label(RichText::new("Looking for plugins…").color(theme::DIM));
                }
                for (f, why) in &list.unavailable {
                    ui.label(
                        RichText::new(format!("{}: {why}", f.to_uppercase())).color(theme::WARN),
                    );
                }
                let q = self.fx.query.to_lowercase();
                let matches = |text: &str| q.is_empty() || text.to_lowercase().contains(&q);
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let pick_refs: HashSet<_> = list
                        .picks
                        .iter()
                        .map(|pick| pick.reference.as_str())
                        .collect();
                    let mut shown_picks = false;
                    for pick in &list.picks {
                        if self.fx.format.is_some_and(|format| {
                            pick.reference.split_once(':').map(|(prefix, _)| prefix)
                                != Some(format.prefix())
                        }) {
                            continue;
                        }
                        if !matches(&pick.name)
                            && !matches(&pick.publisher)
                            && !matches(&pick.reference)
                            && !list
                                .installed(&pick.reference)
                                .is_some_and(|p| matches(&p.name))
                        {
                            continue;
                        }
                        if !shown_picks {
                            ui.label(theme::caption("Mico Picks").color(theme::ACCENT));
                            shown_picks = true;
                        }
                        pick_row(ui, list, pick, &mut chosen, &mut install_url);
                    }
                    let mut shown_installed = false;
                    for fmt in [
                        PluginFormat::Clap,
                        PluginFormat::Lv2,
                        PluginFormat::Ladspa,
                        PluginFormat::Vst3,
                    ] {
                        if self.fx.format.is_some_and(|filter| filter != fmt) {
                            continue;
                        }
                        let items: Vec<_> = list
                            .plugins
                            .iter()
                            .filter(|p| p.format == fmt)
                            .filter(|p| self.patchbay.insert_on.is_none() || p.audio_inputs > 0)
                            .filter(|p| !pick_refs.contains(p.reference.as_str()))
                            .filter(|p| matches(&p.name))
                            .collect();
                        if items.is_empty() {
                            continue;
                        }
                        if !shown_installed && !list.picks.is_empty() {
                            ui.add_space(5.0);
                            ui.label(theme::caption("Other installed plugins"));
                        }
                        shown_installed = true;
                        ui.add_space(4.0);
                        ui.label(theme::caption(fmt.label()));
                        for p in items {
                            match &p.unsupported {
                                None => {
                                    let r = ui
                                        .add(
                                            egui::Button::new(&p.name).frame(false).right_text(
                                                RichText::new(&p.vendor).color(theme::DIM),
                                            ),
                                        )
                                        .on_hover_text(if p.note_input && p.audio_inputs == 0 {
                                            "Add instrument and monitor it in headphones"
                                        } else {
                                            &p.reference
                                        });
                                    if r.clicked() {
                                        chosen = Some(Request::AddEffect {
                                            plugin: p.reference.clone(),
                                        });
                                    }
                                }
                                Some(why) => {
                                    ui.label(RichText::new(&p.name).color(theme::DIM))
                                        .on_hover_text(format!(
                                            "Mico cannot use this plugin: {why}"
                                        ));
                                }
                            }
                        }
                    }
                    if !shown_picks && !shown_installed && !list.scanning {
                        ui.label(RichText::new("No matching plugins.").color(theme::DIM));
                    }
                });
            },
        );
        if closed {
            open = false;
        }
        if let Some(request) = chosen {
            if let Some(cable) = self.patchbay.insert_on.take() {
                let (plugin, preset) = match request {
                    Request::AddEffect { plugin } => (plugin, None),
                    Request::AddEffectWithPreset { plugin, preset } => (plugin, Some(preset)),
                    _ => unreachable!("picker only adds plugins"),
                };
                let list = self.fx.plugins.as_ref();
                let name = list
                    .and_then(|l| l.installed(&plugin))
                    .map_or(plugin.as_str(), |p| &p.name)
                    .to_owned();
                let params = preset
                    .as_ref()
                    .and_then(|preset| {
                        list?
                            .picks
                            .iter()
                            .find(|p| p.reference == plugin)?
                            .presets
                            .iter()
                            .find(|p| &p.id == preset)
                    })
                    .map(|p| p.values.clone())
                    .unwrap_or_default();
                let sidechain = list
                    .and_then(|l| l.installed(&plugin))
                    .is_some_and(|info| info.sidechain_inputs > 0);
                if let Err(e) = self
                    .patchbay
                    .insert(&cable, plugin, sidechain, &name, params)
                {
                    self.toast(e);
                }
            } else {
                self.link.send(request);
            }
            open = false;
        }
        if !open {
            self.patchbay.insert_on = None;
        }
        if let Some(url) = install_url {
            match std::process::Command::new("xdg-open").arg(url).spawn() {
                Ok(mut browser) => {
                    std::thread::spawn(move || {
                        let _ = browser.wait();
                    });
                }
                Err(e) => self.toast(format!("Could not open the browser: {e}")),
            }
        }
        self.fx.picker_open = open;
    }
}
