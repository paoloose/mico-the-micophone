//! Plugin controls built from each plugin's description (and the Discord-style threshold
//! bar), shown inside plugin modules and in their own windows, and "Test mic".

use std::collections::{BTreeSet, HashMap};
use std::time::{Duration, Instant};

use egui::{Color32, RichText, Ui, Vec2};
use mico_ipc::{EffectInfo, EffectStatus, ParamInfo, ParamKind, PluginList, Request, Widget};

use crate::app::MicoApp;
use crate::{icons::Icon, theme};

/// How often a dragged control is sent to the daemon.
const SEND_EVERY: Duration = Duration::from_millis(30);

/// Effects state kept by the window.
#[derive(Debug, Default)]
pub struct EffectsState {
    pub effects: Vec<EffectInfo>,
    pub plugins: Option<PluginList>,
    /// "Test mic" is on (this window holds the mic open).
    pub testing: bool,
    /// Effects whose controls are open in their own window.
    pub inspectors: BTreeSet<String>,
    last_sent: HashMap<(String, String), Instant>,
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

/// Above this many controls, a plugin's controls start folded.
const MANY_PARAMS: usize = 64;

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
        // a control an LFO or Follower moves is theirs: locked, showing the moving value
        let moved = self.moved_by(&id, &p.key);
        if let Some(m) = &moved
            && let Some(live) = self.meters.modulators.get(&m.id)
        {
            v = live.value;
        }
        let hinted = self.patch.hint_param_shown.as_ref() == Some(&(id.clone(), p.key.clone()));
        let label = RichText::new(&p.name).color(theme::DIM);
        if compact {
            ui.label(label.clone());
        }
        let row = ui.horizontal(|ui| {
            if !compact {
                crate::app::field_label(ui, label);
            }
            if moved.is_some() {
                ui.disable();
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
                    // a typed value may go past the slider's end, up to the real maximum
                    let end = p.slider_max.unwrap_or(p.max).clamp(p.min, p.max);
                    let mut s = egui::Slider::new(&mut v, p.min..=end)
                        .trailing_fill(true)
                        .clamping(egui::SliderClamping::Never);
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
                    v = v.clamp(p.min, p.max);
                    changed = r.changed();
                    release = r.drag_stopped() || (r.changed() && !r.dragged());
                }
            }
        });
        if hinted {
            ui.painter().rect_stroke(
                row.response.rect.expand(2.0),
                theme::RADIUS,
                egui::Stroke::new(2.0, theme::ACCENT),
                egui::StrokeKind::Outside,
            );
        }
        if let Some(m) = &moved {
            let name = self.title(m);
            let r = ui
                .add(
                    egui::Label::new(
                        RichText::new(format!("moved by {name}"))
                            .size(11.0)
                            .color(theme::Category::Utilities.color()),
                    )
                    .sense(egui::Sense::click()),
                )
                .on_hover_text(format!(
                    "{name} moves this control; turn it off or point it elsewhere to set it \
                     by hand. Click to select {name}."
                ));
            if r.clicked() {
                self.patch.selected = [m.id.clone()].into();
            }
            return;
        }
        if changed || release {
            if let Some(x) = self.fx.effects[e_idx].values.get_mut(p_idx) {
                *x = v;
            }
            self.send_param(&id, &p.key, v, release);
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
            // a plugin with hundreds of controls (Vital) keeps them folded; the rest show
            // them in the module
            if e.params.len() > MANY_PARAMS {
                ui.collapsing(format!("Plugin parameters ({})", e.params.len()), rows);
            } else {
                rows(ui);
            }
        });
    }

    fn instrument_controls(&mut self, ui: &mut Ui, effect: &EffectInfo) {
        let running = effect.enabled && effect.status == EffectStatus::Running;
        let graph = self.patch.graph();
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
            self.link.send(Request::AddVoiceVocoder {
                effect: effect.id.clone(),
            });
            self.view = crate::shell::View::Patch;
        }
        ui.add_enabled_ui(running, |ui| {
            ui.horizontal(|ui| {
                ui.label(if source { "Carrier note" } else { "MIDI note" });
                let pitch = self
                    .fx
                    .instrument_pitches
                    .entry(effect.id.clone())
                    .or_insert(48);
                // what the daemon says is held: a release from a Keyboard, a restart or a
                // sound that ended shows here too
                let previous = effect.held_notes.first().copied();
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
                    self.link.send(Request::InstrumentNote {
                        effect: effect.id.clone(),
                        pitch: previous,
                        velocity: 0,
                    });
                }
                if (play && previous.is_none()) || (note_changed && previous.is_some() && !play) {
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
            let title = self
                .patch
                .graph()
                .and_then(|g| g.node(&id))
                .map_or_else(|| id.clone(), |n| n.title().to_string());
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
}
