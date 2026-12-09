//! The patch at run time.
//!
//! The control thread compiles a validated [`mico_graph::Graph`] into a [`CompiledGraph`]
//! ([`compile`]): nodes in processing order, one preallocated stereo buffer per output, the
//! mono microphone duplicated onto both channels, per-cable gains, and a delay line on every
//! summing input that may need one. Each maximal serial run of plugin nodes ([`lanes`])
//! becomes one *lane*: a [`crate::fx::Processor`] in one of the engine's [`MAX_LANES`] lane
//! slots (the effects bridge in the daemon), or a plain wire when the lane has nothing to run.
//!
//! Node levels and on/off states are *gain slots* ([`Slots`], [`node_gain`]): stereo gains
//! the engine ramps when they change ([`super::Command::SetSlot`]), so a level or a mute
//! never recompiles the graph. Each clip plays into the buffer of its Soundboard (a *board
//! slot*).
//!
//! At run time every node's latency is tracked block by block (lanes report theirs), and each
//! summing input is delayed so all its inputs line up: a dry branch merged with a processed
//! one never comb-filters, even when the effects host falls back to dry.
//!
//! Mico Mic and the Output sum their cables and apply their level here; both limiters stay
//! outside the graph, so they never restart when it changes. See [`super::EngineRt`] for the
//! crossfade between graphs.

use std::collections::BTreeMap;
use std::sync::Arc;

use mico_graph::{Endpoint, Graph, Link, Node, NodeKind};

use crate::MAX_BLOCK;
use crate::dsp::SmoothedGain;
use crate::dsp::db_to_lin;
use crate::dsp::meter::{MeterBank, MeterId, MeterWriter};
use crate::dsp::scope::Scope;
use crate::dsp::vocoder::Vocoder;
use crate::fx::{AudioBlock, ProcessContext, Processor};

/// Lane slots of the engine (one per serial run of plugins; the graph allows 16 plugins).
pub const MAX_LANES: usize = 16;

/// How one lane of a graph is run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanePlan {
    /// The lane's plugin nodes, in order (as returned by [`lanes`]).
    pub plugins: Vec<String>,
    /// The engine lane slot that runs it; `None` passes the audio through untouched.
    pub slot: Option<u8>,
    /// Largest latency the lane may report, in frames (sizes the delay lines).
    pub max_latency: u32,
}

/// The maximal serial runs of plugin nodes, in processing order. A run continues from one
/// plugin into the next while the cable between them is the only one leaving the first and
/// carries no gain or bound level.
pub fn lanes(g: &Graph) -> Vec<Vec<String>> {
    let g = &*mico_graph::summed(g);
    let Ok(order) = g.order() else {
        return Vec::new();
    };
    let is_plugin = |id: &str| {
        g.node(id)
            .is_some_and(|n| matches!(n.kind, NodeKind::Plugin { .. }))
    };
    // the plugin that continues the run of `id`, if any
    let next_in_run = |id: &str| -> Option<String> {
        let out: Vec<&Link> = g.links_from(id).collect();
        match out.as_slice() {
            [l] if l.to.port == "in"
                && is_plugin(&l.to.node)
                && !g.node(&l.to.node).is_some_and(|node| {
                    matches!(
                        node.kind,
                        NodeKind::Plugin {
                            sidechain: true,
                            ..
                        }
                    )
                })
                && l.gain_db == 0.0 =>
            {
                Some(l.to.node.clone())
            }
            _ => None,
        }
    };
    let mut continued = std::collections::HashSet::new();
    for n in g.plugins() {
        if let Some(next) = next_in_run(&n.id) {
            continued.insert(next);
        }
    }
    let mut out = Vec::new();
    for i in order {
        let id = &g.nodes[i].id;
        if !is_plugin(id) || continued.contains(id) {
            continue;
        }
        let mut run = vec![id.clone()];
        while let Some(next) = next_in_run(run.last().expect("non-empty")) {
            run.push(next);
        }
        out.push(run);
    }
    out
}

const MIC_BUF: usize = 0;
const SILENT_BUF: usize = 1;
const FIRST_BOARD_BUF: usize = 2;
const FIRST_NODE_BUF: usize = FIRST_BOARD_BUF + MAX_BOARDS;
// Bound the delay-line memory per compiled graph (the old and new coexist during a fade).
const MAX_DELAY_BYTES: usize = 64 * 1024 * 1024;

/// Soundboards the engine renders clips for (one buffer each).
pub const MAX_BOARDS: usize = mico_graph::MAX_BOARDS;
/// Gain slots of the engine: one per node with a level or an on/off state.
pub const MAX_GAIN_SLOTS: usize = 128;

