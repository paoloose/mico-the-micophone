//! The Patch: the canvas where the whole signal flow is edited (ADR 0002).
//!
//! Every edit applies immediately. Structural edits (nodes, cables, cable gains) send the
//! whole graph with `apply_graph`; live settings (on/off, levels, pan, names, notes) send
//! `set_node`. Both go onto one undo history. The canvas shows the graph optimistically:
//! the daemon's reply (or a refusal, which reloads its graph) settles it.

mod canvas;
mod keyboard;
mod modulators;
mod modules;
mod spawn;

use std::collections::{BTreeMap, BTreeSet, HashMap};

use egui::{Pos2, Rect, Vec2, pos2, vec2};
use mico_graph::{Endpoint, Graph, Link, Node, NodeKind};
use mico_ipc::{GraphInfo, NodePatch, Request};

pub(crate) use spawn::Spawn;

use crate::desktop::NodePos;

/// Undo steps kept.
const HISTORY: usize = 100;
/// Module width by kind, in canvas points.
/// Modules whose width can be changed (by the grip in their corner).
pub(crate) fn resizable(kind: &NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Plugin { .. }
            | NodeKind::Meter { .. }
            | NodeKind::Note { .. }
            | NodeKind::Vocoder { .. }
    )
}

/// Narrowest and widest a resized module can be.
pub(crate) const WIDTH_RANGE: (f32, f32) = (160.0, 640.0);

/// The width of module `node`: as resized, or its kind's.
pub(crate) fn width_of(
    widths: &std::collections::BTreeMap<String, f32>,
    node: &mico_graph::Node,
) -> f32 {
    widths
        .get(&node.id)
        .copied()
        .filter(|_| resizable(&node.kind))
        .map_or_else(
            || module_width(&node.kind),
            |w| w.clamp(WIDTH_RANGE.0, WIDTH_RANGE.1),
        )
}

/// Elements: small special-purpose nodes drawn as a shape instead of a module (the Adder).
pub(crate) fn is_element(kind: &NodeKind) -> bool {
    matches!(kind, NodeKind::Add)
}

/// Diameter of an element.
pub(crate) const ELEMENT: f32 = 30.0;

pub(crate) fn module_width(kind: &NodeKind) -> f32 {
    match kind {
        k if is_element(k) => ELEMENT,
        // Mico Delay has one control: no need for a wide module
        NodeKind::Plugin { plugin, .. } if plugin.ends_with("mico.delay") => 180.0,
        NodeKind::Plugin { .. } => 250.0,
        NodeKind::Vocoder { .. } => 220.0,
        // room for the queue's names
        NodeKind::Soundboard { .. } | NodeKind::Player { .. } => 260.0,
        NodeKind::Note { .. } => 200.0,
        NodeKind::Gain { .. } | NodeKind::Pan { .. } => 170.0,
        NodeKind::Meter { .. } => 260.0,
        NodeKind::Lfo { .. } | NodeKind::Follower { .. } => 250.0,
        _ => 200.0,
    }
}
/// Height of a module's title bar.
pub(crate) const TITLE_H: f32 = 22.0;
/// First port row below the title, then one row every `PORT_STEP`.
pub(crate) const PORT_TOP: f32 = TITLE_H + 12.0;
pub(crate) const PORT_STEP: f32 = 18.0;

/// Where a port sits relative to its module's top-left corner.
pub(crate) fn port_offset(kind: &NodeKind, port: &str, output: bool, width: f32) -> Option<Vec2> {
    let ports = if output {
        kind.outputs()
    } else {
        kind.inputs()
    };
    let i = ports.iter().position(|p| p.name == port)?;
    let x = if output { width } else { 0.0 };
    if is_element(kind) {
        return Some(vec2(x, ELEMENT / 2.0));
    }
    Some(vec2(x, PORT_TOP + i as f32 * PORT_STEP))
}

