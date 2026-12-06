use std::collections::{BTreeMap, HashMap};

use egui::{Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2, pos2, vec2};
use mico_graph::{Endpoint, Graph, Link, Node, NodeKind, Severity};
use mico_ipc::{GraphInfo, Request};

use crate::{app::MicoApp, desktop::NodePos, theme};

#[derive(Default)]
pub(crate) struct Patchbay {
    live: Option<GraphInfo>,
    draft: Option<Graph>,
    base: Option<Graph>,
    cable: Option<String>,
    source: Option<Endpoint>,
    target: Option<Endpoint>,
    node: Option<String>,
    accept: bool,
    applying: bool,
    pub insert_on: Option<String>,
}

impl Patchbay {
    pub fn snapshot(&mut self, graph: GraphInfo, applied: bool) {
        if applied && self.applying {
            self.draft = None;
            self.accept = false;
            self.applying = false;
        }
        self.live = Some(graph);
    }

    pub fn clear(&mut self) {
        self.live = None;
        self.applying = false;
    }
    pub fn failed(&mut self) -> bool {
        std::mem::take(&mut self.applying)
    }

    fn graph(&self) -> Option<&Graph> {
        self.draft
            .as_ref()
            .or_else(|| self.live.as_ref().map(|state| &state.graph))
    }

    fn edit(&mut self, f: impl FnOnce(&mut Graph)) {
        if self.applying {
            return;
        }
        if let Some(mut draft) = self.graph().cloned() {
            if self.draft.is_none() {
                self.base = Some(draft.clone());
            }
            f(&mut draft);
            self.draft = Some(draft);
            self.accept = false;
        }
    }

    pub fn insert(
        &mut self,
        cable: &str,
        plugin: String,
        title: &str,
        params: BTreeMap<String, f32>,
    ) -> Result<(), String> {
        let mut g = self.graph().cloned().ok_or("Routing has not loaded")?;
        let node = Node::new(
            g.new_node_id("plugin"),
            NodeKind::Plugin {
                plugin,
                enabled: true,
                params,
            },
        )
        .labelled(title);
        mico_graph::insert_on_link(&mut g, cable, node).map_err(|e| e.to_string())?;
        if self.draft.is_none() {
            self.base = self.live.as_ref().map(|info| info.graph.clone());
        }
        self.draft = Some(g);
        self.accept = false;
        Ok(())
    }

    fn connect(&mut self, from: Endpoint, to: Endpoint) {
        if self
            .graph()
            .is_some_and(|g| g.links.iter().any(|l| l.from == from && l.to == to))
        {
            return;
        }
        self.edit(|g| {
            let multi = g
                .node(&to.node)
                .is_some_and(|n| n.kind.inputs().iter().any(|p| p.name == to.port && p.multi));
            if !multi {
                g.links.retain(|l| l.to != to);
            }
            g.links.push(Link {
                id: g.new_link_id(),
                from,
                to,
                gain_db: 0.0,
                level: None,
            });
        });
    }

    fn remove_selection(&mut self) {
        if let Some(id) = self.cable.take() {
            self.edit(|g| g.links.retain(|l| l.id != id));
        } else if let Some(id) = self.node.take() {
            self.edit(|g| {
                g.nodes.retain(|n| n.id != id);
                g.links.retain(|l| l.from.node != id && l.to.node != id);
            });
        }
    }

    pub fn workspace_destination(&self) -> Option<String> {
        let g = &self.live.as_ref()?.graph;
        Some(match mico_graph::mic_chain(g) {
            Ok(chain) => match chain.last().and_then(|id| g.node(id)) {
                Some(last) => format!("Adds after {} on the microphone path", last.title()),
                None => "Adds after Microphone on the default path".into(),
            },
            Err(_) => {
                "Microphone path branches. Select a cable in Routing to insert a plugin.".into()
            }
        })
    }

    pub fn destination(&self, id: &str) -> Option<String> {
        let g = self.graph()?;
        let link = g.link(id)?;
        Some(format!(
            "{} to {}",
            g.node(&link.from.node)?.title(),
            g.node(&link.to.node)?.title()
        ))
    }
}