/// The linear stereo gain of a node's slot: its level, pan and on/off state. `None` for
/// kinds without a slot (plugins bypass in the effects host; meters and notes are silent).
///
/// Off silences sources, Mixers, Adders and outputs, and bypasses what sound only passes
/// through: a Gain or Pan that is off is unity, and a Vocoder's slot is its wet share (off
/// lets the voice through, [`Step::Vocoder`]).
pub fn node_gain(node: &Node) -> Option<[f32; 2]> {
    let lin = |db: f32| if db.is_finite() { db_to_lin(db) } else { 0.0 };
    let g = match node.kind {
        NodeKind::Plugin { .. } | NodeKind::Meter { .. } | NodeKind::Note { .. } => return None,
        NodeKind::Pan { pan } => {
            // balance: the far side keeps unity, the near side fades out
            let p = pan.clamp(-1.0, 1.0);
            [(1.0 - p).min(1.0), (1.0 + p).min(1.0)]
        }
        ref kind => [lin(kind.gain_db().unwrap_or(0.0)); 2],
    };
    Some(match node.kind {
        _ if node.enabled => g,
        NodeKind::Gain { .. } | NodeKind::Pan { .. } => [1.0; 2],
        _ => [0.0; 2],
    })
}

/// Stable gain and board slots for the nodes of a patch (control thread). A node keeps its
/// slots while it stays in the patch, so its level ramps from where it was.
#[derive(Debug, Clone, Default)]
pub struct Slots {
    gains: BTreeMap<String, u16>,
    boards: BTreeMap<String, u8>,
}

impl Slots {
    /// Slots for every node of `g`, as a fresh assignment.
    pub fn for_graph(g: &Graph) -> Self {
        let mut s = Self::default();
        s.assign(g);
        s
    }

    /// Frees the slots of nodes `g` no longer has and gives new nodes free ones. Returns the
    /// nodes that got a new gain slot (their level must be sent before the graph). Nodes
    /// beyond the slot budget get none (and are silent).
    pub fn assign(&mut self, g: &Graph) -> Vec<String> {
        self.gains
            .retain(|id, _| g.node(id).is_some_and(|n| node_gain(n).is_some()));
        self.boards.retain(|id, _| {
            g.node(id)
                .is_some_and(|n| matches!(n.kind, NodeKind::Soundboard { .. }))
        });
        let mut fresh = Vec::new();
        for n in &g.nodes {
            if node_gain(n).is_some() && !self.gains.contains_key(&n.id) {
                let used: std::collections::BTreeSet<u16> = self.gains.values().copied().collect();
                if let Some(free) = (0..MAX_GAIN_SLOTS as u16).find(|s| !used.contains(s)) {
                    self.gains.insert(n.id.clone(), free);
                    fresh.push(n.id.clone());
                }
            }
            if matches!(n.kind, NodeKind::Soundboard { .. }) && !self.boards.contains_key(&n.id) {
                let used: std::collections::BTreeSet<u8> = self.boards.values().copied().collect();
                if let Some(free) = (0..MAX_BOARDS as u8).find(|s| !used.contains(s)) {
                    self.boards.insert(n.id.clone(), free);
                }
            }
        }
        fresh
    }

    pub fn gain(&self, node: &str) -> Option<u16> {
        self.gains.get(node).copied()
    }

    /// The board slot clips of Soundboard `node` play into.
    pub fn board(&self, node: &str) -> Option<u8> {
        self.boards.get(node).copied()
    }

    pub fn gains(&self) -> impl Iterator<Item = (&str, u16)> {
        self.gains.iter().map(|(k, v)| (k.as_str(), *v))
    }
}

/// A delay line for one stereo cable.
struct Delay {
    buf: [Vec<f32>; 2],
    mask: usize,
    pos: usize,
    /// Largest delay it can apply.
    max: usize,
}

impl Delay {
    fn new(max: usize) -> Self {
        let len = (max + MAX_BLOCK).next_power_of_two();
        Self {
            buf: [vec![0.0; len], vec![0.0; len]],
            mask: len - 1,
            pos: 0,
            max,
        }
    }

    /// Writes `src[..n]` and reads it `delay` frames late into `dst[..n]`.
    fn run(&mut self, src: [&[f32]; 2], dst: [&mut [f32]; 2], n: usize, delay: usize) {
        let delay = delay.min(self.max);
        let start = self.pos;
        for (c, d) in dst.into_iter().enumerate() {
            let line = &mut self.buf[c];
            for i in 0..n {
                line[(start + i) & self.mask] = src[c][i];
            }
            for (i, o) in d[..n].iter_mut().enumerate() {
                *o = line[(start + self.mask + 1 + i - delay) & self.mask];
            }
        }
        self.pos = (start + n) & self.mask;
    }
}

