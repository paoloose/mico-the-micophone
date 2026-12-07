//! Routing in the daemon: the active graph, its file, and how it runs.
//!
//! - **Persistence.** `routing.toml` holds the graph. On the first start without it, the v0.1
//!   mic effects (`[[effects.mic]]` in `config.toml`) become the default mic chain
//!   ([`mico_config::load_routing`]); the controller then clears them from `config.toml`.
//!   Saves are debounced: controls change many times a second.
//! - **Revisions.** Structural changes (nodes, cables, cable gains, labels) bump the graph's
//!   revision; live controls (plugin params, on/off) update the stored node and keep it.
//!   `apply_graph` names the revision it was edited from and is refused with `conflict` when
//!   the active graph moved on. A refused or failed apply changes nothing.
//! - **Running it.** Every maximal serial run of plugins ([`graph::lanes`]) gets one of the
//!   engine's lane slots, kept for as long as the run exists (so its plugins keep their
//!   state), and the effects host is told which plugins each lane runs. A lane in which no
//!   plugin can play (all off, failed or not installed) is compiled as a plain wire. The
//!   compiled graph goes to the engine in one command, which crossfades to it.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use mico_core::ENGINE_RATE;
use mico_core::engine::EngineController;
use mico_core::engine::graph::{self, LanePlan, MAX_LANES};
use mico_fx::{EffectSpec, Fx};
use mico_graph::{
    Application, BOARD, ChainError, Endpoint, Graph, HEADPHONES_MIX, Link, MIC, Node, NodeKind,
    Problem, ProblemCode, Severity,
};
use mico_ipc::{ErrorCode, GraphInfo, Request, Response, ServerEnvelope};

const SAVE_AFTER: Duration = Duration::from_millis(500);

/// A refused request: protocol error code, message and (for `invalid_graph`) the problems.
pub type Refusal = (ErrorCode, String, Vec<Problem>);

fn refuse(code: ErrorCode, msg: impl Into<String>) -> Refusal {
    (code, msg.into(), Vec::new())
}

pub struct Routing {
    path: PathBuf,
    writable: bool,
    graph: Graph,
    save_at: Option<Instant>,
    /// Lane slot of every plugin run (by its plugin list), kept while the run exists.
    slots: Vec<(Vec<String>, u8)>,
    /// What the engine was last given: the graph's structure and the lane plans.
    compiled: Option<(Graph, Vec<LanePlan>)>,
    /// Lane slots of the graph the engine plays (or fades out) now.
    running: u32,
    /// The engine has its lane processors.
    lanes_installed: bool,
    /// Tracks state (including removed lanes) for the lifetime of the effects host.
    private_slots: u32,
    private_plugins: HashSet<String>,
    renew_lanes: bool,
    sync_pending: bool,
}

/// The graph without what live controls change (and without its revision).
fn structure(g: &Graph) -> Graph {
    let mut s = g.clone();
    s.revision = 0;
    for n in &mut s.nodes {
        if let NodeKind::Plugin {
            enabled, params, ..
        } = &mut n.kind
        {
            *enabled = true;
            params.clear();
        }
    }
    s
}

/// The plugin nodes of `g` as the effects supervisor runs them, in graph order.
pub fn specs(g: &Graph) -> Vec<EffectSpec> {
    g.plugins()
        .filter_map(|n| match &n.kind {
            NodeKind::Plugin {
                plugin,
                enabled,
                params,
                ..
            } => Some(EffectSpec {
                id: n.id.clone(),
                plugin: plugin.clone(),
                enabled: *enabled,
                params: params.clone(),
            }),
            _ => None,
        })
        .collect()
}