/// What the Patch shows and how it is being edited.
pub(crate) struct Patch {
    /// The daemon's last word.
    pub(crate) live: Option<GraphInfo>,
    /// What the canvas shows: `live`, or an edit on its way to the daemon.
    pub(crate) graph: Option<Graph>,
    undo: Vec<Graph>,
    redo: Vec<Graph>,
    /// An `apply_graph` is waiting for its reply.
    pub(crate) applying: bool,
    /// A structural edit made while another was applying: sent when it lands.
    queued: bool,
    /// The daemon graph the edits in `graph` start from. When the daemon has moved on
    /// (another client changed the patch), our edits are made again on top of its graph
    /// before they are sent (see [`rebase`]).
    base: Option<Graph>,
    /// Our edit was refused because the patch changed: rebase and send it again when the
    /// daemon's graph arrives. Counts the tries.
    retry: Option<u8>,
    pub(crate) selected: BTreeSet<String>,
    pub(crate) cable: Option<String>,
    /// The cable under the pointer (a click there selects it).
    pub(crate) hover_cable: Option<String>,
    /// The module a picker is about to choose (ringed on the canvas this frame), and the
    /// control (highlighted in its plugin from the next frame).
    pub(crate) hint: Option<String>,
    pub(crate) hint_param: Option<(String, String)>,
    pub(crate) hint_param_shown: Option<(String, String)>,
    /// The visible part of the canvas (canvas coordinates).
    pub(crate) view: Rect,
    /// A cable being dragged out of a port.
    pub(crate) wire: Option<Wire>,
    /// The add menu.
    pub(crate) spawn: Option<Spawn>,
    /// A lasso being drawn (start, current), canvas coordinates.
    pub(crate) lasso: Option<(Pos2, Pos2)>,
    /// Module rectangles drawn last frame (canvas coordinates).
    pub(crate) rects: HashMap<String, Rect>,
    /// Collapsed modules (title only).
    pub(crate) collapsed: BTreeSet<String>,
    /// A module whose name is being edited.
    pub(crate) renaming: Option<(String, String)>,
    /// The rename field has had its focus.
    pub(crate) rename_focused: bool,
    /// A live gesture (a value being dragged) already has its undo step.
    gesture: bool,
    /// The wire was started by dragging (released over a port or empty space).
    pub(crate) wire_dragging: bool,
    /// An Alt+drag is moving copies (the selection) instead of the module grabbed.
    pub(crate) dragging_copies: bool,
    /// Keyboard modules' octaves and held notes.
    pub(crate) keys: HashMap<String, keyboard::Keys>,
    /// The graph before a cable gain started moving.
    pub(crate) cable_drag_base: Option<Graph>,
    /// Where each module is this frame.
    pub(crate) positions: HashMap<String, Pos2>,
    /// Canvas to screen, as of the last frame.
    pub(crate) to_screen: egui::emath::TSTransform,
}

/// A cable being dragged from a port.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Wire {
    pub(crate) from: Endpoint,
    /// Dragged from an input: the cable goes the other way.
    pub(crate) reversed: bool,
}

impl Default for Patch {
    fn default() -> Self {
        Self {
            live: None,
            graph: None,
            undo: Vec::new(),
            redo: Vec::new(),
            applying: false,
            queued: false,
            base: None,
            retry: None,
            selected: BTreeSet::new(),
            cable: None,
            hover_cable: None,
            hint: None,
            hint_param: None,
            hint_param_shown: None,
            // nothing yet: the canvas fits the modules on its first frame
            view: Rect::ZERO,
            wire: None,
            spawn: None,
            lasso: None,
            rects: HashMap::new(),
            collapsed: BTreeSet::new(),
            renaming: None,
            rename_focused: false,
            gesture: false,
            wire_dragging: false,
            dragging_copies: false,
            keys: HashMap::new(),
            cable_drag_base: None,
            positions: HashMap::new(),
            to_screen: egui::emath::TSTransform::IDENTITY,
        }
    }
}

impl Patch {
    pub(crate) fn clear(&mut self) {
        *self = Self {
            view: self.view,
            collapsed: std::mem::take(&mut self.collapsed),
            ..Self::default()
        };
    }

    /// Starts renaming module `id`, whose name is `name`.
    pub(crate) fn start_rename(&mut self, id: &str, name: String) {
        self.renaming = Some((id.to_string(), name));
        self.rename_focused = false;
    }

    pub(crate) fn graph(&self) -> Option<&Graph> {
        self.graph.as_ref()
    }

