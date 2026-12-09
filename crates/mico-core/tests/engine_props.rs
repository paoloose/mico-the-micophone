//! Property tests of the engine.
//!
//! The most important one is block-size invariance: sound servers change their block size
//! (quantum) at runtime, so the output must not depend on how the audio is split into blocks.

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;

use common::*;
use mico_core::clip::ClipData;
use mico_core::dsp::{LimiterConfig, db_to_lin};
use mico_core::engine::{Command, MUTE_RAMP_FRAMES, Retrigger, VoiceKey};
use mico_core::fx::Processor;
use mico_core::fx::builtin::{Gain, Limiter};
use proptest::prelude::*;

#[derive(Debug, Clone)]
enum Op {
    Play {
        key: u8,
        clip: u8,
        gain_db: f32,
        retrigger: u8,
        board: u8,
    },
    Stop(u8),
    StopAll,
    Gain {
        target: u8,
        db: f32,
        ramp: u16,
    },
    Mute {
        target: u8,
        muted: bool,
    },
    MicPresent(bool),
    /// A plugin of `kind` on cable `cable` in lane slot `slot` (kind 0: the default graph).
    Graph {
        cable: u8,
        slot: u8,
        kind: u8,
        db: f32,
    },
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        4 => (0u8..6, 0u8..5, -24.0f32..12.0, 0u8..3, 0u8..3)
            .prop_map(|(key, clip, gain_db, retrigger, board)| Op::Play { key, clip, gain_db, retrigger, board }),
        2 => (0u8..6).prop_map(Op::Stop),
        1 => Just(Op::StopAll),
        2 => (0u8..6, -60.0f32..12.0, 0u16..4000).prop_map(|(target, db, ramp)| Op::Gain { target, db, ramp }),
        1 => (0u8..6, any::<bool>()).prop_map(|(target, muted)| Op::Mute { target, muted }),
        1 => any::<bool>().prop_map(Op::MicPresent),
        2 => (0u8..4, 0u8..3, 0u8..3, -12.0f32..6.0).prop_map(|(cable, slot, kind, db)| Op::Graph { cable, slot, kind, db }),
    ]
}

fn clips() -> Vec<Arc<ClipData>> {
    vec![
        clip(0, sine(1000.0, 0.8, 3000)),
        clip(1, noise(1, 0.9, 7000)),
        clip(2, vec![1.0; 50]),
        clip(3, Vec::new()),
        Arc::new(ClipData::stereo(
            mico_core::clip::ClipId(4),
            sine(220.0, 0.5, 5000),
            noise(4, 0.5, 5000),
        )),
    ]
}

/// What an op does: a command, or a lane and a graph to switch to.
#[allow(clippy::large_enum_variant)]
enum Action {
    Send(Command),
    Graph {
        lane: Option<(u8, Box<dyn Processor>)>,
        graph: mico_core::engine::graph::CompiledGraph,
    },
}

fn to_command(op: &Op, clips: &[Arc<ClipData>]) -> Action {
    // the gain slots of the unity patch: mic, board, Mico Mic, headphones
    let target = |t: u8| u16::from(t % 4);
    match *op {
        Op::Play {
            key,
            clip,
            gain_db,
            retrigger,
            board,
        } => Action::Send(Command::Play {
            key: VoiceKey(key as u64),
            playback: 0,
            source: clips[clip as usize % clips.len()].clone().into(),
            gain: db_to_lin(gain_db),
            retrigger: [Retrigger::Restart, Retrigger::Overlap, Retrigger::Toggle]
                [retrigger as usize % 3],
            // board 1 is not in the patch: its clips are silent but still played
            board: board % 2,
        }),
        Op::Stop(k) => Action::Send(Command::Stop {
            key: VoiceKey(k as u64),
        }),
        Op::StopAll => Action::Send(Command::StopAll),
        Op::Gain {
            target: t,
            db,
            ramp,
        } => Action::Send(Command::SetSlot {
            slot: target(t),
            gains: [db_to_lin(db); 2],
            ramp_frames: ramp as u32,
        }),
        Op::Mute { target: t, muted } => Action::Send(Command::SetSlot {
            slot: target(t),
            gains: [if muted { 0.0 } else { 1.0 }; 2],
            ramp_frames: MUTE_RAMP_FRAMES,
        }),
        Op::MicPresent(p) => Action::Send(Command::SetMicPresent(p)),
        Op::Graph {
            cable,
            slot,
            kind,
            db,
        } => {
            let processor: Option<Box<dyn Processor>> = match kind {
                0 => None,
                1 => {
                    let mut g = Gain::default();
                    g.set_param(Gain::PARAM_GAIN_DB, db);
                    Some(Box::new(g))
                }
                _ => Some(Box::new(Limiter::default())),
            };
            let on = ["mic-call", "board-call", "board-headphones", "mic-call"][cable as usize % 4];
            match processor {
                Some(p) => Action::Graph {
                    lane: Some((slot, p)),
                    graph: graph_with(Some(on), Some(slot)),
                },
                None => Action::Graph {
                    lane: None,
                    graph: graph_with(None, None),
                },
            }
        }
    }
}

