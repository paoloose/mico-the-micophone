//! The Patch canvas: pan (middle mouse, Space + drag or scroll), zoom (Ctrl + scroll or
//! pinch, around the pointer), lasso and Shift-click selection, modules moved by their title
//! bar (dropping an unconnected one on a cable inserts it), cables dragged from port to port
//! (or onto empty space, which opens the add menu), and the keyboard: arrows move the
//! selection, Delete, Ctrl+D, Ctrl+Z / Ctrl+Shift+Z, Home to see everything, and typing to
//! add a module.

use std::collections::{BTreeSet, HashMap};

use egui::emath::TSTransform;
use egui::{Color32, Pos2, Rect, Sense, Stroke, Ui, UiBuilder, Vec2, pos2, vec2};
use mico_graph::{Endpoint, Graph, NodeKind};

use super::{PORT_STEP, Spawn, Wire, layout, port_offset, width_of};
use crate::app::MicoApp;
use crate::desktop::NodePos;
use crate::theme;

/// A port drawn this frame: where it is and which way it faces.
#[derive(Debug, Clone)]
struct Port {
    end: Endpoint,
    output: bool,
    center: Pos2,
    kind: mico_graph::Group,
    /// Carries notes (to an instrument) rather than sound.
    notes: bool,
}

const PORT_R: f32 = 5.0;

fn bezier(a: Pos2, b: Pos2) -> [Pos2; 4] {
    let dx = ((b.x - a.x).abs() * 0.5).max(40.0);
    [a, a + vec2(dx, 0.0), b - vec2(dx, 0.0), b]
}

fn bezier_point(p: &[Pos2; 4], t: f32) -> Pos2 {
    let u = 1.0 - t;
    let w = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
    pos2(
        p.iter().zip(w).map(|(p, w)| p.x * w).sum(),
        p.iter().zip(w).map(|(p, w)| p.y * w).sum(),
    )
}

/// How close (screen points) a click must be to a cable to pick it.
const CABLE_PICK: f32 = 12.0;

fn distance_to_bezier(p: &[Pos2; 4], q: Pos2) -> f32 {
    (0..=24)
        .map(|i| bezier_point(p, i as f32 / 24.0).distance(q))
        .fold(f32::INFINITY, f32::min)
}

/// A readable name for a port, for screen readers and tests.
pub(crate) fn port_name(title: &str, port: &str, output: bool) -> String {
    let side = if output { "output" } else { "input" };
    match port {
        "in" | "out" => format!("{title} {side}"),
        other => format!("{title} {other} {side}"),
    }
}

