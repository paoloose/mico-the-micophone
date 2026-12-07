use std::collections::{BTreeMap, HashMap, VecDeque};
use std::time::{Duration, Instant};

use crate::icons::Icon;
use egui::{
    Align2, Color32, FontId, Key, Modifiers, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2, pos2,
    vec2,
};
use mico_graph::{Endpoint, Graph, Link, Node, NodeKind, Severity};
use mico_ipc::{GraphInfo, Request};

use crate::{app::MicoApp, desktop::NodePos, theme};

const MIX_COLOR: Color32 = Color32::from_rgb(102, 191, 174);
const MIX_FILL: Color32 = Color32::from_rgb(24, 41, 42);
const APPLICATION_HEADER: Color32 = Color32::from_rgb(40, 64, 104);

fn header_color(kind: &NodeKind) -> Color32 {
    match kind {
        NodeKind::Application { .. } => APPLICATION_HEADER,
        NodeKind::Mix => Color32::from_rgb(34, 70, 67),
        _ => Color32::from_rgb(48, 55, 70),
    }
}

fn removable(kind: &NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Application { .. }
            | NodeKind::Plugin { .. }
            | NodeKind::Mix
            | NodeKind::Vocoder { .. }
    )
}

fn port_level(
    meters: &mico_ipc::Meters,
    node: &Node,
    port: &Endpoint,
    output: bool,
) -> Option<mico_ipc::MeterPair> {
    match node.kind {
        NodeKind::Microphone => Some(meters.mic),
        NodeKind::Soundboard if port.port == "call" => Some(meters.clips),
        NodeKind::Mix => meters.mixes.get(&node.id).copied(),
        NodeKind::Plugin { .. } if port.port != "sidechain" => {
            let Some(effect) = meters.effects.iter().find(|effect| effect.id == node.id) else {
                return meters.ports.get(port).copied();
            };
            if output {
                effect.output
            } else {
                Some(mico_ipc::MeterPair {
                    peak: effect.input_peak,
                    rms: effect.input_rms,
                })
            }
        }
        _ => meters.ports.get(port).copied(),
    }
}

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
    undo: Vec<Graph>,
    redo: Vec<Graph>,
    changed_at: Option<Instant>,
    live_apply: bool,
    zoom: f32,
    level_history: VecDeque<[f32; 2]>,
    history_node: Option<String>,
    sampled_at: Option<Instant>,
    pub insert_on: Option<String>,
    pub(crate) select_vocoder_for: Option<String>,
    reveal_inspector: bool,
}

impl Default for Patchbay {
    fn default() -> Self {
        Self {
            live: None,
            draft: None,
            base: None,
            cable: None,
            source: None,
            target: None,
            node: None,
            accept: false,
            applying: false,
            undo: Vec::new(),
            redo: Vec::new(),
            changed_at: None,
            live_apply: false,
            zoom: 1.0,
            level_history: VecDeque::new(),
            history_node: None,
            sampled_at: None,
            insert_on: None,
            select_vocoder_for: None,
            reveal_inspector: false,
        }
    }
}

impl Patchbay {
    pub fn snapshot(&mut self, graph: GraphInfo, applied: bool) {
        if applied && self.applying {
            self.draft = None;
            self.accept = false;
            self.applying = false;
            self.base = None;
        } else if !self.applying
            && self.draft.is_none()
            && self
                .live
                .as_ref()
                .is_some_and(|previous| previous.graph.revision != graph.graph.revision)
        {
            self.undo.clear();
            self.redo.clear();
        }
        let selected = self.select_vocoder_for.as_deref().and_then(|carrier| {
            graph
                .graph
                .links_from(carrier)
                .find(|link| {
                    link.to.port == "carrier"
                        && graph
                            .graph
                            .node(&link.to.node)
                            .is_some_and(|node| matches!(node.kind, NodeKind::Vocoder { .. }))
                })
                .map(|link| link.to.node.clone())
        });
        if let Some(id) = selected {
            self.node = Some(id);
            self.select_vocoder_for = None;
            self.reveal_inspector = true;
        }
        self.live = Some(graph);
    }

    pub fn clear(&mut self) {
        self.live = None;
        self.applying = false;
    }
    pub fn failed(&mut self) {
        self.applying = false;
        self.changed_at = None;
    }

    pub(crate) fn graph(&self) -> Option<&Graph> {
        self.draft
            .as_ref()
            .or_else(|| self.live.as_ref().map(|state| &state.graph))
    }

    fn edit(&mut self, f: impl FnOnce(&mut Graph)) {
        if self.applying {
            return;
        }
        if let Some(current) = self.graph().cloned() {
            let mut draft = current.clone();
            f(&mut draft);
            if current != draft {
                if self.undo.len() == 40 {
                    self.undo.remove(0);
                }
                self.undo.push(current);
                self.redo.clear();
                self.set_draft(draft);
            }
        }
    }

    fn set_draft(&mut self, mut graph: Graph) {
        if self.draft.is_none() {
            self.base = self.live.as_ref().map(|info| info.graph.clone());
        }
        if let Some(base) = &self.base {
            graph.revision = base.revision;
        }
        if self.live.as_ref().is_some_and(|live| live.graph == graph) {
            self.draft = None;
            self.base = None;
        } else {
            self.draft = Some(graph);
        }
        self.accept = false;
        self.changed_at = self.draft.as_ref().map(|_| Instant::now());
    }

