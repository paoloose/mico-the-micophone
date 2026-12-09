//! Routing in the daemon: the active patch, its file, and how it runs.
//!
//! - **Persistence.** `routing.toml` holds the patch. Older profiles are migrated on load
//!   ([`mico_config::load_routing`]): the v0.1 mic effects, the mixer levels of
//!   `config.toml` and the per-clip routes; the controller then clears them from the config.
//!   Saves are debounced: controls change many times a second.
//! - **Revisions.** Structural changes (nodes, cables, cable gains) bump the graph's
//!   revision; live settings (levels, on/off, pan, names, plugin params) update the stored
//!   node and keep it ([`mico_graph::Graph::structure`]).
//!   `apply_graph` names the revision it was edited from and is refused with `conflict` when
//!   the active graph moved on. A refused or failed apply changes nothing.
//! - **Running it.** Every maximal serial run of plugins ([`graph::lanes`]) gets one of the
//!   engine's lane slots, kept for as long as the run exists (so its plugins keep their
//!   state), and the effects host is told which plugins each lane runs. A lane in which no
//!   plugin can play (all off, failed or not installed) is compiled as a plain wire. The
//!   compiled graph goes to the engine in one command, which crossfades to it. Every node's
//!   level and on/off state is a gain slot the engine ramps ([`graph::Slots`]): a live
//!   setting only sends the slots that changed.
//! - **Levels of protocol 1.** `set_level` / `set_mute` and the status levels name nodes
//!   and cables of the patch ([`Routing::level`], [`Routing::set_level`]).

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use mico_core::ENGINE_RATE;
use mico_core::engine::graph::{self, LanePlan, MAX_LANES, Slots};
use mico_core::engine::{Command, EngineController, MUTE_RAMP_FRAMES};
use mico_fx::{EffectSpec, Fx};
use mico_graph::{
    Application, BOARD, CALL, ChainError, Endpoint, Graph, HEADPHONES, MIC, Node, NodeKind,
    Problem, ProblemCode, Severity,
};
use mico_ipc::{
    ErrorCode, GraphInfo, MuteTarget, NodePatch, Request, Response, ServerEnvelope, Switch, Target,
};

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
    sync_pending: bool,
    /// Gain and board slots of the nodes.
    node_slots: Slots,
    /// The gains the engine was last given, per gain slot.
    sent: HashMap<u16, [f32; 2]>,
    /// Modulators: LFO phases and Follower envelopes (by node), the value last sent to each
    /// modulated control (plugin, key), and when they last ran.
    mod_phase: HashMap<String, f64>,
    mod_sent: HashMap<(String, String), f32>,
    mod_at: Option<Instant>,
    /// What each running modulator does now, for the meters.
    mod_now: std::collections::BTreeMap<String, mico_ipc::ModulatorMeter>,
}

