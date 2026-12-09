//! The patch at run time: lanes, sums, gain slots, delay compensation and graph switches.

mod common;

use common::*;
use mico_core::engine::graph::{LanePlan, Slots, compile, lanes};
use mico_core::engine::{Command, GRAPH_XFADE_FRAMES, Retrigger, VoiceKey};
use mico_core::fx::builtin::{Gain, Limiter};
use mico_core::fx::{
    AudioBlock, ParamId, ProcessContext, Processor, ProcessorDescriptor, ProcessorKind,
};
use mico_graph::{CALL, Endpoint, Graph, HEADPHONES, Link, MIC, Node, NodeKind};

const LAT: usize = 72; // default limiter lookahead

fn harness() -> Harness {
    engine_with(unity())
}

fn play(board: u8, samples: Vec<f32>) -> Command {
    Command::Play {
        key: VoiceKey(1),
        playback: 0,
        source: clip(1, samples).into(),
        gain: 1.0,
        retrigger: Retrigger::Restart,
        board,
    }
}

/// The unity patch plus "hear myself": the microphone into the headphones at `db`.
fn hearing_myself(db: f32) -> Graph {
    let mut g = unity();
    let id = g.connect(&Endpoint::new(MIC, "out"), &Endpoint::new(HEADPHONES, "in"));
    g.link_mut(&id).unwrap().gain_db = db;
    g
}

#[test]
fn sums_meter_each_cable_and_the_total_after_the_level() {
    let mut g = unity();
    g.link_mut("board-call").unwrap().gain_db = -12.0412;
    let mut h = engine_with(g.clone());
    h.send(play(0, vec![0.25; 5000]));
    h.run(&[0.125; 2048], 256);
    h.ctl.mix_meters().for_each(drop);
    h.ctl.mix_input_meters().for_each(drop);
    h.ctl.meters();
    h.run(&[0.125; 1024], 256);
    let sums: std::collections::BTreeMap<_, _> = h.ctl.mix_meters().collect();
    let call = sums[CALL];
    assert!((call.rms_db[0] - mico_core::dsp::lin_to_db(0.1875)).abs() < 0.01);
    assert!((sums[HEADPHONES].rms_db[0] - mico_core::dsp::lin_to_db(0.25)).abs() < 0.01);
    let inputs: std::collections::BTreeMap<_, _> = h.ctl.mix_input_meters().collect();
    for (id, expected) in [
        ("mic-call", 0.125),
        ("board-call", 0.0625),
        ("board-headphones", 0.25),
    ] {
        for channel in inputs[id].rms_db {
            assert!(
                (channel - mico_core::dsp::lin_to_db(expected)).abs() < 0.01,
                "{id}"
            );
        }
    }
    // Mico Mic's level acts after the cables: its sum reads silence, its cables do not
    h.send(Command::SetSlot {
        slot: slot(&g, CALL),
        gains: [0.0; 2],
        ramp_frames: 0,
    });
    h.run(&[0.125; 1024], 256);
    h.ctl.mix_input_meters().for_each(drop);
    h.ctl.meters();
    h.run(&[0.125; 1024], 256);
    let sums: std::collections::BTreeMap<_, _> = h.ctl.mix_meters().collect();
    assert_eq!(sums[CALL].rms_db, [f32::NEG_INFINITY; 2]);
    let inputs: std::collections::BTreeMap<_, _> = h.ctl.mix_input_meters().collect();
    assert!(inputs["mic-call"].rms_db[0] > -20.0);
    assert_eq!(h.ctl.meters().output.peak_db, [f32::NEG_INFINITY; 2]);
}

fn gain_proc(db: f32) -> Box<dyn Processor> {
    let mut g = Gain::default();
    g.set_param(Gain::PARAM_GAIN_DB, db);
    g.snap();
    Box::new(g)
}

fn plugin(id: &str) -> Node {
    Node::new(id, NodeKind::plugin(format!("test:{id}")))
}

/// Delays by `frames` and says so: a plugin with latency.
struct Delay {
    line: Vec<[f32; 2]>,
    pos: usize,
}

static DELAY: ProcessorDescriptor = ProcessorDescriptor {
    type_id: "test.delay",
    name: "Delay",
    kind: ProcessorKind::Sync,
    params: &[],
};