    fn history(&mut self, redo: bool) {
        if self.applying {
            return;
        }
        let Some(current) = self.graph().cloned() else {
            return;
        };
        let (from, to) = if redo {
            (&mut self.redo, &mut self.undo)
        } else {
            (&mut self.undo, &mut self.redo)
        };
        if let Some(graph) = from.pop() {
            to.push(current);
            self.set_draft(graph);
        }
    }

    pub fn insert(
        &mut self,
        cable: &str,
        plugin: String,
        sidechain: bool,
        title: &str,
        params: BTreeMap<String, f32>,
    ) -> Result<(), String> {
        let mut g = self.graph().cloned().ok_or("Routing has not loaded")?;
        let node = Node::new(
            g.new_node_id("plugin"),
            NodeKind::Plugin {
                plugin,
                source: Some(false),
                sidechain,
                enabled: true,
                params,
            },
        )
        .labelled(title);
        mico_graph::insert_on_link(&mut g, cable, node).map_err(|e| e.to_string())?;
        self.edit(|draft| *draft = g);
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
        } else if let Some(id) = self.node.clone()
            && self
                .graph()
                .and_then(|g| g.node(&id))
                .is_some_and(|n| removable(&n.kind))
        {
            self.node = None;
            self.edit(|g| {
                let incoming = g.links_to(&id).next().cloned();
                if matches!(g.node(&id).map(|n| &n.kind), Some(NodeKind::Plugin { .. }))
                    && let Some(input) = incoming
                {
                    for cable in g.links.iter_mut().filter(|c| c.from.node == id) {
                        cable.from = input.from.clone();
                        cable.gain_db =
                            (cable.gain_db + input.gain_db).min(mico_graph::MAX_LINK_GAIN_DB);
                        cable.level = cable.level.or(input.level);
                    }
                }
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
        let text_focused = ui
            .memory(|memory| memory.focused())
            .is_some_and(|id| egui::TextEdit::load_state(ui.ctx(), id).is_some());
        if !text_focused && !egui::Popup::is_any_open(ui.ctx()) {
            let (undo, redo, delete) = ui.input_mut(|input| {
                let redo = input.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z)
                    || input.consume_key(Modifiers::COMMAND, Key::Y);
                (
                    !redo && input.consume_key(Modifiers::COMMAND, Key::Z),
                    redo,
                    input.consume_key(Modifiers::NONE, Key::Delete),
                )
            });
            if redo {
                self.patchbay.history(true);
            } else if undo {
                self.patchbay.history(false);
            }
            if delete {
                self.patchbay.remove_selection();
            }
        }
        let Some(g) = self.patchbay.graph().cloned() else {
            if ui.button("Load routing").clicked() {
                self.link.send(Request::GetGraph);
            }
            ui.label(RichText::new("Waiting for the active audio routing.").color(theme::DIM));
            return;
        };
        let mut default = mico_graph::default_graph();
        default.revision = g.revision;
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
            if self.routing_detached {
                if Icon::Dock.button(ui, "Bring back").clicked() {
                    self.routing_detached = false;
                    self.view = crate::shell::View::Routing;
                }
            } else if Icon::Detach.button(ui, "Open in window").clicked() {
                self.routing_detached = true;
                self.view = crate::shell::View::Workspace;
            }
            if ui.add_enabled_ui(!self.patchbay.undo.is_empty() && !self.patchbay.applying, |ui| Icon::Undo.button(ui, "Undo")).inner.clicked() {
                self.patchbay.history(false);
            }
            if ui.add_enabled_ui(!self.patchbay.redo.is_empty() && !self.patchbay.applying, |ui| Icon::Redo.button(ui, "Redo")).inner.clicked() {
                self.patchbay.history(true);
            }
            ui.checkbox(&mut self.patchbay.live_apply, "Live apply")
                .on_hover_text("Apply valid changes automatically. Routing that exposes private audio still needs confirmation.");
            ui.add(egui::Slider::new(&mut self.patchbay.zoom, 0.5..=1.75)
                .custom_formatter(|zoom, _| format!("{:.0}%", zoom * 100.0)).text("Zoom"));
            if Icon::Fit.button(ui, "Reset zoom").clicked() { self.patchbay.zoom = 1.0; }
        });
        let mut apply = false;
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(if changed {
                    "Editing draft"
                } else {
                    "Active routing"
                })
                .strong()
                .color(if changed { theme::ACCENT } else { theme::TEXT }),
            );
            if self.patchbay.applying {
                ui.spinner();
                ui.label("Applying changes…");
            } else if changed {
                ui.label(
                    if self.patchbay.live_apply
                        && self.patchbay.changed_at.is_some()
                        && !stale
                        && !warnings
                        && !errors
                    {
                        "Live apply is queued"
                    } else {
                        "Changes are waiting to be applied"
                    },
                );
            }
            if Icon::Plus.button(ui, "Add mix").clicked() {
                self.patchbay
                    .edit(|g| g.nodes.push(Node::new(g.new_node_id("mix"), NodeKind::Mix)));
            }
            if ui.button("Add vocoder").clicked() {
                self.patchbay.edit(|g| {
                    g.nodes.push(Node::new(
                        g.new_node_id("vocoder"),
                        NodeKind::Vocoder {
                            settings: Default::default(),
                        },
                    ))
                });
            }
            self.application_menu(ui, &g);
            if ui
                .add_enabled_ui(
                    self.patchbay
                        .cable
                        .as_ref()
                        .is_some_and(|id| g.link(id).is_some()),
                    |ui| Icon::Plug.button(ui, "Insert plugin…"),
                )
                .inner
                .clicked()
            {
                self.patchbay.insert_on = self.patchbay.cable.clone();
                self.open_picker();
            }
            let can_remove = self.patchbay.cable.is_some()
                || self
                    .patchbay
                    .node
                    .as_ref()
                    .is_some_and(|id| g.node(id).is_some_and(|n| removable(&n.kind)));
            if ui
                .add_enabled_ui(can_remove, |ui| {
                    Icon::Trash.button(ui, "Disconnect / remove")
                })
                .inner
                .clicked()
            {
                self.patchbay.remove_selection();
            }
            if ui
                .add_enabled(
                    g != default && !self.patchbay.applying,
                    egui::Button::new("Reset routing"),
                )
                .on_hover_text(
                    "Restore the default nodes and cables in a draft. Review it, then click Apply.",
                )
                .clicked()
            {
                self.patchbay.live_apply = false;
                self.patchbay.node = None;
                self.patchbay.cable = None;
                self.patchbay.source = None;
                self.patchbay.target = None;
                self.patchbay.edit(|draft| *draft = default);
            }
            if ui
                .add_enabled(
                    changed && !self.patchbay.applying,
                    egui::Button::new("Cancel draft"),
                )
                .clicked()
            {
                self.patchbay.draft = None;
                self.patchbay.base = None;
                self.patchbay.accept = false;
                self.patchbay.undo.clear();
                self.patchbay.redo.clear();
                self.patchbay.changed_at = None;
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
                apply = true;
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
                        self.patchbay.undo = vec![live.graph.clone()];
                        self.patchbay.redo.clear();
                        self.patchbay.draft = Some(graph);
                        self.patchbay.accept = false;
                        self.patchbay.changed_at = Some(Instant::now());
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
        if changed
            && self.patchbay.live_apply
            && !stale
            && !warnings
            && !errors
            && !self.patchbay.applying
            && let Some(edited) = self.patchbay.changed_at
        {
            let remaining = Duration::from_millis(250).saturating_sub(edited.elapsed());
            if remaining.is_zero() {
                apply = true;
            } else {
                ui.ctx().request_repaint_after(remaining);
            }
        }
        if apply && self.patchbay.graph() == Some(&g) {
            self.patchbay.applying = true;
            self.link.send(Request::ApplyGraph {
                base_revision: g.revision,
                graph: g.clone(),
                accept_warnings: self.patchbay.accept,
            });
        }
        let mut g = g;
        for node in &mut g.nodes {
            if let NodeKind::Plugin { plugin, .. } = &node.kind
                && node.label.is_none()
            {
                let name = if self.fx.effects.iter().any(|fx| fx.id == node.id) {
                    self.section_title(&crate::desktop::SectionId::Plugin(node.id.clone()))
                } else if let Some(p) = self.fx.plugins.as_ref().and_then(|l| l.installed(plugin)) {
                    p.name.clone()
                } else {
                    plugin
                        .rsplit(['#', ':', '/'])
                        .next()
                        .unwrap_or(plugin)
                        .replace(['-', '_'], " ")
                };
                node.label = Some(name);
            }
        }
        egui::Panel::bottom("routing-shortcuts").exact_size(24.0).show(ui, |ui| {
            ui.label(RichText::new("Delete removes selection  ·  Ctrl+Z undo  ·  Ctrl+Shift+Z / Ctrl+Y redo  ·  Ctrl+scroll zoom").color(theme::DIM).small());
        });
        self.route_inspector(ui, &g);
        ui.scope(|ui| {
            ui.shrink_clip_rect(ui.available_rect_before_wrap());
            egui::ScrollArea::both()
                .id_salt("patch-canvas")
                .auto_shrink([false, false])
                .show(ui, |ui| self.canvas(ui, &g));
        });
    }

    fn application_menu(&mut self, ui: &mut Ui, graph: &Graph) {
        let mut selected = None;
        ui.menu_button("Add application…", |ui| {
            let applications = self
                .patchbay
                .live
                .as_ref()
                .map_or(&[][..], |info| info.applications.as_slice());
            if applications.is_empty() {
                ui.label("No application playback streams. Start playing audio to add one.");
            }
            egui::ScrollArea::vertical()
                .max_height(250.0)
                .show(ui, |ui| {
                    for app in applications {
                        let choice = ui.button(app.display_name()).on_hover_text(&app.id);
                        if choice.clicked() {
                            selected = Some(app.clone());
                            ui.close();
                        }
                    }
                });
        });
        if let Some(application) = selected {
            let id = graph.new_node_id("application");
            self.patchbay.edit(|g| {
                g.nodes
                    .push(Node::new(&id, NodeKind::Application { application }))
            });
            self.patchbay.node = Some(id);
            self.patchbay.cable = None;
        }
    }

    fn node_appearance(&mut self, ui: &mut Ui, node: &Node) {
        ui.push_id(("node-appearance", &node.id), |ui| {
            let pending = ui.scope_id().with("name");
            let mut name = ui
                .data(|data| data.get_temp::<String>(pending))
                .unwrap_or_else(|| node.title().to_owned());
            let label = ui.label("Node name");
            let edit = ui
                .add(egui::TextEdit::singleline(&mut name).char_limit(80))
                .labelled_by(label.id);
            if edit.changed() {
                ui.data_mut(|data| data.insert_temp(pending, name.clone()));
            }
            if edit.lost_focus()
                && let Some(name) = ui.data_mut(|data| data.remove_temp::<String>(pending))
            {
                let name = name.trim();
                self.patchbay.edit(|g| {
                    if let Some(n) = g.node_mut(&node.id) {
                        n.label = (!name.is_empty()).then(|| name.to_owned());
                    }
                });
            }
            ui.horizontal(|ui| {
                let label = ui.label("Header color");
                let custom = self.ws.desktop.routing_colors.get(&node.id).copied();
                let [r, g, b, _] = header_color(&node.kind).to_array();
                let mut color = custom.unwrap_or([r, g, b]);
                if ui
                    .color_edit_button_srgb(&mut color)
                    .labelled_by(label.id)
                    .changed()
                {
                    self.ws
                        .desktop
                        .routing_colors
                        .insert(node.id.clone(), color);
                    self.layout_changed();
                }
                if custom.is_some() && ui.small_button("Reset color").clicked() {
                    self.ws.desktop.routing_colors.remove(&node.id);
                    self.layout_changed();
                }
            });
        });
    }

    fn route_inspector(&mut self, ui: &mut Ui, graph: &Graph) {
        let narrow = ui.available_width() < 740.0;
        let state = ui.scope_id().with("routing-inspector-expanded");
        if std::mem::take(&mut self.patchbay.reveal_inspector) {
            ui.data_mut(|data| data.insert_temp(state, true));
        }
        let expanded = ui
            .data(|data| data.get_temp::<bool>(state))
            .unwrap_or(!narrow);
        let is_open = !narrow || expanded;
        let panel = if narrow {
            let height = if is_open {
                (ui.available_height() * 0.42).max(32.0)
            } else {
                33.0
            };
            egui::Panel::bottom("routing-inspector-narrow").exact_size(height)
        } else {
            egui::Panel::right("routing-inspector-wide").exact_size(320.0)
        };
        panel
            .frame(
                egui::Frame::new()
                    .fill(theme::CARD)
                    .inner_margin(egui::Margin::same(6)),
            )
            .show(ui, |ui| {
                if narrow {
                    let label = if expanded {
                        "Hide inspector"
                    } else {
                        "Show inspector"
                    };
                    if ui.button(label).clicked() {
                        ui.data_mut(|data| data.insert_temp(state, !expanded));
                    }
                } else {
                    ui.strong("Inspector");
                }
                if !is_open {
                    return;
                }
                egui::ScrollArea::vertical()
                    .id_salt("routing-inspector-content")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        self.cable_toolbar(ui, graph);
                        let Some(id) = self.patchbay.node.clone() else {
                            return;
                        };
                        let Some(node) = graph.node(&id) else { return };
                        ui.separator();
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::Label::new(egui::RichText::new(node.title()).strong())
                                    .truncate(),
                            );
                            if Icon::Close.button(ui, "Clear node selection").clicked() {
                                self.patchbay.node = None;
                            }
                        });
                        self.node_appearance(ui, node);
                        ui.spacing_mut().slider_width = 86.0;
                        self.inspect_port_levels(ui, node);
                        match node.kind {
                            NodeKind::Application { ref application } => {
                                let active = self
                                    .patchbay
                                    .live
                                    .as_ref()
                                    .and_then(|live| live.graph.node(&id))
                                    .is_some_and(|live| live.kind == node.kind);
                                let applications = self
                                    .patchbay
                                    .live
                                    .as_ref()
                                    .map_or(&[][..], |info| info.applications.as_slice());
                                let available =
                                    applications.iter().any(|app| app.id == application.id);
                                let preferred_available = applications.iter().any(|app| {
                                    app.id == application.id && app.title == application.title
                                });
                                let mut selected = None;
                                egui::ComboBox::from_id_salt(("application-source", &id))
                                    .selected_text(application.display_name())
                                    .truncate()
                                    .show_ui(ui, |ui| {
                                        if application.title.is_some()
                                            && ui.button("Any instance of this app").clicked()
                                        {
                                            selected = Some(mico_graph::Application {
                                                title: None,
                                                ..application.clone()
                                            });
                                        }
                                        for app in applications {
                                            if ui
                                                .selectable_label(
                                                    app.id == application.id
                                                        && app.title == application.title,
                                                    app.display_name(),
                                                )
                                                .on_hover_text(&app.id)
                                                .clicked()
                                            {
                                                selected = Some(app.clone());
                                            }
                                        }
                                    });
                                if !active {
                                    ui.label(
                                        RichText::new("Apply the draft to capture playback")
                                            .color(theme::WARN),
                                    );
                                } else if !available {
                                    ui.label(
                                        RichText::new("Waiting for application playback")
                                            .color(theme::DIM),
                                    );
                                } else if application.title.is_some() && !preferred_available {
                                    ui.label(
                                        RichText::new("Using another instance of this app")
                                            .color(theme::DIM),
                                    );
                                }
                                if let Some(application) = selected {
                                    self.patchbay.edit(|g| {
                                        if let Some(node) = g.node_mut(&id) {
                                            node.kind = NodeKind::Application { application };
                                        }
                                    });
                                }
                            }
                            NodeKind::Plugin { .. } => {
                                if let Some(effect) = self.fx.effects.iter().find(|fx| fx.id == id)
                                {
                                    let mut enabled = effect.enabled;
                                    if ui.checkbox(&mut enabled, "Plugin enabled").changed() {
                                        self.set_effect_enabled(&id, enabled);
                                    }
                                    self.plugin_controls(ui, &id);
                                } else {
                                    ui.label("Apply the draft to tune this plugin.");
                                }
                                ui.separator();
                                let (prev, next) = neighbors(graph, &id);
                                for (other, label) in [
                                    (prev, "Swap with previous plugin"),
                                    (next, "Swap with next plugin"),
                                ] {
                                    if let Some(other) = other
                                        && ui.button(label).on_hover_text(other.title()).clicked()
                                    {
                                        self.patchbay
                                            .edit(|graph| swap_plugins(graph, &id, &other.id));
                                    }
                                }
                            }
                            NodeKind::Microphone => self.level_slider(
                                ui,
                                mico_ipc::Target::Mic,
                                "Mic volume",
                                -60.0..=20.0,
                            ),
                            NodeKind::Soundboard => {
                                self.level_slider(
                                    ui,
                                    mico_ipc::Target::ClipsToMic,
                                    "Call send",
                                    -60.0..=12.0,
                                );
                                self.level_slider(
                                    ui,
                                    mico_ipc::Target::ClipsToMonitor,
                                    "Headphone send",
                                    -60.0..=12.0,
                                );
                            }
                            NodeKind::MicoMic => self.level_slider(
                                ui,
                                mico_ipc::Target::Master,
                                "Call output",
                                -60.0..=12.0,
                            ),
                            NodeKind::Headphones => {
                                self.headphones_device(ui);
                                self.level_slider(
                                    ui,
                                    mico_ipc::Target::Monitor,
                                    "Headphones output",
                                    -60.0..=12.0,
                                );
                            }
                            NodeKind::Vocoder { settings } => {
                                use mico_graph::VocoderSettings as Bounds;

                                let mut next = settings;
                                ui.add(
                                    egui::Slider::new(
                                        &mut next.bands,
                                        Bounds::MIN_BANDS..=Bounds::MAX_BANDS,
                                    )
                                    .text("Bands"),
                                );
                                ui.add(
                                    egui::Slider::new(
                                        &mut next.low_hz,
                                        Bounds::MIN_HZ..=next.high_hz - Bounds::MIN_SPAN_HZ,
                                    )
                                    .logarithmic(true)
                                    .text("Low frequency")
                                    .suffix(" Hz"),
                                );
                                ui.add(
                                    egui::Slider::new(
                                        &mut next.high_hz,
                                        next.low_hz + Bounds::MIN_SPAN_HZ..=Bounds::MAX_HZ,
                                    )
                                    .logarithmic(true)
                                    .text("High frequency")
                                    .suffix(" Hz"),
                                );
                                if next != settings {
                                    self.patchbay.edit(|graph| {
                                        if let Some(node) = graph.node_mut(&id) {
                                            node.kind = NodeKind::Vocoder { settings: next };
                                        }
                                    });
                                }
                                let output = Endpoint::new(&id, "out");
                                if !graph.reaches(&output, mico_graph::HEADPHONES)
                                    && ui.button("Send to headphones").clicked()
                                {
                                    self.patchbay.edit(|graph| {
                                        let _ = mico_graph::send_to_headphones(graph, &output);
                                    });
                                }
                                self.headphones_device(ui);
                                self.mic_test_button(ui);
                                if let Some(carrier) =
                                    graph.links_to(&id).find(|link| link.to.port == "carrier")
                                    && self
                                        .fx
                                        .effects
                                        .iter()
                                        .any(|effect| effect.id == carrier.from.node)
                                {
                                    self.plugin_controls(ui, &carrier.from.node);
                                }
                                let call_mix = mico_graph::CALL_MIX;
                                let voice =
                                    graph.links_to(&id).find(|link| link.to.port == "voice");
                                let dry = voice.and_then(|voice| {
                                    graph.links_to(call_mix).find(|link| {
                                        link.from == voice.from && link.to.port == "in"
                                    })
                                });
                                if let Some(dry) = dry
                                    && graph.links_to(&id).any(|link| link.to.port == "carrier")
                                    && ui.button("Replace dry mic in call").clicked()
                                {
                                    let cable = dry.id.clone();
                                    self.patchbay.edit(|graph| {
                                        if let Some(link) =
                                            graph.links.iter_mut().find(|link| link.id == cable)
                                        {
                                            link.from = Endpoint::new(&id, "out");
                                        }
                                    });
                                }
                            }
                            NodeKind::Mix => {
                                ui.separator();
                                ui.strong("Inputs");
                                for cable in graph.links_to(&id) {
                                    let source = port_title(graph, &cable.from);
                                    ui.horizontal(|ui| {
                                        // Keep the gain visible even when the source name is long.
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                self.cable_gain(ui, cable, "Gain");
                                                ui.add(egui::Label::new(&source).truncate())
                                                    .on_hover_text(&source);
                                            },
                                        );
                                    });
                                    if let Some(level) = self.meters.mix_inputs.get(&cable.id) {
                                        crate::app::meter(ui, level.peak, level.rms, &source);
                                    }
                                }
                            }
                        }
                    });
            });
    }

    fn inspect_port_levels(&mut self, ui: &mut Ui, node: &Node) {
        let silence = mico_ipc::MeterPair {
            peak: f32::NEG_INFINITY,
            rms: f32::NEG_INFINITY,
        };
        let mut ports = node
            .kind
            .inputs()
            .iter()
            .map(|port| (port, false))
            .chain(node.kind.outputs().iter().map(|port| (port, true)))
            .map(|(port, output)| {
                let label = match (&node.kind, port.name) {
                    (NodeKind::Microphone, _) => "Microphone output",
                    (NodeKind::Soundboard, "call") => "Call send output",
                    (NodeKind::Soundboard, _) => "Headphones send output",
                    (NodeKind::Application { .. }, _) => "Application output",
                    (NodeKind::Plugin { .. }, "in") => "Plugin input",
                    (NodeKind::Plugin { .. }, "sidechain") => "Sidechain input",
                    (NodeKind::Plugin { .. }, _) => "Plugin output",
                    (NodeKind::Vocoder { .. }, "voice") => "Voice input",
                    (NodeKind::Vocoder { .. }, "carrier") => "Carrier input",
                    (NodeKind::Vocoder { .. }, _) => "Vocoded output",
                    (NodeKind::Mix, "in") => "Summed input",
                    (NodeKind::Mix, _) => "Summed output",
                    (NodeKind::MicoMic, _) => "Mico Mic input",
                    (NodeKind::Headphones, _) => "Headphones input",
                };
                let endpoint = Endpoint::new(&node.id, port.name);
                (
                    label,
                    port_level(&self.meters, node, &endpoint, output).unwrap_or(silence),
                )
            });
        if let Some(first) = ports.next() {
            let second = ports.next();
            self.patchbay
                .sample_levels(&node.id, first.1.rms, second.map(|(_, level)| level.rms));
            for (index, (label, level)) in [Some(first), second].into_iter().flatten().enumerate() {
                ui.label(label);
                crate::app::meter(ui, level.peak, level.rms, label);
                self.patchbay.draw_level_history(ui, index);
            }
        }
    }

    fn cable_gain(&mut self, ui: &mut Ui, cable: &Link, caption: &str) {
        let key = ui.scope_id().with(("cable-gain", &cable.id));
        let mut gain = ui.data(|d| d.get_temp::<f32>(key)).unwrap_or(cable.gain_db);
        let control = ui.add(
            egui::DragValue::new(&mut gain)
                .range(-60.0..=24.0)
                .speed(0.25)
                .suffix(" dB")
                .prefix(format!("{caption} ")),
        );
        if control.dragged() {
            ui.data_mut(|d| d.insert_temp(key, gain));
        } else if control.drag_stopped() || control.changed() {
            ui.data_mut(|d| d.remove::<f32>(key));
            self.patchbay.edit(|g| {
                if let Some(l) = g.links.iter_mut().find(|l| l.id == cable.id) {
                    l.gain_db = gain;
                }
            });
        }
    }

    fn cable_toolbar(&mut self, ui: &mut Ui, g: &Graph) {
        ui.vertical(|ui| {
            let port_menu = |ui: &mut Ui, selected: &mut Option<Endpoint>, output: bool| {
                let caption = if output { "Source" } else { "Destination" };
                egui::ComboBox::from_id_salt(caption)
                    .width(ui.available_width().min(220.0))
                    .truncate()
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
                .width((ui.available_width() - 42.0).clamp(80.0, 170.0))
                .truncate()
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
                self.cable_gain(ui, l, "Cable gain");
            }
        });
    }

    fn canvas(&mut self, ui: &mut Ui, g: &Graph) {
        let mut locations = locations(g, &self.ws.desktop.routing);
        let scale = self.patchbay.zoom;
        let dims = locations.values().fold(vec2(785.0, 410.0), |size, p| {
            size.max(p.to_vec2() + vec2(190.0, 110.0))
        });
        let (stage, response) =
            ui.allocate_exact_size((dims * scale).max(ui.available_size()), Sense::click());
        if ui.rect_contains_pointer(stage) {
            let zoom = ui.input(|i| i.zoom_delta());
            if (zoom - 1.0).abs() > f32::EPSILON {
                self.patchbay.zoom = (scale * zoom).clamp(0.5, 1.75);
            }
        }
        ui.painter().rect_filled(stage, 10, theme::BG);
        let origin = stage.min;
        let sizes = vec2(155.0, 80.0) * scale;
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
            let p = origin + locations[&n.id].to_vec2() * scale;
            for (i, port) in n.kind.inputs().iter().enumerate() {
                inputs.insert(
                    Endpoint::new(&n.id, port.name),
                    p + vec2(0.0, 42.0 + i as f32 * 19.0) * scale,
                );
            }
            for (i, port) in n.kind.outputs().iter().enumerate() {
                outputs.insert(
                    Endpoint::new(&n.id, port.name),
                    p + vec2(sizes.x, (42.0 + i as f32 * 19.0) * scale),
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
                    theme::ACCENT.gamma_multiply(0.65)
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
        let dragged = egui::DragAndDrop::payload::<Endpoint>(ui.ctx());
        if let Some(source) = dragged.as_deref().or(self.patchbay.source.as_ref())
            && let Some(&from) = outputs.get(source)
            && let Some(to) = ui.input(|input| input.pointer.hover_pos())
            && stage.contains(to)
        {
            ui.painter().add(egui::Shape::line(
                cable_points(from, to),
                Stroke::new(2.0, theme::ACCENT),
            ));
        }
        for n in &g.nodes {
            let p = locations.remove(&n.id).expect("every node has a position");
            let rect = Rect::from_min_size(origin + p.to_vec2() * scale, sizes);
            let mix = matches!(n.kind, NodeKind::Mix);
            let title_rect = Rect::from_min_max(
                rect.min + vec2(5.0, -4.0) * scale,
                rect.min + vec2(150.0, 29.0) * scale,
            );
            let title = ui
                .interact(
                    title_rect,
                    ui.scope_id().with(("node", &n.id)),
                    Sense::click_and_drag(),
                )
                .on_hover_cursor(egui::CursorIcon::Grab)
                .on_hover_text(n.title());
            if title.clicked() || title.drag_started() {
                self.patchbay.node = Some(n.id.clone());
                self.patchbay.cable = None;
            }
            if title.dragged() {
                let d = title.drag_delta() / scale;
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
                if mix { 14 } else { 8 },
                if mix { MIX_FILL } else { theme::CARD },
                Stroke::new(
                    1.0,
                    if self.patchbay.node.as_ref() == Some(&n.id) {
                        theme::ACCENT
                    } else if mix {
                        MIX_COLOR.gamma_multiply(0.6)
                    } else {
                        theme::LINE
                    },
                ),
                egui::StrokeKind::Inside,
            );
            let tab = self.ws.desktop.routing_colors.get(&n.id).map_or_else(
                || header_color(&n.kind),
                |&[r, g, b]| Color32::from_rgb(r, g, b),
            );
            let text = if tab.intensity() > 0.42 {
                Color32::BLACK
            } else {
                Color32::WHITE
            };
            ui.painter().rect_filled(
                title_rect,
                egui::CornerRadius {
                    nw: 7,
                    ne: 7,
                    sw: 3,
                    se: 3,
                },
                tab,
            );
            for x in [0.0, 3.0] {
                for y in [-3.0, 0.0, 3.0] {
                    ui.painter().circle_filled(
                        title_rect.left_center() + vec2(8.0 + x, y) * scale,
                        scale,
                        text.gamma_multiply(0.7),
                    );
                }
            }
            let text_left = title_rect.left_center() + vec2(20.0, 0.0) * scale;
            let name = if mix {
                format!("Σ  {}", n.title())
            } else {
                n.title().to_owned()
            };
            let header_painter = ui
                .painter()
                .with_clip_rect(title_rect.shrink2(vec2(5.0, 0.0) * scale));
            header_painter.text(
                text_left,
                Align2::LEFT_CENTER,
                ellipsize(&name, 18),
                FontId::proportional(14.0 * scale),
                text,
            );
            for (ports, out) in [(&inputs, false), (&outputs, true)] {
                for (port, p) in ports.iter().filter(|(e, _)| e.node == n.id) {
                    let r = ui
                        .interact(
                            Rect::from_center_size(*p, Vec2::splat(22.0 * scale.max(0.75))),
                            ui.scope_id().with((port, out)),
                            if out {
                                Sense::click_and_drag()
                            } else {
                                Sense::click()
                            },
                        )
                        .on_hover_cursor(egui::CursorIcon::Crosshair);
                    let port_name = port_title(g, port);
                    r.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Button, true, &port_name)
                    });
                    if out {
                        r.dnd_set_drag_payload(port.clone());
                        if r.clicked() {
                            self.patchbay.source = Some(port.clone());
                        }
                    } else if let Some(from) = r.dnd_release_payload::<Endpoint>() {
                        self.patchbay.connect((*from).clone(), port.clone());
                        self.patchbay.source = None;
                    } else if r.clicked() {
                        if let Some(from) = self.patchbay.source.take() {
                            self.patchbay.connect(from, port.clone());
                        } else {
                            self.patchbay.target = Some(port.clone());
                        }
                    }
                    ui.painter().circle_filled(
                        *p,
                        5.0 * scale,
                        if r.hovered() || self.patchbay.source.as_ref() == Some(port) {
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
                        *p + vec2(dx, 0.0) * scale,
                        align,
                        port_label(&port.port),
                        FontId::proportional(11.0 * scale),
                        theme::DIM,
                    );
                    let bar = Rect::from_min_size(
                        *p + vec2(if out { -57.0 } else { 9.0 }, 7.0) * scale,
                        vec2(48.0, 3.0) * scale,
                    );
                    ui.painter().rect_filled(bar, 1, theme::LINE);
                    if let Some(level) = port_level(&self.meters, n, port, out) {
                        let rms = ((level.rms + 60.0) / 60.0).clamp(0.0, 1.0);
                        let peak = ((level.peak + 60.0) / 60.0).clamp(0.0, 1.0);
                        let color = if out { theme::ACCENT } else { MIX_COLOR };
                        if peak > 0.0 {
                            ui.painter().rect_filled(
                                Rect::from_min_size(
                                    bar.min,
                                    vec2(bar.width() * peak, bar.height()),
                                ),
                                1,
                                color.gamma_multiply(0.35),
                            );
                        }
                        if rms > 0.0 {
                            ui.painter().rect_filled(
                                Rect::from_min_size(bar.min, vec2(bar.width() * rms, bar.height())),
                                1,
                                color,
                            );
                        }
                    }
                }
            }
        }
    }
}

