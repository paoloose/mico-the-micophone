//! The routing graph at run time.
//!
//! The control thread compiles a validated [`mico_graph::Graph`] into a [`CompiledGraph`]
//! ([`compile`]): nodes in processing order, one preallocated stereo buffer per output, the
//! mono microphone duplicated onto both channels, per-cable gains and bound levels, and a
//! delay line on every Mix input that may need one. Each maximal serial run of plugin nodes
//! ([`lanes`]) becomes one *lane*: a [`crate::fx::Processor`] in one of the engine's
//! [`MAX_LANES`] lane slots (the effects bridge in the daemon), or a plain wire when the
//! lane has nothing to run.
//!
//! At run time every node's latency is tracked block by block (lanes report theirs), and each
//! Mix input is delayed so all its inputs line up: a dry branch merged with a processed one
//! never comb-filters, even when the effects host falls back to dry.
//!
//! The engine runs the sources (microphone after its level, the soundboard's two sends after
//! the clip levels) into the graph and takes the `call` and `headphones` inputs out of it;
//! master and monitor levels and both limiters stay outside, so they never restart when the
//! graph changes. See [`super::EngineRt`] for the crossfade between graphs.

use std::sync::Arc;

use mico_graph::{BOARD, CALL, Endpoint, Graph, HEADPHONES, Link, LinkLevel, MIC, NodeKind};

