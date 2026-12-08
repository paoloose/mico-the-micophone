//! LFO and Envelope Follower modules: what they move (a plugin control and its range) and how
//! (rate and shape, or attack and release). The daemon runs them; a dotted line on the canvas
//! shows the module they move.

use egui::{Color32, Stroke, Ui, pos2};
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
        egui::ComboBox::from_id_salt(("mod-plugin", &node.id))
            .selected_text(current)
            .width(ui.available_width() - 8.0)
            .show_ui(ui, |ui| {
                for (id, name) in &plugins {
                    if ui
                        .selectable_label(target.target_node.as_deref() == Some(id), name)
                        .clicked()
                    {
                        picked.target_node = Some(id.clone());
                        picked.target_param = None;
                    }
                }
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
            egui::ComboBox::from_id_salt(("mod-param", &node.id))
                .selected_text(param.map_or("Choose a control", |p| p.name.as_str()))
                .width(ui.available_width() - 8.0)
                .show_ui(ui, |ui| {
                    for p in &params {
                        if ui
                            .selectable_label(Some(&p.key) == target.target_param.as_ref(), &p.name)
                            .clicked()
                        {
                            picked.target_param = Some(p.key.clone());
                            picked.min = p.min;
                            picked.max = p.max;
                        }
                    }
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
        match &mut kind {
            NodeKind::Lfo { rate_hz, .. } => {
                responses.push(
                    ValueBar::new("Rate", rate_hz, 0.05, 20.0)
                        .unit("Hz")
                        .default_value(1.0)
                        .color(color)
                        .show(ui),
                );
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
