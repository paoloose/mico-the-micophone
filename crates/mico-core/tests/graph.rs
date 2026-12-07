//! The routing graph at run time: lanes, mixes, delay compensation and graph switches.

mod common;

use common::*;
use mico_core::engine::graph::{LanePlan, compile, lanes};
use mico_core::engine::{
    Command, EngineConfig, GRAPH_XFADE_FRAMES, GainTarget, Retrigger, Route, VoiceKey, new_engine,
};
use mico_core::fx::builtin::{Gain, Limiter};
use mico_core::fx::{
    AudioBlock, ParamId, ProcessContext, Processor, ProcessorDescriptor, ProcessorKind,
};
use mico_graph::{Graph, Link, Node, NodeKind};

const LAT: usize = 72; // default limiter lookahead

fn harness() -> Harness {
    Harness::new(new_engine(EngineConfig::default()))
}

#[test]
fn mix_meter_reads_the_weighted_sum_before_outgoing_gain() {
    let mut h = harness();
    let mut graph = mico_graph::default_graph();
    for link in &mut graph.links {
        match link.id.as_str() {
            "board-call" => link.gain_db = -12.0412,
            "call-out" => link.gain_db = f32::NEG_INFINITY,
            _ => {}
        }
    }
    h.ctl.set_graph(compile(&graph, &[]).unwrap()).unwrap();
    h.send(Command::Play {
        key: VoiceKey(1),
        playback: 0,
        source: clip(1, vec![0.25; 5000]).into(),
        gain: 1.0,
        retrigger: Retrigger::Restart,
        route: Route::MIC_ONLY,
    });
    h.run(&[0.125; 2048], 256);
    h.ctl.mix_meters().for_each(drop);
    h.ctl.mix_input_meters().for_each(drop);
    h.ctl.meters();
    h.run(&[0.125; 1024], 256);
    let meters: std::collections::BTreeMap<_, _> = h.ctl.mix_meters().collect();
    let call = meters[mico_graph::CALL_MIX];
    assert!((call.rms_db[0] - mico_core::dsp::lin_to_db(0.1875)).abs() < 0.01);
    assert_eq!(call.rms_db, call.peak_db);
    let inputs: std::collections::BTreeMap<_, _> = h.ctl.mix_input_meters().collect();
    for (id, expected) in [("mic-call", 0.125), ("board-call", 0.0625)] {
        for channel in inputs[id].rms_db {
            assert!(
                (channel - mico_core::dsp::lin_to_db(expected)).abs() < 0.01,
                "{id}"
            );
        }
    }
    assert_eq!(inputs["board-headphones"].rms_db, [f32::NEG_INFINITY; 2]);
    assert!(!inputs.contains_key("call-out"));
    assert_eq!(
        meters[mico_graph::HEADPHONES_MIX].rms_db,
        [f32::NEG_INFINITY; 2]
    );
    assert_eq!(h.ctl.meters().output.peak_db, [f32::NEG_INFINITY; 2]);
}

fn gain_proc(db: f32) -> Box<dyn Processor> {
    let mut g = Gain::default();
    g.set_param(Gain::PARAM_GAIN_DB, db);
    g.snap();
    Box::new(g)
}

fn plugin(id: &str) -> Node {
    Node::new(
        id,
        NodeKind::Plugin {
            plugin: format!("test:{id}"),
            source: None,
            sidechain: false,
            enabled: true,
            params: Default::default(),
        },
    )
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
    let mut g = mico_graph::default_graph();
    mico_graph::chain_insert(&mut g, 0, plugin("a")).unwrap();
    mico_graph::chain_insert(&mut g, 1, plugin("b")).unwrap();
    assert_eq!(lanes(&g), vec![vec!["a".to_string(), "b".to_string()]]);

    // a split after `a` ends its run; a cable with a gain does too
    g.links
        .push(Link::new("x", ("a", "out"), ("call-mix", "in")));
    mico_graph::insert_on_link(&mut g, "x", plugin("c")).unwrap();
    assert_eq!(
        lanes(&g),
        vec![
            vec!["a".to_string()],
            vec!["b".to_string()],
            vec!["c".to_string()]
        ]
    );
    let mut g = mico_graph::default_graph();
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
    let mut g = mico_graph::default_graph();
    g.links
        .push(Link::new("dup", ("mic", "out"), ("call", "in")));
    assert!(compile(&g, &[]).is_err(), "call input taken twice");

    let mut g = mico_graph::default_graph();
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
    assert!(compile(&g, &plans).is_err());
}