/// A cable into a node.
#[derive(Debug, Clone, Copy)]
struct Input {
    src: usize,
    gain: f32,
    /// Index into `delays` (summing inputs only).
    delay: Option<usize>,
}

#[derive(Debug, Clone, Copy)]
enum Step {
    /// One lane of plugins (`slot` None: a wire).
    Lane {
        slot: Option<usize>,
        input: Option<Input>,
        sidechain: Option<Input>,
        sidechain_buffer: Option<usize>,
        out: usize,
    },
    Vocoder {
        inputs: [Option<Input>; 2],
        buffers: [usize; 2],
        out: usize,
        state: usize,
        gain: Option<usize>,
    },
    /// Sums `inputs[from..to]`, then applies gain slot `gain`.
    Sum {
        from: usize,
        to: usize,
        out: usize,
        meter: usize,
        gain: Option<usize>,
    },
    /// `out` = `input` × gain slot `gain` (sources, Gain, Pan; `input` may be `out`).
    Scale {
        input: Option<Input>,
        out: usize,
        gain: Option<usize>,
    },
}

/// The engine's lane slots: one processor each, shared by the graphs running during a
/// crossfade (a lane present in both is processed once per block).
pub struct LaneTable {
    slots: Vec<LaneSlot>,
}

struct LaneSlot {
    proc: Option<Box<dyn Processor>>,
    buf: [Vec<f32>; 2],
    done: bool,
    latency: u32,
}

impl LaneTable {
    pub(super) fn new() -> Self {
        Self {
            slots: (0..MAX_LANES)
                .map(|_| LaneSlot {
                    proc: None,
                    buf: [vec![0.0; MAX_BLOCK], vec![0.0; MAX_BLOCK]],
                    done: false,
                    latency: 0,
                })
                .collect(),
        }
    }

    pub(super) fn set(
        &mut self,
        slot: usize,
        proc: Option<Box<dyn Processor>>,
    ) -> Option<Box<dyn Processor>> {
        match self.slots.get_mut(slot) {
            Some(s) => std::mem::replace(&mut s.proc, proc),
            None => proc,
        }
    }

    pub(super) fn reset(&mut self, slot: usize) {
        if let Some(p) = self.slots.get_mut(slot).and_then(|s| s.proc.as_mut()) {
            p.reset();
        }
    }

    pub(super) fn new_block(&mut self) {
        for s in &mut self.slots {
            s.done = false;
        }
    }
}

/// What the engine feeds a graph for one block.
pub(super) struct Sources<'a> {
    /// The microphone (mono), before its level.
    pub mic: &'a [f32],
    /// Each board slot's clips, before the board's level.
    pub boards: &'a [[Vec<f32>; 2]],
    pub applications: &'a [Option<super::ApplicationAudio<'a>>],
    pub application_offset: usize,
    /// Every gain slot as it stands at the start of the block (copied, then advanced by
    /// the engine after the block, so graphs running side by side see the same curve).
    pub gains: &'a [[SmoothedGain; 2]],
}

pub(super) struct GraphMeters {
    /// Summed signal of each Mixer, Mico Mic and Output, after its level.
    pub(super) outputs: Vec<(String, MeterBank)>,
    /// Each cable into a summing input (by cable id), after its gain and delay.
    pub(super) inputs: Vec<(String, MeterBank)>,
    pub(super) ports: Vec<(Endpoint, MeterBank)>,
    /// The latest samples into each Meter node (by node id), for its scope and spectrum.
    pub(super) scopes: Vec<(String, Scope)>,
}

/// A graph ready for the audio thread. Built (and dropped) on the control thread.
pub struct CompiledGraph {
    revision: u64,
    steps: Vec<Step>,
    applications: Vec<(String, usize)>,
    pub(super) meters: Arc<GraphMeters>,
    mix_writers: Vec<MeterWriter>,
    input_writers: Vec<MeterWriter>,
    port_writers: Vec<MeterWriter>,
    port_buffers: Vec<usize>,
    /// The buffer each scope of [`GraphMeters::scopes`] records.
    scope_buffers: Vec<usize>,
    inputs: Vec<Input>,
    vocoders: Vec<Vocoder>,
    call_buf: Option<usize>,
    headphones_buf: Option<usize>,
    bufs: Vec<[Vec<f32>; 2]>,
    /// Latency of each buffer this block (frames).
    lat: Vec<u32>,
    delays: Vec<Delay>,
    tmp: [Vec<f32>; 2],
    /// Pre-limiter outputs.
    pub(super) call_out: [Vec<f32>; 2],
    pub(super) headphones_out: [Vec<f32>; 2],
    /// Bit `k`: lane slot `k` is used.
    lane_mask: u32,
    /// Bit `k`: board slot `k` is used.
    board_mask: u32,
    latency: u32,
}

