//! The add menu: one searchable list of everything that can go on the Patch (node kinds,
//! installed plugins with Mico Picks first, running applications). Right-click on the canvas,
//! type on it, use the toolbar's Add, or drop a cable on empty space; the new module appears
//! there, connected to the cable when there is one.

use egui::{Pos2, RichText, Ui};
use mico_graph::{Application, Endpoint, Group, Node, NodeKind};
use mico_ipc::Request;

use super::Wire;
use crate::app::MicoApp;
use crate::{desktop::NodePos, theme};

/// The open add menu.
#[derive(Debug, Clone)]
pub(crate) struct Spawn {
    /// Where the module goes (canvas coordinates).
    pub(crate) at: Pos2,
    /// Where the menu is drawn (screen coordinates).
    pub(crate) screen: Pos2,
    pub(crate) query: String,
    /// Connect the new module to this cable end.
    pub(crate) wire: Option<Wire>,
    /// Put the new module on this cable.
    pub(crate) on_cable: Option<String>,
    pub(crate) focus: bool,
    pub(crate) highlighted: usize,
    /// The highlight moved by keyboard: bring it into view once.
    reveal: bool,
}

impl Spawn {
    pub(crate) fn new(at: Pos2, screen: Pos2) -> Self {
        Self {
            at,
            screen,
            query: String::new(),
            wire: None,
            on_cable: None,
            focus: true,
            highlighted: 0,
            reveal: false,
        }
    }
}

/// One thing the menu can add.
#[derive(Debug, Clone)]
enum Entry {
    Kind {
        kind: NodeKind,
        name: &'static str,
        hint: &'static str,
    },
    Plugin {
        reference: String,
        name: String,
        vendor: String,
        instrument: bool,
        sidechain: bool,
        notes: bool,
        params: std::collections::BTreeMap<String, f32>,
        pick: bool,
    },
    Install {
        name: String,
        url: String,
        /// The pick's id, when Mico can download it for this computer.
        pick: Option<String>,
    },
    Application(Application),
}

impl Entry {
    fn name(&self) -> String {
        match self {
            Entry::Kind { name, .. } => (*name).into(),
            Entry::Plugin { name, .. } | Entry::Install { name, .. } => name.clone(),
            Entry::Application(a) => a.display_name(),
        }
    }

    fn group(&self) -> Group {
        match self {
            Entry::Kind { kind, .. } => kind.group(),
            Entry::Plugin { instrument, .. } if *instrument => Group::Sources,
            Entry::Plugin { .. } | Entry::Install { .. } => Group::Effects,
            Entry::Application(_) => Group::Inputs,
        }
    }

    fn detail(&self) -> String {
        match self {
            Entry::Kind { hint, .. } => (*hint).into(),
            Entry::Plugin { vendor, pick, .. } if *pick => format!("Mico Pick · {vendor}"),
            Entry::Plugin { vendor, .. } => vendor.clone(),
            Entry::Install { pick: Some(_), .. } => "not installed · click to install".into(),
            Entry::Install { .. } => "not installed · how to install".into(),
            Entry::Application(_) => "application audio".into(),
        }
    }
}

pub(crate) fn group_label(g: Group) -> &'static str {
    match g {
        Group::Inputs => "Inputs",
        Group::Sources => "Sources",
        Group::Effects => "Effects",
        Group::Utilities => "Utilities",
        Group::Outputs => "Outputs",
    }
}

pub(crate) fn group_color(g: Group) -> egui::Color32 {
    crate::theme::Category::from(g).color()
}

impl MicoApp {
    /// Opens the add menu at screen point `screen`; the module goes in the middle of the view.
    pub fn open_add_menu(&mut self, screen: Pos2) {
        let at = self.patch.view.center();
        self.open_spawn(Spawn::new(at, screen));
    }

    /// Opens the add menu at canvas point `at`, drawn at screen point `screen`.
    pub(crate) fn open_spawn(&mut self, spawn: Spawn) {
        if self.fx.plugins.is_none() {
            self.link.send(Request::ListPlugins);
        }
        self.patch.spawn = Some(spawn);
    }