/// Renders the scenario, cutting blocks at every event frame and at `cuts`.
fn render(
    frames: usize,
    mic: &[f32],
    events: &[(usize, Op)],
    cuts: &BTreeSet<usize>,
) -> (Rendered, Vec<Arc<ClipData>>) {
    let clips = clips();
    let mut h = engine_with(unity());
    let mut bounds: BTreeSet<usize> = cuts
        .iter()
        .copied()
        .filter(|&c| c > 0 && c < frames)
        .collect();
    bounds.extend(
        events
            .iter()
            .map(|(f, _)| *f)
            .filter(|&f| f > 0 && f < frames),
    );
    bounds.insert(frames);
    let mut start = 0;
    let mut ev = events.iter().peekable();
    for end in bounds {
        while let Some((f, op)) = ev.peek() {
            if *f <= start {
                match to_command(op, &clips) {
                    Action::Graph { lane, graph } => {
                        if let Some((slot, p)) = lane {
                            h.ctl.set_lane(slot, Some(p)).expect("queue");
                        }
                        h.ctl.set_graph(graph).expect("queue");
                    }
                    Action::Send(cmd) => h.send(cmd),
                }
                ev.next();
            } else {
                break;
            }
        }
        h.block(Some(&mic[start..end]), end - start);
        start = end;
    }
    (h.out, clips)
}

fn scenario() -> impl Strategy<Value = (usize, f32, Vec<(usize, Op)>, BTreeSet<usize>)> {
    (2000usize..12_000, 0.0f32..2.0).prop_flat_map(|(frames, amp)| {
        (
            Just(frames),
            Just(amp),
            prop::collection::vec((0..frames, op()), 0..40).prop_map(|mut v| {
                v.sort_by_key(|(f, _)| *f);
                v
            }),
            prop::collection::btree_set(1..frames, 0..60),
        )
    })
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(128),
        ..ProptestConfig::default()
    })]

    #[test]
    fn output_is_block_size_invariant((frames, amp, events, cuts) in scenario()) {
        let mic = noise(42, amp, frames);
        let (reference, _) = render(frames, &mic, &events, &BTreeSet::new());
        let (split, _) = render(frames, &mic, &events, &cuts);
        let diff = reference.max_abs_diff(&split);
        prop_assert!(diff <= 1e-6, "max difference {diff}");
    }

    #[test]
    fn output_is_finite_bounded_and_returns_all_clips((frames, amp, mut events, cuts) in scenario()) {
        let mic = noise(7, amp, frames);
        // finish with stop-all and enough silence for every fade to complete
        events.push((frames.saturating_sub(1), Op::StopAll));
        let (out, clips) = render(frames + 2000, &[mic, vec![0.0; 2000]].concat(), &events, &cuts);
        prop_assert!(out.all_finite());
        let ceiling = db_to_lin(LimiterConfig::default().ceiling_db);
        for ch in out.mic.iter().chain(out.mon.iter()) {
            prop_assert!(peak(ch) <= ceiling + 1e-6);
        }
        for c in &clips {
            prop_assert_eq!(Arc::strong_count(c), 1, "clip {:?} still referenced", c.id);
        }
    }

    #[test]
    fn limiter_holds_ceiling_for_any_input(
        input in prop::collection::vec(-20.0f32..20.0, 1..4000),
        ceiling_db in -12.0f32..0.0,
        release_ms in 1.0f32..500.0,
        block in 1usize..512,
    ) {
        let cfg = LimiterConfig { ceiling_db, release_ms, lookahead: 72 };
        let mut lim = mico_core::dsp::LookaheadLimiter::new(2, cfg);
        let mut l = input.clone();
        let mut r: Vec<f32> = input.iter().map(|x| -x * 0.5).collect();
        for (lc, rc) in l.chunks_mut(block).zip(r.chunks_mut(block)) {
            let n = lc.len();
            let mut chans: [&mut [f32]; 2] = [lc, rc];
            lim.process(&mut chans, n);
        }
        let c = db_to_lin(ceiling_db);
        prop_assert!(peak(&l) <= c + 1e-6 && peak(&r) <= c + 1e-6);
    }

    #[test]
    fn gain_ramp_is_monotonic_and_exact(from in 0.0f32..4.0, to in 0.0f32..4.0, frames in 0u32..10_000) {
        let mut g = mico_core::dsp::SmoothedGain::new(from);
        g.set(to, frames);
        let mut prev = from;
        for _ in 0..frames {
            let v = g.next_value();
            if to >= from { prop_assert!(v >= prev - 1e-6) } else { prop_assert!(v <= prev + 1e-6) }
            prev = v;
        }
        prop_assert_eq!(g.current(), to);
        prop_assert!(!g.is_ramping());
    }
}