/// Removes plugin `id` and joins its input to everything it fed.
fn splice_out(g: &mut Graph, id: &str) -> Result<(), String> {
    if !g
        .node(id)
        .is_some_and(|n| matches!(n.kind, NodeKind::Plugin { .. }))
    {
        return Err(format!("no plugin '{id}' in the graph"));
    }
    let input = g
        .links_to(id)
        .find(|l| l.to.port == "in")
        .map(|l| l.from.clone());
    g.links.retain(|l| l.to.node != id);
    match input {
        Some(from) => {
            for l in g.links.iter_mut().filter(|l| l.from.node == id) {
                l.from = from.clone();
            }
        }
        None => g.links.retain(|l| l.from.node != id),
    }
    g.nodes.retain(|n| n.id != id);
    Ok(())
}

fn chain_refusal(e: ChainError) -> Refusal {
    let code = match e {
        ChainError::NotInChain(_) => ErrorCode::EffectNotFound,
        ChainError::Ambiguous(_) | ChainError::Invalid(_) => ErrorCode::BadRequest,
    };
    refuse(code, e.to_string())
}

impl Routing {
    /// Loads `routing.toml`, migrating `legacy` (v0.1 mic effects) on the first start.
    /// Returns whether the legacy effects were taken over (clear them from the config).
    pub fn load(
        path: PathBuf,
        legacy: &[mico_config::EffectEntry],
        writable: bool,
    ) -> (Routing, bool, Option<String>) {
        let mut warning = None;
        let (graph, created, writable) = match mico_config::load_routing(&path, legacy) {
            Ok(l) => match plan_all_lanes(&l.value).map(|_| ()) {
                Ok(()) => (l.value, l.created, writable),
                Err(e) => {
                    tracing::error!(error = %e, "invalid routing; using the default graph");
                    warning = Some(format!("{e} — using the default routing"));
                    (mico_graph::default_graph(), false, false)
                }
            },
            Err(e) => {
                // never overwrite a file we could not read (e.g. from a newer Mico)
                tracing::error!(error = %e, "routing not loaded; using the default graph");
                warning = Some(format!("{e} — using the default routing"));
                (mico_graph::default_graph(), false, false)
            }
        };
        let mut r = Routing {
            path,
            writable,
            graph,
            save_at: None,
            slots: Vec::new(),
            compiled: None,
            running: 0,
            lanes_installed: false,
            private_slots: 0,
            private_plugins: HashSet::new(),
            renew_lanes: false,
            sync_pending: false,
        };
        let mut took_over = writable && !created && !legacy.is_empty();
        if created {
            if !legacy.is_empty() {
                tracing::info!(
                    effects = legacy.len(),
                    "moved the mic effects into routing.toml"
                );
            }
            took_over = r.save() && !legacy.is_empty();
        }
        (r, took_over, warning)
    }

    pub fn graph(&self) -> &Graph {
        &self.graph
    }

    pub fn application_sources(&self) -> Vec<Application> {
        self.graph
            .nodes
            .iter()
            .filter_map(|node| {
                let NodeKind::Application { application } = &node.kind else {
                    return None;
                };
                Some((application.source_key(), application.clone()))
            })
            .collect::<std::collections::BTreeMap<_, _>>()
            .into_values()
            .collect()
    }

    /// Writes `routing.toml` now. Returns whether it worked.
    pub fn save(&mut self) -> bool {
        self.save_at = None;
        if !self.writable {
            return false;
        }
        match mico_config::save_routing(&self.path, &self.graph) {
            Ok(()) => true,
            Err(e) => {
                tracing::error!(error = %e, "cannot save the routing");
                false
            }
        }
    }

    fn save_soon(&mut self) {
        if self.save_at.is_none() {
            self.save_at = Some(Instant::now() + SAVE_AFTER);
        }
    }

    /// Saves if a debounced save is due (or `now` is set and one is pending).
    pub fn tick(&mut self, now: bool) {
        if self.save_at.is_some_and(|t| now || Instant::now() >= t) {
            self.save();
        }
    }