impl MicoApp {
    pub fn routing_view(&mut self, ui: &mut Ui) {
        let Some(g) = self.patchbay.graph().cloned() else {
            if ui.button("Load routing").clicked() {
                self.link.send(Request::GetGraph);
            }
            ui.label(RichText::new("Waiting for the active audio routing.").color(theme::DIM));
            return;
        };
        let active = self.patchbay.live.as_ref();
        let stale = active.is_some_and(|info| info.graph.revision != g.revision);
        let mut problems = mico_graph::validate(&g);
        if self.patchbay.draft.is_none()
            && let Some(info) = active
        {
            let more: Vec<_> = info
                .problems
                .iter()
                .filter(|problem| !problems.contains(problem))
                .cloned()
                .collect();
            problems.extend(more);
        }
        let errors = problems.iter().any(|p| p.severity == Severity::Error);
        let warnings = problems.iter().any(|p| p.severity == Severity::Warning);
        let changed = self
            .patchbay
            .draft
            .as_ref()
            .is_some_and(|draft| active.is_none_or(|info| info.graph != *draft));
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(if changed {
                    "Draft routing"
                } else {
                    "Active routing"
                })
                .strong(),
            );
            if ui.button("Add mix").clicked() {
                self.patchbay
                    .edit(|g| g.nodes.push(Node::new(g.new_node_id("mix"), NodeKind::Mix)));
            }
            if ui
                .add_enabled(
                    self.patchbay
                        .cable
                        .as_ref()
                        .is_some_and(|id| g.link(id).is_some()),
                    egui::Button::new("Insert plugin…"),
                )
                .clicked()
            {
                self.patchbay.insert_on = self.patchbay.cable.clone();
                self.open_picker();
            }
            let can_remove = self.patchbay.cable.is_some()
                || self.patchbay.node.as_ref().is_some_and(|id| {
                    g.node(id)
                        .is_some_and(|n| matches!(n.kind, NodeKind::Mix | NodeKind::Plugin { .. }))
                });
            if ui
                .add_enabled(can_remove, egui::Button::new("Disconnect / remove"))
                .clicked()
            {
                self.patchbay.remove_selection();
            }
            if ui
                .add_enabled(
                    changed && !self.patchbay.applying,
                    egui::Button::new("Cancel draft"),
                )
                .clicked()
            {
                self.patchbay.draft = None;
                self.patchbay.accept = false;
                self.link.send(Request::GetGraph);
            }
            if ui
                .add_enabled(
                    changed
                        && !stale
                        && !errors
                        && (!warnings || self.patchbay.accept)
                        && !self.patchbay.applying,
                    egui::Button::new("Apply"),
                )
                .clicked()
            {
                self.patchbay.applying = true;
                self.link.send(Request::ApplyGraph {
                    base_revision: g.revision,
                    graph: g.clone(),
                    accept_warnings: self.patchbay.accept,
                });
            }
        });
        if stale {
            ui.label(
                RichText::new("Routing changed in another client. Your draft is still here.")
                    .color(theme::WARN),
            );
            if ui.button("Reapply draft onto current routing").clicked()
                && let (Some(base), Some(draft), Some(live)) = (
                    &self.patchbay.base,
                    &self.patchbay.draft,
                    &self.patchbay.live,
                )
            {
                match rebase(base, draft, &live.graph) {
                    Ok(graph) => {
                        self.patchbay.base = Some(live.graph.clone());
                        self.patchbay.draft = Some(graph);
                        self.patchbay.accept = false;
                    }
                    Err(msg) => self.toast(msg),
                }
            }
        }
        for p in &problems {
            ui.label(
                RichText::new(p.to_string()).color(if p.severity == Severity::Error {
                    theme::LIVE
                } else {
                    theme::WARN
                }),
            );
        }
        if warnings {
            ui.checkbox(
                &mut self.patchbay.accept,
                "Allow headphones-only audio to reach Mico Mic",
            );
        }
        self.cable_toolbar(ui, &g);
        egui::ScrollArea::both()
            .id_salt("patch-canvas")
            .auto_shrink([false, false])
            .show(ui, |ui| self.canvas(ui, &g));
    }

    fn cable_toolbar(&mut self, ui: &mut Ui, g: &Graph) {
        ui.horizontal_wrapped(|ui| {
            let port_menu = |ui: &mut Ui, selected: &mut Option<Endpoint>, output: bool| {
                let caption = if output { "Source" } else { "Destination" };
                egui::ComboBox::from_label(caption)
                    .selected_text(
                        selected
                            .as_ref()
                            .map_or_else(|| caption.into(), |p| port_title(g, p)),
                    )
                    .show_ui(ui, |ui| {
                        for n in &g.nodes {
                            let ports = if output {
                                n.kind.outputs()
                            } else {
                                n.kind.inputs()
                            };
                            for p in ports {
                                let endpoint = Endpoint::new(&n.id, p.name);
                                let label = port_title(g, &endpoint);
                                ui.selectable_value(selected, Some(endpoint), label);
                            }
                        }
                    });
            };
            port_menu(ui, &mut self.patchbay.source, true);
            port_menu(ui, &mut self.patchbay.target, false);
            if let (Some(from), Some(to)) = (&self.patchbay.source, &self.patchbay.target)
                && ui.button("Connect").clicked()
            {
                self.patchbay.connect(from.clone(), to.clone());
            }
            egui::ComboBox::from_label("Cable")
                .selected_text(self.patchbay.cable.as_deref().unwrap_or("Select cable"))
                .show_ui(ui, |ui| {
                    for l in &g.links {
                        ui.selectable_value(
                            &mut self.patchbay.cable,
                            Some(l.id.clone()),
                            format!("{} to {}", port_title(g, &l.from), port_title(g, &l.to)),
                        );
                    }
                });
            if let Some(l) = self.patchbay.cable.as_ref().and_then(|id| g.link(id)) {
                let mut gain = l.gain_db;
                if ui
                    .add(
                        egui::DragValue::new(&mut gain)
                            .range(-60.0..=24.0)
                            .speed(0.25)
                            .suffix(" dB")
                            .prefix("Cable gain "),
                    )
                    .changed()
                {
                    self.patchbay.edit(|g| {
                        if let Some(c) = g.links.iter_mut().find(|c| c.id == l.id) {
                            c.gain_db = gain;
                        }
                    });
                }
            }
        });
    }

    fn canvas(&mut self, ui: &mut Ui, g: &Graph) {
        let mut locations = locations(g, &self.ws.desktop.routing);
        let dims = locations.values().fold(vec2(785.0, 410.0), |size, p| {
            size.max(p.to_vec2() + vec2(190.0, 110.0))
        });
        let (stage, response) =
            ui.allocate_exact_size(dims.max(ui.available_size()), Sense::click());
        ui.painter().rect_filled(stage, 10, theme::BG);
        let origin = stage.min;
        let sizes = vec2(155.0, 80.0);
        for x in (14..stage.width() as usize).step_by(22) {
            for y in (14..stage.height() as usize).step_by(22) {
                let p = origin + vec2(x as f32, y as f32);
                if ui.clip_rect().contains(p) {
                    ui.painter().circle_filled(p, 1.0, theme::LINE);
                }
            }
        }
        let mut inputs = HashMap::new();
        let mut outputs = HashMap::new();
        for n in &g.nodes {
            let p = origin + locations[&n.id].to_vec2();
            for (i, port) in n.kind.inputs().iter().enumerate() {
                inputs.insert(
                    Endpoint::new(&n.id, port.name),
                    p + vec2(0.0, 42.0 + i as f32 * 19.0),
                );
            }
            for (i, port) in n.kind.outputs().iter().enumerate() {
                outputs.insert(
                    Endpoint::new(&n.id, port.name),
                    p + vec2(sizes.x, 42.0 + i as f32 * 19.0),
                );
            }
        }
        let click = response
            .clicked()
            .then(|| response.interact_pointer_pos())
            .flatten();
        let mut nearest = (12.0, None);
        for l in &g.links {
            if let (Some(&a), Some(&b)) = (outputs.get(&l.from), inputs.get(&l.to)) {
                let color = if self.patchbay.cable.as_ref() == Some(&l.id) {
                    theme::ACCENT
                } else if l.from.port == "headphones" {
                    theme::WARN.gamma_multiply(0.74)
                } else {
                    Color32::from_rgb(104, 153, 209)
                };
                let points = cable_points(a, b);
                if let Some(at) = click {
                    let distance = points
                        .windows(2)
                        .map(|p| distance(at, p[0], p[1]))
                        .fold(f32::INFINITY, f32::min);
                    if distance < nearest.0 {
                        nearest = (distance, Some(l.id.clone()));
                    }
                }
                ui.painter()
                    .add(egui::Shape::line(points, Stroke::new(2.0, color)));
            }
        }
        if click.is_some() {
            self.patchbay.cable = nearest.1;
            self.patchbay.node = None;
        }
        if let Some(source) = egui::DragAndDrop::payload::<Endpoint>(ui.ctx())
            && let Some(&from) = outputs.get(&*source)
            && let Some(to) = ui.input(|input| input.pointer.interact_pos())
        {
            ui.painter().add(egui::Shape::line(
                cable_points(from, to),
                Stroke::new(2.0, theme::ACCENT),
            ));
        }
        for n in &g.nodes {
            let p = locations.remove(&n.id).expect("every node has a position");
            let rect = Rect::from_min_size(origin + p.to_vec2(), sizes);
            let title_rect = Rect::from_min_max(rect.min, pos2(rect.right(), rect.top() + 30.0));
            let title = ui.interact(
                title_rect,
                ui.scope_id().with(("node", &n.id)),
                Sense::click_and_drag(),
            );
            if title.clicked() || title.drag_started() {
                self.patchbay.node = Some(n.id.clone());
                self.patchbay.cable = None;
            }
            if title.dragged() {
                let d = title.drag_delta();
                let new = (p + d).clamp(pos2(14.0, 14.0), pos2(2040.0, 2040.0));
                self.ws
                    .desktop
                    .routing
                    .insert(n.id.clone(), NodePos { x: new.x, y: new.y });
            }
            if title.drag_stopped() {
                self.layout_changed();
            }
            title.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, n.title()));
            ui.painter().rect(
                rect,
                8,
                theme::CARD,
                Stroke::new(
                    1.0,
                    if self.patchbay.node.as_ref() == Some(&n.id) {
                        theme::ACCENT
                    } else {
                        theme::LINE
                    },
                ),
                egui::StrokeKind::Inside,
            );
            ui.painter().text(
                rect.min + vec2(10.0, 9.0),
                Align2::LEFT_TOP,
                ellipsize(n.title()),
                FontId::proportional(14.0),
                theme::TEXT,
            );
            for (ports, out) in [(&inputs, false), (&outputs, true)] {
                for (port, p) in ports.iter().filter(|(e, _)| e.node == n.id) {
                    let r = ui.interact(
                        Rect::from_center_size(*p, Vec2::splat(22.0)),
                        ui.scope_id().with((port, out)),
                        if out {
                            Sense::click_and_drag()
                        } else {
                            Sense::click()
                        },
                    );
                    if out {
                        r.dnd_set_drag_payload(port.clone());
                    } else if let Some(from) = r.dnd_release_payload::<Endpoint>() {
                        self.patchbay.connect((*from).clone(), port.clone());
                    }
                    ui.painter().circle_filled(
                        *p,
                        5.0,
                        if r.hovered() {
                            theme::ACCENT
                        } else if out {
                            Color32::from_rgb(104, 153, 209)
                        } else {
                            theme::DIM
                        },
                    );
                    let (dx, align) = if out {
                        (-9.0, Align2::RIGHT_CENTER)
                    } else {
                        (9.0, Align2::LEFT_CENTER)
                    };
                    ui.painter().text(
                        *p + vec2(dx, 0.0),
                        align,
                        port_label(&port.port),
                        FontId::proportional(11.0),
                        theme::DIM,
                    );
                }
            }
        }
    }
}