impl Routing {
    /// Runs the LFOs and Envelope Followers (about 30 times a second): each moves its target
    /// control between its min and max. A control no longer modulated (the modulator was
    /// turned off, deleted or pointed elsewhere) goes back to its own value.
    pub fn modulate(&mut self, engine: &EngineController, fx: &mut Fx) {
        let now = Instant::now();
        let dt = self
            .mod_at
            .replace(now)
            .map_or(0.0, |t| now.duration_since(t).as_secs_f64().min(0.25));
        let levels: HashMap<&str, f32> = engine
            .port_meters()
            .filter(|(e, _)| e.port == "in")
            .map(|(e, r)| (e.node.as_str(), r.rms_db[0].max(r.rms_db[1])))
            .collect();
        let mut active = std::collections::HashSet::new();
        let mut readings: HashMap<String, f64> = HashMap::new();
        let mut now_state = std::collections::BTreeMap::new();
        for n in &self.graph.nodes {
            let Some(t) = n.kind.mod_target() else {
                continue;
            };
            let (Some(node), Some(param)) = (&t.target_node, &t.target_param) else {
                continue;
            };
            if !n.enabled || self.graph.node(node).is_none() {
                continue;
            }
            let state = self.mod_phase.entry(n.id.clone()).or_insert(0.0);
            let x = match &n.kind {
                NodeKind::Lfo {
                    rate_hz,
                    shape,
                    phase,
                    skew,
                    ..
                } => {
                    *state = (*state + dt * f64::from(rate_hz.max(0.0))).rem_euclid(1.0);
                    let at = (*state + f64::from(*phase)).rem_euclid(1.0);
                    readings.insert(n.id.clone(), at);
                    shape.skewed(at, f64::from(*skew))
                }
                NodeKind::Follower {
                    attack_ms,
                    release_ms,
                    ..
                } => {
                    let db = levels
                        .get(n.id.as_str())
                        .copied()
                        .unwrap_or(f32::NEG_INFINITY);
                    let target = if db.is_finite() {
                        f64::from(((db + 60.0) / 60.0).clamp(0.0, 1.0))
                    } else {
                        0.0
                    };
                    let ms = if target > *state {
                        attack_ms
                    } else {
                        release_ms
                    };
                    let k = 1.0 - (-dt * 1000.0 / f64::from(ms.max(1.0))).exp();
                    *state += (target - *state) * k;
                    readings.insert(n.id.clone(), *state);
                    *state
                }
                _ => continue,
            };
            let v = t.min + (t.max - t.min) * x as f32;
            if let Some(at) = readings.get(&n.id) {
                now_state.insert(
                    n.id.clone(),
                    mico_ipc::ModulatorMeter {
                        phase: *at as f32,
                        value: v,
                    },
                );
            }
            let key = (node.clone(), param.clone());
            active.insert(key.clone());
            let step = (t.max - t.min).abs() / 1000.0;
            if self
                .mod_sent
                .get(&key)
                .is_none_or(|old| (old - v).abs() > step)
                && fx.modulate(node, param, v).is_ok()
            {
                self.mod_sent.insert(key, v);
            }
        }
        self.mod_now = now_state;
        let graph = &self.graph;
        self.mod_phase.retain(|id, _| {
            graph
                .node(id)
                .is_some_and(|n| n.kind.mod_target().is_some())
        });
        let gone: Vec<(String, String)> = self
            .mod_sent
            .keys()
            .filter(|k| !active.contains(*k))
            .cloned()
            .collect();
        for (node, param) in gone {
            self.mod_sent.remove(&(node.clone(), param.clone()));
            let _ = fx.restore_param(&node, &param);
        }
    }
}

impl Routing {
    /// What each running LFO and Envelope Follower does now.
    pub fn modulator_meters(&self) -> std::collections::BTreeMap<String, mico_ipc::ModulatorMeter> {
        self.mod_now.clone()
    }
}

fn structure(g: &Graph) -> Graph {
    g.structure()
}

/// The plugin nodes of `g` as the effects supervisor runs them, in graph order.
pub fn specs(g: &Graph) -> Vec<EffectSpec> {
    g.plugins()
        .filter_map(|n| match &n.kind {
            NodeKind::Plugin { plugin, params, .. } => Some(EffectSpec {
                id: n.id.clone(),
                plugin: plugin.clone(),
                enabled: n.enabled,
                params: params.clone(),
            }),
            _ => None,
        })
        .collect()
}

fn plugin_ref(node: &Node) -> &str {
    match &node.kind {
        NodeKind::Plugin { plugin, .. } => plugin,
        _ => "",
    }
}

fn chain_refusal(e: ChainError) -> Refusal {
    let code = match e {
        ChainError::NotInChain(_) => ErrorCode::EffectNotFound,
        ChainError::Ambiguous(_) | ChainError::Invalid(_) => ErrorCode::BadRequest,
    };
    refuse(code, e.to_string())
}