    /// The active graph and how it runs.
    pub fn info(
        &self,
        engine: &EngineController,
        fx: Option<&Fx>,
        applications: &[Application],
    ) -> GraphInfo {
        let mut problems = Vec::new();
        if let Some(fx) = fx {
            for e in fx.info() {
                let message = match &e.status {
                    mico_ipc::EffectStatus::Failed { reason } => format!("{}: {reason}", e.name),
                    mico_ipc::EffectStatus::Missing => {
                        format!("{} is not installed; audio passes through", e.plugin)
                    }
                    _ => continue,
                };
                problems.push(Problem {
                    severity: Severity::Warning,
                    code: ProblemCode::Other,
                    node: Some(e.id),
                    link: None,
                    message,
                });
            }
        }
        GraphInfo {
            graph: self.graph.clone(),
            latency_ms: engine.latency_frames() as f32 * 1000.0 / ENGINE_RATE as f32,
            problems,
            applications: applications.to_vec(),
        }
    }

    // ------------------------------------------------------------------ running

    /// Gives a freshly created engine its lane processors and the graph.
    pub fn engine_started(&mut self, engine: &mut EngineController, fx: Option<&mut Fx>) {
        self.lanes_installed = false;
        self.compiled = None;
        self.running = 0;
        self.sync(engine, fx);
    }

    /// Lane plans for the active graph: slots kept per run, new runs on free slots (avoiding
    /// the ones the engine is still playing).
    fn plan(&mut self, fx: Option<&Fx>) -> Vec<LanePlan> {
        let runs = graph::lanes(&self.graph);
        let mut slots: Vec<(Vec<String>, u8)> = Vec::new();
        let mut fresh = Vec::new();
        for run in &runs {
            match self.slots.iter().find(|(r, _)| r == run) {
                Some((_, s)) => slots.push((run.clone(), *s)),
                None => fresh.push(run.clone()),
            }
        }
        for run in fresh {
            let taken =
                |s: u8, avoid: u32| slots.iter().any(|(_, x)| *x == s) || avoid & (1 << s) != 0;
            let pick = (0..MAX_LANES as u8)
                .find(|&s| !taken(s, self.running))
                .or_else(|| (0..MAX_LANES as u8).find(|&s| !taken(s, 0)));
            if let Some(s) = pick {
                slots.push((run, s));
            }
        }
        self.slots = slots;
        let enabled = |id: &str| {
            self.graph
                .node(id)
                .is_some_and(|n| matches!(n.kind, NodeKind::Plugin { enabled: true, .. }))
        };
        runs.into_iter()
            .map(|plugins| {
                let slot = self
                    .slots
                    .iter()
                    .find(|(r, _)| *r == plugins)
                    .map(|(_, s)| *s);
                let active =
                    fx.is_some_and(|fx| plugins.iter().any(|id| enabled(id) && fx.usable(id)));
                LanePlan {
                    plugins,
                    slot: if active { slot } else { None },
                    max_latency: mico_fx::MAX_LANE_LATENCY,
                }
            })
            .collect()
    }

    fn needs_fresh_host(&self) -> bool {
        let source = Endpoint::new(BOARD, "headphones");
        self.slots.iter().any(|(run, slot)| {
            !self.graph.reaches(&source, &run[0])
                && (self.private_slots & (1 << slot) != 0
                    || run.iter().any(|id| self.private_plugins.contains(id)))
        })
    }

    fn remember_private_lanes(&mut self) {
        let source = Endpoint::new(BOARD, "headphones");
        for (run, slot) in &self.slots {
            if self.graph.reaches(&source, &run[0]) {
                self.private_slots |= 1 << slot;
                self.private_plugins.extend(run.iter().cloned());
            }
        }
    }