use crate::MAX_BLOCK;
use crate::dsp::db_to_lin;
use crate::dsp::meter::{MeterBank, MeterId, MeterWriter};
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
                && l.gain_db == 0.0
                && l.level.is_none() =>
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
const CALL_BUF: usize = 1;
const HEADPHONES_BUF: usize = 2;
const SILENT_BUF: usize = 3;
const FIRST_NODE_BUF: usize = 4;
// Bound the delay-line memory per compiled graph (the old and new coexist during a fade).
const MAX_DELAY_BYTES: usize = 64 * 1024 * 1024;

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
    /// Multiply by the "hear myself" level.
    hear_myself: bool,
    /// Index into `delays` (Mix inputs only).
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
    },
    /// Sums `inputs[from..to]`.
    Mix {
        from: usize,
        to: usize,
        out: usize,
        meter: usize,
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
    /// The microphone after its level and mute (mono).
    pub mic: &'a [f32],
    /// The soundboard's sends after the clip levels.
    pub call: [&'a [f32]; 2],
    pub headphones: [&'a [f32]; 2],
    pub applications: &'a [Option<super::ApplicationAudio<'a>>],
    pub application_offset: usize,
    /// The "hear myself" level, per frame.
    pub hear_myself: &'a [f32],
}

pub(super) struct GraphMeters {
    pub(super) outputs: Vec<(String, MeterBank)>,
    pub(super) inputs: Vec<(String, MeterBank)>,
    pub(super) ports: Vec<(Endpoint, MeterBank)>,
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
    inputs: Vec<Input>,
    vocoders: Vec<Vocoder>,
    call_in: Option<Input>,
    headphones_in: Option<Input>,
    bufs: Vec<[Vec<f32>; 2]>,
    /// Latency of each buffer this block (frames).
    lat: Vec<u32>,
    delays: Vec<Delay>,
    tmp: [Vec<f32>; 2],
    /// Pre-master outputs.
    pub(super) call_out: [Vec<f32>; 2],
    pub(super) headphones_out: [Vec<f32>; 2],
    /// Bit `k`: lane slot `k` is used.
    lane_mask: u32,
    latency: u32,
    /// Private-source provenance; never share a lane across privacy domains.
    pub(super) private_lanes: u32,
    pub(super) private_call: bool,
    pub(super) fresh_lanes: Option<LaneTable>,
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
/// entry of [`lanes`]; a lane without a plan is a wire).
pub fn compile(g: &Graph, plans: &[LanePlan]) -> Result<CompiledGraph, String> {
    if let Some(p) = mico_graph::validate(g)
        .into_iter()
        .find(|p| p.severity == mico_graph::Severity::Error)
    {
        return Err(p.to_string());
    }
    let order = g.order().map_err(|p| p.to_string())?;
    let runs = lanes(g);

    // the buffer each node's output lands in
    let mut out_buf: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    out_buf.insert(MIC, MIC_BUF);
    let mut nbufs = FIRST_NODE_BUF;
    // max latency per buffer, for sizing delay lines
    let mut max_lat: Vec<u64> = vec![0; FIRST_NODE_BUF];

    let mut steps = Vec::new();
    let mut applications = Vec::new();
    let mut port_meters = Vec::new();
    let mut port_buffers = Vec::new();
    let mut mix_meters = Vec::new();
    let mut input_meters = Vec::new();
    let mut inputs = Vec::new();
    let mut vocoders = Vec::new();
    let mut delays = Vec::new();
    let mut delay_bytes = 0;
    let mut lane_mask = 0u32;
    let private_source = Endpoint::new(BOARD, "headphones");
    let mut private_lanes = 0u32;

    let source = |l: &Link, out_buf: &std::collections::HashMap<&str, usize>| -> usize {
        if l.from.node == BOARD {
            if l.from.port == "headphones" {
                HEADPHONES_BUF
            } else {
                CALL_BUF
            }
        } else {
            out_buf
                .get(l.from.node.as_str())
                .copied()
                .unwrap_or(SILENT_BUF)
        }
    };
    let input_of = |l: &Link, out_buf: &std::collections::HashMap<&str, usize>| Input {
        src: source(l, out_buf),
        gain: gain_of(l),
        hear_myself: l.level == Some(LinkLevel::MicToMonitor),
        delay: None,
    };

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
        match &node.kind {
            NodeKind::Application { application } => {
                out_buf.insert(&node.id, nbufs);
                applications.push((application.source_key(), nbufs));
                port_meters.push((Endpoint::new(&node.id, "out"), MeterBank::default()));
                port_buffers.push(nbufs);
                max_lat.push(0);
                nbufs += 1;
            }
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
                    if g.reaches(&private_source, &node.id) {
                        private_lanes |= 1 << s;
                    }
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
                });
                vocoders.push(Vocoder::new(*settings));
            }
            NodeKind::Mix => {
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
                let out = nbufs;
                nbufs += 1;
                max_lat.push(mix_max);
                out_buf.insert(&node.id, out);
                let meter = mix_meters.len();
                mix_meters.push((node.id.clone(), MeterBank::default()));
                steps.push(Step::Mix {
                    from,
                    to: inputs.len(),
                    out,
                    meter,
                });
            }
            NodeKind::Microphone
            | NodeKind::Soundboard
            | NodeKind::MicoMic
            | NodeKind::Headphones => {}
        }
    }
    let call_in = g.links_to(CALL).next().map(|l| input_of(l, &out_buf));
    let headphones_in = g.links_to(HEADPHONES).next().map(|l| input_of(l, &out_buf));
    for (node, port) in [(BOARD, "headphones"), (CALL, "in"), (HEADPHONES, "in")] {
        port_meters.push((Endpoint::new(node, port), MeterBank::default()));
    }
    port_buffers.push(HEADPHONES_BUF);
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
        meters: Arc::new(GraphMeters {
            outputs: mix_meters,
            inputs: input_meters,
            ports: port_meters,
        }),
        inputs,
        vocoders,
        call_in,
        headphones_in,
        bufs: (0..nbufs).map(|_| buf()).collect(),
        lat: vec![0; nbufs],
        delays,
        tmp: buf(),
        call_out: buf(),
        headphones_out: buf(),
        lane_mask,
        latency: 0,
        private_lanes,
        private_call: g.reaches(&private_source, CALL),
        fresh_lanes: None,
    })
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

    /// Writes `input` (gain, bound level, delay) into `self.tmp[..][..n]`; returns its
    /// latency.
    fn feed(&mut self, input: Option<Input>, delay: usize, src: &Sources<'_>, n: usize) -> u32 {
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
        if inp.hear_myself {
            for ((l, r), g) in tl[..n].iter_mut().zip(&mut tr[..n]).zip(src.hear_myself) {
                *l *= g * inp.gain;
                *r *= g * inp.gain;
            }
        } else if inp.gain != 1.0 {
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
        skip_processors: u32,
    ) {
        // sources
        {
            let [ml, mr] = &mut self.bufs[MIC_BUF];
            ml[..n].copy_from_slice(&src.mic[..n]);
            mr[..n].copy_from_slice(&src.mic[..n]);
            for (b, s) in [(CALL_BUF, src.call), (HEADPHONES_BUF, src.headphones)] {
                let [l, r] = &mut self.bufs[b];
                l[..n].copy_from_slice(&s[0][..n]);
                r[..n].copy_from_slice(&s[1][..n]);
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
                        self.feed(sidechain, delay as usize, src, n);
                        let [left, right] = &mut self.bufs[buffer];
                        left[..n].copy_from_slice(&self.tmp[0][..n]);
                        right[..n].copy_from_slice(&self.tmp[1][..n]);
                    }
                    let delay = input.map_or(0, |i| target - self.lat[i.src]);
                    self.feed(input, delay as usize, src, n);
                    let lane = slot.filter(|s| skip_processors & (1 << s) == 0);
                    let lane_lat = match lane.and_then(|s| lanes.slots.get_mut(s)) {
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
                } => {
                    let target = inputs
                        .iter()
                        .flatten()
                        .map(|i| self.lat[i.src])
                        .max()
                        .unwrap_or(0);
                    for (input, buffer) in inputs.into_iter().zip(buffers) {
                        let delay = input.map_or(0, |i| target - self.lat[i.src]);
                        self.feed(input, delay as usize, src, n);
                        let [left, right] = &mut self.bufs[buffer];
                        left[..n].copy_from_slice(&self.tmp[0][..n]);
                        right[..n].copy_from_slice(&self.tmp[1][..n]);
                    }
                    let [voice, carrier] = buffers;
                    for frame in 0..n {
                        let voice = (self.bufs[voice][0][frame] + self.bufs[voice][1][frame]) * 0.5;
                        let carrier = [self.bufs[carrier][0][frame], self.bufs[carrier][1][frame]];
                        let [left, right] = self.vocoders[state].sample(voice, carrier);
                        self.bufs[out][0][frame] = left;
                        self.bufs[out][1][frame] = right;
                    }
                    self.lat[out] = target;
                }
                Step::Mix {
                    from,
                    to,
                    out,
                    meter,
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
                        self.feed(Some(inp), delay, src, n);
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

        self.latency = self.feed(self.call_in, 0, src, n);
        let [cl, cr] = &mut self.call_out;
        cl[..n].copy_from_slice(&self.tmp[0][..n]);
        cr[..n].copy_from_slice(&self.tmp[1][..n]);
        self.feed(self.headphones_in, 0, src, n);
        let [hl, hr] = &mut self.headphones_out;
        hl[..n].copy_from_slice(&self.tmp[0][..n]);
        hr[..n].copy_from_slice(&self.tmp[1][..n]);

        let port_audio = self
            .port_buffers
            .iter()
            .map(|&b| &self.bufs[b])
            .chain([&self.call_out, &self.headphones_out]);
        for ((writer, (_, bank)), [left, right]) in self
            .port_writers
            .iter_mut()
            .zip(&self.meters.ports)
            .zip(port_audio)
        {
            writer.record(bank, MeterId::Output, &left[..n], &right[..n]);
        }
    }
}