impl Patchbay {
    fn sample_levels(&mut self, id: &str, input: f32, output: Option<f32>) {
        if self.history_node.as_deref() != Some(id) {
            self.history_node = Some(id.into());
            self.level_history.clear();
            self.sampled_at = None;
        }
        if self
            .sampled_at
            .is_none_or(|t| t.elapsed() >= Duration::from_millis(50))
        {
            self.sampled_at = Some(Instant::now());
            if self.level_history.len() == 80 {
                self.level_history.pop_front();
            }
            self.level_history.push_back(
                [input, output.unwrap_or(f32::NEG_INFINITY)]
                    .map(|db| ((db + 60.0) / 60.0).clamp(0.0, 1.0)),
            );
        }
    }

    fn draw_level_history(&self, ui: &mut Ui, channel: usize) {
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 46.0), Sense::hover());
        ui.painter().rect_filled(rect, 4, theme::BG);
        let points: Vec<_> = self
            .level_history
            .iter()
            .rev()
            .enumerate()
            .map(|(i, levels)| {
                pos2(
                    rect.right() - i as f32 * rect.width() / 80.0,
                    rect.bottom() - 2.0 - levels[channel] * (rect.height() - 4.0),
                )
            })
            .collect();
        if points.len() > 1 {
            ui.painter()
                .add(egui::Shape::line(points, Stroke::new(1.5, theme::ACCENT)));
        }
    }
}