    /// Brings the effects host and the engine in line with the active graph (after a graph
    /// change, or when plugins start, fail or report a new latency). Cheap when nothing
    /// changed.
    pub fn sync(&mut self, engine: &mut EngineController, mut fx: Option<&mut Fx>) {
        self.sync_pending = false;
        if !self.lanes_installed && !self.renew_lanes {
            if let Some(fx) = fx.as_deref() {
                for k in 0..MAX_LANES {
                    let _ = engine.set_lane(k as u8, Some(fx.lane_processor(k)));
                }
            }
            self.lanes_installed = true;
        }
        let plans = self.plan(fx.as_deref());
        self.remember_private_lanes();
        if let Some(fx) = &mut fx {
            let mut lanes = vec![Vec::new(); MAX_LANES];
            for (run, s) in &self.slots {
                lanes[*s as usize] = run.clone();
            }
            fx.set_lanes(lanes);
        }
        let shape = structure(&self.graph);
        if !self.renew_lanes
            && self
                .compiled
                .as_ref()
                .is_some_and(|(g, p)| *g == shape && *p == plans)
        {
            return;
        }
        match graph::compile(&self.graph, &plans) {
            Ok(c) => {
                let mask = c.lane_mask();
                let result = if self.renew_lanes {
                    let fx = fx.expect("renewing a running host");
                    engine.set_graph_with_lanes(c, (0..MAX_LANES).map(|k| fx.lane_processor(k)))
                } else {
                    engine.set_graph(c)
                };
                match result {
                    Ok(()) => {
                        tracing::debug!(
                            revision = self.graph.revision,
                            ?plans,
                            "graph sent to the engine"
                        );
                        self.renew_lanes = false;
                        self.lanes_installed = true;
                        self.running = mask;
                        self.compiled = Some((shape, plans));
                    }
                    Err(_) => {
                        tracing::debug!("engine command queue full; graph switch deferred");
                        self.sync_pending = true;
                    }
                }
            }
            Err(e) => tracing::error!(error = %e, "the active graph does not compile"),
        }
    }

    pub fn sync_pending(&self) -> bool {
        self.sync_pending
    }

    pub fn meters(&self, fx: &Fx) -> Vec<mico_ipc::EffectMeters> {
        let mut meters = fx.meters();
        meters.retain(|meter| {
            self.slots
                .iter()
                .any(|(run, slot)| self.running & (1 << slot) != 0 && run.contains(&meter.id))
        });
        meters
    }

    // ------------------------------------------------------------------ editing

    /// Checks a draft (`check_graph`).
    pub fn check(&self, g: &Graph) -> Vec<Problem> {
        let mut problems = mico_graph::validate(g);
        if problems.iter().all(|p| p.severity != Severity::Error)
            && let Err(message) = plan_all_lanes(g)
        {
            problems.push(Problem {
                severity: Severity::Error,
                code: ProblemCode::TooLarge,
                node: None,
                link: None,
                message,
            });
        }
        problems
    }

    /// Replaces the active graph with `g`, edited from `base_revision` (`apply_graph`).
    pub fn apply(
        &mut self,
        base_revision: u64,
        mut g: Graph,
        accept_warnings: bool,
        engine: &mut EngineController,
        fx: Option<&mut Fx>,
    ) -> Result<(), Refusal> {
        if base_revision != self.graph.revision {
            return Err(refuse(
                ErrorCode::Conflict,
                format!(
                    "the routing changed since revision {base_revision} (it is now {}); reload it and apply your changes again",
                    self.graph.revision
                ),
            ));
        }
        // plugins named by a unique name or suffix become references
        if let Some(fx) = fx.as_deref() {
            for n in &mut g.nodes {
                if let NodeKind::Plugin {
                    plugin,
                    source,
                    sidechain,
                    ..
                } = &mut n.kind
                    && let Some(info) = fx.resolve(plugin)
                {
                    *sidechain = info.sidechain_inputs > 0;
                    *source = (info.format == mico_ipc::PluginFormat::Vst3)
                        .then_some(info.audio_inputs == 0);
                    *plugin = info.reference;
                }
            }
        }
        // A structural edit can be based on a snapshot taken before someone else
        // tuned a plugin. Live controls are authoritative for retained instances.
        for node in &mut g.nodes {
            if let Some(active) = self.graph.node(&node.id)
                && let (
                    NodeKind::Plugin {
                        plugin,
                        enabled,
                        params,
                        ..
                    },
                    NodeKind::Plugin {
                        plugin: previous,
                        enabled: active_enabled,
                        params: active_params,
                        ..
                    },
                ) = (&mut node.kind, &active.kind)
                && plugin == previous
            {
                *enabled = *active_enabled;
                params.clone_from(active_params);
            }
        }
        let problems = self.check(&g);
        if !mico_graph::applicable(&problems, accept_warnings) {
            let errors = problems.iter().any(|p| p.severity == Severity::Error);
            let msg = if errors {
                format!(
                    "the graph has problems: {}",
                    problems
                        .iter()
                        .filter(|p| p.severity == Severity::Error)
                        .map(|p| p.to_string())
                        .collect::<Vec<_>>()
                        .join("; ")
                )
            } else {
                format!(
                    "{}; apply it again accepting the warnings to go ahead",
                    problems
                        .iter()
                        .map(|p| p.to_string())
                        .collect::<Vec<_>>()
                        .join("; ")
                )
            };
            return Err((ErrorCode::InvalidGraph, msg, problems));
        }
        self.commit(g, engine, fx)
    }

