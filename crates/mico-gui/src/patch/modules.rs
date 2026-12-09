//! Modules: a node of the patch drawn on the canvas with its controls inside, like a
//! Bespoke module. The title bar carries the on/off light, the name (double-click to rename),
//! the collapse arrow and a menu; dragging it moves the module (and the rest of the
//! selection).

use egui::{Pos2, Rect, RichText, Sense, Stroke, Ui, UiBuilder, Vec2, vec2};
use mico_graph::{Endpoint, Graph, Node, NodeKind, VocoderSettings};
use mico_ipc::{MeterPair, NodePatch, Request};

use super::{TITLE_H, WIDTH_RANGE, resizable, width_of};
use crate::app::MicoApp;
use crate::icons::Icon;
use crate::theme::{self, Category};
use crate::widgets::{ValueBar, enable_light, meter};

/// A small frameless button drawn by `paint` (the default fonts lack the usual glyphs).
fn glyph_button(
    ui: &mut Ui,
    paint: impl FnOnce(&egui::Painter, Rect, egui::Color32),
) -> egui::Response {
    let (rect, r) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::click());
    let color = if r.hovered() { theme::TEXT } else { theme::DIM };
    if r.hovered() {
        ui.painter()
            .rect_filled(rect, theme::RADIUS, theme::CONTROL_HOVER);
    }
    paint(ui.painter(), rect, color);
    r
}

impl MicoApp {
    /// What a node is called: its name, or for a plugin without one the plugin's.
    pub(crate) fn title(&self, node: &Node) -> String {
        if node.label.is_none()
            && matches!(node.kind, NodeKind::Plugin { .. })
            && let Some(e) = self.fx.effects.iter().find(|e| e.id == node.id)
        {
            return e.name.clone();
        }
        node.title().to_owned()
    }

    /// The level at a port, from the meters the daemon sends.
    pub(crate) fn port_level(
        &self,
        graph: &Graph,
        end: &Endpoint,
        output: bool,
    ) -> Option<MeterPair> {
        let node = graph.node(&end.node)?;
        let m = &self.meters;
        match node.kind {
            NodeKind::Plugin { .. } if end.port != "sidechain" => {
                match m.effects.iter().find(|e| e.id == node.id) {
                    Some(e) if output => e.output,
                    Some(e) => Some(MeterPair {
                        peak: e.input_peak,
                        rms: e.input_rms,
                    }),
                    None => m.ports.get(end).copied(),
                }
            }
            NodeKind::Mix | NodeKind::Add | NodeKind::MicoMic { .. } | NodeKind::Output { .. } => {
                m.mixes.get(&node.id).copied().or(m.ports.get(end).copied())
            }
            _ => m.ports.get(end).copied(),
        }
    }

    pub(crate) fn send(&mut self, req: Option<Request>) {
        if let Some(r) = req {
            self.link.send(r);
        }
    }

    /// Changes a live setting of `id` (one undo step per gesture).
    fn live(&mut self, id: &str, patch: NodePatch, end: bool) {
        let r = self.patch.set_node(id, patch);
        self.send(r);
        if end {
            self.patch.end_gesture();
        }
    }