impl std::fmt::Debug for CompiledGraph {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompiledGraph")
            .field("revision", &self.revision)
            .field("steps", &self.steps)
            .field("buffers", &self.bufs.len())
            .field("delays", &self.delays.len())
            .field("lane_mask", &format_args!("{:#06x}", self.lane_mask))
            .finish()
    }
}

fn gain_of(l: &Link) -> f32 {
    if l.gain_db.is_finite() {
        db_to_lin(l.gain_db)
    } else {
        0.0
    }
}

/// Compiles `g` (which must validate without errors) with `plans` for its lanes (one per
/// entry of [`lanes`]; a lane without a plan is a wire) and `slots` for its levels and
/// boards.
pub fn compile(g: &Graph, plans: &[LanePlan], slots: &Slots) -> Result<CompiledGraph, String> {
    if let Some(p) = mico_graph::validate(g)
        .into_iter()
        .find(|p| p.severity == mico_graph::Severity::Error)
    {
        return Err(p.to_string());
    }
    // inputs with several cables that do not sum by themselves get a Mixer in front
    let g = &*mico_graph::summed(g);
    let order = g.order().map_err(|p| p.to_string())?;
    let runs = lanes(g);

    // the buffer each node's output lands in
    let mut out_buf: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    let mut nbufs = FIRST_NODE_BUF;
    // max latency per buffer, for sizing delay lines
    let mut max_lat: Vec<u64> = vec![0; FIRST_NODE_BUF];

    let mut steps = Vec::new();
    let mut applications = Vec::new();
    let mut port_meters = Vec::new();
    let mut port_buffers = Vec::new();
    let mut scopes = Vec::new();
    let mut scope_buffers = Vec::new();
    let mut mix_meters = Vec::new();
    let mut input_meters = Vec::new();
    let mut inputs = Vec::new();
    let mut vocoders = Vec::new();
    let mut delays = Vec::new();
    let mut delay_bytes = 0;
    let mut lane_mask = 0u32;
    let mut board_mask = 0u32;
    let mut call_buf = None;
    let mut headphones_buf = None;

    let input_of = |l: &Link, out_buf: &std::collections::HashMap<&str, usize>| Input {
        src: out_buf
            .get(l.from.node.as_str())
            .copied()
            .unwrap_or(SILENT_BUF),
        gain: gain_of(l),
        delay: None,
    };
    let plain = |src: usize| Input {
        src,
        gain: 1.0,
        delay: None,
    };
    let gain_slot = |node: &Node| slots.gain(&node.id).map(usize::from);

    let mut align = |input: &mut Input, maximum: u64, title: &str| -> Result<(), String> {
        if maximum > 0 {
            let bytes = (maximum as usize + MAX_BLOCK)
                .next_power_of_two()
                .saturating_mul(2 * size_of::<f32>());
            if bytes > MAX_DELAY_BYTES - delay_bytes {
                return Err(format!(
                    "'{title}' exceeds the graph's delay memory budget; simplify its delayed inputs"
                ));
            }
            delay_bytes += bytes;
            input.delay = Some(delays.len());
            delays.push(Delay::new(maximum as usize));
        }
        Ok(())
    };

    for i in order {
        let node = &g.nodes[i];
        // a node's own output buffer, metered as `node:<port>`
        macro_rules! new_out {
            ($lat:expr, $port:expr) => {{
                let lat: u64 = $lat;
                let port: &str = $port;
                let b = nbufs;
                nbufs += 1;
                max_lat.push(lat);
                port_meters.push((Endpoint::new(&node.id, port), MeterBank::default()));
                port_buffers.push(b);
                if port == "out" {
                    out_buf.insert(&node.id, b);
                }
                b
            }};
        }
        match &node.kind {
            NodeKind::Microphone { .. } => {
                let out = new_out!(0, "out");
                steps.push(Step::Scale {
                    input: Some(plain(MIC_BUF)),
                    out,
                    gain: gain_slot(node),
                });
            }
            NodeKind::Soundboard { .. } => {
                let src = match slots.board(&node.id) {
                    Some(b) => {
                        board_mask |= 1 << b;
                        FIRST_BOARD_BUF + usize::from(b)
                    }
                    None => SILENT_BUF,
                };
                let out = new_out!(0, "out");
                steps.push(Step::Scale {
                    input: Some(plain(src)),
                    out,
                    gain: gain_slot(node),
                });
            }
            NodeKind::Application { application, .. } => {
                let out = new_out!(0, "out");
                applications.push((application.source_key(), out));
                steps.push(Step::Scale {
                    input: Some(plain(out)),
                    out,
                    gain: gain_slot(node),
                });
            }
            NodeKind::Gain { .. } | NodeKind::Pan { .. } => {
                let input = g
                    .links_to(&node.id)
                    .find(|l| l.to.port == "in")
                    .map(|l| input_of(l, &out_buf));
                let lat = input.map_or(0, |i| max_lat[i.src]);
                let out = new_out!(lat, "out");
                steps.push(Step::Scale {
                    input,
                    out,
                    gain: gain_slot(node),
                });
            }
            NodeKind::Meter { .. } | NodeKind::Follower { .. } => {
                let input = g
                    .links_to(&node.id)
                    .find(|l| l.to.port == "in")
                    .map(|l| input_of(l, &out_buf));
                let lat = input.map_or(0, |i| max_lat[i.src]);
                let out = new_out!(lat, "in");
                steps.push(Step::Scale {
                    input,
                    out,
                    gain: None,
                });
                if matches!(node.kind, NodeKind::Meter { .. }) {
                    scopes.push((node.id.clone(), Scope::default()));
                    scope_buffers.push(out);
                }
            }
            NodeKind::Note { .. } | NodeKind::Keyboard | NodeKind::Lfo { .. } => {}
            NodeKind::Plugin {
                sidechain: has_sidechain,
                ..
            } => {
                // only the first plugin of a run is a step; the run's output is the last's
                let Some(run) = runs.iter().find(|r| r[0] == node.id) else {
                    continue;
                };
                let plan = plans.iter().find(|p| &p.plugins == run);
                let slot = plan.and_then(|p| p.slot).map(usize::from);
                if let Some(s) = slot {
                    if s >= MAX_LANES {
                        return Err(format!("lane slot {s} out of range"));
                    }
                    if lane_mask & (1 << s) != 0 {
                        return Err(format!("lane slot {s} used twice"));
                    }
                    lane_mask |= 1 << s;
                }
                let input_at = |port| {
                    g.links_to(&node.id)
                        .find(|link| link.to.port == port)
                        .map(|link| input_of(link, &out_buf))
                };
                let mut input = input_at("in");
                let mut sidechain = input_at("sidechain");
                let maximum = [input, sidechain]
                    .into_iter()
                    .flatten()
                    .map(|input| max_lat[input.src])
                    .max()
                    .unwrap_or(0);
                if *has_sidechain {
                    for input in [&mut input, &mut sidechain].into_iter().flatten() {
                        align(input, maximum, node.title())?;
                    }
                }
                let sidechain_buffer = has_sidechain.then(|| {
                    let buffer = nbufs;
                    nbufs += 1;
                    max_lat.push(maximum);
                    port_meters.push((Endpoint::new(&node.id, "sidechain"), MeterBank::default()));
                    port_buffers.push(buffer);
                    buffer
                });
                let out = nbufs;
                nbufs += 1;
                if slot.is_none() {
                    for id in run {
                        for port in ["in", "out"] {
                            port_meters.push((Endpoint::new(id, port), MeterBank::default()));
                            port_buffers.push(out);
                        }
                    }
                }
                let lane_lat = if slot.is_some() {
                    plan.map_or(0, |p| p.max_latency as u64)
                } else {
                    0
                };
                max_lat.push(maximum + lane_lat);
                out_buf.insert(run.last().expect("non-empty run"), out);
                steps.push(Step::Lane {
                    slot,
                    input,
                    sidechain,
                    sidechain_buffer,
                    out,
                });
            }
            NodeKind::Vocoder { settings } => {
                let ports = ["voice", "carrier"];
                let mut inputs = ports.map(|port| {
                    g.links_to(&node.id)
                        .find(|link| link.to.port == port)
                        .map(|link| input_of(link, &out_buf))
                });
                let maximum = inputs
                    .iter()
                    .flatten()
                    .map(|i| max_lat[i.src])
                    .max()
                    .unwrap_or(0);
                for input in inputs.iter_mut().flatten() {
                    align(input, maximum, node.title())?;
                }
                let buffers = [nbufs, nbufs + 1];
                let out = nbufs + 2;
                nbufs += 3;
                for (port, buffer) in ports.into_iter().zip(buffers).chain([("out", out)]) {
                    port_meters.push((Endpoint::new(&node.id, port), MeterBank::default()));
                    port_buffers.push(buffer);
                    max_lat.push(maximum);
                }
                out_buf.insert(&node.id, out);
                steps.push(Step::Vocoder {
                    inputs,
                    buffers,
                    out,
                    state: vocoders.len(),
                    gain: gain_slot(node),
                });
                vocoders.push(Vocoder::new(*settings));
            }
            NodeKind::Mix | NodeKind::Add | NodeKind::MicoMic { .. } | NodeKind::Output { .. } => {
                let from = inputs.len();
                let mut mix_max = 0;
                for l in g.links_to(&node.id) {
                    let inp = input_of(l, &out_buf);
                    mix_max = mix_max.max(max_lat[inp.src]);
                    inputs.push(inp);
                    input_meters.push((l.id.clone(), MeterBank::default()));
                }
                for inp in &mut inputs[from..] {
                    align(inp, mix_max, node.title())?;
                }
                let port = if node.kind.outputs().is_empty() {
                    "in"
                } else {
                    "out"
                };
                let out = new_out!(mix_max, port);
                match node.kind {
                    NodeKind::MicoMic { .. } => call_buf = Some(out),
                    NodeKind::Output { .. } => headphones_buf = Some(out),
                    _ => {}
                }
                let meter = mix_meters.len();
                mix_meters.push((node.id.clone(), MeterBank::default()));
                steps.push(Step::Sum {
                    from,
                    to: inputs.len(),
                    out,
                    meter,
                    gain: gain_slot(node),
                });
            }
        }
    }
    let buf = || [vec![0.0f32; MAX_BLOCK], vec![0.0f32; MAX_BLOCK]];
    Ok(CompiledGraph {
        revision: g.revision,
        steps,
        applications,
        mix_writers: (0..mix_meters.len())
            .map(|_| MeterWriter::default())
            .collect(),
        input_writers: (0..input_meters.len())
            .map(|_| MeterWriter::default())
            .collect(),
        port_writers: (0..port_meters.len())
            .map(|_| MeterWriter::default())
            .collect(),
        port_buffers,
        scope_buffers,
        meters: Arc::new(GraphMeters {
            outputs: mix_meters,
            inputs: input_meters,
            ports: port_meters,
            scopes,
        }),
        inputs,
        vocoders,
        call_buf,
        headphones_buf,
        bufs: (0..nbufs).map(|_| buf()).collect(),
        lat: vec![0; nbufs],
        delays,
        tmp: buf(),
        call_out: buf(),
        headphones_out: buf(),
        lane_mask,
        board_mask,
        latency: 0,
    })
}