    /// Makes `g` the active graph: a new revision if its structure changed.
    fn commit(
        &mut self,
        mut g: Graph,
        engine: &mut EngineController,
        mut fx: Option<&mut Fx>,
    ) -> Result<(), Refusal> {
        if let Some(p) = self
            .check(&g)
            .into_iter()
            .find(|p| p.severity == Severity::Error)
        {
            return Err((
                ErrorCode::InvalidGraph,
                format!("the graph has problems: {p}"),
                vec![p],
            ));
        }
        let structural = structure(&g) != structure(&self.graph);
        g.revision = if structural {
            self.graph
                .revision
                .checked_add(1)
                .ok_or_else(|| refuse(ErrorCode::InvalidGraph, "routing revision limit reached"))?
        } else {
            self.graph.revision
        };
        // Compile and reserve a queue entry before changing the host. The engine has
        // one producer, so its callback can only free space during this request.
        if engine.command_slots() == 0 {
            return Err(refuse(ErrorCode::Busy, "the audio engine is busy"));
        }
        let probe = self.slots.clone();
        let old = std::mem::replace(&mut self.graph, g);
        let plans = self.plan(fx.as_deref());
        if let Err(e) = graph::compile(&self.graph, &plans) {
            self.graph = old;
            self.slots = probe;
            return Err(refuse(ErrorCode::InvalidGraph, e));
        }
        if self.needs_fresh_host()
            && let Some(fx) = &mut fx
        {
            if let Err(e) = fx.renew_audio() {
                self.graph = old;
                self.slots = probe;
                return Err(refuse(
                    ErrorCode::Internal,
                    format!("cannot reset the audio host safely: {e}"),
                ));
            }
            self.private_slots = 0;
            self.private_plugins.clear();
            self.renew_lanes = true;
        }
        self.slots = probe;
        if let Some(fx) = fx.as_deref_mut() {
            fx.set_effects(specs(&self.graph));
        }
        self.sync(engine, fx);
        self.save_soon();
        if structural {
            tracing::info!(revision = self.graph.revision, "routing changed");
        }
        Ok(())
    }

    /// `add_effect`: a new plugin at the end of the default mic chain. Returns its id.
    pub fn add_effect(
        &mut self,
        plugin: &str,
        preset: Option<&str>,
        engine: &mut EngineController,
        fx: &mut Fx,
    ) -> Result<String, Refusal> {
        let spec = fx.new_spec(plugin, preset).map_err(|e| {
            let code = if preset.is_some() {
                ErrorCode::BadRequest
            } else {
                ErrorCode::PluginNotFound
            };
            refuse(code, e)
        })?;
        if self.graph.plugins().count() >= mico_graph::MAX_PLUGINS {
            return Err(refuse(
                ErrorCode::BadRequest,
                format!("Mico runs at most {} plugins", mico_graph::MAX_PLUGINS),
            ));
        }
        let id = spec.id.clone();
        let node = Node::new(
            &spec.id,
            NodeKind::Plugin {
                sidechain: fx
                    .catalog()
                    .find(&spec.plugin)
                    .is_some_and(|info| info.sidechain_inputs > 0),
                source: fx
                    .catalog()
                    .find(&spec.plugin)
                    .filter(|info| info.format == mico_ipc::PluginFormat::Vst3)
                    .map(|info| info.audio_inputs == 0),
                plugin: spec.plugin,
                enabled: spec.enabled,
                params: spec.params,
            },
        );
        let mut g = self.graph.clone();
        if node.kind.inputs().is_empty() {
            if g.node(HEADPHONES_MIX).is_some() {
                let link = format!("{id}-preview");
                g.links
                    .push(Link::new(&link, (&id, "out"), (HEADPHONES_MIX, "in")));
            }
            g.nodes.push(node);
        } else {
            mico_graph::chain_insert(&mut g, usize::MAX, node).map_err(chain_refusal)?;
        }
        self.commit(g, engine, Some(fx))?;
        Ok(id)
    }