    fn spawn_entries(&self) -> Vec<Entry> {
        let g = self.patch.graph();
        let has = |id: &str| g.is_some_and(|g| g.node(id).is_some());
        let mut out = Vec::new();
        let kind = |kind: NodeKind, name, hint| Entry::Kind { kind, name, hint };
        if !has(mico_graph::MIC) {
            out.push(kind(NodeKind::microphone(), "Microphone", "your real mic"));
        }
        out.push(kind(
            NodeKind::soundboard(),
            "Soundboard",
            "plays its own clips",
        ));
        out.push(kind(
            NodeKind::player(),
            "Player",
            "plays a playlist, one track after another",
        ));
        out.push(kind(
            NodeKind::Keyboard,
            "Keyboard",
            "plays notes on instruments",
        ));
        out.push(kind(
            NodeKind::Lfo {
                target: Default::default(),
                rate_hz: 1.0,
                shape: Default::default(),
                phase: 0.0,
                skew: 0.5,
            },
            "LFO",
            "moves a plugin control back and forth",
        ));
        out.push(kind(
            NodeKind::Follower {
                target: Default::default(),
                attack_ms: 10.0,
                release_ms: 200.0,
            },
            "Envelope Follower",
            "moves a plugin control with a level",
        ));
        out.push(kind(NodeKind::Add, "Adder", "groups cables into one"));
        out.push(kind(NodeKind::Mix, "Mixer", "a level for each cable"));
        out.push(kind(NodeKind::gain(), "Gain", "a level"));
        out.push(kind(
            NodeKind::Pan { pan: 0.0 },
            "Pan",
            "left / right balance",
        ));
        out.push(kind(NodeKind::meter(), "Meter", "shows a level"));
        out.push(kind(
            NodeKind::Note {
                text: String::new(),
            },
            "Note",
            "a comment",
        ));
        out.push(kind(
            NodeKind::Vocoder {
                settings: Default::default(),
            },
            "Vocoder",
            "voice shapes a carrier",
        ));
        if !has(mico_graph::HEADPHONES) {
            out.push(kind(
                NodeKind::output(),
                "Headphones",
                "your headphones or speakers",
            ));
        }
        if let Some(info) = &self.patch.live {
            out.extend(info.applications.iter().cloned().map(Entry::Application));
        }
        if let Some(list) = &self.fx.plugins {
            let entry = |p: &mico_ipc::PluginInfo, params, pick| Entry::Plugin {
                reference: p.reference.clone(),
                name: p.name.clone(),
                vendor: p.vendor.clone(),
                instrument: p.audio_inputs == 0,
                sidechain: p.sidechain_inputs > 0,
                notes: p.note_input,
                params,
                pick,
            };
            for pick in &list.picks {
                match list.installed(&pick.reference) {
                    // once: a preset is a setting of the module (Automatic is a switch on
                    // Input Sensitivity), not another module
                    Some(p) if p.unsupported.is_none() => {
                        out.push(entry(p, Default::default(), true));
                    }
                    Some(_) => {}
                    None => {
                        if let Some(url) = pick.sources.iter().find_map(|s| s.https_url()) {
                            out.push(Entry::Install {
                                name: pick.name.clone(),
                                url: url.to_string(),
                                pick: pick.download().map(|_| pick.id.clone()),
                            });
                        }
                    }
                }
            }
            for p in &list.plugins {
                if p.unsupported.is_none() && !list.picks.iter().any(|k| k.reference == p.reference)
                {
                    out.push(entry(p, Default::default(), false));
                }
            }
        }
        out
    }