fn port_label(port: &str) -> &str {
    match port {
        "call" => "Call send",
        "headphones" => "Headphone send",
        "out" => "Output",
        "in" => "Input",
        other => other,
    }
}

fn port_title(g: &Graph, p: &Endpoint) -> String {
    format!(
        "{} · {}",
        g.node(&p.node).map_or(p.node.as_str(), Node::title),
        port_label(&p.port)
    )
}

fn ellipsize(title: &str) -> String {
    let mut s: String = title.chars().take(19).collect();
    if s.len() < title.len() {
        s.push('…');
    }
    s
}

fn cable_points(a: Pos2, b: Pos2) -> Vec<Pos2> {
    let handle = (b.x - a.x).abs().mul_add(0.42, 20.0).min(105.0);
    let c = a + vec2(handle, 0.0);
    let d = b - vec2(handle, 0.0);
    (0..=24)
        .map(|i| {
            let t = i as f32 / 24.0;
            let u = 1.0 - t;
            (a.to_vec2() * (u * u * u)
                + c.to_vec2() * (3.0 * u * u * t)
                + d.to_vec2() * (3.0 * u * t * t)
                + b.to_vec2() * (t * t * t))
                .to_pos2()
        })
        .collect()
}

fn distance(p: Pos2, a: Pos2, b: Pos2) -> f32 {
    let v = b - a;
    let t = ((p - a).dot(v) / v.length_sq().max(0.0001)).clamp(0.0, 1.0);
    p.distance(a + v * t)
}