    /// Builds a two-source patch and previews it in headphones.
    fn add_voice_vocoder(
        &mut self,
        id: &str,
        engine: &mut EngineController,
        fx: &mut Fx,
    ) -> Result<(), Refusal> {
        let mut graph = self.graph.clone();
        let instrument = graph
            .node(id)
            .is_some_and(|node| node.kind.is_plugin_source());
        if !instrument {
            return Err(refuse(
                ErrorCode::BadRequest,
                "choose a VST3 instrument as carrier",
            ));
        }
        if graph.links_from(id).any(|link| {
            link.to.port == "carrier"
                && graph
                    .node(&link.to.node)
                    .is_some_and(|node| matches!(node.kind, NodeKind::Vocoder { .. }))
        }) {
            return Err(refuse(
                ErrorCode::BadRequest,
                "this instrument already feeds a vocoder",
            ));
        }
        let vocoder = graph.new_node_id("vocoder");
        let voice = mico_graph::mic_chain(&graph)
            .ok()
            .and_then(|chain| chain.last().cloned())
            .unwrap_or_else(|| MIC.into());
        graph.nodes.push(Node::new(
            &vocoder,
            NodeKind::Vocoder {
                settings: Default::default(),
            },
        ));
        graph.links.retain(|link| {
            link.id != format!("{id}-preview")
                || link.from != Endpoint::new(id, "out")
                || link.to != Endpoint::new(HEADPHONES_MIX, "in")
        });
        for (suffix, from, to) in [
            (
                "voice",
                (voice.as_str(), "out"),
                (vocoder.as_str(), "voice"),
            ),
            ("carrier", (id, "out"), (vocoder.as_str(), "carrier")),
        ] {
            graph
                .links
                .push(Link::new(&format!("{vocoder}-{suffix}"), from, to));
        }
        mico_graph::send_to_headphones(&mut graph, &Endpoint::new(&vocoder, "out"))
            .map_err(chain_refusal)?;
        self.commit(graph, engine, Some(fx))
    }

    /// `remove_effect`: takes a plugin out, joining its neighbours.
    pub fn remove_effect(
        &mut self,
        id: &str,
        engine: &mut EngineController,
        fx: &mut Fx,
    ) -> Result<(), Refusal> {
        let mut g = self.graph.clone();
        let in_chain = mico_graph::mic_chain(&g).is_ok_and(|c| c.iter().any(|x| x == id));
        if in_chain {
            mico_graph::chain_remove(&mut g, id).map_err(chain_refusal)?;
        } else {
            splice_out(&mut g, id).map_err(|e| refuse(ErrorCode::EffectNotFound, e))?;
        }
        self.commit(g, engine, Some(fx))
    }

    /// `move_effect`: moves a plugin within the default mic chain.
    pub fn move_effect(
        &mut self,
        id: &str,
        to: usize,
        engine: &mut EngineController,
        fx: &mut Fx,
    ) -> Result<(), Refusal> {
        let mut g = self.graph.clone();
        mico_graph::chain_move(&mut g, id, to).map_err(chain_refusal)?;
        self.commit(g, engine, Some(fx))
    }