/// Multiplies `buf[..n]` by gain slot `gain` as of the start of the block.
fn apply_gain(gains: &[[SmoothedGain; 2]], gain: Option<usize>, buf: &mut [Vec<f32>; 2], n: usize) {
    let Some(slot) = gains.get(gain.unwrap_or(usize::MAX)) else {
        return;
    };
    for (c, g) in buf.iter_mut().zip(slot) {
        if g.is_ramping() {
            let mut g = g.clone();
            for s in &mut c[..n] {
                *s *= g.next_value();
            }
        } else {
            let v = g.current();
            if v != 1.0 {
                for s in &mut c[..n] {
                    *s *= v;
                }
            }
        }
    }
}

impl CompiledGraph {
    /// Revision of the graph this was compiled from.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Lane slots this graph runs (bit `k` = slot `k`).
    pub fn lane_mask(&self) -> u32 {
        self.lane_mask
    }

    /// Delay from the sources to Mico Mic, as of the last block (frames).
    pub fn latency(&self) -> u32 {
        self.latency
    }

    /// Writes `input` (gain, delay) into `self.tmp[..][..n]`; returns its latency.
    fn feed(&mut self, input: Option<Input>, delay: usize, n: usize) -> u32 {
        let Some(inp) = input else {
            self.tmp[0][..n].fill(0.0);
            self.tmp[1][..n].fill(0.0);
            return 0;
        };
        let [tl, tr] = &mut self.tmp;
        let [sl, sr] = &self.bufs[inp.src];
        match inp.delay.and_then(|d| self.delays.get_mut(d)) {
            Some(line) => line.run([&sl[..n], &sr[..n]], [&mut tl[..n], &mut tr[..n]], n, delay),
            None => {
                tl[..n].copy_from_slice(&sl[..n]);
                tr[..n].copy_from_slice(&sr[..n]);
            }
        }
        if inp.gain != 1.0 {
            for (l, r) in tl[..n].iter_mut().zip(&mut tr[..n]) {
                *l *= inp.gain;
                *r *= inp.gain;
            }
        }
        self.lat[inp.src] + delay as u32
    }