impl MicoApp {
    /// The Patch tab.
    pub(crate) fn patch_view(&mut self, ui: &mut Ui) {
        let Some(graph) = self.patch.graph().cloned() else {
            ui.centered_and_justified(|ui| {
                ui.label(egui::RichText::new("Loading the patch…").color(theme::DIM));
            });
            return;
        };
        let positions = layout(&graph, &self.desktop.routing);
        self.patch.positions = positions.clone();
        // hints last one frame: whatever hovers a picker this frame sets them again
        self.patch.hint = None;
        self.patch.hint_param_shown = self.patch.hint_param.take();

        let mut view = self.patch.view;
        let space = ui.input(|i| i.key_down(egui::Key::Space)) && !ui.ctx().text_edit_focused();
        let canvas_rect = ui.available_rect_before_wrap();
        ui.painter().rect_filled(canvas_rect, 0.0, theme::CANVAS);
        let scene = egui::Scene::new()
            .zoom_range(0.25..=2.0)
            .drag_pan_buttons(egui::containers::DragPanButtons::MIDDLE)
            .sense(Sense::click_and_drag());
        let mut to_screen = TSTransform::IDENTITY;
        let mut ports: Vec<Port> = Vec::new();
        let mut background = None;
        let response = scene.show(ui, &mut view, |ui| {
            to_screen = ui
                .ctx()
                .layer_transform_to_global(ui.layer_id())
                .unwrap_or_default();
            self.paint_grid(ui);
            ports = self.cables_and_ports_layout(&graph, &positions);
            let hover = ui
                .input(|i| i.pointer.hover_pos())
                .map(|p| to_screen.inverse() * p)
                .filter(|c| !self.patch.rects.values().any(|r| r.contains(*c)));
            self.patch.hover_cable = hover
                .filter(|_| self.patch.wire.is_none() && self.patch.lasso.is_none())
                .and_then(|c| self.cable_near(&graph, &ports, c, to_screen.scaling));
            if self.patch.hover_cable.is_some() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            self.paint_cables(ui, &graph, &ports);
            self.paint_mod_links(ui, &graph);
            for node in &graph.nodes {
                if let Some(p) = positions.get(&node.id) {
                    self.module(ui, &graph, node, *p);
                }
            }
            self.paint_hint(ui);
            self.port_widgets(ui, &graph, &ports);
            self.selected_cable_controls(ui, &graph, &ports);
            self.paint_wire(ui, &ports);
            if let Some((a, b)) = self.patch.lasso {
                let r = Rect::from_two_pos(a, b);
                ui.painter()
                    .rect_filled(r, 0.0, theme::ACCENT.gamma_multiply(0.08));
                ui.painter().rect_stroke(
                    r,
                    0.0,
                    Stroke::new(1.0, theme::ACCENT.gamma_multiply(0.6)),
                    egui::StrokeKind::Inside,
                );
            }
            background = Some(ui.response());
        });
        let bg = response.response;
        // after the modules, so a focused control gets its keys first
        self.patch_shortcuts(ui, &graph, &positions);
        let pointer = ui.input(|i| i.pointer.interact_pos());
        self.patch.to_screen = to_screen;
        let to_canvas = to_screen.inverse();

        // Space + drag pans like the middle mouse button
        if space && bg.dragged_by(egui::PointerButton::Primary) {
            view = view.translate(-bg.drag_delta());
        } else if bg.drag_started_by(egui::PointerButton::Primary) {
            if let Some(p) = pointer {
                let c = to_canvas * p;
                self.patch.lasso = Some((c, c));
            }
        } else if bg.dragged_by(egui::PointerButton::Primary)
            && let (Some((a, _)), Some(p)) = (self.patch.lasso, pointer)
        {
            self.patch.lasso = Some((a, to_canvas * p));
        }
        if bg.drag_stopped()
            && let Some((a, b)) = self.patch.lasso.take()
        {
            let area = Rect::from_two_pos(a, b);
            let add = ui.input(|i| i.modifiers.shift);
            if !add {
                self.patch.selected.clear();
            }
            for (id, r) in &self.patch.rects {
                if area.intersects(*r) {
                    self.patch.selected.insert(id.clone());
                }
            }
        }
        if bg.clicked()
            && let Some(p) = pointer
        {
            let c = to_canvas * p;
            // a click near a cable selects it
            self.patch.cable = self.cable_near(&graph, &ports, c, to_screen.scaling);
            self.patch.selected.clear();
            if self.patch.wire.is_some() {
                self.patch.wire = None;
            }
        }
        if bg.secondary_clicked()
            && let Some(p) = pointer
        {
            self.open_spawn(Spawn::new(to_canvas * p, p));
        }
        // a cable dropped on empty space: add something there and connect it
        if let Some(wire) = self.patch.wire.clone()
            && ui.input(|i| i.pointer.any_released())
            && self.patch.wire_dragging
        {
            self.patch.wire_dragging = false;
            if let Some(p) = pointer {
                let c = to_canvas * p;
                match ports.iter().find(|q| q.center.distance(c) < PORT_R * 2.5) {
                    Some(target) => self.connect_ports(&wire, target.end.clone(), target.output),
                    None if canvas_rect.contains(p) => {
                        let mut spawn = Spawn::new(c, p);
                        spawn.wire = Some(wire);
                        self.open_spawn(spawn);
                    }
                    None => {}
                }
            }
            self.patch.wire = None;
        }
        let _ = background;
        if let Some(center) = self.minimap(ui, &graph, canvas_rect, view) {
            view = view.translate(center - view.center());
        }
        if view != self.patch.view {
            self.patch.view = view;
            if ui.input(|i| !i.pointer.any_down()) {
                self.desktop.patch_view = Some([view.min.x, view.min.y, view.max.x, view.max.y]);
                self.save_desktop();
            }
        }
        // keep the module rectangles of nodes that still exist
        self.patch.rects.retain(|id, _| graph.node(id).is_some());
        self.patch_help(ui, canvas_rect);
    }