    /// `mico route insert`'s daemon side is `apply_graph`; this is for live controls: copies
    /// a plugin's on/off state and controls from the supervisor into the stored node (no new
    /// revision) and re-plans the lanes.
    pub fn live_changed(&mut self, id: &str, engine: &mut EngineController, fx: &mut Fx) {
        let Some(spec) = fx.specs().into_iter().find(|s| s.id == id) else {
            return;
        };
        if let Some(Node {
            kind: NodeKind::Plugin {
                enabled, params, ..
            },
            ..
        }) = self.graph.node_mut(id)
        {
            *enabled = spec.enabled;
            *params = spec.params;
        }
        self.save_soon();
        self.sync(engine, Some(fx));
    }
}

/// Budget for every lane even if its plugins are missing now: a later scan may activate them.
fn plan_all_lanes(graph: &Graph) -> Result<(), String> {
    let lanes: Vec<_> = graph::lanes(graph)
        .into_iter()
        .enumerate()
        .map(|(slot, plugins)| LanePlan {
            plugins,
            slot: Some(slot as u8),
            max_latency: mico_fx::MAX_LANE_LATENCY,
        })
        .collect();
    graph::compile(graph, &lanes).map(|_| ())
}

/// Handles the routing and effect requests. Returns the reply and whether the active graph
/// changed (broadcast it), or `None` for other requests.
pub fn request(
    routing: &mut Routing,
    rid: u64,
    req: &Request,
    engine: &mut EngineController,
    fx: Option<&mut Fx>,
    fx_error: Option<&str>,
    applications: &[Application],
) -> Option<(ServerEnvelope, bool)> {
    let before = match req {
        Request::GetGraph | Request::CheckGraph { .. } => None,
        _ => Some(routing.graph.clone()),
    };
    let changed = |r: &Routing| before.is_some_and(|g| r.graph != g);
    let err = |(code, msg, problems): Refusal| {
        let mut e = ServerEnvelope::err(rid, code, msg);
        if let Some(b) = e.err.as_mut() {
            b.problems = problems;
        }
        e
    };
    let reply = match req {
        Request::GetGraph => ServerEnvelope::ok(
            rid,
            Response::Graph(routing.info(engine, fx.as_deref(), applications)),
        ),
        Request::CheckGraph { graph } => ServerEnvelope::ok(
            rid,
            Response::GraphCheck {
                problems: routing.check(graph),
            },
        ),
        Request::ApplyGraph {
            base_revision,
            graph,
            accept_warnings,
        } => {
            let mut fx = fx;
            match routing.apply(
                *base_revision,
                graph.clone(),
                *accept_warnings,
                engine,
                fx.as_deref_mut(),
            ) {
                Ok(()) => ServerEnvelope::ok(
                    rid,
                    Response::Graph(routing.info(engine, fx.as_deref(), applications)),
                ),
                Err(r) => err(r),
            }
        }
        Request::AddEffect { .. }
        | Request::AddEffectWithPreset { .. }
        | Request::RemoveEffect { .. }
        | Request::MoveEffect { .. }
        | Request::SetEffectEnabled { .. }
        | Request::SetEffectParam { .. }
        | Request::AddVoiceVocoder { .. }
        | Request::OpenPluginEditor { .. }
        | Request::InstrumentNote { .. } => {
            let Some(fx) = fx else {
                return Some((
                    ServerEnvelope::err(
                        rid,
                        ErrorCode::Unavailable,
                        fx_error.unwrap_or("effects are not available"),
                    ),
                    false,
                ));
            };
            match effect_request(routing, req, engine, fx) {
                Ok(id) => match fx.info().into_iter().find(|e| e.id == id) {
                    Some(info) => ServerEnvelope::ok(rid, Response::Effect(info)),
                    None => ServerEnvelope::ok(rid, Response::Ok),
                },
                Err(r) => err(r),
            }
        }
        _ => return None,
    };
    let changed = changed(routing);
    Some((reply, changed))
}