    /// Runs one block. Real-time safe.
    pub(super) fn run(
        &mut self,
        src: &Sources<'_>,
        lanes: &mut LaneTable,
        n: usize,
        ctx: &ProcessContext<'_>,
    ) {
        // sources
        {
            let [ml, mr] = &mut self.bufs[MIC_BUF];
            ml[..n].copy_from_slice(&src.mic[..n]);
            mr[..n].copy_from_slice(&src.mic[..n]);
            for (b, s) in src.boards.iter().enumerate().take(MAX_BOARDS) {
                if self.board_mask & (1 << b) != 0 {
                    let [l, r] = &mut self.bufs[FIRST_BOARD_BUF + b];
                    l[..n].copy_from_slice(&s[0][..n]);
                    r[..n].copy_from_slice(&s[1][..n]);
                }
            }
            let [sl, sr] = &mut self.bufs[SILENT_BUF];
            sl[..n].fill(0.0);
            sr[..n].fill(0.0);
        }
        for (application, buffer) in &self.applications {
            let [left, right] = &mut self.bufs[*buffer];
            left[..n].fill(0.0);
            right[..n].fill(0.0);
            for feed in src
                .applications
                .iter()
                .flatten()
                .filter(|feed| feed.application == application)
            {
                let start = src.application_offset * 2;
                if let Some(samples) = feed.interleaved.get(start..start + n * 2) {
                    for ((l, r), frame) in left[..n]
                        .iter_mut()
                        .zip(&mut right[..n])
                        .zip(samples.chunks_exact(2))
                    {
                        *l += frame[0];
                        *r += frame[1];
                    }
                }
            }
        }

        for k in 0..self.steps.len() {
            match self.steps[k] {
                Step::Scale { input, out, gain } => {
                    let lat = self.feed(input, 0, n);
                    apply_gain(src.gains, gain, &mut self.tmp, n);
                    let [ol, or] = &mut self.bufs[out];
                    ol[..n].copy_from_slice(&self.tmp[0][..n]);
                    or[..n].copy_from_slice(&self.tmp[1][..n]);
                    self.lat[out] = lat;
                }
                Step::Lane {
                    slot,
                    input,
                    sidechain,
                    sidechain_buffer,
                    out,
                } => {
                    let target = [input, sidechain]
                        .into_iter()
                        .flatten()
                        .map(|input| self.lat[input.src])
                        .max()
                        .unwrap_or(0);
                    if let Some(buffer) = sidechain_buffer {
                        let delay = sidechain.map_or(0, |i| target - self.lat[i.src]);
                        self.feed(sidechain, delay as usize, n);
                        let [left, right] = &mut self.bufs[buffer];
                        left[..n].copy_from_slice(&self.tmp[0][..n]);
                        right[..n].copy_from_slice(&self.tmp[1][..n]);
                    }
                    let delay = input.map_or(0, |i| target - self.lat[i.src]);
                    self.feed(input, delay as usize, n);
                    let lane_lat = match slot.and_then(|s| lanes.slots.get_mut(s)) {
                        Some(lane) if lane.proc.is_some() => {
                            if !lane.done {
                                let [bl, br] = &mut lane.buf;
                                bl[..n].copy_from_slice(&self.tmp[0][..n]);
                                br[..n].copy_from_slice(&self.tmp[1][..n]);
                                let mut chans: [&mut [f32]; 2] = [&mut bl[..n], &mut br[..n]];
                                let mut block = AudioBlock::new(&mut chans, n);
                                let p = lane.proc.as_mut().expect("checked");
                                let context = ProcessContext {
                                    routed_sidechain: sidechain_buffer.map(|buffer| {
                                        let [left, right] = &self.bufs[buffer];
                                        [&left[..n], &right[..n]]
                                    }),
                                    ..*ctx
                                };
                                p.process(&mut block, &context);
                                lane.latency = p.latency();
                                lane.done = true;
                            }
                            let [ol, or] = &mut self.bufs[out];
                            ol[..n].copy_from_slice(&lane.buf[0][..n]);
                            or[..n].copy_from_slice(&lane.buf[1][..n]);
                            lane.latency
                        }
                        _ => {
                            let [ol, or] = &mut self.bufs[out];
                            ol[..n].copy_from_slice(&self.tmp[0][..n]);
                            or[..n].copy_from_slice(&self.tmp[1][..n]);
                            0
                        }
                    };
                    self.lat[out] = target + lane_lat;
                }
                Step::Vocoder {
                    inputs,
                    buffers,
                    out,
                    state,
                    gain,
                } => {
                    let target = inputs
                        .iter()
                        .flatten()
                        .map(|i| self.lat[i.src])
                        .max()
                        .unwrap_or(0);
                    for (input, buffer) in inputs.into_iter().zip(buffers) {
                        let delay = input.map_or(0, |i| target - self.lat[i.src]);
                        self.feed(input, delay as usize, n);
                        let [left, right] = &mut self.bufs[buffer];
                        left[..n].copy_from_slice(&self.tmp[0][..n]);
                        right[..n].copy_from_slice(&self.tmp[1][..n]);
                    }
                    let [voice, carrier] = buffers;
                    // the slot is the wet share: off crossfades to the plain voice
                    let mut wet = gain
                        .and_then(|k| src.gains.get(k))
                        .map(|[l, r]| [l.clone(), r.clone()]);
                    for frame in 0..n {
                        let dry = [self.bufs[voice][0][frame], self.bufs[voice][1][frame]];
                        let mono = (dry[0] + dry[1]) * 0.5;
                        let carrier = [self.bufs[carrier][0][frame], self.bufs[carrier][1][frame]];
                        let [left, right] = self.vocoders[state].sample(mono, carrier);
                        let [wl, wr] = wet
                            .as_mut()
                            .map_or([1.0; 2], |[l, r]| [l.next_value(), r.next_value()]);
                        self.bufs[out][0][frame] = left * wl + dry[0] * (1.0 - wl);
                        self.bufs[out][1][frame] = right * wr + dry[1] * (1.0 - wr);
                    }
                    self.lat[out] = target;
                }
                Step::Sum {
                    from,
                    to,
                    out,
                    meter,
                    gain,
                } => {
                    let target = self.inputs[from..to]
                        .iter()
                        .map(|i| self.lat[i.src])
                        .max()
                        .unwrap_or(0);
                    {
                        let [ol, or] = &mut self.bufs[out];
                        ol[..n].fill(0.0);
                        or[..n].fill(0.0);
                    }
                    for j in from..to {
                        let inp = self.inputs[j];
                        let delay = (target - self.lat[inp.src]) as usize;
                        self.feed(Some(inp), delay, n);
                        let [l, r] = &self.tmp;
                        self.input_writers[j].record(
                            &self.meters.inputs[j].1,
                            MeterId::Output,
                            &l[..n],
                            &r[..n],
                        );
                        let [ol, or] = &mut self.bufs[out];
                        for ((o, p), (a, b)) in ol[..n]
                            .iter_mut()
                            .zip(&mut or[..n])
                            .zip(self.tmp[0][..n].iter().zip(&self.tmp[1][..n]))
                        {
                            *o += a;
                            *p += b;
                        }
                    }
                    apply_gain(src.gains, gain, &mut self.bufs[out], n);
                    let [l, r] = &self.bufs[out];
                    self.mix_writers[meter].record(
                        &self.meters.outputs[meter].1,
                        MeterId::Output,
                        &l[..n],
                        &r[..n],
                    );
                    self.lat[out] = target;
                }
            }
        }

        for (dst, buf) in [
            (&mut self.call_out, self.call_buf),
            (&mut self.headphones_out, self.headphones_buf),
        ] {
            let [dl, dr] = dst;
            match buf {
                Some(b) => {
                    dl[..n].copy_from_slice(&self.bufs[b][0][..n]);
                    dr[..n].copy_from_slice(&self.bufs[b][1][..n]);
                }
                None => {
                    dl[..n].fill(0.0);
                    dr[..n].fill(0.0);
                }
            }
        }
        self.latency = self.call_buf.map_or(0, |b| self.lat[b]);

        for ((writer, (_, bank)), &b) in self
            .port_writers
            .iter_mut()
            .zip(&self.meters.ports)
            .zip(&self.port_buffers)
        {
            let [left, right] = &self.bufs[b];
            writer.record(bank, MeterId::Output, &left[..n], &right[..n]);
        }
        for ((_, scope), &b) in self.meters.scopes.iter().zip(&self.scope_buffers) {
            let [left, right] = &self.bufs[b];
            scope.write(&left[..n], &right[..n]);
        }
    }
}
