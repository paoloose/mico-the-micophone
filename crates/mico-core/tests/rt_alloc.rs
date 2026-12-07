//! Verifies that the real-time path never allocates or frees memory.
//!
//! The whole test binary runs with `assert_no_alloc`'s allocator; any allocation or
//! deallocation inside `assert_no_alloc(|| ...)` aborts the process.

mod common;

use std::sync::Arc;

use assert_no_alloc::{AllocDisabler, assert_no_alloc};
use common::*;
use mico_core::clip::ClipId;
use mico_core::engine::{
    Command, EngineConfig, EngineIo, PlaybackOp, Retrigger, VoiceKey, new_engine,
};
use mico_core::fx::Processor;
use mico_core::fx::builtin::{Gain, Limiter};
use mico_core::stream::{CHUNK_FRAMES, Chunk, stream_channel};

#[global_allocator]
static ALLOC: AllocDisabler = AllocDisabler;

#[test]
fn real_time_path_does_not_allocate() {
    let (mut ctl, mut rt) = new_engine(EngineConfig {
        max_voices: 4,
        reserve_voices: 2,
        ..EngineConfig::default()
    });
    let mic = sine(440.0, 0.9, 2048);
    let mut bufs = [
        vec![0.0f32; 2048],
        vec![0.0; 2048],
        vec![0.0; 2048],
        vec![0.0; 2048],
    ];
    let clips: Vec<Arc<_>> = vec![
        clip(1, sine(1000.0, 0.9, 900)),
        clip(2, noise(2, 1.0, 300)),
        clip(3, vec![]),
    ];

    let mut step = |rt: &mut mico_core::engine::EngineRt, frames: usize, with_mic: bool| {
        let [a, b, c, d] = &mut bufs;
        let io = EngineIo {
            mic: with_mic.then(|| &mic[..frames]),
            out_mic: [&mut a[..frames], &mut b[..frames]],
            out_monitor: [&mut c[..frames], &mut d[..frames]],
        };
        assert_no_alloc(|| rt.process(io));
    };

    let mut fillers = Vec::new();
    let mut playback = 0u64;
    for round in 0..20u64 {
        // control side (allowed to allocate)
        for (i, c) in clips.iter().enumerate() {
            playback += 1;
            let _ = ctl.send(Command::Play {
                key: VoiceKey(round * 10 + i as u64),
                playback,
                source: c.clone().into(),
                gain: 1.5,
                retrigger: [Retrigger::Restart, Retrigger::Overlap, Retrigger::Toggle]
                    [round as usize % 3],
                board: (playback % 2) as u8,
            });
        }
        let _ = ctl.send(Command::SetSlot {
            slot: 1,
            gains: [0.7, 0.6],
            ramp_frames: 300,
        });
        let _ = ctl.send(Command::SetSlot {
            slot: 0,
            gains: [if round % 2 == 0 { 0.0 } else { 1.0 }; 2],
            ramp_frames: 480,
        });
        let _ = ctl.send(Command::SetMicPresent(round % 3 != 0));
        let proc: Option<Box<dyn Processor>> = match round % 3 {
            0 => Some(Box::new(Gain::default())),
            1 => Some(Box::new(Limiter::default())),
            _ => None,
        };
        // lanes and graph switches, sometimes several in one block
        let slot = (round % 4) as u8;
        let _ = ctl.set_lane(slot + 4, proc);
        let cable = ["mic-call", "board-call", "board-headphones", "mic-call"][round as usize % 4];
        let _ = ctl.set_graph(graph_with(Some(cable), Some(slot + 4)));
        if round % 3 == 0 {
            let _ = ctl.set_graph(graph_with(None, None));
        }
        // a streamed instance, fed a little each round (sometimes not enough: underruns)
        let (src, fill) = stream_channel(ClipId(9), 20_000, 1.0, 4096);
        playback += 1;
        let _ = ctl.send(Command::Play {
            key: VoiceKey(1000 + round),
            playback,
            source: src.into(),
            gain: 1.0,
            retrigger: Retrigger::Overlap,
            board: (playback % 2) as u8,
        });
        fillers.push((fill, 0u64));
        for (fill, pos) in fillers.iter_mut() {
            let (generation, frame) = fill.request();
            if frame != *pos && round % 2 == 0 {
                *pos = frame;
            }
            for _ in 0..(round as usize % 4) {
                let mut c = Chunk::new(generation, *pos);
                c.len = CHUNK_FRAMES as u32;
                c.left.fill(0.1);
                c.end = *pos > 19_000;
                if !fill.push(c) {
                    break;
                }
                *pos += CHUNK_FRAMES as u64;
            }
        }
        fillers.retain(|(f, _)| !f.is_closed());
        for (p, op) in [
            PlaybackOp::Pause,
            PlaybackOp::Resume,
            PlaybackOp::Seek { frame: 300 },
            PlaybackOp::Loop(true),
            PlaybackOp::Gain { linear: 0.5 },
            PlaybackOp::Loop(false),
            PlaybackOp::FadeOut { frames: 4800 },
            PlaybackOp::Stop,
        ]
        .into_iter()
        .enumerate()
        {
            if (p as u64 + round).is_multiple_of(3) {
                let _ = ctl.send(Command::Playback {
                    playback: playback - p as u64 % 4,
                    op,
                });
            }
        }
        if round % 5 == 4 {
            let _ = ctl.send(Command::StopAll);
        }

        // real-time side (must not allocate or free)
        for frames in [64usize, 1, 333, 2048, 128] {
            step(&mut rt, frames, round % 2 == 1);
        }

        ctl.poll_events(|_| {});
        ctl.collect_garbage();
        let _ = ctl.meters();
        let mut heads = Vec::new();
        ctl.playheads(&mut heads);
    }
    assert_eq!(ctl.leaked(), 0);
}