/// The legacy effect requests (`mico fx …`), on the plugin nodes of the graph.
fn effect_request(
    routing: &mut Routing,
    req: &Request,
    engine: &mut EngineController,
    fx: &mut Fx,
) -> Result<String, Refusal> {
    let find = |fx: &Fx, q: &str| {
        fx.find(q).ok_or_else(|| {
            refuse(
                ErrorCode::EffectNotFound,
                format!("no effect '{q}' (see `mico fx list`)"),
            )
        })
    };
    match req {
        Request::AddEffect { plugin } => routing.add_effect(plugin, None, engine, fx),
        Request::AddEffectWithPreset { plugin, preset } => {
            routing.add_effect(plugin, Some(preset), engine, fx)
        }
        Request::RemoveEffect { effect } => {
            let id = find(fx, effect)?;
            routing.remove_effect(&id, engine, fx)?;
            Ok(String::new())
        }
        Request::MoveEffect { effect, to } => {
            let id = find(fx, effect)?;
            routing.move_effect(&id, *to, engine, fx)?;
            Ok(id)
        }
        Request::SetEffectEnabled { effect, on } => {
            let id = find(fx, effect)?;
            fx.enable(&id, *on)
                .map_err(|e| refuse(ErrorCode::EffectNotFound, e))?;
            routing.live_changed(&id, engine, fx);
            Ok(id)
        }
        Request::OpenPluginEditor { effect } => {
            let id = find(fx, effect)?;
            fx.open_editor(&id)
                .map_err(|e| refuse(ErrorCode::BadRequest, e))?;
            Ok(String::new())
        }
        Request::InstrumentNote {
            effect,
            pitch,
            velocity,
        } => {
            let id = find(fx, effect)?;
            fx.instrument_note(&id, *pitch, *velocity)
                .map_err(|e| refuse(ErrorCode::BadRequest, e))?;
            Ok(String::new())
        }
        Request::AddVoiceVocoder { effect } => {
            let id = find(fx, effect)?;
            routing.add_voice_vocoder(&id, engine, fx)?;
            Ok(String::new())
        }
        Request::SetEffectParam { effect, key, value } => {
            let id = find(fx, effect)?;
            fx.set_param(&id, key, *value)
                .map_err(|e| refuse(ErrorCode::BadRequest, e))?;
            routing.live_changed(&id, engine, fx);
            Ok(id)
        }
        _ => Err(refuse(ErrorCode::BadRequest, "not an effect request")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mico_graph::Link;

    fn plugin(id: &str) -> Node {
        Node::new(
            id,
            NodeKind::Plugin {
                plugin: format!("clap:{id}"),
                source: None,
                sidechain: false,
                enabled: true,
                params: Default::default(),
            },
        )
    }

    #[test]
    fn live_controls_are_not_structure() {
        let mut a = mico_graph::default_graph();
        mico_graph::chain_insert(&mut a, 0, plugin("g")).unwrap();
        let mut b = a.clone();
        if let NodeKind::Plugin {
            enabled, params, ..
        } = &mut b.node_mut("g").unwrap().kind
        {
            *enabled = false;
            params.insert("threshold".into(), -30.0);
        }
        b.revision = 9;
        assert_eq!(structure(&a), structure(&b));
        b.links[0].gain_db = -3.0;
        assert_ne!(structure(&a), structure(&b));
    }

    #[test]
    fn splicing_out_joins_the_neighbours() {
        let mut g = mico_graph::default_graph();
        mico_graph::insert_on_link(&mut g, "board-call", plugin("p")).unwrap();
        g.links
            .push(Link::new("x", ("p", "out"), ("headphones-mix", "in")));
        splice_out(&mut g, "p").unwrap();
        assert!(g.node("p").is_none());
        assert!(
            mico_graph::validate(&g)
                .iter()
                .all(|p| p.severity != Severity::Error)
        );
        assert_eq!(
            g.links_from("board")
                .filter(|l| l.to.node == "headphones-mix")
                .count(),
            2
        );
    }
}