impl Routing {
    /// Loads `routing.toml`, migrating what `legacy` kept elsewhere. Returns whether the
    /// legacy settings were taken over (clear them from the config).
    pub fn load(
        path: PathBuf,
        legacy: &mico_config::routing::LegacyProfile<'_>,
        writable: bool,
    ) -> (Routing, bool, Option<String>) {
        let mut warning = None;
        let (graph, created, migrated, writable) = match mico_config::load_routing(&path, legacy) {
            Ok(l) => match plan_all_lanes(&l.value).map(|_| ()) {
                Ok(()) => (l.value, l.created, l.migrated, writable),
                Err(e) => {
                    tracing::error!(error = %e, "invalid routing; using the default graph");
                    warning = Some(format!("{e} — using the default routing"));
                    (mico_graph::default_graph(), false, false, false)
                }
            },
            Err(e) => {
                // never overwrite a file we could not read (e.g. from a newer Mico)
                tracing::error!(error = %e, "routing not loaded; using the default graph");
                warning = Some(format!("{e} — using the default routing"));
                (mico_graph::default_graph(), false, false, false)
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
            sync_pending: false,
            node_slots: Slots::default(),
            sent: HashMap::new(),
            mod_phase: HashMap::new(),
            mod_sent: HashMap::new(),
            mod_at: None,
            mod_now: Default::default(),
        };
        // the patch exists (it was loaded or saved): the legacy settings can go
        let mut took_over = writable && !created;
        if created || migrated {
            tracing::info!(
                effects = legacy.effects.len(),
                created,
                "moved the older settings into routing.toml"
            );
            took_over = r.save();
        }
        (r, took_over, warning)
    }

    /// The engine board slot of every Soundboard node, in patch order.
    pub fn boards(&self) -> Vec<(String, u8)> {
        self.graph
            .boards()
            .filter_map(|b| Some((b.id.clone(), self.node_slots.board(&b.id)?)))
            .collect()
    }

    pub fn graph(&self) -> &Graph {
        &self.graph
    }

    /// Source keys of the applications that play only into Mico.
    pub fn exclusive_applications(&self) -> std::collections::BTreeSet<String> {
        self.graph
            .nodes
            .iter()
            .filter_map(|node| match &node.kind {
                NodeKind::Application {
                    application,
                    exclusive: true,
                } => Some(application.source_key()),
                _ => None,
            })
            .collect()
    }

    pub fn application_sources(&self) -> Vec<Application> {
        self.graph
            .nodes
            .iter()
            .filter_map(|node| {
                let NodeKind::Application { application, .. } = &node.kind else {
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
        self.sent.clear();
        self.sync(engine, fx);
    }

    /// Sends the gain slots whose node settings changed (new slots jump, others ramp).
    /// Returns false when the engine queue was full (try again later).
    fn send_gains(&mut self, engine: &mut EngineController) -> bool {
        for n in &self.graph.nodes {
            let (Some(slot), Some(gains)) = (self.node_slots.gain(&n.id), graph::node_gain(n))
            else {
                continue;
            };
            let ramp = match self.sent.get(&slot) {
                Some(g) if *g == gains => continue,
                Some(_) => MUTE_RAMP_FRAMES,
                None => 0,
            };
            if engine
                .send(Command::SetSlot {
                    slot,
                    gains,
                    ramp_frames: ramp,
                })
                .is_err()
            {
                return false;
            }
            self.sent.insert(slot, gains);
        }
        let live: std::collections::BTreeSet<u16> =
            self.node_slots.gains().map(|(_, s)| s).collect();
        self.sent.retain(|s, _| live.contains(s));
        true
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
        let enabled = |id: &str| self.graph.node(id).is_some_and(|n| n.enabled);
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

    /// Brings the effects host and the engine in line with the active graph (after a graph
    /// change, or when plugins start, fail or report a new latency). Cheap when nothing
    /// changed.
    pub fn sync(&mut self, engine: &mut EngineController, mut fx: Option<&mut Fx>) {
        self.sync_pending = false;
        if !self.lanes_installed {
            if let Some(fx) = fx.as_deref() {
                for k in 0..MAX_LANES {
                    let _ = engine.set_lane(k as u8, Some(fx.lane_processor(k)));
                }
            }
            self.lanes_installed = true;
        }
        let plans = self.plan(fx.as_deref());
        self.node_slots.assign(&self.graph);
        if !self.send_gains(engine) {
            tracing::debug!("engine command queue full; level change deferred");
            self.sync_pending = true;
            return;
        }
        if let Some(fx) = &mut fx {
            let mut lanes = vec![Vec::new(); MAX_LANES];
            for (run, s) in &self.slots {
                lanes[*s as usize] = run.clone();
            }
            fx.set_lanes(lanes);
        }
        let shape = structure(&self.graph);
        if self
            .compiled
            .as_ref()
            .is_some_and(|(g, p)| *g == shape && *p == plans)
        {
            return;
        }
        match graph::compile(&self.graph, &plans, &self.node_slots) {
            Ok(c) => {
                let mask = c.lane_mask();
                match engine.set_graph(c) {
                    Ok(()) => {
                        tracing::debug!(
                            revision = self.graph.revision,
                            ?plans,
                            "graph sent to the engine"
                        );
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
                    NodeKind::Plugin { plugin, params, .. },
                    NodeKind::Plugin {
                        plugin: previous,
                        params: active_params,
                        ..
                    },
                ) = (&mut node.kind, &active.kind)
                && plugin == previous
            {
                node.enabled = active.enabled;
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
        if let Err(e) = graph::compile(&self.graph, &plans, &Slots::for_graph(&self.graph)) {
            self.graph = old;
            self.slots = probe;
            return Err(refuse(ErrorCode::InvalidGraph, e));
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
        let mut node = Node::new(
            &spec.id,
            NodeKind::Plugin {
                sidechain: fx
                    .catalog()
                    .find(&spec.plugin)
                    .is_some_and(|info| info.sidechain_inputs > 0),
                source: fx
                    .catalog()
                    .find(&spec.plugin)
                    .map(|info| info.audio_inputs == 0),
                notes: fx
                    .catalog()
                    .find(&spec.plugin)
                    .is_some_and(|info| info.note_input),
                plugin: spec.plugin,
                params: spec.params,
            },
        );
        node.enabled = spec.enabled;
        // named after the plugin; a second instance gets a number
        if let Some(name) = fx.catalog().find(plugin_ref(&node)).map(|i| i.name.clone()) {
            let taken = |n: &str| {
                self.graph
                    .nodes
                    .iter()
                    .any(|x| x.label.as_deref() == Some(n))
            };
            node.label = (1..)
                .map(|i| {
                    if i == 1 {
                        name.clone()
                    } else {
                        format!("{name} {i}")
                    }
                })
                .find(|n| !taken(n));
        }
        let mut g = self.graph.clone();
        if !node.kind.takes_sound() {
            // an instrument: heard in your headphones until it is wired elsewhere
            g.nodes.push(node);
            if g.node(HEADPHONES).is_some() {
                let link = format!("{id}-preview");
                g.links.push(mico_graph::Link::new(
                    &link,
                    (&id, "out"),
                    (HEADPHONES, "in"),
                ));
            }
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
                || link.to != Endpoint::new(HEADPHONES, "in")
        });
        for (suffix, from, to) in [
            (
                "voice",
                (voice.as_str(), "out"),
                (vocoder.as_str(), "voice"),
            ),
            ("carrier", (id, "out"), (vocoder.as_str(), "carrier")),
        ] {
            graph.links.push(mico_graph::Link::new(
                &format!("{vocoder}-{suffix}"),
                from,
                to,
            ));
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
        } else if g
            .node(id)
            .is_some_and(|n| matches!(n.kind, NodeKind::Plugin { .. }))
        {
            g.remove_node(id);
        } else {
            return Err(refuse(
                ErrorCode::EffectNotFound,
                format!("no plugin '{id}' in the graph"),
            ));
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
        if let Some(node) = self.graph.node_mut(id)
            && let NodeKind::Plugin { params, .. } = &mut node.kind
        {
            node.enabled = spec.enabled;
            *params = spec.params;
        }
        self.save_soon();
        self.sync(engine, Some(fx));
    }

    /// `set_node`: changes a node's live settings (no new revision).
    pub fn set_node(
        &mut self,
        id: &str,
        patch: &NodePatch,
        engine: &mut EngineController,
        fx: Option<&mut Fx>,
    ) -> Result<(), Refusal> {
        let Some(node) = self.graph.node(id) else {
            return Err(refuse(
                ErrorCode::BadRequest,
                format!("there is no node '{id}' in the patch"),
            ));
        };
        let mut node = node.clone();
        if let Some(on) = patch.enabled {
            node.enabled = on;
        }
        if let Some(db) = patch.gain_db {
            let db = if db.is_nan() {
                0.0
            } else {
                db.min(mico_graph::MAX_GAIN_DB)
            };
            let db = if db <= -120.0 { f32::NEG_INFINITY } else { db };
            if !node.kind.set_gain_db(db) {
                return Err(refuse(
                    ErrorCode::BadRequest,
                    format!("'{}' has no level", node.title()),
                ));
            }
        }
        match (&mut node.kind, patch.pan) {
            (NodeKind::Pan { pan }, Some(p)) => {
                *pan = if p.is_nan() { 0.0 } else { p.clamp(-1.0, 1.0) }
            }
            (_, Some(_)) => {
                return Err(refuse(ErrorCode::BadRequest, "only Pan nodes have a pan"));
            }
            _ => {}
        }
        match (&mut node.kind, &patch.text) {
            (NodeKind::Note { text }, Some(t)) => text.clone_from(t),
            (_, Some(_)) => return Err(refuse(ErrorCode::BadRequest, "only Notes have text")),
            _ => {}
        }
        if let Some(label) = &patch.label {
            node.label = label
                .as_deref()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(|l| l.chars().take(80).collect());
        }
        let mut fx = fx;
        if matches!(node.kind, NodeKind::Plugin { .. })
            && let (Some(on), Some(fx)) = (patch.enabled, fx.as_deref_mut())
        {
            fx.enable(id, on)
                .map_err(|e| refuse(ErrorCode::EffectNotFound, e))?;
        }
        *self.graph.node_mut(id).expect("checked") = node;
        self.save_soon();
        self.sync(engine, fx);
        Ok(())
    }

    // ------------------------------------------------------- levels of protocol 1

    /// The cable a protocol-1 level names: the default board into Mico Mic or the
    /// headphones, or "hear myself" (the end of the mic chain into the headphones).
    fn level_cable(&self, target: Target) -> Option<(Endpoint, Endpoint)> {
        let board = self
            .graph
            .node(BOARD)
            .or_else(|| self.graph.boards().next())
            .map(|b| b.id.clone());
        let voice = mico_graph::mic_chain(&self.graph)
            .ok()
            .and_then(|c| c.last().cloned())
            .unwrap_or_else(|| MIC.into());
        let (from, to) = match target {
            Target::ClipsToMic => (board?, CALL),
            Target::ClipsToMonitor => (board?, HEADPHONES),
            Target::MicToMonitor => (voice, HEADPHONES),
            _ => return None,
        };
        Some((Endpoint::new(&from, "out"), Endpoint::new(to, "in")))
    }

    /// The node a protocol-1 level or mute names.
    fn level_node(target: Target) -> Option<&'static str> {
        match target {
            Target::Mic => Some(MIC),
            Target::Master => Some(CALL),
            Target::Monitor => Some(HEADPHONES),
            _ => None,
        }
    }

    /// A protocol-1 level as the patch has it (-inf when its node or cable is missing).
    pub fn level(&self, target: Target) -> f32 {
        if let Some(id) = Self::level_node(target) {
            return self
                .graph
                .node(id)
                .and_then(|n| n.kind.gain_db())
                .unwrap_or(f32::NEG_INFINITY);
        }
        self.level_cable(target)
            .and_then(|(from, to)| {
                self.graph
                    .links
                    .iter()
                    .find(|l| l.from == from && l.to == to)
            })
            .map_or(f32::NEG_INFINITY, |l| l.gain_db)
    }

    /// Whether a protocol-1 mute is on: a disabled Microphone, Output, or every board.
    pub fn muted(&self, target: MuteTarget) -> bool {
        match target {
            MuteTarget::Mic => self.graph.node(MIC).is_none_or(|n| !n.enabled),
            MuteTarget::Monitor => self.graph.node(HEADPHONES).is_none_or(|n| !n.enabled),
            MuteTarget::Clips => self.graph.boards().all(|b| !b.enabled),
        }
    }

    /// `set_level`: a node's level, or the gain of the cable the level names (made when
    /// missing; "hear myself" off removes its cable).
    pub fn set_level(
        &mut self,
        target: Target,
        db: f32,
        engine: &mut EngineController,
        fx: Option<&mut Fx>,
    ) -> Result<(), Refusal> {
        if let Some(id) = Self::level_node(target) {
            let patch = NodePatch {
                gain_db: Some(db),
                ..NodePatch::default()
            };
            return self.set_node(id, &patch, engine, fx);
        }
        let Some((from, to)) = self.level_cable(target) else {
            return Err(refuse(
                ErrorCode::BadRequest,
                "the patch has no Soundboard for this level",
            ));
        };
        if self.graph.node(&to.node).is_none() {
            return Err(refuse(
                ErrorCode::BadRequest,
                format!("the patch has no '{}' node", to.node),
            ));
        }
        let mut g = self.graph.clone();
        let db = if db <= -120.0 {
            f32::NEG_INFINITY
        } else {
            db.min(mico_graph::MAX_GAIN_DB)
        };
        let existing = g.links.iter().position(|l| l.from == from && l.to == to);
        match existing {
            Some(i) if target == Target::MicToMonitor && db == f32::NEG_INFINITY => {
                g.links.remove(i);
            }
            Some(i) => g.links[i].gain_db = db,
            None if db == f32::NEG_INFINITY => return Ok(()),
            None => {
                let id = g.connect(&from, &to);
                g.link_mut(&id).expect("just made").gain_db = db;
            }
        }
        self.commit(g, engine, fx)
    }

    /// `set_mute`: turns the Microphone, the Output or every Soundboard off or on.
    pub fn set_mute(
        &mut self,
        target: MuteTarget,
        state: Switch,
        engine: &mut EngineController,
        fx: Option<&mut Fx>,
    ) -> Result<(), Refusal> {
        let muted = match state {
            Switch::On => true,
            Switch::Off => false,
            Switch::Toggle => !self.muted(target),
        };
        let ids: Vec<String> = match target {
            MuteTarget::Mic => vec![MIC.into()],
            MuteTarget::Monitor => vec![HEADPHONES.into()],
            MuteTarget::Clips => self.graph.boards().map(|b| b.id.clone()).collect(),
        };
        let mut fx = fx;
        for id in ids {
            let patch = NodePatch {
                enabled: Some(!muted),
                ..NodePatch::default()
            };
            self.set_node(&id, &patch, engine, fx.as_deref_mut())?;
        }
        Ok(())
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
    graph::compile(graph, &lanes, &Slots::for_graph(graph)).map(|_| ())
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
        Request::SetNode { node, patch } => {
            let mut fx = fx;
            match routing.set_node(node, patch, engine, fx.as_deref_mut()) {
                Ok(()) => ServerEnvelope::ok(
                    rid,
                    Response::Graph(routing.info(engine, fx.as_deref(), applications)),
                ),
                Err(r) => err(r),
            }
        }
        Request::SetLevel { target, db } => match routing.set_level(*target, *db, engine, fx) {
            Ok(()) => ServerEnvelope::ok(rid, Response::Ok),
            Err(r) => err(r),
        },
        Request::SetMute { target, state } => match routing.set_mute(*target, *state, engine, fx) {
            Ok(()) => ServerEnvelope::ok(rid, Response::Ok),
            Err(r) => err(r),
        },
        Request::AddEffect { .. }
        | Request::AddEffectWithPreset { .. }
        | Request::RemoveEffect { .. }
        | Request::MoveEffect { .. }
        | Request::SetEffectEnabled { .. }
        | Request::SetEffectParam { .. }
        | Request::AddVoiceVocoder { .. }
        | Request::OpenPluginEditor { .. }
        | Request::InstrumentNote { .. }
        | Request::KeyboardNote { .. } => {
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
        Request::KeyboardNote {
            keyboard,
            pitch,
            velocity,
        } => {
            let g = &routing.graph;
            let Some(node) = g.node(keyboard).filter(|n| n.kind == NodeKind::Keyboard) else {
                return Err(refuse(
                    ErrorCode::BadRequest,
                    format!("no Keyboard '{keyboard}' on the patch"),
                ));
            };
            // a Keyboard that is off plays nothing (releases still go through)
            if node.enabled || *velocity == 0 {
                let instruments: Vec<String> = g
                    .links_from(keyboard)
                    .filter(|l| l.from.port == "notes")
                    .map(|l| l.to.node.clone())
                    .collect();
                for id in instruments {
                    // an instrument that is off or still loading misses the note
                    let _ = fx.instrument_note(&id, *pitch, *velocity);
                }
            }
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

    fn plugin(id: &str) -> Node {
        Node::new(id, NodeKind::plugin(format!("clap:{id}")))
    }

    #[test]
    fn live_controls_are_not_structure() {
        let mut a = mico_graph::default_graph();
        mico_graph::chain_insert(&mut a, 0, plugin("g")).unwrap();
        let mut b = a.clone();
        b.node_mut("g").unwrap().enabled = false;
        if let NodeKind::Plugin { params, .. } = &mut b.node_mut("g").unwrap().kind {
            params.insert("threshold".into(), -30.0);
        }
        b.node_mut(MIC).unwrap().kind.set_gain_db(-6.0);
        b.revision = 9;
        assert_eq!(structure(&a), structure(&b));
        b.links[0].gain_db = -3.0;
        assert_ne!(structure(&a), structure(&b));
    }
}