impl Processor for Delay {
    fn descriptor(&self) -> &'static ProcessorDescriptor {
        &DELAY
    }
    fn prepare(&mut self, _cfg: &mico_core::fx::ProcessConfig) {}
    fn reset(&mut self) {
        self.line.iter_mut().for_each(|x| *x = [0.0; 2]);
    }
    fn latency(&self) -> u32 {
        self.line.len() as u32
    }
    fn set_param(&mut self, _id: ParamId, _value: f32) {}
    fn param(&self, _id: ParamId) -> Option<f32> {
        None
    }
    fn process(&mut self, block: &mut AudioBlock<'_, '_>, _ctx: &ProcessContext<'_>) {
        let n = block.frames();
        for i in 0..n {
            let x = [block.channel(0)[i], block.channel(1)[i]];
            let y = std::mem::replace(&mut self.line[self.pos], x);
            block.channel_mut(0)[i] = y[0];
            block.channel_mut(1)[i] = y[1];
            self.pos = (self.pos + 1) % self.line.len();
        }
    }
}

fn delay(frames: usize) -> Box<dyn Processor> {
    Box::new(Delay {
        line: vec![[0.0; 2]; frames],
        pos: 0,
    })
}

/// Outputs how many frames it has processed (on both channels), ignoring its input.
struct Counter(f32);

static COUNTER: ProcessorDescriptor = ProcessorDescriptor {
    type_id: "test.counter",
    name: "Counter",
    kind: ProcessorKind::Sync,
    params: &[],
};

impl Processor for Counter {
    fn descriptor(&self) -> &'static ProcessorDescriptor {
        &COUNTER
    }
    fn prepare(&mut self, _cfg: &mico_core::fx::ProcessConfig) {}
    fn reset(&mut self) {}
    fn set_param(&mut self, _id: ParamId, _value: f32) {}
    fn param(&self, _id: ParamId) -> Option<f32> {
        None
    }
    fn process(&mut self, block: &mut AudioBlock<'_, '_>, _ctx: &ProcessContext<'_>) {
        for i in 0..block.frames() {
            self.0 += 1.0;
            block.channel_mut(0)[i] = self.0 / 100_000.0;
            block.channel_mut(1)[i] = self.0 / 100_000.0;
        }
    }
}

#[test]
fn lanes_are_maximal_serial_runs() {
    // the v0.1 chain: two plugins in a row are one lane
    let mut g = unity();
    mico_graph::chain_insert(&mut g, 0, plugin("a")).unwrap();
    mico_graph::chain_insert(&mut g, 1, plugin("b")).unwrap();
    assert_eq!(lanes(&g), vec![vec!["a".to_string(), "b".to_string()]]);

    // a split after `a` ends its run; a cable with a gain does too
    g.links.push(Link::new("x", ("a", "out"), (CALL, "in")));
    mico_graph::insert_on_link(&mut g, "x", plugin("c")).unwrap();
    assert_eq!(
        lanes(&g),
        vec![
            vec!["a".to_string()],
            vec!["b".to_string()],
            vec!["c".to_string()]
        ]
    );
    let mut g = unity();
    mico_graph::chain_insert(&mut g, 0, plugin("a")).unwrap();
    mico_graph::chain_insert(&mut g, 1, plugin("b")).unwrap();
    let ab = g
        .links
        .iter_mut()
        .find(|l| l.from.node == "a" && l.to.node == "b")
        .unwrap();
    ab.gain_db = -3.0;
    assert_eq!(lanes(&g).len(), 2);
}

#[test]
fn compile_refuses_invalid_graphs_and_reused_slots() {
    let mut g = unity();
    mico_graph::insert_on_link(&mut g, "mic-call", plugin("a")).unwrap();
    g.links.push(Link::new("loop", ("a", "out"), ("a", "in")));
    assert!(compile(&g, &[], &Slots::for_graph(&g)).is_err(), "a cycle");

    let mut g = unity();
    mico_graph::insert_on_link(&mut g, "mic-call", plugin("a")).unwrap();
    mico_graph::insert_on_link(&mut g, "board-call", plugin("b")).unwrap();
    let plans: Vec<LanePlan> = lanes(&g)
        .into_iter()
        .map(|plugins| LanePlan {
            plugins,
            slot: Some(3),
            max_latency: 0,
        })
        .collect();
    assert!(compile(&g, &plans, &Slots::for_graph(&g)).is_err());
}

