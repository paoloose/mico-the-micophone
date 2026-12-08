//! LFO and Envelope Follower modules: what they move (a plugin control and its range) and how
//! (rate, shape, phase and skew, or attack and release). The daemon runs them; a dotted line
//! on the canvas shows the module they move, and the control they move is locked in its
//! plugin (it shows the moving value).
//!
//! The curve shows one cycle between From (bottom line) and To (top line): drag a line to
//! move it, drag the turning point sideways to skew the wave, Shift+drag sideways to shift
//! its phase. Hovering a plugin or control in the pickers rings its module on the canvas.

use egui::{Color32, Pos2, Rect, Sense, Stroke, Ui, pos2, vec2};
use mico_graph::{Graph, LfoShape, ModTarget, Node, NodeKind};

use crate::app::MicoApp;
use crate::theme::{self, Category};
use crate::widgets::ValueBar;

impl MicoApp {
    pub(crate) fn modulator_body(&mut self, ui: &mut Ui, graph: &Graph, node: &Node) {
        let color = Category::Utilities.color();
        let Some(target) = node.kind.mod_target().cloned() else {
            return;
        };
        // what it moves: a plugin, then one of its controls
        let plugins: Vec<(String, String)> = graph
            .plugins()
            .map(|n| (n.id.clone(), self.title(n)))
            .collect();
        let mut picked = target.clone();
        let current = target
            .target_node
            .as_deref()
            .and_then(|id| plugins.iter().find(|p| p.0 == id))
            .map_or("Choose a plugin".to_string(), |p| p.1.clone());
        let picker = egui::ComboBox::from_id_salt(("mod-plugin", &node.id))
            .selected_text(current)
            .width(ui.available_width() - 8.0)
            .show_ui(ui, |ui| {
                for (id, name) in &plugins {
                    let r = ui.selectable_label(target.target_node.as_deref() == Some(id), name);
                    if r.hovered() {
                        // ring the module about to be picked
                        self.patch.hint = Some(id.clone());
                    }
                    if r.clicked() {
                        picked.target_node = Some(id.clone());
                        picked.target_param = None;
                    }
                }
            });
        let title = self.title(node);
        ui.ctx().accesskit_node_builder(picker.response.id, |n| {
            n.set_label(format!("{title} plugin"));
        });
        let params = target
            .target_node
            .as_deref()
            .and_then(|id| self.fx.effects.iter().find(|e| e.id == id))
            .map(|e| e.params.clone())
            .unwrap_or_default();
        let param = target
            .target_param
            .as_deref()
            .and_then(|k| params.iter().find(|p| p.key == k));
        if target.target_node.is_some() {
            let picker = egui::ComboBox::from_id_salt(("mod-param", &node.id))
                .selected_text(param.map_or("Choose a control", |p| p.name.as_str()))
                .width(ui.available_width() - 8.0)
                .show_ui(ui, |ui| {
                    for p in &params {
                        let r = ui.selectable_label(
                            Some(&p.key) == target.target_param.as_ref(),
                            &p.name,
                        );
                        if r.hovered()
                            && let Some(node) = &target.target_node
                        {
                            self.patch.hint = Some(node.clone());
                            self.patch.hint_param = Some((node.clone(), p.key.clone()));
                        }
                        if r.clicked() {
                            picked.target_param = Some(p.key.clone());
                            picked.min = p.min;
                            picked.max = p.max;
                        }
                    }
                });
            ui.ctx().accesskit_node_builder(picker.response.id, |n| {
                n.set_label(format!("{title} control"));
            });
        }
        let mut kind = node.kind.clone();
        let mut shape_picked = None;
        if let NodeKind::Lfo { shape, .. } = &node.kind {
            ui.horizontal(|ui| {
                for s in LfoShape::ALL {
                    if ui.selectable_label(*shape == s, s.label()).clicked() && *shape != s {
                        shape_picked = Some(s);
                    }
                }
            });
        }
        if picked != target || shape_picked.is_some() {
            if let Some(t) = kind.mod_target_mut() {
                *t = picked;
            }
            if let (NodeKind::Lfo { shape, .. }, Some(s)) = (&mut kind, shape_picked) {
                *shape = s;
            }
            let id = node.id.clone();
            if let Some(req) = self.patch.edit(|g| {
                if let Some(n) = g.node_mut(&id) {
                    n.kind = kind;
                }
            }) {
                self.send(Some(req));
            }
            return;
        }

        // how: value bars, previewed while dragged and sent when let go
        let (lo, hi) = param.map_or((0.0, 1.0), |p| (p.min.min(p.max), p.max.max(p.min)));
        let mut t: ModTarget = target.clone();
        let mut responses = Vec::new();
        let mut kind = node.kind.clone();
        let live = self.meters.modulators.get(&node.id).copied();
        if param.is_some() {
            let wave = match &kind {
                NodeKind::Lfo {
                    shape, phase, skew, ..
                } => Some((*shape, *phase, *skew)),
                _ => None,
            };
            let mut curve = Curve {
                wave,
                from: t.min,
                to: t.max,
                lo,
                hi,
                live: live.filter(|_| node.enabled),
                color,
            };
            let r = ui
                .push_id(("mod-curve", &node.id), |ui| curve.show(ui))
                .inner;
            let name = format!("{} curve", self.title(node));
            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Canvas, true, &name));
            t.min = curve.from;
            t.max = curve.to;
            if let (NodeKind::Lfo { phase, skew, .. }, Some((_, p, k))) = (&mut kind, curve.wave) {
                *phase = p;
                *skew = k;
            }
            responses.push(r);
        }
        match &mut kind {
            NodeKind::Lfo {
                rate_hz,
                phase,
                skew,
                ..
            } => {
                responses.push(
                    ValueBar::new("Rate", rate_hz, 0.05, 20.0)
                        .unit("Hz")
                        .default_value(1.0)
                        .color(color)
                        .show(ui),
                );
                let mut deg = *phase * 360.0;
                responses.push(
                    ValueBar::new("Phase", &mut deg, 0.0, 360.0)
                        .integer()
                        .unit("°")
                        .default_value(0.0)
                        .color(color)
                        .show(ui),
                );
                *phase = (deg / 360.0).clamp(0.0, 1.0);
                let mut pct = *skew * 100.0;
                responses.push(
                    ValueBar::new("Skew", &mut pct, 0.0, 100.0)
                        .integer()
                        .unit("%")
                        .default_value(50.0)
                        .color(color)
                        .show(ui),
                );
                *skew = (pct / 100.0).clamp(0.0, 1.0);
            }
            NodeKind::Follower {
                attack_ms,
                release_ms,
                ..
            } => {
                responses.push(
                    ValueBar::new("Attack", attack_ms, 1.0, 1000.0)
                        .unit("ms")
                        .default_value(10.0)
                        .color(color)
                        .show(ui),
                );
                responses.push(
                    ValueBar::new("Release", release_ms, 1.0, 3000.0)
                        .unit("ms")
                        .default_value(200.0)
                        .color(color)
                        .show(ui),
                );
            }
            _ => {}
        }
        if param.is_some() {
            responses.push(
                ValueBar::new("From", &mut t.min, lo, hi)
                    .color(color)
                    .show(ui),
            );
            responses.push(
                ValueBar::new("To", &mut t.max, lo, hi)
                    .color(color)
                    .show(ui),
            );
        }
        if let Some(target) = kind.mod_target_mut() {
            *target = t;
        }
        let started = responses
            .iter()
            .any(|r| r.drag_started() || (r.changed() && !r.dragged()));
        let ended = responses
            .iter()
            .any(|r| r.drag_stopped() || (r.changed() && !r.dragged()));
        if started {
            self.patch.cable_drag_base = self.patch.graph().cloned();
        }
        if kind != node.kind {
            let id = node.id.clone();
            self.patch.preview(|g| {
                if let Some(n) = g.node_mut(&id) {
                    n.kind = kind;
                }
            });
        }
        if ended && let Some(before) = self.patch.cable_drag_base.take() {
            let req = self.patch.commit(before);
            self.send(req);
        }
        if matches!(node.kind, NodeKind::Follower { .. }) {
            self.port_meter(ui, graph, node, "in", false, "input");
        }
    }

    /// Which enabled modulator moves control `key` of plugin `node`, if any.
    pub(crate) fn moved_by(&self, node: &str, key: &str) -> Option<Node> {
        self.patch.graph()?.nodes.iter().find_map(|n| {
            let t = n.kind.mod_target()?;
            (n.enabled
                && t.target_node.as_deref() == Some(node)
                && t.target_param.as_deref() == Some(key))
            .then(|| n.clone())
        })
    }

    /// A ring around the module a picker is about to choose.
    pub(crate) fn paint_hint(&self, ui: &Ui) {
        let Some(r) = self
            .patch
            .hint
            .as_ref()
            .and_then(|id| self.patch.rects.get(id))
        else {
            return;
        };
        let p = ui.painter();
        p.rect_stroke(
            r.expand(5.0),
            theme::RADIUS + 5,
            Stroke::new(2.5, theme::ACCENT),
            egui::StrokeKind::Middle,
        );
    }

    /// Dotted lines from each modulator to the module it moves.
    pub(crate) fn paint_mod_links(&self, ui: &Ui, graph: &Graph) {
        for n in &graph.nodes {
            let Some(target) = n.kind.mod_target().and_then(|t| t.target_node.as_deref()) else {
                continue;
            };
            let (Some(a), Some(b)) = (self.patch.rects.get(&n.id), self.patch.rects.get(target))
            else {
                continue;
            };
            let from = a.center();
            let to = pos2(b.center().x, b.top());
            let color = Color32::from_rgba_unmultiplied(138, 111, 209, 160);
            let steps = ((to - from).length() / 8.0).max(1.0) as usize;
            for i in (0..steps).step_by(2) {
                let p = from + (to - from) * (i as f32 / steps as f32);
                let q = from + (to - from) * ((i + 1) as f32 / steps as f32);
                ui.painter().line_segment([p, q], Stroke::new(1.5, color));
            }
            ui.painter()
                .circle_filled(to, 3.0, theme::mix(color, Color32::WHITE, 0.2));
        }
    }
}

