//! The Effects area of the Microphone card: the chain, generic controls built from each
//! plugin's description, the Discord-style threshold bar, "Test mic" and the plugin picker.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use egui::{Color32, RichText, Ui, Vec2};
use mico_ipc::{
    EffectInfo, EffectStatus, ParamInfo, ParamKind, PluginFormat, PluginList, Request, Widget,
};

use crate::app::MicoApp;
use crate::theme;

/// How often a dragged control is sent to the daemon.
const SEND_EVERY: Duration = Duration::from_millis(30);

/// Effects state kept by the window.
#[derive(Debug, Default)]
pub struct EffectsState {
    pub effects: Vec<EffectInfo>,
    pub plugins: Option<PluginList>,
    pub picker_open: bool,
    pub query: String,
    /// "Test mic" is on (this window holds the mic open).
    pub testing: bool,
    last_sent: HashMap<(String, String), Instant>,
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
        ui.horizontal(|ui| {
            crate::app::field_label(ui, RichText::new(&p.name).color(theme::DIM));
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
                    if ui.checkbox(&mut on, "").changed() {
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
                    let r = ui.add(s);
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

    pub(crate) fn effects_section(&mut self, ui: &mut Ui) {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(theme::caption("Effects"));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Add effect…").clicked() {
                    self.fx.picker_open = true;
                    self.fx.query.clear();
                    self.link.send(Request::ListPlugins);
                }
                let label = if self.fx.testing {
                    "Stop test"
                } else {
                    "Test mic"
                };
                if ui
                    .add(egui::Button::new(label).selected(self.fx.testing))
                    .on_hover_text(
                        "Keep your microphone open to tune the effects before a call. Nobody \
                         hears you unless an app is using Mico Mic.",
                    )
                    .clicked()
                {
                    self.fx.testing = !self.fx.testing;
                    self.link.send(Request::HoldMic {
                        on: self.fx.testing,
                    });
                }
            });
        });
        if self.fx.effects.is_empty() {
            ui.label(
                RichText::new(
                    "No effects. Input Sensitivity silences your mic while you are not talking.",
                )
                .color(theme::DIM),
            );
            return;
        }
        for i in 0..self.fx.effects.len() {
            let e = self.fx.effects[i].clone();
            egui::Frame::new()
                .fill(theme::CONTROL.gamma_multiply(0.6))
                .stroke(egui::Stroke::new(1.0, theme::LINE))
                .corner_radius(8)
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let mut on = e.enabled;
                        if ui
                            .checkbox(&mut on, RichText::new(&e.name).strong())
                            .on_hover_text("Turn this effect on or off")
                            .changed()
                        {
                            self.fx.effects[i].enabled = on;
                            self.link.send(Request::SetEffectEnabled {
                                effect: e.id.clone(),
                                on,
                            });
                        }
                        if let Some((s, c)) = status_line(&e) {
                            ui.label(RichText::new(s).size(11.0).color(c));
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(
                                    egui::Button::new(RichText::new("Remove").color(theme::DIM))
                                        .frame(false),
                                )
                                .clicked()
                            {
                                self.link.send(Request::RemoveEffect {
                                    effect: e.id.clone(),
                                });
                                self.fx.effects.retain(|x| x.id != e.id);
                            }
                        });
                    });
                    if !e.enabled || i >= self.fx.effects.len() {
                        return;
                    }
                    for k in 0..e.params.len() {
                        self.param_row(ui, i, k);
                    }
                });
        }
    }

    pub(crate) fn plugin_picker(&mut self, ctx: &egui::Context) {
        if !self.fx.picker_open {
            return;
        }
        let mut open = true;
        let mut chosen = None;
        egui::Window::new("Add effect")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size([380.0, 420.0])
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.fx.query)
                            .hint_text("Search")
                            .desired_width(ui.available_width() - 90.0),
                    );
                    if ui.button("Rescan").clicked() {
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
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    for fmt in [PluginFormat::Clap, PluginFormat::Lv2, PluginFormat::Ladspa] {
                        let items: Vec<_> = list
                            .plugins
                            .iter()
                            .filter(|p| p.format == fmt)
                            .filter(|p| q.is_empty() || p.name.to_lowercase().contains(&q))
                            .collect();
                        if items.is_empty() {
                            continue;
                        }
                        ui.add_space(4.0);
                        ui.label(theme::caption(fmt.label()));
                        for p in items {
                            match &p.unsupported {
                                None => {
                                    let r =
                                        ui.add(egui::Button::new(&p.name).frame(false).right_text(
                                            RichText::new(&p.vendor).color(theme::DIM),
                                        ))
                                        .on_hover_text(&p.reference);
                                    if r.clicked() {
                                        chosen = Some(p.reference.clone());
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
                    if list.plugins.is_empty() && !list.scanning {
                        ui.label(
                            RichText::new(
                                "No plugins found. Install LV2, LADSPA or CLAP plugins (for \
                                 example noise-suppression-for-voice) and press Rescan.",
                            )
                            .color(theme::DIM),
                        );
                    }
                });
            });
        if let Some(plugin) = chosen {
            self.link.send(Request::AddEffect { plugin });
            open = false;
        }
        self.fx.picker_open = open;
    }
}