#[test]
fn a_plugin_on_the_call_cable_leaves_hear_myself_dry() {
    let mut g = hearing_myself(0.0);
    mico_graph::insert_on_link(&mut g, "mic-call", plugin("fx")).unwrap();
    let mut h = engine_with(hearing_myself(0.0));
    h.ctl.set_lane(0, Some(gain_proc(-6.0206))).unwrap();
    h.ctl.set_graph(compile_with(&g, &[Some(0)])).unwrap();
    h.run(&vec![0.5f32; 4800], 256);
    assert!(
        (h.out.mic[0][4799] - 0.25).abs() < 1e-4,
        "processed on the call: {}",
        h.out.mic[0][4799]
    );
    assert!(
        (h.out.mon[0][4799] - 0.5).abs() < 1e-4,
        "dry in the headphones"
    );
}

#[test]
fn hear_myself_after_the_plugin_hears_it_processed() {
    // v0.1 behaviour: with effects on, "hear myself" plays the processed voice
    let mut g = hearing_myself(-6.0206);
    mico_graph::chain_insert(&mut g, 0, plugin("a")).unwrap();
    let mut h = harness();
    h.ctl.set_lane(2, Some(gain_proc(-6.0206))).unwrap();
    h.ctl.set_graph(compile_with(&g, &[Some(2)])).unwrap();
    h.run(&vec![0.8f32; 4800], 256);
    assert!((h.out.mic[0][4799] - 0.4).abs() < 1e-4);
    assert!(
        (h.out.mon[0][4799] - 0.2).abs() < 1e-4,
        "{}",
        h.out.mon[0][4799]
    );
}

#[test]
fn a_lane_without_a_slot_is_a_wire() {
    let mut h = harness();
    h.ctl.set_graph(graph_with(Some("mic-call"), None)).unwrap();
    h.run(&vec![0.5f32; 2400], 256);
    assert!((h.out.mic[0][2399] - 0.5).abs() < 1e-6);
    assert_eq!(h.ctl.latency_frames(), LAT as u32);
}

#[test]
fn lane_latency_is_reported() {
    let mut h = harness();
    h.ctl
        .set_lane(1, Some(Box::new(Limiter::default())))
        .unwrap();
    h.ctl
        .set_graph(graph_with(Some("board-call"), Some(1)))
        .unwrap();
    h.run_silent(1024, 256);
    assert_eq!(h.ctl.latency_frames(), (LAT * 2) as u32);
    h.ctl.set_graph(graph_with(None, None)).unwrap();
    h.run_silent(1024, 256);
    assert_eq!(h.ctl.latency_frames(), LAT as u32);
}

/// Mic split into a delayed plugin branch and a dry branch, merged again at Mico Mic: the
/// dry branch is delayed to match, so the sum is the mic itself (no comb filter), just later.
#[test]
fn split_and_merge_is_time_aligned() {
    let mut g = unity();
    g.links.push(Link::new("wet", ("mic", "out"), (CALL, "in")));
    mico_graph::insert_on_link(&mut g, "wet", plugin("d")).unwrap();
    for l in g
        .links
        .iter_mut()
        .filter(|l| l.to.node == CALL && l.from.node != "board")
    {
        l.gain_db = -6.0206;
    }
    const D: usize = 100;
    let mut h = harness();
    h.ctl.set_lane(0, Some(delay(D))).unwrap();
    h.ctl.set_graph(compile_with(&g, &[Some(0)])).unwrap();
    let mic = sine(1000.0, 0.5, 9600);
    h.run(&mic, 256);
    assert_eq!(h.ctl.latency_frames(), (D + LAT) as u32);
    let out = &h.out.mic[0];
    for t in 2000..9600 {
        assert!(
            (out[t] - mic[t - D - LAT]).abs() < 1e-4,
            "t={t}: {} vs {}",
            out[t],
            mic[t - D - LAT]
        );
    }
}

#[test]
fn a_lane_keeps_left_and_right_apart() {
    let mut h = harness();
    h.ctl.set_lane(5, Some(gain_proc(-6.0206))).unwrap();
    h.ctl
        .set_graph(graph_with(Some("board-call"), Some(5)))
        .unwrap();
    let st = std::sync::Arc::new(mico_core::clip::ClipData::stereo(
        mico_core::clip::ClipId(1),
        vec![0.5; 4800],
        vec![-0.25; 4800],
    ));
    h.send(Command::Play {
        key: VoiceKey(1),
        playback: 0,
        source: (st).into(),
        gain: 1.0,
        retrigger: Retrigger::Restart,
        board: 0,
    });
    h.run_silent(4000, 256);
    assert!(
        (h.out.mic[0][3000] - 0.25).abs() < 1e-4,
        "{}",
        h.out.mic[0][3000]
    );
    assert!(
        (h.out.mic[1][3000] + 0.125).abs() < 1e-4,
        "{}",
        h.out.mic[1][3000]
    );
}