    /// A map of the whole patch in the corner, shown while some module is out of view.
    /// Click or drag on it to look there. Returns the canvas point to center the view on.
    fn minimap(&self, ui: &mut Ui, graph: &Graph, canvas: Rect, view: Rect) -> Option<Pos2> {
        let modules: Vec<(Rect, Color32)> = self
            .patch
            .rects
            .iter()
            .filter_map(|(id, r)| {
                let node = graph.node(id)?;
                Some((*r, theme::Category::from(node.kind.group()).color()))
            })
            .collect();
        if modules.iter().all(|(r, _)| view.contains_rect(*r)) {
            return None;
        }
        let world = modules
            .iter()
            .fold(view, |acc, (r, _)| acc.union(*r))
            .expand(40.0);
        let size =
            vec2(180.0, 180.0 * world.height() / world.width().max(1.0)).min(vec2(180.0, 120.0));
        let scale = (size.x / world.width()).min(size.y / world.height());
        let map = Rect::from_min_size(
            canvas.right_bottom() - size - vec2(12.0, 12.0),
            world.size() * scale,
        );
        let to_map = |p: Pos2| map.min + (p - world.min) * scale;
        // its own layer, above the modules
        egui::Area::new(ui.scope_id().with("minimap"))
            .fixed_pos(map.min)
            .show(ui.ctx(), |ui| {
                let (_, r) = ui.allocate_exact_size(map.size(), Sense::click_and_drag());
                r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, true, "Minimap"));
                let p = ui.painter();
                p.rect_filled(
                    map.expand(4.0),
                    theme::RADIUS,
                    theme::BG.gamma_multiply(0.92),
                );
                p.rect_stroke(
                    map.expand(4.0),
                    theme::RADIUS,
                    Stroke::new(1.0, theme::LINE),
                    egui::StrokeKind::Inside,
                );
                for (rect, color) in &modules {
                    p.rect_filled(
                        Rect::from_min_max(to_map(rect.min), to_map(rect.max)),
                        1.0,
                        color.gamma_multiply(0.8),
                    );
                }
                p.rect_stroke(
                    Rect::from_min_max(to_map(view.min), to_map(view.max)).intersect(map),
                    1.0,
                    Stroke::new(1.0, theme::ACCENT),
                    egui::StrokeKind::Inside,
                );
                ((r.clicked() || r.dragged()).then(|| r.interact_pointer_pos()))
                    .flatten()
                    .map(|at| world.min + (at - map.min) / scale)
            })
            .inner
    }

    fn patch_help(&self, ui: &Ui, canvas: Rect) {
        let text = "Right-click or type to add · Drag from a port to connect · Middle mouse or \
                    Space + drag to pan · Ctrl + scroll to zoom · Home to see everything";
        ui.painter().text(
            canvas.left_bottom() + vec2(10.0, -8.0),
            egui::Align2::LEFT_BOTTOM,
            text,
            egui::FontId::proportional(10.5),
            theme::DIM.gamma_multiply(0.8),
        );
    }

    fn paint_grid(&self, ui: &Ui) {
        let r = ui.clip_rect();
        let step = 24.0;
        let painter = ui.painter();
        let (x0, y0) = ((r.left() / step).floor(), (r.top() / step).floor());
        let cols = ((r.width() / step) as i32 + 2).min(400);
        let rows = ((r.height() / step) as i32 + 2).min(400);
        for i in 0..cols {
            for j in 0..rows {
                let p = pos2((x0 + i as f32) * step, (y0 + j as f32) * step);
                painter.circle_filled(p, 1.0, theme::CANVAS_DOT);
            }
        }
    }

    fn cables_and_ports_layout(
        &self,
        graph: &Graph,
        positions: &HashMap<String, Pos2>,
    ) -> Vec<Port> {
        let mut out = Vec::new();
        for n in &graph.nodes {
            let Some(at) = positions.get(&n.id) else {
                continue;
            };
            let w = width_of(&self.desktop.widths, n);
            for (ports, output) in [(n.kind.inputs(), false), (n.kind.outputs(), true)] {
                for p in ports {
                    let off = port_offset(&n.kind, p.name, output, w).unwrap_or_default();
                    out.push(Port {
                        end: Endpoint::new(&n.id, p.name),
                        output,
                        center: *at + off,
                        kind: n.kind.group(),
                        notes: p.channels == 0,
                    });
                }
            }
        }
        out
    }

    /// The cable nearest to canvas point `c`, within [`CABLE_PICK`] screen points.
    fn cable_near(&self, graph: &Graph, ports: &[Port], c: Pos2, zoom: f32) -> Option<String> {
        let reach = CABLE_PICK / zoom.max(0.05);
        graph
            .links
            .iter()
            .filter_map(|l| {
                let a = ports.iter().find(|p| p.output && p.end == l.from)?;
                let b = ports.iter().find(|p| !p.output && p.end == l.to)?;
                let d = distance_to_bezier(&bezier(a.center, b.center), c);
                (d < reach).then(|| (d, l.id.clone()))
            })
            .min_by(|x, y| x.0.total_cmp(&y.0))
            .map(|(_, id)| id)
    }

    fn paint_cables(&self, ui: &Ui, graph: &Graph, ports: &[Port]) {
        let painter = ui.painter();
        for l in &graph.links {
            let (Some(a), Some(b)) = (
                ports.iter().find(|p| p.output && p.end == l.from),
                ports.iter().find(|p| !p.output && p.end == l.to),
            ) else {
                continue;
            };
            // what the cable carries: the source's level after the cable's gain
            let level = self
                .port_level(graph, &l.from, true)
                .map_or(-90.0, |m| m.rms)
                + l.gain_db;
            let lively = if level.is_finite() {
                ((level + 60.0) / 60.0).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let selected = self.patch.cable.as_deref() == Some(&l.id);
            let hovered = self.patch.hover_cable.as_deref() == Some(&l.id);
            let base = crate::theme::Category::from(a.kind).color();
            let color = if selected {
                theme::ACCENT
            } else if !l.gain_db.is_finite() {
                theme::DIM.gamma_multiply(0.5)
            } else {
                theme::mix(theme::mix(theme::CANVAS, base, 0.55), base, lively)
            };
            let width = if selected {
                3.0
            } else {
                1.8 + 1.6 * lively + if hovered { 1.5 } else { 0.0 }
            };
            let color = if hovered && !selected {
                theme::mix(color, Color32::WHITE, 0.3)
            } else {
                color
            };
            let pts = bezier(a.center, b.center);
            if a.notes {
                // notes: a dashed cable in the keyboard's color
                let curve = egui::epaint::CubicBezierShape::from_points_stroke(
                    pts,
                    false,
                    Color32::TRANSPARENT,
                    Stroke::NONE,
                );
                let at: Vec<Pos2> = (0..=48).map(|i| curve.sample(i as f32 / 48.0)).collect();
                let color = if selected { theme::ACCENT } else { base };
                for seg in at.windows(2).step_by(2) {
                    painter.line_segment([seg[0], seg[1]], Stroke::new(2.0, color));
                }
                continue;
            }
            painter.add(egui::epaint::CubicBezierShape::from_points_stroke(
                pts,
                false,
                Color32::TRANSPARENT,
                Stroke::new(width, color),
            ));
        }
    }

    /// The port circles: drag (or click, then click another port) to connect.
    fn port_widgets(&mut self, ui: &mut Ui, graph: &Graph, ports: &[Port]) {
        for p in ports {
            let Some(node) = graph.node(&p.end.node) else {
                continue;
            };
            let rect = Rect::from_center_size(p.center, Vec2::splat(PORT_R * 3.0));
            let id = ui.scope_id().with(("port", &p.end, p.output));
            let r = ui.interact(rect, id, Sense::click_and_drag());
            let name = port_name(&self.title(node), &p.end.port, p.output);
            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &name));
            let color = crate::theme::Category::from(p.kind).color();
            let wired = graph.links.iter().any(|l| {
                if p.output {
                    l.from == p.end
                } else {
                    l.to == p.end
                }
            });
            let active = self.patch.wire.as_ref().is_some_and(|w| w.from == p.end);
            let painter = ui.painter();
            let fill = if wired || active { color } else { theme::CARD };
            let stroke = Stroke::new(if r.hovered() || active { 2.0 } else { 1.2 }, color);
            if p.notes {
                // notes ports are square
                let sq = Rect::from_center_size(p.center, Vec2::splat(PORT_R * 2.0));
                painter.rect_filled(sq, 1.0, fill);
                painter.rect_stroke(sq, 1.0, stroke, egui::StrokeKind::Middle);
            } else {
                painter.circle_filled(p.center, PORT_R, fill);
                painter.circle_stroke(p.center, PORT_R, stroke);
            }
            if r.hovered() {
                let side = if p.output {
                    egui::Align2::LEFT_CENTER
                } else {
                    egui::Align2::RIGHT_CENTER
                };
                let dx = if p.output { 9.0 } else { -9.0 };
                painter.text(
                    p.center + vec2(dx, 0.0),
                    side,
                    &p.end.port,
                    egui::FontId::proportional(10.0),
                    theme::DIM,
                );
            }
            if r.drag_started() {
                self.patch.wire = Some(Wire {
                    from: p.end.clone(),
                    reversed: !p.output,
                });
                self.patch.wire_dragging = true;
            }
            if r.clicked() {
                match self.patch.wire.clone() {
                    Some(w) if w.from != p.end => {
                        self.connect_ports(&w, p.end.clone(), p.output);
                        self.patch.wire = None;
                    }
                    Some(_) => self.patch.wire = None,
                    None => {
                        self.patch.wire = Some(Wire {
                            from: p.end.clone(),
                            reversed: !p.output,
                        })
                    }
                }
            }
            if r.secondary_clicked() {
                // disconnect everything at this port
                let end = p.end.clone();
                let output = p.output;
                if let Some(req) = self.patch.edit(|g| {
                    g.links
                        .retain(|l| if output { l.from != end } else { l.to != end })
                }) {
                    self.link.send(req);
                }
            }
        }
    }

    /// Connects the dragged wire to `target` when it is an end of the other kind.
    fn connect_ports(&mut self, wire: &Wire, target: Endpoint, target_is_output: bool) {
        let (from, to) = match (wire.reversed, target_is_output) {
            (false, false) => (wire.from.clone(), target),
            (true, true) => (target, wire.from.clone()),
            _ => return,
        };
        if from.node == to.node {
            return;
        }
        if let Some(req) = self.patch.edit(|g| {
            g.connect(&from, &to);
            // a loop, or notes into a sound input (or the other way): refuse it here instead
            // of in the daemon
            let mismatch = mico_graph::validate(g)
                .iter()
                .any(|p| p.code == mico_graph::ProblemCode::ChannelMismatch);
            if g.order().is_err() || mismatch {
                g.links.retain(|l| !(l.from == from && l.to == to));
            }
        }) {
            self.link.send(req);
        }
    }

    fn paint_wire(&self, ui: &Ui, ports: &[Port]) {
        let Some(w) = &self.patch.wire else { return };
        let Some(start) = ports
            .iter()
            .find(|p| p.end == w.from && p.output != w.reversed)
        else {
            return;
        };
        let Some(pointer) = ui.ctx().pointer_latest_pos() else {
            return;
        };
        let to_canvas = ui
            .ctx()
            .layer_transform_to_global(ui.layer_id())
            .unwrap_or_default()
            .inverse();
        let end = to_canvas * pointer;
        let (a, b) = if w.reversed {
            (end, start.center)
        } else {
            (start.center, end)
        };
        ui.painter()
            .add(egui::epaint::CubicBezierShape::from_points_stroke(
                bezier(a, b),
                false,
                Color32::TRANSPARENT,
                Stroke::new(2.0, theme::ACCENT),
            ));
    }

    /// A selected cable shows its gain at its middle (drag it; release applies) and can be
    /// removed with Delete or the × next to it.
    fn selected_cable_controls(&mut self, ui: &mut Ui, graph: &Graph, ports: &[Port]) {
        let Some(id) = self.patch.cable.clone() else {
            return;
        };
        let Some(l) = graph.link(&id) else { return };
        let (Some(a), Some(b)) = (
            ports.iter().find(|p| p.output && p.end == l.from),
            ports.iter().find(|p| !p.output && p.end == l.to),
        ) else {
            return;
        };
        let mid = bezier_point(&bezier(a.center, b.center), 0.5);
        let rect = Rect::from_center_size(mid, vec2(170.0, 24.0));
        let mut gain = l.gain_db;
        ui.scope_builder(
            UiBuilder::new().max_rect(rect).id_salt(("cable", &id)),
            |ui| {
                egui::Frame::new()
                    .fill(theme::CARD)
                    .stroke(Stroke::new(1.0, theme::ACCENT))
                    .corner_radius(theme::RADIUS)
                    .inner_margin(3)
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.set_width(160.0);
                            let r = ui
                                .scope(|ui| {
                                    ui.set_width(130.0);
                                    crate::widgets::ValueBar::db(
                                        "Cable gain",
                                        &mut gain,
                                        -60.0,
                                        24.0,
                                    )
                                    .show(ui)
                                })
                                .inner;
                            if r.drag_started() || (r.changed() && !r.dragged()) {
                                self.patch.cable_drag_base = self.patch.graph().cloned();
                            }
                            if r.changed() {
                                let id = id.clone();
                                self.patch.preview(|g| {
                                    if let Some(l) = g.link_mut(&id) {
                                        l.gain_db = gain;
                                    }
                                });
                            }
                            if (r.drag_stopped() || (r.changed() && !r.dragged()))
                                && let Some(before) = self.patch.cable_drag_base.take()
                                && let Some(req) = self.patch.commit(before)
                            {
                                self.link.send(req);
                            }
                            if crate::icons::Icon::Close
                                .button(ui, "Remove cable")
                                .clicked()
                                && let Some(req) =
                                    self.patch.edit(|g| g.links.retain(|x| x.id != id))
                            {
                                self.link.send(req);
                                self.patch.cable = None;
                            }
                        });
                    });
            },
        );
    }

    fn patch_shortcuts(&mut self, ui: &Ui, graph: &Graph, positions: &HashMap<String, Pos2>) {
        if self.patch.spawn.is_some() || ui.ctx().text_edit_focused() {
            return;
        }
        let nudge = ui.input(|i| {
            let step = if i.modifiers.shift { 50.0 } else { 10.0 };
            let mut d = Vec2::ZERO;
            for (key, v) in [
                (egui::Key::ArrowLeft, vec2(-step, 0.0)),
                (egui::Key::ArrowRight, vec2(step, 0.0)),
                (egui::Key::ArrowUp, vec2(0.0, -step)),
                (egui::Key::ArrowDown, vec2(0.0, step)),
            ] {
                if i.key_pressed(key) {
                    d += v;
                }
            }
            d
        });
        if nudge != Vec2::ZERO
            && let Some(first) = self.patch.selected.iter().next().cloned()
        {
            self.move_modules(&first, nudge, positions);
            self.save_desktop();
        }
        let (undo, redo, delete, dup, home, typed, esc) = ui.input(|i| {
            let cmd = i.modifiers.command;
            let typed: String = i
                .events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::Text(t) if !cmd && t != " " => Some(t.clone()),
                    _ => None,
                })
                .collect();
            (
                cmd && !i.modifiers.shift && i.key_pressed(egui::Key::Z),
                cmd && (i.key_pressed(egui::Key::Y)
                    || (i.modifiers.shift && i.key_pressed(egui::Key::Z))),
                i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace),
                cmd && i.key_pressed(egui::Key::D),
                i.key_pressed(egui::Key::Home),
                typed,
                i.key_pressed(egui::Key::Escape),
            )
        });
        if undo || redo {
            for r in self.patch.step(undo) {
                self.link.send(r);
            }
        }
        if esc {
            self.patch.wire = None;
            self.patch.selected.clear();
            self.patch.cable = None;
        }
        if delete {
            self.delete_selection(graph);
        }
        if dup {
            self.duplicate_selection(positions, vec2(30.0, 30.0));
        }
        if home {
            self.fit_patch();
        }
        // letters play a selected Keyboard instead of opening the add menu
        let playing = self.patch.selected.iter().any(|id| {
            graph
                .node(id)
                .is_some_and(|n| n.kind == mico_graph::NodeKind::Keyboard)
        });
        if !typed.is_empty() && !playing && ui.ui_contains_pointer() {
            let pointer = ui
                .input(|i| i.pointer.hover_pos())
                .unwrap_or(ui.max_rect().center());
            let at = self.patch.to_screen.inverse() * pointer;
            let mut spawn = Spawn::new(at, pointer);
            spawn.query = typed;
            self.open_spawn(spawn);
        }
    }

    /// Shows every module.
    pub(crate) fn fit_patch(&mut self) {
        let mut all: Option<Rect> = None;
        for r in self.patch.rects.values() {
            all = Some(all.map_or(*r, |a| a.union(*r)));
        }
        if let Some(r) = all {
            self.patch.view = r.expand(60.0);
        }
    }

    pub(crate) fn delete_selection(&mut self, graph: &Graph) {
        if let Some(id) = self.patch.cable.take() {
            if let Some(req) = self.patch.edit(|g| g.links.retain(|l| l.id != id)) {
                self.link.send(req);
            }
            return;
        }
        let ids: Vec<String> = self
            .patch
            .selected
            .iter()
            .filter(|id| {
                graph
                    .node(id)
                    .is_some_and(|n| !matches!(n.kind, NodeKind::MicoMic { .. }))
            })
            .cloned()
            .collect();
        if ids.is_empty() {
            return;
        }
        if let Some(req) = self.patch.edit(|g| {
            for id in &ids {
                g.remove_node(id);
            }
        }) {
            self.link.send(req);
        }
        self.patch.selected.clear();
    }

    /// Copies the selected modules (and the cables between them) `offset` away, and selects
    /// the copies.
    pub(crate) fn duplicate_selection(&mut self, positions: &HashMap<String, Pos2>, offset: Vec2) {
        let ids: BTreeSet<String> = self.patch.selected.clone();
        if ids.is_empty() {
            return;
        }
        let mut map = Default::default();
        if let Some(req) = self.patch.edit(|g| map = super::duplicate(g, &ids)) {
            self.link.send(req);
        }
        for (old, new) in &map {
            if let Some(p) = positions.get(old) {
                self.desktop.routing.insert(
                    new.clone(),
                    NodePos {
                        x: p.x + offset.x,
                        y: p.y + offset.y,
                    },
                );
            }
        }
        // nothing copied (only Mico Mic selected): keep the selection
        if !map.is_empty() {
            self.patch.selected = map.into_values().collect();
        }
        self.save_desktop();
    }

    /// Moves module `id` (and the rest of the selection with it) by `delta`.
    pub(crate) fn move_modules(
        &mut self,
        id: &str,
        delta: Vec2,
        positions: &HashMap<String, Pos2>,
    ) {
        let ids: Vec<String> = if self.patch.selected.contains(id) {
            self.patch.selected.iter().cloned().collect()
        } else {
            vec![id.to_string()]
        };
        for id in ids {
            // copies made this frame are only in the saved layout so far
            let Some(mut at) = self
                .desktop
                .routing
                .get(&id)
                .copied()
                .or_else(|| positions.get(&id).map(|p| NodePos { x: p.x, y: p.y }))
            else {
                continue;
            };
            at.x += delta.x;
            at.y += delta.y;
            self.desktop.routing.insert(id, at);
        }
    }

    /// A module dropped on a cable goes onto it, when it has an input and an output and no
    /// cables yet.
    pub(crate) fn drop_on_cable(&mut self, graph: &Graph, id: &str) {
        let Some(node) = graph.node(id) else { return };
        if !node.kind.takes_sound()
            || node.kind.outputs().is_empty()
            || graph
                .links
                .iter()
                .any(|l| l.from.node == id || l.to.node == id)
        {
            return;
        }
        let Some(rect) = self.patch.rects.get(id).copied() else {
            return;
        };
        let positions = layout(graph, &self.desktop.routing);
        let ports = self.cables_and_ports_layout(graph, &positions);
        let center = rect.center();
        let target = graph.links.iter().find(|l| {
            let a = ports.iter().find(|p| p.output && p.end == l.from);
            let b = ports.iter().find(|p| !p.output && p.end == l.to);
            match (a, b) {
                (Some(a), Some(b)) => {
                    distance_to_bezier(&bezier(a.center, b.center), center) < rect.height() * 0.5
                }
                _ => false,
            }
        });
        let Some(cable) = target.map(|l| l.id.clone()) else {
            return;
        };
        let node = node.clone();
        if let Some(req) = self.patch.edit(|g| {
            g.remove_node(&node.id);
            let _ = mico_graph::insert_on_link(g, &cable, node);
        }) {
            self.link.send(req);
        }
    }

    /// Ports are spaced `PORT_STEP` apart; how tall the port column of a node is.
    pub(crate) fn ports_height(kind: &NodeKind) -> f32 {
        if super::is_element(kind) {
            return super::ELEMENT;
        }
        let n = kind.inputs().len().max(kind.outputs().len()) as f32;
        super::PORT_TOP + (n - 1.0).max(0.0) * PORT_STEP + 10.0
    }
}