fn locations(g: &Graph, saved: &BTreeMap<String, NodePos>) -> HashMap<String, Pos2> {
    let mut positions = HashMap::new();
    let mut extras = [0; 4];
    for n in &g.nodes {
        let point = match n.id.as_str() {
            "mic" => pos2(22.0, 32.0),
            "board" => pos2(22.0, 220.0),
            "call-mix" => pos2(420.0, 90.0),
            "headphones-mix" => pos2(420.0, 255.0),
            "call" => pos2(614.0, 90.0),
            "headphones" => pos2(614.0, 255.0),
            _ => {
                let col = if matches!(n.kind, NodeKind::Plugin { .. }) {
                    1
                } else {
                    2
                };
                let row = extras[col];
                extras[col] += 1;
                pos2(
                    22.0 + col as f32 * 194.0,
                    if col == 1 { 32.0 } else { 360.0 } + row as f32 * 94.0,
                )
            }
        };
        positions.insert(
            n.id.clone(),
            saved
                .get(&n.id)
                .filter(|p| p.x.is_finite() && p.y.is_finite())
                .map_or(point, |p| {
                    pos2(p.x, p.y).clamp(pos2(14.0, 14.0), pos2(2040.0, 2040.0))
                }),
        );
    }
    positions
}

fn rebase(base: &Graph, draft: &Graph, live: &Graph) -> Result<Graph, String> {
    fn layer<T: Clone + PartialEq>(
        base: &[T],
        draft: &[T],
        live: &[T],
        id: impl Fn(&T) -> &str,
    ) -> Result<Vec<T>, String> {
        let mut merged = live.to_vec();
        for prior in base {
            let key = id(prior);
            let edit = draft.iter().find(|x| id(x) == key);
            if edit == Some(prior) {
                continue;
            }
            let current = merged.iter().position(|x| id(x) == key);
            if current.map(|i| &merged[i]) == edit {
                continue;
            }
            if let Some(i) = current
                && &merged[i] == prior
            {
                if let Some(edit) = edit {
                    merged[i] = edit.clone();
                } else {
                    merged.remove(i);
                }
            } else {
                return Err(format!(
                    "'{key}' changed in both drafts. Cancel or resolve the conflict in Routing."
                ));
            }
        }
        for added in draft
            .iter()
            .filter(|a| !base.iter().any(|old| id(old) == id(a)))
        {
            if let Some(same) = merged.iter().find(|x| id(x) == id(added)) {
                if same != added {
                    return Err(format!("The id '{}' was added in both drafts.", id(added)));
                }
            } else {
                merged.push(added.clone());
            }
        }
        Ok(merged)
    }
    Ok(Graph {
        revision: live.revision,
        nodes: layer(&base.nodes, &draft.nodes, &live.nodes, |n| &n.id)?,
        links: layer(&base.links, &draft.links, &live.links, |l| &l.id)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rebases_disjoint_cables_without_overwriting_new_work() {
        let base = mico_graph::default_graph();
        let mut draft = base.clone();
        draft.links[0].gain_db = -4.0;
        let mut live = base.clone();
        live.links[1].gain_db = -8.0;
        live.revision = 8;
        let merged = rebase(&base, &draft, &live).unwrap();
        assert_eq!(merged.revision, 8);
        assert_eq!(merged.links[0].gain_db, -4.0);
        assert_eq!(merged.links[1].gain_db, -8.0);
        live.links[0].gain_db = -9.0;
        assert!(rebase(&base, &draft, &live).is_err());
    }

    #[test]
    fn inserting_on_cable_changes_only_the_draft() {
        let graph = mico_graph::default_graph();
        let id = graph.links[0].id.clone();
        let mut canvas = Patchbay::default();
        canvas.snapshot(
            GraphInfo {
                graph: graph.clone(),
                latency_ms: 0.0,
                problems: vec![],
            },
            false,
        );
        canvas
            .insert(&id, "ladspa:123".into(), "Compressor", BTreeMap::new())
            .unwrap();
        assert_eq!(canvas.live.unwrap().graph, graph);
        let draft = canvas.draft.unwrap();
        assert_eq!(draft.links.len(), graph.links.len() + 1);
        assert_eq!(draft.nodes.len(), graph.nodes.len() + 1);
    }
}