#[test]
fn a_private_board_stays_off_the_call_through_graph_switches() {
    let patch = with_private();
    let private = board(&patch, "private");
    let mut h = engine_with(patch.clone());
    h.send(play(private, sine(3150.0, 0.5, 9600)));
    h.run_silent(2048, 256);
    let mut g = patch.clone();
    mico_graph::insert_on_link(&mut g, "mic-call", plugin("fx")).unwrap();
    h.ctl.set_lane(0, Some(gain_proc(0.0))).unwrap();
    h.ctl.set_graph(compile_with(&g, &[Some(0)])).unwrap();
    h.run_silent(2048, 256);
    h.ctl.set_graph(compile_with(&patch, &[])).unwrap();
    h.run_silent(2048, 256);
    assert_eq!(peak(&h.out.mic[0]), 0.0);
    assert_eq!(peak(&h.out.mic[1]), 0.0);
    assert!(peak(&h.out.mon[0]) > 0.4);
}

#[test]
fn node_levels_ramp_without_recompiling() {
    let patch = unity();
    let mut h = engine_with(patch.clone());
    h.send(play(0, vec![0.5; 9600]));
    h.run_silent(2000, 100);
    h.send(Command::SetSlot {
        slot: slot(&patch, "board"),
        gains: [0.25; 2],
        ramp_frames: 960,
    });
    h.run_silent(4000, 100);
    let out = &h.out.mic[0];
    let max_step = out[LAT + 1000..5000]
        .windows(2)
        .map(|w| (w[1] - w[0]).abs())
        .fold(0.0, f32::max);
    assert!(max_step < 0.5 * 0.75 / 960.0 * 1.5, "step {max_step}");
    assert!((out[4000] - 0.125).abs() < 1e-5);
}

#[test]
fn gain_pan_and_disabled_nodes_shape_the_signal() {
    let mut g = unity();
    mico_graph::insert_on_link(&mut g, "mic-call", Node::new("level", NodeKind::gain())).unwrap();
    mico_graph::insert_on_link(
        &mut g,
        "board-headphones",
        Node::new("pan", NodeKind::Pan { pan: 1.0 }),
    )
    .unwrap();
    let meter = g.add_node(NodeKind::meter());
    g.connect(&Endpoint::new("level", "out"), &Endpoint::new(&meter, "in"));
    let slots = Slots::for_graph(&g);
    let mut h = harness();
    h.send(Command::SetSlot {
        slot: slots.gain("level").unwrap(),
        gains: [0.5; 2],
        ramp_frames: 0,
    });
    h.send(Command::SetSlot {
        slot: slots.gain("pan").unwrap(),
        gains: [0.0, 1.0],
        ramp_frames: 0,
    });
    h.send(Command::SetSlot {
        slot: slots.gain("board").unwrap(),
        gains: [1.0; 2],
        ramp_frames: 0,
    });
    h.ctl.set_graph(compile_with(&g, &[])).unwrap();
    h.send(play(0, vec![0.4; 9600]));
    h.run(&vec![0.5; 4800], 256);
    assert!(
        (h.out.mic[0][4000] - (0.25 + 0.4)).abs() < 1e-4,
        "{}",
        h.out.mic[0][4000]
    );
    assert!(h.out.mon[0][4000].abs() < 1e-6, "panned right");
    assert!((h.out.mon[1][4000] - 0.4).abs() < 1e-4);
    let ports: std::collections::BTreeMap<_, _> = h
        .ctl
        .port_meters()
        .map(|(p, m)| (p.to_string(), m))
        .collect();
    assert!(
        (ports[&format!("{meter}:in")].peak_db[0] - mico_core::dsp::lin_to_db(0.25)).abs() < 0.1
    );
    // a disabled node is a muted slot
    h.send(Command::SetSlot {
        slot: slots.gain("level").unwrap(),
        gains: [0.0; 2],
        ramp_frames: 0,
    });
    h.run(&vec![0.5; 1024], 256);
    assert!((h.out.mic[0][4800 + 1000] - 0.4).abs() < 1e-4);
}