    pub(crate) fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub(crate) fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// The daemon's graph arrived (`applied`: the reply to our `apply_graph`).
    pub(crate) fn snapshot(&mut self, info: GraphInfo, applied: bool) -> Option<Request> {
        if applied {
            self.applying = false;
            self.base = Some(info.graph.clone());
            self.retry = None;
        }
        self.live = Some(info);
        if self.applying {
            return None;
        }
        if self.retry.is_some() || self.queued {
            // send our edits again (refused as stale) or the ones made meanwhile, rebased
            // onto this graph if it is newer than theirs
            self.queued = false;
            return self.send_structure();
        }
        self.graph = self.live.as_ref().map(|i| i.graph.clone());
        self.base = self.graph.clone();
        self.forget_missing();
        None
    }

    /// Our `apply_graph` was refused: show the daemon's graph again.
    pub(crate) fn failed(&mut self) {
        self.applying = false;
        self.queued = false;
        self.retry = None;
        self.graph = self.live.as_ref().map(|i| i.graph.clone());
        self.base = self.graph.clone();
        self.forget_missing();
    }

    /// Our `apply_graph` was refused because the patch changed meanwhile. Keeps our edits to
    /// make them again on the daemon's next graph (ask for it); after a few tries, gives up
    /// like [`Patch::failed`] and returns false.
    pub(crate) fn conflicted(&mut self) -> bool {
        let tries = self.retry.unwrap_or(0) + 1;
        if tries > 3 {
            self.failed();
            return false;
        }
        self.applying = false;
        self.queued = false;
        self.retry = Some(tries);
        true
    }

    fn forget_missing(&mut self) {
        let Some(g) = &self.graph else { return };
        self.selected.retain(|id| g.node(id).is_some());
        if self.cable.as_ref().is_some_and(|c| g.link(c).is_none()) {
            self.cable = None;
        }
    }