    /// Draws the add menu when open.
    pub(crate) fn spawn_menu(&mut self, ctx: &egui::Context) {
        let Some(mut spawn) = self.patch.spawn.take() else {
            return;
        };
        let q = spawn.query.to_lowercase();
        let wire_notes = match (&spawn.wire, self.patch.graph()) {
            (Some(w), Some(g)) => port_is_notes(g, &w.from, !w.reversed),
            _ => false,
        };
        let entries: Vec<Entry> = self
            .spawn_entries()
            .into_iter()
            .filter(|e| {
                q.is_empty()
                    || e.name().to_lowercase().contains(&q)
                    || e.detail().to_lowercase().contains(&q)
                    || group_label(e.group()).to_lowercase().contains(&q)
            })
            .filter(|e| match (&spawn.wire, &spawn.on_cable, e) {
                // a cable needs something with a matching input (or, dragged backwards, a
                // matching output): notes go to instruments, sound to sound
                (Some(w), _, Entry::Kind { kind, .. }) => {
                    let ports = if w.reversed {
                        kind.outputs()
                    } else {
                        kind.inputs()
                    };
                    ports.iter().any(|p| (p.channels == 0) == wire_notes)
                }
                (Some(w), _, Entry::Plugin { .. }) if wire_notes => !w.reversed && plugin_notes(e),
                (Some(w), _, Entry::Plugin { instrument, .. }) => w.reversed || !instrument,
                (Some(w), _, Entry::Application(_)) => w.reversed,
                (_, Some(_), Entry::Kind { kind, .. }) => {
                    kind.takes_sound() && !kind.outputs().is_empty()
                }
                (_, Some(_), Entry::Plugin { instrument, .. }) => !instrument,
                (_, Some(_), Entry::Application(_)) => false,
                _ => true,
            })
            .collect::<Vec<_>>();
        let mut entries = entries;
        entries.sort_by_key(Entry::group);
        spawn.highlighted = spawn.highlighted.min(entries.len().saturating_sub(1));
        let mut chosen = None;
        let mut close = false;
        // A fixed size that fits the window: the list never shrinks to what an earlier search
        // or a spot near the bottom left it (the area remembers its last size).
        let screen = ctx.content_rect();
        const HEAD: f32 = 70.0;
        let list_h = (screen.height() - HEAD - 16.0).clamp(120.0, 420.0);
        let at = egui::pos2(
            spawn
                .screen
                .x
                .min(screen.right() - 316.0)
                .max(screen.left()),
            spawn
                .screen
                .y
                .min(screen.bottom() - list_h - HEAD - 8.0)
                .max(screen.top()),
        );
        egui::Area::new(egui::Id::unique("patch-spawn"))
            .order(egui::Order::Foreground)
            .fixed_pos(at)
            .constrain(false)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style())
                    .fill(theme::CARD)
                    .stroke(egui::Stroke::new(1.0, theme::LINE))
                    .inner_margin(6)
                    .show(ui, |ui| {
                        ui.set_width(300.0);
                        let title = match (&spawn.wire, &spawn.on_cable) {
                            (Some(_), _) => "Add and connect",
                            (_, Some(_)) => "Insert on cable",
                            _ => "Add module",
                        };
                        ui.label(theme::caption(title));
                        let search = ui.add(
                            egui::TextEdit::singleline(&mut spawn.query)
                                .hint_text("Search modules and plugins")
                                .desired_width(f32::INFINITY),
                        );
                        search.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::TextInput, true, "Search modules")
                        });
                        if std::mem::take(&mut spawn.focus) {
                            search.request_focus();
                        }
                        if search.changed() {
                            spawn.highlighted = 0;
                            spawn.reveal = true;
                        }
                        ui.input(|i| {
                            if i.key_pressed(egui::Key::ArrowDown) {
                                spawn.highlighted =
                                    (spawn.highlighted + 1).min(entries.len().saturating_sub(1));
                                spawn.reveal = true;
                            }
                            if i.key_pressed(egui::Key::ArrowUp) {
                                spawn.highlighted = spawn.highlighted.saturating_sub(1);
                                spawn.reveal = true;
                            }
                            if i.key_pressed(egui::Key::Enter) && !entries.is_empty() {
                                chosen = Some(spawn.highlighted);
                            }
                            if i.key_pressed(egui::Key::Escape) {
                                close = true;
                            }
                        });
                        if self.fx.plugins.as_ref().is_some_and(|l| l.scanning) {
                            ui.label(RichText::new("Looking for plugins…").color(theme::DIM));
                        }
                        egui::ScrollArea::vertical()
                            .min_scrolled_height(list_h)
                            .max_height(list_h)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                let mut last = None;
                                let reveal = std::mem::take(&mut spawn.reveal);
                                for (i, e) in entries.iter().enumerate() {
                                    let group = e.group();
                                    if last != Some(group) {
                                        ui.add_space(3.0);
                                        ui.label(
                                            RichText::new(group_label(group))
                                                .size(11.0)
                                                .color(group_color(group)),
                                        );
                                        last = Some(group);
                                    }
                                    let highlighted = i == spawn.highlighted;
                                    let row = entry_row(ui, e, highlighted);
                                    if highlighted && reveal {
                                        // only when the keyboard moved it: the wheel scrolls freely
                                        row.scroll_to_me(None);
                                    }
                                    if row.clicked() {
                                        chosen = Some(i);
                                    }
                                }
                                if entries.is_empty() {
                                    ui.label(RichText::new("Nothing matches.").color(theme::DIM));
                                }
                            });
                    });
            });
        let clicked_away = ctx.input(|i| i.pointer.any_pressed())
            && !ctx
                .layer_id_at(ctx.input(|i| i.pointer.interact_pos().unwrap_or_default()))
                .is_some_and(|l| l.id == egui::Id::unique("patch-spawn"));
        if let Some(i) = chosen {
            match &entries[i] {
                Entry::Install {
                    pick: Some(id),
                    name,
                    ..
                } => self.install_pick(id, name, ctx),
                e => self.spawn_entry(&spawn, e.clone()),
            }
        } else if !close && !clicked_away {
            self.patch.spawn = Some(spawn);
        }
    }

    fn spawn_entry(&mut self, spawn: &Spawn, entry: Entry) {
        let Some(graph) = self.patch.graph() else {
            return;
        };
        let (kind, label) = match entry {
            Entry::Kind { kind, .. } => (kind, None),
            Entry::Application(application) => (
                NodeKind::Application {
                    application,
                    exclusive: false,
                },
                None,
            ),
            Entry::Install { url, .. } => {
                if let Err(e) = crate::open_external(&url) {
                    self.toast(format!("Could not open {url}: {e}"));
                }
                return;
            }
            Entry::Plugin {
                reference,
                name,
                instrument,
                sidechain,
                notes,
                params,
                ..
            } => {
                let base = name.split(" · ").next().unwrap_or(&name).to_string();
                let taken = |n: &str| graph.nodes.iter().any(|x| self.title(x) == n);
                let label = (1..)
                    .map(|i| {
                        if i == 1 {
                            base.clone()
                        } else {
                            format!("{base} {i}")
                        }
                    })
                    .find(|n| !taken(n))
                    .expect("unbounded");
                (
                    NodeKind::Plugin {
                        plugin: reference,
                        source: Some(instrument),
                        sidechain,
                        notes,
                        params,
                    },
                    Some(label),
                )
            }
        };
        let id = match kind.singleton_id() {
            Some(id) if graph.node(id).is_none() => id.to_string(),
            _ => graph.new_node_id(kind.id_prefix()),
        };
        let mut node = Node::new(&id, kind);
        node.label = label;
        // the port of the dragged cable's kind (notes or sound)
        let wire_notes = spawn
            .wire
            .as_ref()
            .is_some_and(|w| port_is_notes(graph, &w.from, !w.reversed));
        let pick = |ports: &'static [mico_graph::PortSpec]| {
            ports
                .iter()
                .find(|p| (p.channels == 0) == wire_notes)
                .map(|p| p.name)
        };
        let (first_in, first_out) = (pick(node.kind.inputs()), pick(node.kind.outputs()));
        self.desktop.routing.insert(
            id.clone(),
            NodePos {
                x: spawn.at.x,
                y: spawn.at.y,
            },
        );
        self.save_desktop();
        let wire = spawn.wire.clone();
        let on_cable = spawn.on_cable.clone();
        let request = self.patch.edit(|g| match (&wire, &on_cable) {
            (_, Some(cable)) => {
                let _ = mico_graph::insert_on_link(g, cable, node);
            }
            (Some(w), _) => {
                g.nodes.push(node);
                match (w.reversed, first_in, first_out) {
                    (false, Some(port), _) => {
                        g.connect(&w.from, &Endpoint::new(&id, port));
                    }
                    (true, _, Some(port)) => {
                        g.connect(&Endpoint::new(&id, port), &w.from);
                    }
                    _ => {}
                }
            }
            _ => g.nodes.push(node),
        });
        if let Some(r) = request {
            self.link.send(r);
        }
        self.patch.selected = [id].into();
        self.patch.cable = None;
    }
}

/// Port `end` (an output when `output`) carries notes.
fn port_is_notes(g: &mico_graph::Graph, end: &Endpoint, output: bool) -> bool {
    g.node(&end.node).is_some_and(|n| {
        let ports = if output {
            n.kind.outputs()
        } else {
            n.kind.inputs()
        };
        ports.iter().any(|p| p.name == end.port && p.channels == 0)
    })
}

/// A plugin entry that takes notes.
fn plugin_notes(e: &Entry) -> bool {
    matches!(e, Entry::Plugin { notes: true, .. })
}

fn entry_row(ui: &mut Ui, e: &Entry, highlighted: bool) -> egui::Response {
    let name = e.name();
    ui.add(
        egui::Button::new(RichText::new(&name).color(theme::TEXT))
            .right_text(RichText::new(e.detail()).size(10.5).color(theme::DIM))
            .fill(if highlighted {
                theme::CONTROL_HOVER
            } else {
                egui::Color32::TRANSPARENT
            })
            .frame_when_inactive(highlighted)
            .min_size(egui::vec2(ui.available_width(), 22.0)),
    )
}