#[test]
fn off_bypasses_what_sound_passes_through() {
    let off = |kind: NodeKind| {
        let mut n = Node::new("n", kind);
        n.enabled = false;
        mico_core::engine::graph::node_gain(&n)
    };
    assert_eq!(off(NodeKind::gain()), Some([1.0; 2]));
    assert_eq!(off(NodeKind::Pan { pan: 1.0 }), Some([1.0; 2]));
    assert_eq!(off(NodeKind::soundboard()), Some([0.0; 2]));
    assert_eq!(off(NodeKind::Mix), Some([0.0; 2]));

    // a Vocoder that is off lets the voice through
    let mut g = unity();
    let vocoder = Node::new(
        "vocoder",
        NodeKind::Vocoder {
            settings: Default::default(),
        },
    );
    mico_graph::insert_on_link(&mut g, "mic-call", vocoder).unwrap();
    g.links.retain(|l| l.id != "board-call");
    let slots = Slots::for_graph(&g);
    let mut h = harness();
    h.send(Command::SetSlot {
        slot: slots.gain("vocoder").unwrap(),
        gains: [0.0; 2],
        ramp_frames: 0,
    });
    h.ctl.set_graph(compile_with(&g, &[])).unwrap();
    h.run(&vec![0.5; 4800], 256);
    let got = h.out.mic[0][4000];
    assert!((got - 0.5).abs() < 1e-4, "{got}");
}

#[test]
fn an_input_with_two_cables_sums_them() {
    // Microphone and Soundboard both into one Gain, which alone feeds Mico Mic
    let mut g = unity();
    mico_graph::insert_on_link(&mut g, "mic-call", Node::new("level", NodeKind::gain())).unwrap();
    g.links.retain(|l| l.id != "board-call");
    let board = g.connect(
        &Endpoint::new("board", "out"),
        &Endpoint::new("level", "in"),
    );
    g.link_mut(&board).unwrap().gain_db = -6.0206;
    assert_eq!(mico_graph::validate(&g), vec![]);
    let slots = Slots::for_graph(&g);
    let mut h = harness();
    for (id, gain) in [("level", 0.5), ("board", 1.0)] {
        h.send(Command::SetSlot {
            slot: slots.gain(id).unwrap(),
            gains: [gain; 2],
            ramp_frames: 0,
        });
    }
    h.ctl.set_graph(compile_with(&g, &[])).unwrap();
    h.send(play(0, vec![0.4; 9600]));
    h.run(&vec![0.5; 4800], 256);
    // (0.5 + 0.4 × 0.5) × 0.5
    let got = h.out.mic[0][4000];
    assert!((got - 0.35).abs() < 1e-4, "{got}");
    // each cable is still metered on its own
    h.ctl.mix_input_meters().for_each(drop);
    h.run(&vec![0.5; 1024], 256);
    let inputs: std::collections::BTreeMap<_, _> = h.ctl.mix_input_meters().collect();
    let db = inputs[board.as_str()].rms_db[0];
    assert!((db - mico_core::dsp::lin_to_db(0.2)).abs() < 0.05, "{db}");
}

#[test]
fn a_second_cable_into_a_plugin_ends_its_run() {
    let mut g = unity();
    mico_graph::chain_insert(&mut g, 0, plugin("a")).unwrap();
    mico_graph::chain_insert(&mut g, 1, plugin("b")).unwrap();
    assert_eq!(lanes(&g), vec![vec!["a".to_string(), "b".to_string()]]);
    g.connect(&Endpoint::new("board", "out"), &Endpoint::new("b", "in"));
    assert_eq!(
        lanes(&g),
        vec![vec!["a".to_string()], vec!["b".to_string()]]
    );
    compile_with(&g, &[Some(0), Some(1)]);
}

#[test]
fn switching_graphs_crossfades_and_returns_the_old_one() {
    let mut h = harness();
    h.ctl.set_lane(0, Some(gain_proc(-6.0206))).unwrap();
    h.run(&vec![0.5f32; 1000], 100);
    h.ctl
        .set_graph(graph_with(Some("mic-call"), Some(0)))
        .unwrap();
    h.run(&vec![0.5f32; 2000], 100);
    let out = &h.out.mic[0];
    // 0.5 → 0.25 over the crossfade, without a step
    let max_step = out[900..1700]
        .windows(2)
        .map(|w| (w[1] - w[0]).abs())
        .fold(0.0, f32::max);
    assert!(
        max_step < 0.25 / GRAPH_XFADE_FRAMES as f32 * 1.5,
        "step {max_step}"
    );
    assert!((out[1000 + LAT - 1] - 0.5).abs() < 1e-3);
    assert!((out[1000 + LAT + GRAPH_XFADE_FRAMES as usize] - 0.25).abs() < 1e-4);
    // the old graph came back (collected by the harness): nothing leaked
    assert_eq!(h.ctl.leaked(), 0);
}