#[test]
fn a_plugin_on_the_call_cable_leaves_hear_myself_dry() {
    let mut h = harness();
    h.send(Command::SetGain {
        target: GainTarget::MicToMonitor,
        linear: 1.0,
        ramp_frames: 0,
    });
    h.ctl.set_lane(0, Some(gain_proc(-6.0206))).unwrap();
    h.ctl
        .set_graph(graph_with(Some("mic-call"), Some(0)))
        .unwrap();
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
    let mut g = mico_graph::default_graph();
    mico_graph::chain_insert(&mut g, 0, plugin("a")).unwrap();
    let mut h = harness();
    h.send(Command::SetGain {
        target: GainTarget::MicToMonitor,
        linear: db_to_lin(-6.0206),
        ramp_frames: 0,
    });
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

fn db_to_lin(db: f32) -> f32 {
    mico_core::dsp::db_to_lin(db)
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
        .set_graph(graph_with(Some("call-out"), Some(1)))
        .unwrap();
    h.run_silent(1024, 256);
    assert_eq!(h.ctl.latency_frames(), (LAT * 2) as u32);
    h.ctl.set_graph(graph_with(None, None)).unwrap();
    h.run_silent(1024, 256);
    assert_eq!(h.ctl.latency_frames(), LAT as u32);
}

/// Mic split into a delayed plugin branch and a dry branch, merged again: the dry branch is
/// delayed to match, so the sum is the mic itself (no comb filter), just later.
#[test]
fn split_and_merge_is_time_aligned() {
    let mut g = mico_graph::default_graph();
    // mic → call-mix stays (dry); a second branch through plugin "d"
    g.links
        .push(Link::new("wet", ("mic", "out"), ("call-mix", "in")));
    mico_graph::insert_on_link(&mut g, "wet", plugin("d")).unwrap();
    for l in g.links.iter_mut().filter(|l| l.to.node == "call-mix") {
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
        route: Route::MIC_ONLY,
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
fn headphones_only_clips_stay_off_the_call() {
    let mut h = harness();
    let c = clip(1, sine(3150.0, 0.5, 4800));
    h.send(Command::Play {
        key: VoiceKey(1),
        playback: 0,
        source: (c).into(),
        gain: 1.0,
        retrigger: Retrigger::Restart,
        route: Route::MONITOR_ONLY,
    });
    h.run_silent(4800, 256);
    assert_eq!(peak(&h.out.mic[0]), 0.0);
    assert_eq!(peak(&h.out.mic[1]), 0.0);
    assert!(peak(&h.out.mon[0]) > 0.4);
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
        .set_graph(graph_with(Some("call-out"), Some(4)))
        .unwrap();
    h.run_silent(1024, 256);
    let out = &h.out.mic[0];
    for t in 1100..2048 - LAT {
        let d = out[t + 1] - out[t];
        assert!((d - 1e-5).abs() < 1e-7, "t={t}: counter jumped by {d}");
    }
}

#[test]
fn every_mix_input_is_aligned_even_with_two_lanes() {
    // board → call through a 50-frame lane, mic → call through a 200-frame lane
    let mut g: Graph = mico_graph::default_graph();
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
            h.send(Command::Play {
                key: VoiceKey(1),
                playback: 0,
                source: (clip(1, vec![0.25; 4096])).into(),
                gain: 1.0,
                retrigger: Retrigger::Restart,
                route: Route::MIC_ONLY,
            });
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
fn a_lane_switch_cannot_send_the_private_source_to_the_fading_call_path() {
    let mut h = harness();
    h.ctl.set_lane(0, Some(gain_proc(0.0))).unwrap();
    h.ctl
        .set_graph(graph_with(Some("mic-call"), Some(0)))
        .unwrap();
    h.run_silent(1024, 128);
    h.send(Command::Play {
        key: VoiceKey(1),
        playback: 0,
        source: (clip(1, vec![0.5; 4096])).into(),
        gain: 1.0,
        retrigger: Retrigger::Restart,
        route: Route::MONITOR_ONLY,
    });
    h.ctl
        .set_graph(graph_with(Some("board-headphones"), Some(0)))
        .unwrap();
    h.run_silent(1024, 128);
    assert_eq!(peak(&h.out.mic[0]), 0.0);
    assert!(peak(&h.out.mon[0]) > 0.49);
}

#[test]
fn removing_a_private_to_call_connection_clears_even_the_limiter_history() {
    let mut h = harness();
    let mut private = mico_graph::default_graph();
    private.links.push(Link::new(
        "private-test",
        ("board", "headphones"),
        ("call-mix", "in"),
    ));
    h.ctl.set_graph(compile(&private, &[]).unwrap()).unwrap();
    h.send(Command::Play {
        key: VoiceKey(1),
        playback: 0,
        source: (clip(1, vec![0.5; 4096])).into(),
        gain: 1.0,
        retrigger: Retrigger::Restart,
        route: Route::MONITOR_ONLY,
    });
    h.run_silent(1024, 128);
    assert!(peak(&h.out.mic[0]) > 0.49);
    h.ctl
        .set_graph(compile(&mico_graph::default_graph(), &[]).unwrap())
        .unwrap();
    h.run_silent(1024, 128);
    assert_eq!(peak(&h.out.mic[0][1024..]), 0.0);
    assert!(peak(&h.out.mon[0][1024..]) > 0.49);
}