    fn push_undo(&mut self, g: Graph) {
        self.undo.push(g);
        if self.undo.len() > HISTORY {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    /// The `apply_graph` for what the canvas shows (or queues it behind the one in flight).
    fn send_structure(&mut self) -> Option<Request> {
        let mut graph = self.graph.clone()?;
        if self.applying {
            self.queued = true;
            return None;
        }
        if let (Some(base), Some(live)) = (&self.base, &self.live)
            && base.revision != live.graph.revision
        {
            graph = rebase(base, &graph, &live.graph);
            self.graph = Some(graph.clone());
            self.base = Some(live.graph.clone());
            self.forget_missing();
        }
        self.applying = true;
        let base_revision = self.base.as_ref().map_or(graph.revision, |b| b.revision);
        Some(Request::ApplyGraph {
            base_revision,
            graph,
            accept_warnings: false,
        })
    }

    /// A structural edit: changes the graph, records an undo step and returns the request.
    pub(crate) fn edit(&mut self, f: impl FnOnce(&mut Graph)) -> Option<Request> {
        let before = self.graph.clone()?;
        let mut after = before.clone();
        f(&mut after);
        if after == before {
            return None;
        }
        self.push_undo(before);
        self.graph = Some(after);
        self.gesture = false;
        self.send_structure()
    }

    /// Changes what the canvas shows without sending it (a structural value being dragged);
    /// [`Patch::commit`] sends it when the gesture ends.
    pub(crate) fn preview(&mut self, f: impl FnOnce(&mut Graph)) {
        if let Some(g) = self.graph.as_mut() {
            f(g);
        }
    }

    /// Sends the previewed graph, with `before` as its undo step.
    pub(crate) fn commit(&mut self, before: Graph) -> Option<Request> {
        if self.graph.as_ref() == Some(&before) {
            return None;
        }
        self.push_undo(before);
        self.gesture = false;
        self.send_structure()
    }

    /// A live setting of node `id`. Several calls during one gesture (a drag) make one undo
    /// step; call [`Patch::end_gesture`] when it ends.
    pub(crate) fn set_node(&mut self, id: &str, patch: NodePatch) -> Option<Request> {
        let g = self.graph.as_mut()?;
        let before = g.clone();
        let node = g.node_mut(id)?;
        apply_patch(node, &patch);
        if *g == before {
            return None;
        }
        if !self.gesture {
            self.push_undo(before);
            self.gesture = true;
        }
        Some(Request::SetNode {
            node: id.to_string(),
            patch,
        })
    }

    pub(crate) fn end_gesture(&mut self) {
        self.gesture = false;
    }

    /// Undo or redo: restores a graph and returns the requests that make the daemon agree.
    pub(crate) fn step(&mut self, back: bool) -> Vec<Request> {
        let (from, to) = if back {
            (&mut self.undo, &mut self.redo)
        } else {
            (&mut self.redo, &mut self.undo)
        };
        let (Some(target), Some(current)) = (from.pop(), self.graph.clone()) else {
            return Vec::new();
        };
        to.push(current.clone());
        self.gesture = false;
        self.graph = Some(target.clone());
        self.forget_missing();
        restore(&current, &target, |g| {
            self.graph = Some(g);
            self.send_structure()
        })
    }
}

/// Requests that take the daemon from `current` to `target`: `set_node` for live settings,
/// and one `apply_graph` (from `send`) when the structure differs. Plugin on/off states are
/// live in the daemon even inside `apply_graph`, so they always go as `set_node`.
fn restore(
    current: &Graph,
    target: &Graph,
    send: impl FnOnce(Graph) -> Option<Request>,
) -> Vec<Request> {
    let mut out = Vec::new();
    if current.structure() != target.structure() {
        out.extend(send(target.clone()));
    }
    for n in &target.nodes {
        let Some(was) = current.node(&n.id) else {
            continue;
        };
        let mut patch = NodePatch::default();
        if was.enabled != n.enabled {
            patch.enabled = Some(n.enabled);
        }
        if was.kind.gain_db() != n.kind.gain_db() {
            patch.gain_db = n.kind.gain_db();
        }
        if let (NodeKind::Pan { pan: a }, NodeKind::Pan { pan: b }) = (&was.kind, &n.kind)
            && a != b
        {
            patch.pan = Some(*b);
        }
        if let (NodeKind::Note { text: a }, NodeKind::Note { text: b }) = (&was.kind, &n.kind)
            && a != b
        {
            patch.text = Some(b.clone());
        }
        if was.label != n.label {
            patch.label = Some(n.label.clone());
        }
        if patch != NodePatch::default() {
            out.push(Request::SetNode {
                node: n.id.clone(),
                patch,
            });
        }
    }
    out
}

/// Applies a live-settings patch to a node, as the daemon does.
pub(crate) fn apply_patch(node: &mut Node, patch: &NodePatch) {
    if let Some(on) = patch.enabled {
        node.enabled = on;
    }
    if let Some(db) = patch.gain_db {
        node.kind.set_gain_db(db);
    }
    if let (NodeKind::Pan { pan }, Some(p)) = (&mut node.kind, patch.pan) {
        *pan = p.clamp(-1.0, 1.0);
    }
    if let (NodeKind::Note { text }, Some(t)) = (&mut node.kind, &patch.text) {
        text.clone_from(t);
    }
    if let Some(label) = &patch.label {
        node.label = label.clone();
    }
}

/// Copies of `ids` (with the cables between them), placed `offset` away. Returns the new ids
/// by old id.
/// Our edits (from `base` to `mine`) made again on top of `theirs`, a newer daemon graph:
/// modules and cables we added, removed or changed. Theirs win where we did not touch
/// anything. Our new modules get fresh ids when theirs took the same ones.
pub(crate) fn rebase(base: &Graph, mine: &Graph, theirs: &Graph) -> Graph {
    let mut out = theirs.clone();
    let mut renamed: BTreeMap<String, String> = BTreeMap::new();
    for n in &mine.nodes {
        match base.node(&n.id) {
            None => {
                let mut n = n.clone();
                if out.node(&n.id).is_some() {
                    let fresh = out.new_node_id(n.kind.id_prefix());
                    renamed.insert(n.id.clone(), fresh.clone());
                    n.id = fresh;
                }
                out.nodes.push(n);
            }
            Some(b) if b != n => {
                if let Some(o) = out.node_mut(&n.id) {
                    *o = n.clone();
                }
            }
            Some(_) => {}
        }
    }
    for b in &base.nodes {
        if mine.node(&b.id).is_none() {
            out.nodes.retain(|n| n.id != b.id);
            out.links
                .retain(|l| l.from.node != b.id && l.to.node != b.id);
        }
    }
    let rename = |e: &Endpoint| Endpoint::new(renamed.get(&e.node).unwrap_or(&e.node), &e.port);
    for l in &mine.links {
        match base.link(&l.id) {
            None => {
                let mut l = l.clone();
                l.from = rename(&l.from);
                l.to = rename(&l.to);
                if out.node(&l.from.node).is_none() || out.node(&l.to.node).is_none() {
                    continue;
                }
                if out.link(&l.id).is_some() {
                    l.id = out.new_link_id();
                }
                out.links.push(l);
            }
            Some(b) if b != l => {
                if let Some(o) = out.links.iter_mut().find(|x| x.id == l.id) {
                    *o = l.clone();
                }
            }
            Some(_) => {}
        }
    }
    for b in &base.links {
        if mine.link(&b.id).is_none() {
            out.links.retain(|l| l.id != b.id);
        }
    }
    out
}

pub(crate) fn duplicate(g: &mut Graph, ids: &BTreeSet<String>) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for id in ids {
        let Some(node) = g.node(id).cloned() else {
            continue;
        };
        if node.kind.singleton_id().is_some() {
            continue;
        }
        let new = g.new_node_id(node.kind.id_prefix());
        let mut copy = node;
        copy.id = new.clone();
        g.nodes.push(copy);
        map.insert(id.clone(), new);
    }
    let inner: Vec<Link> = g
        .links
        .iter()
        .filter(|l| map.contains_key(&l.from.node) && map.contains_key(&l.to.node))
        .cloned()
        .collect();
    for l in inner {
        let id = g.new_link_id();
        g.links.push(Link {
            id,
            from: Endpoint::new(&map[&l.from.node], &l.from.port),
            to: Endpoint::new(&map[&l.to.node], &l.to.port),
            gain_db: l.gain_db,
            v1_level: None,
        });
    }
    map
}

/// Where each node goes: its saved position, or a column by its depth in the graph.
pub(crate) fn layout(g: &Graph, saved: &BTreeMap<String, NodePos>) -> HashMap<String, Pos2> {
    let mut positions = HashMap::new();
    let mut columns: HashMap<&str, usize> = HashMap::new();
    let mut rows: HashMap<usize, usize> = HashMap::new();
    let order = g.order().unwrap_or_else(|_| (0..g.nodes.len()).collect());
    for n in order.into_iter().map(|i| &g.nodes[i]) {
        let depth = g
            .links_to(&n.id)
            .filter_map(|l| columns.get(l.from.node.as_str()))
            .map(|c| c + 1)
            .max()
            .unwrap_or(0);
        let column = match n.kind {
            NodeKind::MicoMic { .. } | NodeKind::Output { .. } => depth.max(2),
            _ => depth,
        };
        columns.insert(&n.id, column);
        let row = rows.entry(column).or_insert(0);
        let auto = pos2(40.0 + column as f32 * 300.0, 40.0 + *row as f32 * 190.0);
        *row += 1;
        let p = saved
            .get(&n.id)
            .filter(|p| p.x.is_finite() && p.y.is_finite())
            .map_or(auto, |p| pos2(p.x, p.y));
        positions.insert(n.id.clone(), p);
    }
    positions
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rebase_keeps_their_changes_and_makes_ours_again() {
        let base = mico_graph::default_graph();
        // ours: a Gain on the mic's cable, the board turned down
        let mut mine = base.clone();
        let gain = mine.add_node(NodeKind::gain());
        let cable = mine
            .links
            .iter()
            .find(|l| l.from.node == mico_graph::MIC)
            .unwrap()
            .id
            .clone();
        mine.links.retain(|l| l.id != cable);
        let ours_in = mine.new_link_id();
        mine.links.push(Link::new(
            &ours_in,
            (mico_graph::MIC, "out"),
            (gain.as_str(), "in"),
        ));
        mine.node_mut(mico_graph::BOARD).unwrap().enabled = false;
        // theirs: another Gain (taking the same id) and a Note
        let mut theirs = base.clone();
        theirs.revision += 1;
        let their_gain = theirs.add_node(NodeKind::gain());
        assert_eq!(their_gain, gain);
        let note = theirs.add_node(NodeKind::Note { text: "hi".into() });

        let out = rebase(&base, &mine, &theirs);
        assert_eq!(out.revision, theirs.revision);
        assert!(out.node(&their_gain).is_some() && out.node(&note).is_some());
        let ours = out
            .nodes
            .iter()
            .find(|n| matches!(n.kind, NodeKind::Gain { .. }) && n.id != their_gain)
            .expect("our Gain, renamed");
        assert!(
            out.links
                .iter()
                .any(|l| l.from.node == mico_graph::MIC && l.to.node == ours.id),
            "our cable follows the rename"
        );
        assert!(
            out.link(&cable).is_none(),
            "the cable we removed stays removed"
        );
        assert!(!out.node(mico_graph::BOARD).unwrap().enabled);
    }

    #[test]
    fn rebase_drops_what_we_deleted_and_cables_to_their_deletions() {
        let mut base = mico_graph::default_graph();
        let gain = base.add_node(NodeKind::gain());
        let note = base.add_node(NodeKind::Note {
            text: String::new(),
        });
        let mut mine = base.clone();
        mine.nodes.retain(|n| n.id != note);
        let id = mine.new_link_id();
        mine.links.push(Link::new(
            &id,
            (mico_graph::MIC, "out"),
            (gain.as_str(), "in"),
        ));
        let mut theirs = base.clone();
        theirs.nodes.retain(|n| n.id != gain);
        let out = rebase(&base, &mine, &theirs);
        assert!(out.node(&note).is_none() && out.node(&gain).is_none());
        assert!(
            out.links.iter().all(|l| l.to.node != gain),
            "no cable to a missing module"
        );
    }

    fn info(graph: Graph) -> GraphInfo {
        GraphInfo {
            graph,
            latency_ms: 0.0,
            problems: vec![],
            applications: vec![],
        }
    }

    #[test]
    fn edits_racing_another_client_keep_both_sets_of_changes() {
        let mut p = patch();
        let r1 = p.graph.clone().unwrap();
        let Some(Request::ApplyGraph { base_revision, .. }) = p.edit(|g| {
            g.add_node(NodeKind::gain());
        }) else {
            panic!("no apply")
        };
        assert_eq!(base_revision, r1.revision);
        // a second edit while the first is on its way: queued
        assert!(
            p.edit(|g| {
                g.add_node(NodeKind::meter());
            })
            .is_none()
        );
        // the daemon applies ours as r+1, then another client adds a Note (r+2), and its
        // event overtakes our reply
        let mut ours = r1.clone();
        ours.add_node(NodeKind::gain());
        ours.revision += 1;
        let mut theirs = ours.clone();
        let note = theirs.add_node(NodeKind::Note { text: "hi".into() });
        theirs.revision += 1;
        assert!(p.snapshot(info(theirs.clone()), false).is_none());
        // our reply sends the queued edit on top of what we know: refused as stale
        let Some(Request::ApplyGraph { base_revision, .. }) = p.snapshot(info(ours.clone()), true)
        else {
            panic!("the queued edit is sent")
        };
        assert_eq!(base_revision, ours.revision);
        assert!(p.conflicted());
        // with the daemon's graph again, our Meter is added on top of their Note
        let Some(Request::ApplyGraph {
            base_revision,
            graph,
            ..
        }) = p.snapshot(info(theirs.clone()), false)
        else {
            panic!("the edit is sent again")
        };
        assert_eq!(base_revision, theirs.revision);
        assert!(graph.node(&note).is_some(), "their Note stays");
        assert!(
            graph
                .nodes
                .iter()
                .any(|n| matches!(n.kind, NodeKind::Meter { .. }))
        );
        assert_eq!(
            graph
                .nodes
                .iter()
                .filter(|n| matches!(n.kind, NodeKind::Gain { .. }))
                .count(),
            1,
            "our first edit is not made twice"
        );
    }

    #[test]
    fn a_patch_that_keeps_changing_is_given_up_after_a_few_tries() {
        let mut p = patch();
        p.edit(|g| {
            g.add_node(NodeKind::gain());
        });
        for _ in 0..3 {
            assert!(p.conflicted());
            p.snapshot(info(mico_graph::default_graph()), false);
        }
        assert!(!p.conflicted());
        assert!(!p.applying);
        assert_eq!(p.graph, Some(mico_graph::default_graph()));
    }

    fn patch() -> Patch {
        let mut p = Patch::default();
        p.snapshot(
            GraphInfo {
                graph: mico_graph::default_graph(),
                latency_ms: 0.0,
                problems: vec![],
                applications: vec![],
            },
            false,
        );
        p
    }

    fn applied(p: &mut Patch) {
        let mut graph = p.graph.clone().unwrap();
        graph.revision += 1;
        p.snapshot(
            GraphInfo {
                graph,
                latency_ms: 0.0,
                problems: vec![],
                applications: vec![],
            },
            true,
        );
    }

    #[test]
    fn structural_edits_apply_one_at_a_time_and_undo() {
        let mut p = patch();
        let r = p.edit(|g| {
            g.add_node(NodeKind::gain());
        });
        assert!(matches!(
            r,
            Some(Request::ApplyGraph {
                base_revision: 1,
                ..
            })
        ));
        // a second edit while the first is in flight waits for it
        assert_eq!(p.edit(|g| g.links.clear()), None);
        let r = p.snapshot(
            GraphInfo {
                graph: {
                    let mut g = p.undo.last().unwrap().clone();
                    g.add_node(NodeKind::gain());
                    g.revision = 2;
                    g
                },
                latency_ms: 0.0,
                problems: vec![],
                applications: vec![],
            },
            true,
        );
        let Some(Request::ApplyGraph {
            base_revision,
            graph,
            ..
        }) = r
        else {
            panic!("queued edit sent: {r:?}")
        };
        assert_eq!(base_revision, 2);
        assert!(graph.links.is_empty());
        applied(&mut p);
        let undo = p.step(true);
        assert!(
            matches!(&undo[..], [Request::ApplyGraph { graph, .. }] if !graph.links.is_empty())
        );
    }

    #[test]
    fn a_dragged_level_is_one_undo_step_of_live_settings() {
        let mut p = patch();
        for db in [-1.0, -2.0, -3.0] {
            let r = p.set_node(
                "mic",
                NodePatch {
                    gain_db: Some(db),
                    ..NodePatch::default()
                },
            );
            assert!(matches!(r, Some(Request::SetNode { .. })));
        }
        p.end_gesture();
        assert_eq!(p.undo.len(), 1);
        let undo = p.step(true);
        assert_eq!(
            undo,
            vec![Request::SetNode {
                node: "mic".into(),
                patch: NodePatch {
                    gain_db: Some(0.0),
                    ..NodePatch::default()
                }
            }]
        );
        assert_eq!(
            p.graph().unwrap().node("mic").unwrap().kind.gain_db(),
            Some(0.0)
        );
        let redo = p.step(false);
        assert!(matches!(&redo[..], [Request::SetNode { .. }]));
    }

    #[test]
    fn a_refusal_shows_the_daemon_graph_again() {
        let mut p = patch();
        p.edit(|g| g.links.clear());
        p.failed();
        assert_eq!(p.graph().unwrap().links.len(), 3);
        assert!(!p.applying);
    }

    #[test]
    fn duplicating_copies_inner_cables_and_skips_singletons() {
        let mut g = mico_graph::default_graph();
        let a = g.add_node(NodeKind::gain());
        let b = g.add_node(NodeKind::meter());
        g.connect(&Endpoint::new(&a, "out"), &Endpoint::new(&b, "in"));
        let ids: BTreeSet<String> = [a.clone(), b.clone(), "call".into()].into();
        let map = duplicate(&mut g, &ids);
        assert_eq!(map.len(), 2);
        assert!(g.reaches(&Endpoint::new(&map[&a], "out"), &map[&b]));
        assert_eq!(mico_graph::validate(&g), vec![]);
    }

    #[test]
    fn layout_puts_outputs_last_and_keeps_saved_positions() {
        let g = mico_graph::default_graph();
        let saved = BTreeMap::from([("mic".to_string(), NodePos { x: 7.0, y: 9.0 })]);
        let p = layout(&g, &saved);
        assert_eq!(p["mic"], pos2(7.0, 9.0));
        assert!(p["call"].x > p["board"].x);
        assert!(p["headphones"].x > p["board"].x);
    }
}