#[test]
fn graphs_sent_in_a_burst_play_in_order() {
    let mut h = harness();
    h.ctl.set_lane(0, Some(gain_proc(-6.0206))).unwrap();
    h.ctl.set_lane(1, Some(gain_proc(-20.0))).unwrap();
    h.ctl
        .set_graph(graph_with(Some("mic-call"), Some(0)))
        .unwrap();
    h.ctl
        .set_graph(graph_with(Some("mic-call"), Some(1)))
        .unwrap();
    h.ctl
        .set_graph(graph_with(Some("mic-call"), Some(0)))
        .unwrap();
    h.run(&vec![0.5f32; 4800], 256);
    assert!(
        (h.out.mic[0][4799] - 0.25).abs() < 1e-4,
        "the last one wins"
    );
    assert_eq!(h.ctl.leaked(), 0);
}

#[test]
fn a_lane_shared_by_both_graphs_runs_once_per_block() {
    let mut h = harness();
    h.ctl.set_lane(4, Some(Box::new(Counter(0.0)))).unwrap();
    h.ctl
        .set_graph(graph_with(Some("mic-call"), Some(4)))
        .unwrap();
    h.run_silent(1024, 256);
    // the same lane on another cable: both graphs use slot 4 during the crossfade
    h.ctl
        .set_graph(graph_with(Some("board-call"), Some(4)))
        .unwrap();
    h.run_silent(1024, 256);
    let out = &h.out.mic[0];
    for t in 1100..2048 - LAT {
        let d = out[t + 1] - out[t];
        assert!((d - 1e-5).abs() < 1e-7, "t={t}: counter jumped by {d}");
    }
}

#[test]
fn every_summed_input_is_aligned_even_with_two_lanes() {
    // board → call through a 50-frame lane, mic → call through a 200-frame lane
    let mut g: Graph = unity();
    mico_graph::insert_on_link(&mut g, "mic-call", plugin("m")).unwrap();
    mico_graph::insert_on_link(&mut g, "board-call", plugin("b")).unwrap();
    let runs = lanes(&g);
    let slots: Vec<Option<u8>> = runs
        .iter()
        .map(|r| Some(if r[0] == "m" { 0 } else { 1 }))
        .collect();
    // when does something that enters at frame 2048 come out?
    let first_sound = |with_mic: bool| {
        let mut h = harness();
        h.ctl.set_lane(0, Some(delay(200))).unwrap();
        h.ctl.set_lane(1, Some(delay(50))).unwrap();
        h.ctl.set_graph(compile_with(&g, &slots)).unwrap();
        h.run_silent(2048, 256);
        let mut mic = vec![0.0f32; 4096];
        if with_mic {
            mic.fill(0.5);
        } else {
            h.send(play(0, vec![0.25; 4096]));
        }
        h.run(&mic, 256);
        h.out.mic[0][2048..].iter().position(|x| *x != 0.0).unwrap()
    };
    assert_eq!(first_sound(true), 200 + LAT);
    assert_eq!(
        first_sound(false),
        200 + LAT,
        "the clip waits for the voice"
    );
}

#[test]
fn a_meter_keeps_its_latest_samples_for_its_views() {
    let mut g = unity();
    let meter = g.add_node(NodeKind::meter());
    g.connect(&Endpoint::new(MIC, "out"), &Endpoint::new(&meter, "in"));
    let mut h = harness();
    h.ctl.set_graph(compile_with(&g, &[])).unwrap();
    let ramp: Vec<f32> = (0..4800).map(|i| i as f32 / 4800.0).collect();
    h.run(&ramp, 256);
    let scopes: Vec<_> = h.ctl.scopes().map(|(id, _)| id.to_owned()).collect();
    assert_eq!(scopes, std::slice::from_ref(&meter));
    let (_, scope) = h.ctl.scopes().next().unwrap();
    let (mut l, mut r) = (vec![0.0; 4], vec![0.0; 4]);
    assert_eq!(scope.latest(&mut l, &mut r), 4);
    // the newest input frames, the mono mic on both sides
    assert!((l[3] - 4799.0 / 4800.0).abs() < 1e-6, "{l:?}");
    assert_eq!(l, r);
}