fn neighbors<'a>(g: &'a Graph, id: &str) -> (Option<&'a Node>, Option<&'a Node>) {
    let plugin = |id| {
        g.node(id)
            .filter(|n| matches!(n.kind, NodeKind::Plugin { .. }))
    };
    let previous = g.links_to(id).find(|l| l.to.port == "in").and_then(|l| {
        (g.links_from(&l.from.node).count() == 1)
            .then(|| plugin(l.from.node.as_str()))
            .flatten()
    });
    let next = if g.links_from(id).count() == 1 {
        g.links_from(id)
            .next()
            .filter(|l| l.to.port == "in")
            .and_then(|l| plugin(l.to.node.as_str()))
    } else {
        None
    };
    (previous, next)
}

fn swap_plugins(g: &mut Graph, first: &str, second: &str) {
    for link in &mut g.links {
        if link.to.port == "sidechain" {
            continue;
        }
        for endpoint in [&mut link.from, &mut link.to] {
            if endpoint.node == first {
                endpoint.node = second.into();
            } else if endpoint.node == second {
                endpoint.node = first.into();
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
        "sidechain" => "Sidechain",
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

fn ellipsize(title: &str, max: usize) -> String {
    let mut s: String = title.chars().take(max).collect();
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
    let mut columns = HashMap::new();
    let mut rows = HashMap::new();
    let order = g.order().unwrap_or_else(|_| (0..g.nodes.len()).collect());
    for n in order.into_iter().map(|i| &g.nodes[i]) {
        let depth = g
            .links_to(&n.id)
            .filter_map(|link| columns.get(&link.from.node))
            .map(|column| column + 1)
            .max()
            .unwrap_or(0);
        let (min_col, y) = match n.id.as_str() {
            "mic" => (0, 32.0),
            "board" => (0, 220.0),
            "call-mix" => (2, 90.0),
            "headphones-mix" => (2, 255.0),
            "call" => (3, 90.0),
            "headphones" => (3, 255.0),
            _ => {
                let plugin = matches!(n.kind, NodeKind::Plugin { .. });
                let min_col = match n.kind {
                    NodeKind::Application { .. } => 0,
                    NodeKind::Plugin { .. } => 1,
                    _ => 2,
                };
                let column = depth.max(min_col);
                let row = rows.entry((column, plugin)).or_insert(0);
                let y = if plugin && *row == 0 {
                    32.0
                } else {
                    360.0 + *row as f32 * 94.0
                };
                *row += 1;
                (min_col, y)
            }
        };
        let column = depth.max(min_col);
        columns.insert(n.id.clone(), column);
        let point = pos2(22.0 + column as f32 * 184.0, y);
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
                applications: vec![],
            },
            false,
        );
        canvas
            .insert(
                &id,
                "ladspa:123".into(),
                false,
                "Compressor",
                BTreeMap::new(),
            )
            .unwrap();
        assert_eq!(canvas.live.unwrap().graph, graph);
        let draft = canvas.draft.unwrap();
        assert_eq!(draft.links.len(), graph.links.len() + 1);
        assert_eq!(draft.nodes.len(), graph.nodes.len() + 1);
    }

    #[test]
    fn swapping_adjacent_plugins_keeps_instances_and_connection_gains() {
        let mut graph = mico_graph::default_graph();
        for (index, id, enabled) in [(0, "gate", false), (1, "compressor", true)] {
            let plugin = Node::new(
                id,
                NodeKind::Plugin {
                    plugin: format!("clap:{id}"),
                    source: None,
                    sidechain: false,
                    enabled,
                    params: BTreeMap::from([("0".into(), index as f32)]),
                },
            );
            mico_graph::chain_insert(&mut graph, index, plugin).unwrap();
        }
        let link = graph
            .links
            .iter_mut()
            .find(|l| l.from.node == "gate")
            .unwrap();
        link.gain_db = -12.0;
        let cable = link.id.clone();
        let plugins = graph.nodes.clone();

        assert_eq!(neighbors(&graph, "gate").1.unwrap().id, "compressor");
        swap_plugins(&mut graph, "gate", "compressor");

        assert_eq!(
            mico_graph::mic_chain(&graph).unwrap(),
            ["compressor", "gate"]
        );
        assert_eq!(graph.nodes, plugins);
        assert_eq!(graph.link(&cable).unwrap().gain_db, -12.0);
        let positions = locations(&graph, &BTreeMap::new());
        assert!(positions["mic"].x < positions["compressor"].x);
        assert!(positions["compressor"].x < positions["gate"].x);
        assert!(positions["gate"].x < positions["call"].x);
    }
}