/// One cycle of a modulator between its From and To, drawn over its control's range and
/// edited by dragging (see the module docs).
struct Curve {
    /// Shape, phase and skew of an LFO; a Follower has no wave.
    wave: Option<(LfoShape, f32, f32)>,
    from: f32,
    to: f32,
    lo: f32,
    hi: f32,
    live: Option<mico_ipc::ModulatorMeter>,
    color: Color32,
}

#[derive(Clone, Copy, PartialEq)]
enum Grip {
    From,
    To,
    Turn,
    Phase,
}

impl Curve {
    fn show(&mut self, ui: &mut Ui) -> egui::Response {
        let (rect, mut r) =
            ui.allocate_exact_size(vec2(ui.available_width(), 76.0), Sense::click_and_drag());
        let plot = rect.shrink2(vec2(6.0, 8.0));
        let span = (self.hi - self.lo).max(1e-6);
        let y_of = |v: f32| plot.bottom() - ((v - self.lo) / span).clamp(0.0, 1.0) * plot.height();
        let v_of = |y: f32| self.lo + ((plot.bottom() - y) / plot.height()).clamp(0.0, 1.0) * span;
        // where the wave turns, on screen
        let turn_x = self
            .wave
            .map(|(_, phase, skew)| plot.left() + (skew - phase).rem_euclid(1.0) * plot.width());
        let grip_id = r.id.with("grip");
        if r.drag_started()
            && let Some(p) = r.interact_pointer_pos()
        {
            let shift = ui.input(|i| i.modifiers.shift);
            let grip = if shift && self.wave.is_some() {
                Grip::Phase
            } else if turn_x.is_some_and(|x| (p.x - x).abs() < 8.0)
                && (p.y - y_of(self.to))
                    .abs()
                    .min((p.y - y_of(self.from)).abs())
                    > 8.0
            {
                Grip::Turn
            } else if (p.y - y_of(self.to)).abs() <= (p.y - y_of(self.from)).abs() {
                Grip::To
            } else {
                Grip::From
            };
            ui.data_mut(|d| d.insert_temp(grip_id, grip));
        }
        let grip: Option<Grip> = ui.data(|d| d.get_temp(grip_id));
        if r.dragged()
            && let (Some(grip), Some(p)) = (grip, r.interact_pointer_pos())
        {
            match grip {
                Grip::To => self.to = v_of(p.y),
                Grip::From => self.from = v_of(p.y),
                Grip::Turn => {
                    if let Some((_, phase, skew)) = &mut self.wave {
                        let x = ((p.x - plot.left()) / plot.width()).clamp(0.0, 1.0);
                        *skew = ((x + *phase).rem_euclid(1.0)).clamp(0.02, 0.98);
                    }
                }
                Grip::Phase => {
                    if let Some((_, phase, _)) = &mut self.wave {
                        *phase = (*phase - r.drag_delta().x / plot.width()).rem_euclid(1.0);
                    }
                }
            }
            r.mark_changed();
        }
        if r.drag_stopped() {
            ui.data_mut(|d| d.remove::<Grip>(grip_id));
        }
        let hover_grip = r.hover_pos().map(|p| {
            if turn_x.is_some_and(|x| (p.x - x).abs() < 8.0) {
                egui::CursorIcon::ResizeHorizontal
            } else {
                egui::CursorIcon::ResizeVertical
            }
        });
        let r = match hover_grip {
            Some(c) => r.on_hover_cursor(c),
            None => r,
        };

        let p = ui.painter_at(rect);
        p.rect_filled(rect, theme::RADIUS, theme::CANVAS);
        let (y_to, y_from) = (y_of(self.to), y_of(self.from));
        p.rect_filled(
            Rect::from_x_y_ranges(plot.x_range(), y_to.min(y_from)..=y_to.max(y_from)),
            0.0,
            theme::mix(theme::CANVAS, self.color, 0.12),
        );
        for (y, name) in [(y_to, "To"), (y_from, "From")] {
            p.line_segment(
                [pos2(plot.left(), y), pos2(plot.right(), y)],
                Stroke::new(1.0, theme::mix(theme::LINE, self.color, 0.5)),
            );
            p.text(
                pos2(plot.right() - 2.0, y),
                egui::Align2::RIGHT_BOTTOM,
                name,
                egui::FontId::proportional(9.0),
                theme::DIM,
            );
        }
        let value_at = |x: f32| -> f32 {
            match self.wave {
                Some((shape, phase, skew)) => {
                    let w = shape.skewed(f64::from(x + phase), f64::from(skew)) as f32;
                    self.from + (self.to - self.from) * w
                }
                None => self.from + (self.to - self.from) * x,
            }
        };
        let pts: Vec<Pos2> = (0..=96)
            .map(|i| {
                let x = i as f32 / 96.0;
                pos2(plot.left() + x * plot.width(), y_of(value_at(x)))
            })
            .collect();
        p.add(egui::Shape::line(pts, Stroke::new(2.0, self.color)));
        if let Some(x) = turn_x {
            let at = pos2(x, y_of(value_at((x - plot.left()) / plot.width())));
            p.circle_filled(at, 4.0, theme::TEXT);
            p.circle_stroke(at, 4.0, Stroke::new(1.0, self.color));
        }
        if let Some(live) = self.live {
            let x = match self.wave {
                Some((_, phase, _)) => (live.phase - phase).rem_euclid(1.0),
                None => live.phase,
            };
            let at = pos2(plot.left() + x * plot.width(), y_of(live.value));
            p.circle_filled(at, 3.5, theme::ACCENT);
            ui.ctx().request_repaint();
        }
        r.on_hover_text(
            "Drag the To or From line to set the range; drag the white point sideways to skew \
             the wave; Shift+drag sideways to shift its phase",
        )
    }
}