    /// The grip in a resizable module's bottom-right corner: drag to change its width.
    fn resize_grip(&mut self, ui: &mut Ui, node: &Node, rect: Rect, w: f32) {
        let grip = Rect::from_min_max(rect.right_bottom() - vec2(12.0, 12.0), rect.right_bottom());
        let r = ui.interact(
            grip,
            ui.scope_id().with(("resize", &node.id)),
            Sense::drag(),
        );
        let name = format!("Resize {}", self.title(node));
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Splitter, true, &name));
        let r = r.on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
        let c = if r.hovered() || r.dragged() {
            theme::TEXT
        } else {
            theme::DIM
        };
        for k in [4.0, 8.0] {
            ui.painter().line_segment(
                [
                    grip.right_bottom() - vec2(k, 2.0),
                    grip.right_bottom() - vec2(2.0, k),
                ],
                Stroke::new(1.0, c),
            );
        }
        if r.dragged() {
            let next = (w + r.drag_delta().x).clamp(WIDTH_RANGE.0, WIDTH_RANGE.1);
            self.desktop.widths.insert(node.id.clone(), next);
        }
        if r.double_clicked() {
            self.desktop.widths.remove(&node.id);
        }
        if r.drag_stopped() || r.double_clicked() {
            self.save_desktop();
        }
    }

    /// Draws element `node` (an Adder): a circle with its symbol, no title or body.
    fn element(&mut self, ui: &mut Ui, node: &Node, at: Pos2) -> egui::Response {
        let rect = Rect::from_min_size(at, vec2(super::ELEMENT, super::ELEMENT));
        let r = ui.interact(
            rect,
            ui.scope_id().with(("element", &node.id)),
            Sense::click_and_drag(),
        );
        let name = self.title(node);
        r.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{name} module"))
        });
        let cat = Category::from(node.kind.group());
        let selected = self.patch.selected.contains(&node.id);
        let level = self
            .meters
            .mixes
            .get(&node.id)
            .map_or(f32::NEG_INFINITY, |m| m.peak);
        // brighter while sound passes
        let lit = ((level + 60.0) / 60.0).clamp(0.0, 1.0) * f32::from(node.enabled);
        let p = ui.painter();
        let c = rect.center();
        let radius = super::ELEMENT / 2.0;
        p.circle_filled(
            c,
            radius,
            theme::mix(theme::CARD, cat.color(), 0.15 + 0.35 * lit),
        );
        let ring = if selected {
            Stroke::new(1.5, theme::ACCENT)
        } else if r.hovered() {
            Stroke::new(1.0, theme::TEXT)
        } else {
            Stroke::new(1.0, cat.color())
        };
        p.circle_stroke(c, radius - 0.5, ring);
        let ink = if node.enabled {
            theme::TEXT
        } else {
            theme::DIM
        };
        let arm = radius * 0.45;
        p.line_segment(
            [c - vec2(arm, 0.0), c + vec2(arm, 0.0)],
            Stroke::new(2.0, ink),
        );
        p.line_segment(
            [c - vec2(0.0, arm), c + vec2(0.0, arm)],
            Stroke::new(2.0, ink),
        );
        r.on_hover_text(format!("{name}: adds every cable into it"))
    }

    /// Draws module `node` with its top-left corner at `at`.
    pub(crate) fn module(&mut self, ui: &mut Ui, graph: &Graph, node: &Node, at: Pos2) {
        if super::is_element(&node.kind) {
            let r = self.element(ui, node, at);
            self.patch.rects.insert(node.id.clone(), r.rect);
            self.grab(ui, graph, node, &r);
            return;
        }
        let w = width_of(&self.desktop.widths, node);
        let cat = Category::from(node.kind.group());
        let selected = self.patch.selected.contains(&node.id);
        let collapsed = self.patch.collapsed.contains(&node.id);
        let outline = if selected {
            theme::ACCENT
        } else {
            theme::mix(theme::LINE, cat.color(), 0.45)
        };
        let max = Rect::from_min_size(at, vec2(w, 4000.0));
        let id = node.id.clone();
        let inner = ui.scope_builder(
            UiBuilder::new().max_rect(max).id_salt(("module", &id)),
            |ui| {
                egui::Frame::new()
                    .fill(if node.enabled {
                        theme::CARD
                    } else {
                        theme::mix(theme::CARD, theme::BG, 0.5)
                    })
                    .stroke(Stroke::new(if selected { 1.5 } else { 1.0 }, outline))
                    .corner_radius(theme::RADIUS)
                    .show(ui, |ui| {
                        ui.set_width(w);
                        ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                        let title = self.title_bar(ui, graph, node, cat, collapsed);
                        if !collapsed {
                            let min_h = Self::ports_height(&node.kind) - TITLE_H;
                            egui::Frame::new()
                                .inner_margin(egui::Margin {
                                    left: 12,
                                    right: 12,
                                    top: 6,
                                    bottom: 8,
                                })
                                .show(ui, |ui| {
                                    ui.set_width(w - 24.0);
                                    ui.set_min_height(min_h - 14.0);
                                    if !node.enabled {
                                        ui.disable();
                                    }
                                    self.module_body(ui, graph, node);
                                });
                        } else {
                            ui.add_space((Self::ports_height(&node.kind) - TITLE_H).max(4.0));
                        }
                        title
                    })
                    .inner
            },
        );
        let rect = inner.response.rect;
        self.patch.rects.insert(id.clone(), rect);
        if resizable(&node.kind) && !collapsed {
            self.resize_grip(ui, node, rect, w);
        }
        let title = inner.inner;
        self.grab(ui, graph, node, &title);
        if title.double_clicked() {
            self.patch.start_rename(&id, self.title(node));
        }
    }

    /// Selecting, moving (Alt: copies), dropping on a cable and the menu, by the module's
    /// handle `title` (its title bar, or the whole of an element).
    fn grab(&mut self, ui: &mut Ui, graph: &Graph, node: &Node, title: &egui::Response) {
        let id = node.id.clone();
        let selected = self.patch.selected.contains(&id);
        let (shift, alt) = ui.input(|i| (i.modifiers.shift, i.modifiers.alt));
        if title.drag_started() && !selected && !shift {
            self.patch.selected = [id.clone()].into();
            self.patch.cable = None;
        }
        if title.drag_started() && alt {
            // Alt+drag: leave the originals and carry copies
            let positions = self.patch.positions.clone();
            self.duplicate_selection(&positions, Vec2::ZERO);
            self.patch.dragging_copies = !self.patch.selected.contains(&id);
        }
        if title.dragged() {
            let positions = self.patch.positions.clone();
            let grabbed = if self.patch.dragging_copies {
                self.patch.selected.iter().next().cloned()
            } else {
                Some(id.clone())
            };
            if let Some(grabbed) = grabbed {
                self.move_modules(&grabbed, title.drag_delta(), &positions);
            }
        }
        if title.drag_stopped() {
            self.save_desktop();
            if !std::mem::take(&mut self.patch.dragging_copies) {
                self.drop_on_cable(graph, &id);
            }
        }
        if title.clicked() {
            if shift {
                if !self.patch.selected.remove(&id) {
                    self.patch.selected.insert(id.clone());
                }
            } else {
                self.patch.selected = [id.clone()].into();
            }
            self.patch.cable = None;
        }
        title.context_menu(|ui| self.module_menu(ui, graph, node));
    }

    fn title_bar(
        &mut self,
        ui: &mut Ui,
        graph: &Graph,
        node: &Node,
        cat: Category,
        collapsed: bool,
    ) -> egui::Response {
        let w = ui.available_width();
        let (rect, _) = ui.allocate_exact_size(vec2(w, TITLE_H), Sense::hover());
        let title = ui.interact(rect, ui.scope_id().with("title"), Sense::click_and_drag());
        let name = self.title(node);
        title.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{name} module"))
        });
        ui.painter().rect_filled(
            rect,
            egui::CornerRadius {
                nw: theme::RADIUS,
                ne: theme::RADIUS,
                sw: 0,
                se: 0,
            },
            cat.title_fill(),
        );
        let mut row = ui.new_child(
            UiBuilder::new()
                .max_rect(rect.shrink2(vec2(6.0, 2.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        let label = format!("{name} on");
        let on = node.enabled;
        if enable_light(&mut row, on, cat.color(), &label).clicked() {
            self.live(
                &node.id,
                NodePatch {
                    enabled: Some(!on),
                    ..NodePatch::default()
                },
                true,
            );
        }
        let renaming = self
            .patch
            .renaming
            .as_ref()
            .filter(|(id, _)| *id == node.id)
            .map(|(_, t)| t.clone());
        match renaming {
            Some(mut text) => {
                let r = row.add(
                    egui::TextEdit::singleline(&mut text)
                        .desired_width(w - 80.0)
                        .font(egui::FontId::proportional(12.0)),
                );
                // focus once: asking every frame would undo Enter and clicks elsewhere
                let fresh = !self.patch.rename_focused;
                if fresh {
                    r.request_focus();
                    self.patch.rename_focused = true;
                }
                if !fresh && !r.has_focus() {
                    self.patch.renaming = None;
                    self.patch.rename_focused = false;
                    if !row.input(|i| i.key_pressed(egui::Key::Escape)) {
                        let label =
                            (text.trim() != node.kind.label()).then(|| text.trim().to_string());
                        self.live(
                            &node.id,
                            NodePatch {
                                label: Some(label.filter(|l| !l.is_empty())),
                                ..NodePatch::default()
                            },
                            true,
                        );
                    }
                } else {
                    self.patch.renaming = Some((node.id.clone(), text));
                }
            }
            None => {
                row.add(
                    egui::Label::new(RichText::new(&name).size(12.0).strong().color(if on {
                        theme::TEXT
                    } else {
                        theme::DIM
                    }))
                    .truncate()
                    .selectable(false),
                );
            }
        }
        row.with_layout(egui::Layout::right_to_left(egui::Align::Center), |row| {
            let menu = glyph_button(row, |p, r, c| {
                for dx in [-4.0, 0.0, 4.0] {
                    p.circle_filled(r.center() + vec2(dx, 0.0), 1.4, c);
                }
            });
            menu.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{name} actions"))
            });
            egui::Popup::menu(&menu).show(|ui| self.module_menu(ui, graph, node));
            let caret = glyph_button(row, move |p, r, c| {
                let m = r.center();
                let pts = if collapsed {
                    vec![
                        m + vec2(-2.0, -4.0),
                        m + vec2(3.0, 0.0),
                        m + vec2(-2.0, 4.0),
                    ]
                } else {
                    vec![
                        m + vec2(-4.0, -2.0),
                        m + vec2(4.0, -2.0),
                        m + vec2(0.0, 3.0),
                    ]
                };
                p.add(egui::Shape::convex_polygon(pts, c, Stroke::NONE));
            });
            let what = if collapsed { "Expand" } else { "Collapse" };
            caret.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{what} {name}"))
            });
            if caret.clicked() {
                if collapsed {
                    self.patch.collapsed.remove(&node.id);
                } else {
                    self.patch.collapsed.insert(node.id.clone());
                }
                self.desktop.collapsed = self.patch.collapsed.clone();
                self.save_desktop();
            }
        });
        title
    }

    fn module_menu(&mut self, ui: &mut Ui, graph: &Graph, node: &Node) {
        let id = node.id.clone();
        if ui.button("Rename").clicked() {
            self.patch.start_rename(&id, self.title(node));
            ui.close();
        }
        if node.kind.singleton_id().is_none() && ui.button("Duplicate").clicked() {
            self.patch.selected = [id.clone()].into();
            let positions = self.patch.positions.clone();
            self.duplicate_selection(&positions, Vec2::splat(30.0));
            ui.close();
        }
        if let NodeKind::Soundboard { .. } = node.kind
            && ui.button("Open view").clicked()
        {
            self.open_board(&id);
            ui.close();
        }
        if let NodeKind::Plugin { .. } = node.kind {
            let native = self
                .fx
                .effects
                .iter()
                .any(|e| e.id == id && e.native_editor);
            if native && ui.button("Open editor").clicked() {
                self.link
                    .send(Request::OpenPluginEditor { effect: id.clone() });
                ui.close();
            }
            if ui.button("Open in a window").clicked() {
                self.fx.inspectors.insert(id.clone());
                ui.close();
            }
        }
        let unconnected = !graph
            .links
            .iter()
            .any(|l| l.from.node == id || l.to.node == id);
        if unconnected && node.kind.takes_sound() && !node.kind.outputs().is_empty() {
            ui.menu_button("Put on a cable", |ui| {
                for l in &graph.links {
                    let name = |e: &Endpoint| {
                        graph
                            .node(&e.node)
                            .map_or(e.node.clone(), |n| self.title(n))
                    };
                    let label = format!("{} to {}", name(&l.from), name(&l.to));
                    if ui.button(label).clicked() {
                        let (cable, moved) = (l.id.clone(), node.clone());
                        let r = self.patch.edit(|g| {
                            g.remove_node(&moved.id);
                            let _ = mico_graph::insert_on_link(g, &cable, moved);
                        });
                        self.send(r);
                        ui.close();
                    }
                }
            });
        }
        if !unconnected && ui.button("Disconnect").clicked() {
            let r = self
                .patch
                .edit(|g| g.links.retain(|l| l.from.node != id && l.to.node != id));
            self.send(r);
            ui.close();
        }
        if !matches!(node.kind, NodeKind::MicoMic { .. }) && ui.button("Delete").clicked() {
            let r = self.patch.edit(|g| {
                g.remove_node(&id);
            });
            self.send(r);
            self.patch.selected.remove(&id);
            ui.close();
        }
    }

    /// A node's own level as a value bar.
    pub(crate) fn gain_bar(&mut self, ui: &mut Ui, node: &Node, label: &str, max: f32) {
        let Some(mut db) = node.kind.gain_db() else {
            return;
        };
        let color = Category::from(node.kind.group()).color();
        let r = ValueBar::db(label, &mut db, -60.0, max)
            .color(color)
            .show(ui);
        if r.changed() {
            self.live(
                &node.id,
                NodePatch {
                    gain_db: Some(db),
                    ..NodePatch::default()
                },
                false,
            );
        }
        if r.drag_stopped() || (r.changed() && !r.dragged()) {
            self.patch.end_gesture();
        }
    }

    pub(crate) fn port_meter(
        &self,
        ui: &mut Ui,
        graph: &Graph,
        node: &Node,
        port: &str,
        output: bool,
        what: &str,
    ) {
        let level = self
            .port_level(graph, &Endpoint::new(&node.id, port), output)
            .unwrap_or_default();
        meter(
            ui,
            level.peak,
            level.rms,
            &format!("{} {what}", self.title(node)),
            6.0,
        );
    }

    fn module_body(&mut self, ui: &mut Ui, graph: &Graph, node: &Node) {
        match &node.kind {
            NodeKind::Add => {}
            NodeKind::Player { .. } => self.player_body(ui, graph, node),
            NodeKind::Keyboard => self.keyboard_body(ui, node),
            NodeKind::Lfo { .. } | NodeKind::Follower { .. } => {
                self.modulator_body(ui, graph, node)
            }
            NodeKind::Microphone { .. } => {
                let current = self
                    .status
                    .as_ref()
                    .and_then(|s| s.mic.as_ref().map(|d| d.name.clone()))
                    .unwrap_or_else(|| "default".into());
                if let Some(dev) =
                    self.device_combo(ui, "mic-device", "source", &current, "Microphone device")
                {
                    self.link.send(Request::SetMic { device: dev });
                }
                self.gain_bar(ui, node, "Level", 24.0);
                self.port_meter(ui, graph, node, "out", true, "level");
                self.mic_test_button(ui);
            }
            NodeKind::Soundboard { .. } => {
                self.gain_bar(ui, node, "Level", 12.0);
                self.port_meter(ui, graph, node, "out", true, "level");
                let count = self.board_clips(&node.id).count();
                let playing = self.board_clips(&node.id).filter(|c| c.playing).count();
                ui.label(
                    RichText::new(match playing {
                        0 => format!("{count} clips"),
                        n => format!("{count} clips · {n} playing"),
                    })
                    .size(11.0)
                    .color(theme::DIM),
                );
                // everything playing now, to seek, pause, loop or stop
                let clips: Vec<_> = self.board_clips(&node.id).cloned().collect();
                for r in self.now_playing.compact(ui, &clips, &node.id) {
                    self.link.send(r);
                }
                // the favorites, to play from here
                ui.push_id(("favorites", &node.id), |ui| {
                    self.favorites_strip(ui, &node.id)
                });
                ui.horizontal(|ui| {
                    if ui.button("Open pads").clicked() {
                        self.open_board(&node.id);
                    }
                    if playing > 0 && Icon::Stop.button(ui, "Stop all").clicked() {
                        for c in self
                            .board_clips(&node.id)
                            .filter(|c| c.playing)
                            .cloned()
                            .collect::<Vec<_>>()
                        {
                            self.link.send(Request::Stop { clip: c.id });
                        }
                    }
                });
            }
            NodeKind::Application {
                application,
                exclusive,
            } => {
                ui.label(
                    RichText::new(application.display_name())
                        .size(11.0)
                        .color(theme::DIM),
                );
                self.port_meter(ui, graph, node, "out", true, "level");
                // where Mico can take an app's audio away from its output: PipeWire, and
                // Core Audio process taps (muted taps)
                if cfg!(any(target_os = "linux", target_os = "macos", windows)) {
                    let mut only = *exclusive;
                    let r = ui.checkbox(&mut only, "Only to Mico").on_hover_text(
                        "Take this app's sound away from your speakers or headphones: it \
                             plays only into Mico. Unchecked, or when Mico stops, it plays \
                             normally again.",
                    );
                    if r.changed() {
                        let id = node.id.clone();
                        let req = self.patch.edit(|g| {
                            if let Some(NodeKind::Application { exclusive, .. }) =
                                g.node_mut(&id).map(|n| &mut n.kind)
                            {
                                *exclusive = only;
                            }
                        });
                        self.send(req);
                    }
                }
            }
            NodeKind::Plugin { .. } => {
                if self.fx.effects.iter().any(|e| e.id == node.id) {
                    ui.spacing_mut().slider_width = (ui.available_width() - 90.0).max(60.0);
                    self.plugin_controls(ui, &node.id);
                } else {
                    ui.label(RichText::new("Starting…").size(11.0).color(theme::DIM));
                }
                let out = if node.kind.outputs().is_empty() {
                    "in"
                } else {
                    "out"
                };
                self.port_meter(ui, graph, node, out, out == "out", "output");
            }
            NodeKind::Vocoder { settings } => self.vocoder_body(ui, graph, node, *settings),
            NodeKind::Mix => {
                let inputs: Vec<_> = graph.links_to(&node.id).cloned().collect();
                if inputs.is_empty() {
                    ui.label(
                        RichText::new("Connect any number of cables to its input.")
                            .size(11.0)
                            .color(theme::DIM),
                    );
                }
                for l in inputs {
                    let source = graph
                        .node(&l.from.node)
                        .map_or(l.from.node.clone(), |n| self.title(n));
                    self.cable_gain_bar(ui, &l.id, &source);
                    let m = self
                        .meters
                        .mix_inputs
                        .get(&l.id)
                        .copied()
                        .unwrap_or_default();
                    meter(
                        ui,
                        m.peak,
                        m.rms,
                        &format!("{source} into {}", self.title(node)),
                        4.0,
                    );
                }
                self.port_meter(ui, graph, node, "out", true, "sum");
            }
            NodeKind::Gain { .. } => {
                self.gain_bar(ui, node, "Gain", 24.0);
                self.port_meter(ui, graph, node, "out", true, "level");
            }
            NodeKind::Pan { pan } => {
                let mut v = *pan;
                let r = ValueBar::new("Pan", &mut v, -1.0, 1.0)
                    .color(Category::Utilities.color())
                    .default_value(0.0)
                    .show(ui);
                if r.changed() {
                    self.live(
                        &node.id,
                        NodePatch {
                            pan: Some(v),
                            ..NodePatch::default()
                        },
                        false,
                    );
                }
                if r.drag_stopped() || (r.changed() && !r.dragged()) {
                    self.patch.end_gesture();
                }
            }
            NodeKind::Meter { view } => {
                let view = *view;
                let title = self.title(node);
                // what it shows: a live setting
                ui.horizontal(|ui| {
                    for v in mico_graph::MeterView::ALL {
                        let r = ui.selectable_label(view == v, v.label());
                        if r.clicked() && v != view {
                            let id = node.id.clone();
                            let req = self.patch.edit(|g| {
                                if let Some(n) = g.node_mut(&id) {
                                    n.kind = NodeKind::Meter { view: v };
                                }
                            });
                            self.send(req);
                        }
                    }
                });
                let level = self
                    .port_level(graph, &Endpoint::new(&node.id, "in"), false)
                    .unwrap_or_default();
                meter(ui, level.peak, level.rms, &format!("{title} level"), 14.0);
                let color = Category::Utilities.color();
                let data = self.meters.views.get(&node.id);
                use mico_ipc::MeterViewData as D;
                match view {
                    mico_graph::MeterView::Levels => {
                        let empty = Default::default();
                        let history = self.meter_history.get(&node.id).unwrap_or(&empty);
                        crate::widgets::level_history(ui, history, color);
                    }
                    mico_graph::MeterView::Scope => {
                        let wave = match data {
                            Some(D::Scope { wave }) => Some(wave.as_slice()),
                            _ => None,
                        };
                        crate::meter_views::scope(ui, wave, color, &title);
                    }
                    mico_graph::MeterView::Spectrum => {
                        let bands = match data {
                            Some(D::Spectrum { bands }) => Some(bands.as_slice()),
                            _ => None,
                        };
                        let peaks = self.spectrum_peaks.get(&node.id).map(Vec::as_slice);
                        crate::meter_views::spectrum(ui, bands, peaks, color, &title);
                    }
                    mico_graph::MeterView::Stereo => {
                        let stereo = match data {
                            Some(D::Stereo {
                                points,
                                correlation,
                                rms_db,
                            }) => Some((points.as_slice(), *correlation, *rms_db)),
                            _ => None,
                        };
                        crate::meter_views::stereo(ui, stereo, color, &title);
                    }
                }
                ui.label(
                    RichText::new(if level.rms.is_finite() {
                        format!("{:.1} dB RMS · {:.1} dB peak", level.rms, level.peak)
                    } else {
                        "silent".into()
                    })
                    .monospace()
                    .size(11.0)
                    .color(theme::TEXT),
                );
            }
            NodeKind::Note { text } => {
                let mut t = text.clone();
                let r = ui.add(
                    egui::TextEdit::multiline(&mut t)
                        .desired_rows(3)
                        .desired_width(f32::INFINITY)
                        .hint_text("Write a note"),
                );
                if r.changed() {
                    self.live(
                        &node.id,
                        NodePatch {
                            text: Some(t),
                            ..NodePatch::default()
                        },
                        false,
                    );
                }
                if r.lost_focus() {
                    self.patch.end_gesture();
                }
            }
            NodeKind::MicoMic { .. } => {
                self.gain_bar(ui, node, "Level", 12.0);
                let m = self.meters.output;
                meter(ui, m.peak, m.rms, "Mico Mic output", 6.0);
                let limiting = self.meters.limiter_gr_db < -0.5;
                let apps = self.consumers();
                ui.horizontal(|ui| {
                    let (dot, text) = match apps {
                        _ if self.virtual_mic_unavailable() => {
                            (theme::WARN, "Unavailable in Windows".to_string())
                        }
                        0 => (theme::DIM, "No app is listening".to_string()),
                        1 => (theme::LIVE, "On air · 1 app".to_string()),
                        n => (theme::LIVE, format!("On air · {n} apps")),
                    };
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                    ui.painter().circle_filled(r.center(), 3.5, dot);
                    ui.label(RichText::new(text).size(11.0).color(theme::DIM));
                });
                if limiting {
                    ui.label(
                        RichText::new(format!("Limiting {:.0} dB", self.meters.limiter_gr_db))
                            .size(11.0)
                            .color(theme::WARN),
                    );
                }
            }
            NodeKind::Output { .. } => {
                let current = self
                    .status
                    .as_ref()
                    .and_then(|s| s.monitor.as_ref().map(|d| d.name.clone()))
                    .unwrap_or_else(|| "default".into());
                if let Some(dev) =
                    self.device_combo(ui, "monitor-device", "sink", &current, "Headphones device")
                {
                    self.link.send(Request::SetMonitor { device: dev });
                }
                self.gain_bar(ui, node, "Level", 12.0);
                let m = self.meters.monitor;
                meter(
                    ui,
                    m.peak,
                    m.rms,
                    &format!("{} output", self.title(node)),
                    6.0,
                );
            }
        }
    }

    /// The gain of cable `id` (a structural setting: applied when the drag ends).
    fn cable_gain_bar(&mut self, ui: &mut Ui, id: &str, label: &str) {
        let Some(mut gain) = self
            .patch
            .graph()
            .and_then(|g| g.link(id))
            .map(|l| l.gain_db)
        else {
            return;
        };
        let r = ui
            .push_id(("cable-gain", id), |ui| {
                ValueBar::db(label, &mut gain, -60.0, 24.0)
                    .color(Category::Utilities.color())
                    .show(ui)
            })
            .inner;
        if r.drag_started() || (r.changed() && !r.dragged()) {
            self.patch.cable_drag_base = self.patch.graph().cloned();
        }
        if r.changed() {
            self.patch.preview(|g| {
                if let Some(l) = g.link_mut(id) {
                    l.gain_db = gain;
                }
            });
        }
        if (r.drag_stopped() || (r.changed() && !r.dragged()))
            && let Some(before) = self.patch.cable_drag_base.take()
        {
            let req = self.patch.commit(before);
            self.send(req);
        }
    }

    fn vocoder_body(&mut self, ui: &mut Ui, graph: &Graph, node: &Node, settings: VocoderSettings) {
        let mut s = settings;
        let mut bands = s.bands as f32;
        let mut low = s.low_hz as f32;
        let mut high = s.high_hz as f32;
        let color = Category::Effects.color();
        let rs = [
            ValueBar::new(
                "Bands",
                &mut bands,
                VocoderSettings::MIN_BANDS as f32,
                VocoderSettings::MAX_BANDS as f32,
            )
            .integer()
            .color(color)
            .show(ui),
            ValueBar::new("Low", &mut low, VocoderSettings::MIN_HZ as f32, 2000.0)
                .integer()
                .unit("Hz")
                .color(color)
                .show(ui),
            ValueBar::new("High", &mut high, 1000.0, VocoderSettings::MAX_HZ as f32)
                .integer()
                .unit("Hz")
                .color(color)
                .show(ui),
        ];
        s.bands = bands.round() as u8;
        s.low_hz = low.round() as u16;
        s.high_hz = high.round() as u16;
        let started = rs
            .iter()
            .any(|r| r.drag_started() || (r.changed() && !r.dragged()));
        let ended = rs
            .iter()
            .any(|r| r.drag_stopped() || (r.changed() && !r.dragged()));
        if started {
            self.patch.cable_drag_base = self.patch.graph().cloned();
        }
        if s != settings && s.valid() {
            let id = node.id.clone();
            self.patch.preview(|g| {
                if let Some(n) = g.node_mut(&id) {
                    n.kind = NodeKind::Vocoder { settings: s };
                }
            });
        }
        if ended && let Some(before) = self.patch.cable_drag_base.take() {
            let req = self.patch.commit(before);
            self.send(req);
        }
        self.port_meter(ui, graph, node, "out", true, "output");
    }
}
