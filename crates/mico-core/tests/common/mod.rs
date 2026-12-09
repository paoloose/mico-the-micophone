//! Helpers shared by the engine integration tests.
#![allow(dead_code)]

use std::sync::Arc;

use mico_core::clip::{ClipData, ClipId};
use mico_core::engine::graph::Slots;
use mico_core::engine::{
    Command, EngineConfig, EngineController, EngineIo, EngineRt, Event, new_engine,
};
use mico_graph::{Endpoint, Graph};

pub const RATE: f32 = 48_000.0;

pub fn sine(freq: f32, amp: f32, frames: usize) -> Vec<f32> {
    (0..frames)
        .map(|i| (2.0 * std::f32::consts::PI * freq * i as f32 / RATE).sin() * amp)
        .collect()
}

/// Deterministic white noise in [-amp, amp].
pub fn noise(seed: u64, amp: f32, frames: usize) -> Vec<f32> {
    let mut x = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    (0..frames)
        .map(|_| {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((x >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0) * amp
        })
        .collect()
}

pub fn clip(id: u64, samples: Vec<f32>) -> Arc<ClipData> {
    Arc::new(ClipData::mono(ClipId(id), samples))
}

pub fn peak(x: &[f32]) -> f32 {
    x.iter().fold(0.0f32, |m, s| m.max(s.abs()))
}

pub fn rms(x: &[f32]) -> f32 {
    if x.is_empty() {
        return 0.0;
    }
    (x.iter().map(|s| s * s).sum::<f32>() / x.len() as f32).sqrt()
}

/// Rendered output of the engine.
#[derive(Debug, Default, Clone)]
pub struct Rendered {
    pub mic: [Vec<f32>; 2],
    pub mon: [Vec<f32>; 2],
}

impl Rendered {
    pub fn len(&self) -> usize {
        self.mic[0].len()
    }

    pub fn max_abs_diff(&self, other: &Rendered) -> f32 {
        let mut d = 0.0f32;
        for (a, b) in self
            .mic
            .iter()
            .chain(self.mon.iter())
            .zip(other.mic.iter().chain(other.mon.iter()))
        {
            assert_eq!(a.len(), b.len());
            for (x, y) in a.iter().zip(b) {
                d = d.max((x - y).abs());
            }
        }
        d
    }

    pub fn all_finite(&self) -> bool {
        self.mic
            .iter()
            .chain(self.mon.iter())
            .all(|c| c.iter().all(|s| s.is_finite()))
    }
}

/// Drives an engine block by block.
pub struct Harness {
    pub ctl: EngineController,
    pub rt: EngineRt,
    pub out: Rendered,
    pub events: Vec<Event>,
}

impl Harness {
    pub fn new(pair: (EngineController, EngineRt)) -> Self {
        Self {
            ctl: pair.0,
            rt: pair.1,
            out: Rendered::default(),
            events: Vec::new(),
        }
    }

    pub fn send(&mut self, cmd: Command) {
        self.ctl.send(cmd).expect("command queue full");
    }

    /// Processes `mic` (or silence when None, `frames` long) in one host block.
    pub fn block(&mut self, mic: Option<&[f32]>, frames: usize) {
        let mut ml = vec![0.0; frames];
        let mut mr = vec![0.0; frames];
        let mut nl = vec![0.0; frames];
        let mut nr = vec![0.0; frames];
        self.rt.process(EngineIo {
            mic,
            out_mic: [&mut ml, &mut mr],
            out_monitor: [&mut nl, &mut nr],
        });
        self.out.mic[0].extend_from_slice(&ml);
        self.out.mic[1].extend_from_slice(&mr);
        self.out.mon[0].extend_from_slice(&nl);
        self.out.mon[1].extend_from_slice(&nr);
        let events = &mut self.events;
        self.ctl.poll_events(|e| events.push(e));
        self.ctl.collect_garbage();
    }

    /// Processes the whole `mic` signal in blocks of `block` frames.
    pub fn run(&mut self, mic: &[f32], block: usize) {
        for chunk in mic.chunks(block) {
            self.block(Some(chunk), chunk.len());
        }
    }

    /// Processes `frames` frames without a microphone.
    pub fn run_silent(&mut self, frames: usize, block: usize) {
        let mut left = frames;
        while left > 0 {
            let n = left.min(block);
            self.block(None, n);
            left -= n;
        }
    }
}

/// The default patch with every cable at 0 dB: the microphone into Mico Mic, the board into
/// Mico Mic and the headphones.
pub fn unity() -> Graph {
    let mut g = mico_graph::default_graph();
    for l in &mut g.links {
        l.gain_db = 0.0;
    }
    g
}

/// [`unity`] plus a second board, `private`, wired only to the headphones.
pub fn with_private() -> Graph {
    let mut g = unity();
    g.nodes.push(mico_graph::Node::new(
        "private",
        mico_graph::NodeKind::soundboard(),
    ));
    g.connect(
        &Endpoint::new("private", "out"),
        &Endpoint::new(mico_graph::HEADPHONES, "in"),
    );
    g
}

/// An engine that starts with `patch`.
pub fn engine_with(patch: Graph) -> Harness {
    Harness::new(new_engine(EngineConfig {
        patch,
        ..EngineConfig::default()
    }))
}

/// The gain slot of node `id` in `patch` (as the engine assigns it for its initial patch).
pub fn slot(patch: &Graph, id: &str) -> u16 {
    Slots::for_graph(patch).gain(id).expect("node with a level")
}

/// The board slot of Soundboard `id` in `patch`.
pub fn board(patch: &Graph, id: &str) -> u8 {
    Slots::for_graph(patch).board(id).expect("a soundboard")
}

/// The unity patch with plugin node `fx` inserted on cable `on` (None: no plugin), its lane
/// run in engine lane slot `slot` (None: a wire).
pub fn graph_with(on: Option<&str>, slot: Option<u8>) -> mico_core::engine::graph::CompiledGraph {
    use mico_core::engine::graph::{LanePlan, compile, lanes};
    let mut g = unity();
    if let Some(cable) = on {
        let node = mico_graph::Node::new("fx", mico_graph::NodeKind::plugin("test:fx"));
        mico_graph::insert_on_link(&mut g, cable, node).expect("cable exists");
    }
    let plans: Vec<LanePlan> = lanes(&g)
        .into_iter()
        .map(|plugins| LanePlan {
            plugins,
            slot,
            max_latency: 1024,
        })
        .collect();
    compile(&g, &plans, &Slots::for_graph(&g)).expect("compiles")
}

/// Compiles `g` with lane `i` (in [`lanes`] order) in slot `slots[i]`.
pub fn compile_with(
    g: &mico_graph::Graph,
    slots: &[Option<u8>],
) -> mico_core::engine::graph::CompiledGraph {
    use mico_core::engine::graph::{LanePlan, compile, lanes};
    let plans: Vec<LanePlan> = lanes(g)
        .into_iter()
        .zip(slots)
        .map(|(plugins, slot)| LanePlan {
            plugins,
            slot: *slot,
            max_latency: 1024,
        })
        .collect();
    compile(g, &plans, &Slots::for_graph(g)).expect("compiles")
}
