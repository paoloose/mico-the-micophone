//! Playback instances: per-instance transport (pause, seek, loop, gain, stop),
//! overlapping instances of one clip, playheads, and streamed sources.

mod common;

use std::sync::Arc;

use common::*;
use mico_core::clip::{ClipData, ClipId};
use mico_core::engine::{
    Command, Event, PAUSE_FADE_FRAMES, PlaybackOp, Playhead, Retrigger, SEEK_FADE_FRAMES, Source,
    VoiceKey,
};
use mico_core::stream::{CHUNK_FRAMES, Chunk, StreamFiller, stream_channel};

const LAT: usize = 72; // default limiter lookahead
const AMP: f32 = 0.25;

fn harness() -> Harness {
    engine_with(unity())
}

fn play(key: u64, playback: u64, source: Source, retrigger: Retrigger) -> Command {
    Command::Play {
        key: VoiceKey(key),
        playback,
        source,
        gain: 1.0,
        retrigger,
        board: 0,
    }
}

fn op(playback: u64, op: PlaybackOp) -> Command {
    Command::Playback { playback, op }
}

fn playheads(h: &Harness) -> Vec<Playhead> {
    let mut v = Vec::new();
    h.ctl.playheads(&mut v);
    v.sort_by_key(|p| p.playback);
    v
}

fn playhead(h: &Harness, id: u64) -> Option<Playhead> {
    playheads(h).into_iter().find(|p| p.playback == id)
}

/// Largest jump between neighbouring samples.
fn max_step(x: &[f32]) -> f32 {
    x.windows(2).fold(0.0, |m, w| m.max((w[1] - w[0]).abs()))
}

/// A slow ramp: sample `i` is `i * scale`, so the value tells the position.
fn ramp(frames: usize, scale: f32) -> Arc<ClipData> {
    Arc::new(ClipData::mono(
        ClipId(1),
        (0..frames).map(|i| i as f32 * scale).collect(),
    ))
}

#[test]
fn pause_fades_out_holds_the_position_and_resume_fades_back_in() {
    let mut h = harness();
    h.send(play(
        1,
        1,
        clip(1, vec![AMP; 48_000]).into(),
        Retrigger::Restart,
    ));
    h.run_silent(4800, 128);
    let before = playhead(&h, 1).unwrap();
    assert_eq!(before.frames, 4800);
    assert!(!before.paused);

    h.send(op(1, PlaybackOp::Pause));
    h.run_silent(4800, 128);
    let paused = playhead(&h, 1).unwrap();
    assert!(paused.paused);
    // the fade-out is the only progress while paused
    assert_eq!(paused.frames, 4800 + PAUSE_FADE_FRAMES as u64);
    h.run_silent(4800, 128);
    assert_eq!(playhead(&h, 1).unwrap().frames, paused.frames);
    let out = &h.out.mic[0];
    assert!(peak(&out[4800 + LAT + PAUSE_FADE_FRAMES as usize..9600 + LAT]) == 0.0);

    h.send(op(1, PlaybackOp::Resume));
    h.run_silent(4800, 128);
    let resumed = playhead(&h, 1).unwrap();
    assert!(!resumed.paused);
    assert_eq!(resumed.frames, paused.frames + 4800);
    let out = &h.out.mic[0];
    assert!(
        (out[out.len() - 1] - AMP).abs() < 1e-6,
        "back to full level"
    );
    // de-clicked: a 5 ms fade of a 0.25 step moves at most ~0.001 per sample
    let step = max_step(&out[LAT + 100..]);
    assert!(step < 0.002, "click of {step}");
    assert_eq!(h.rt.active_voices(), 1);
}

#[test]
fn seek_fades_out_jumps_and_fades_in() {
    let mut h = harness();
    let scale = 1e-6; // 48 000 frames → 0.048
    h.send(play(1, 7, ramp(48_000, scale).into(), Retrigger::Restart));
    h.run_silent(1000, 100);
    h.send(op(7, PlaybackOp::Seek { frame: 30_000 }));
    h.block(None, 1);
    // the playhead reports the target at once
    assert_eq!(playhead(&h, 7).unwrap().frames, 30_000);
    h.run_silent(1999, 100);
    // played 1 + fade (old position) then the rest from the target
    let ph = playhead(&h, 7).unwrap();
    // the fade-out still plays from the old position
    let after_fade = 2000 - SEEK_FADE_FRAMES as u64;
    assert_eq!(ph.frames, 30_000 + after_fade);
    let out = &h.out.mic[0];
    let expected = (30_000 + after_fade - 1 - LAT as u64) as f32 * scale;
    let last = *out.last().unwrap();
    assert!((last - expected).abs() < 1e-6, "{last} vs {expected}");
    let step = max_step(out);
    assert!(
        step < 0.03 / SEEK_FADE_FRAMES as f32 * 1.5,
        "click of {step}"
    );
}

#[test]
fn seek_while_paused_jumps_and_stays_paused() {
    let mut h = harness();
    h.send(play(1, 3, ramp(48_000, 1e-6).into(), Retrigger::Restart));
    h.run_silent(1000, 100);
    h.send(op(3, PlaybackOp::Pause));
    h.run_silent(1000, 100);
    h.send(op(3, PlaybackOp::Seek { frame: 100 }));
    h.run_silent(1000, 100);
    let ph = playhead(&h, 3).unwrap();
    assert!(ph.paused);
    assert_eq!(ph.frames, 100);
    h.send(op(3, PlaybackOp::Resume));
    h.run_silent(1000, 100);
    assert_eq!(playhead(&h, 3).unwrap().frames, 1100);
}

#[test]
fn looping_wraps_without_a_gap_and_stops_looping_on_request() {
    let mut h = harness();
    // 100 Hz has a whole number of periods (480 frames) in 4800 frames
    let tone = sine(100.0, AMP, 4800);
    h.send(play(1, 1, clip(1, tone.clone()).into(), Retrigger::Restart));
    h.send(op(1, PlaybackOp::Loop(true)));
    h.run_silent(48_000, 256);
    assert!(playhead(&h, 1).unwrap().looping);
    let out = &h.out.mic[0][LAT..];
    for (i, s) in out.iter().enumerate().skip(4800).take(40_000) {
        assert!((s - tone[i % 4800]).abs() < 1e-5, "gap at frame {i}");
    }
    assert_eq!(playhead(&h, 1).unwrap().frames % 4800, 0);
    h.send(op(1, PlaybackOp::Loop(false)));
    h.run_silent(9600, 256);
    assert_eq!(h.rt.active_voices(), 0);
    assert!(matches!(
        h.events.last(),
        Some(Event::VoiceEnded { playback: 1, .. })
    ));
}

#[test]
fn overlapping_instances_of_one_clip_are_controlled_independently() {
    let mut h = harness();
    let c = clip(1, vec![AMP; 96_000]);
    h.send(play(1, 10, c.clone().into(), Retrigger::Overlap));
    h.run_silent(4800, 128);
    h.send(play(1, 11, c.clone().into(), Retrigger::Overlap));
    h.run_silent(4800, 128);
    let p = playheads(&h);
    assert_eq!(p.len(), 2);
    assert_eq!((p[0].playback, p[0].frames), (10, 9600));
    assert_eq!((p[1].playback, p[1].frames), (11, 4800));
    assert!((h.out.mic[0].last().unwrap() - 2.0 * AMP).abs() < 1e-5);

    // pause one: the other keeps going
    h.send(op(10, PlaybackOp::Pause));
    h.run_silent(4800, 128);
    let p = playheads(&h);
    assert!(p[0].paused && !p[1].paused);
    assert_eq!(p[1].frames, 9600);
    assert!((h.out.mic[0].last().unwrap() - AMP).abs() < 1e-5);

    // gain per instance
    h.send(op(11, PlaybackOp::Gain { linear: 0.5 }));
    h.send(op(10, PlaybackOp::Resume));
    h.run_silent(4800, 128);
    let (mic, mon) = (h.out.mic[0].last().unwrap(), h.out.mon[0].last().unwrap());
    assert!((mic - 1.5 * AMP).abs() < 1e-5, "call {mic}");
    assert!((mon - 1.5 * AMP).abs() < 1e-5, "headphones {mon}");
    let step = max_step(&h.out.mic[0][LAT + 9600..]);
    assert!(step < 0.002, "gain change clicked: {step}");

    // stop one by its playback id
    h.send(op(11, PlaybackOp::Stop));
    h.run_silent(4800, 128);
    let p = playheads(&h);
    assert_eq!(p.len(), 1);
    assert_eq!(p[0].playback, 10);
    assert!(h.events.contains(&Event::VoiceEnded {
        key: VoiceKey(1),
        voice: 2,
        playback: 11
    }));
    // stop-by-clip still stops every instance of the clip
    h.send(Command::Stop { key: VoiceKey(1) });
    h.run_silent(4800, 128);
    assert!(playheads(&h).is_empty());
}

#[test]
fn ops_for_unknown_or_finished_instances_are_ignored() {
    let mut h = harness();
    h.send(play(
        1,
        5,
        clip(1, vec![AMP; 100]).into(),
        Retrigger::Restart,
    ));
    h.run_silent(1000, 128);
    for o in [
        PlaybackOp::Pause,
        PlaybackOp::Seek { frame: 10 },
        PlaybackOp::Stop,
    ] {
        h.send(op(5, o));
        h.send(op(99, o));
    }
    h.run_silent(1000, 128);
    assert_eq!(h.rt.active_voices(), 0);
    assert!(playheads(&h).is_empty());
}

// ------------------------------------------------------------ streams

/// A stand-in for the reader thread: answers the current request synchronously.
fn feed(f: &mut StreamFiller, src: &[f32], next: &mut (u32, u64), max_chunks: usize) {
    let (generation, frame) = f.request();
    if generation != next.0 {
        *next = (generation, frame);
    }
    for _ in 0..max_chunks.min(f.free()) {
        let start = next.1;
        if start >= src.len() as u64 {
            if f.looping() {
                next.1 = 0;
                continue;
            }
            let mut c = Chunk::new(generation, start);
            c.end = true;
            f.push(c);
            return;
        }
        let mut c = Chunk::new(generation, start);
        let n = (src.len() - start as usize).min(CHUNK_FRAMES);
        c.left[..n].copy_from_slice(&src[start as usize..start as usize + n]);
        c.right[..n].copy_from_slice(&src[start as usize..start as usize + n]);
        c.len = n as u32;
        f.push(c);
        next.1 += n as u64;
    }
}

#[test]
fn a_stream_plays_seeks_and_counts_underruns() {
    let mut h = harness();
    let audio: Vec<f32> = (0..48_000).map(|i| i as f32 * 1e-6).collect();
    let (src, mut fill) = stream_channel(ClipId(9), audio.len() as u64, 1.0, 4096);
    let mut next = (0, 0);
    h.send(play(1, 1, src.into(), Retrigger::Restart));
    // nothing read yet: buffering, but not an underrun
    h.run_silent(256, 256);
    let ph = playhead(&h, 1).unwrap();
    assert!(ph.buffering && ph.underruns == 0, "{ph:?}");
    feed(&mut fill, &audio, &mut next, 4);
    h.run_silent(2048, 256);
    let ph = playhead(&h, 1).unwrap();
    assert_eq!(ph.frames, 2048);
    assert!(!ph.buffering);
    // ran dry: silence and one underrun, never a block
    h.run_silent(1024, 256);
    let ph = playhead(&h, 1).unwrap();
    assert!(ph.buffering && ph.underruns == 1, "{ph:?}");
    assert_eq!(ph.frames, 2048);
    assert_eq!(*h.out.mic[0].last().unwrap(), 0.0);

    // a seek discards what was read for the old position
    feed(&mut fill, &audio, &mut next, 4);
    h.send(op(1, PlaybackOp::Seek { frame: 40_000 }));
    h.run_silent(256, 256);
    assert_eq!(playhead(&h, 1).unwrap().frames, 40_000);
    feed(&mut fill, &audio, &mut next, 64);
    h.run_silent(1024, 256);
    let ph = playhead(&h, 1).unwrap();
    assert_eq!(ph.frames, 41_024);
    assert_eq!(ph.underruns, 1, "waiting for a seek is not an underrun");
    let last = *h.out.mic[0].last().unwrap();
    assert!(
        (last - (41_024 - LAT as u64 - 1) as f32 * 1e-6).abs() < 1e-6,
        "{last}"
    );

    // the end chunk ends the voice
    for _ in 0..20 {
        feed(&mut fill, &audio, &mut next, 64);
        h.run_silent(1024, 256);
    }
    assert_eq!(h.rt.active_voices(), 0);
    assert!(fill.is_closed(), "the reader is told to stop");
}

#[test]
fn a_looping_stream_wraps_gaplessly() {
    let mut h = harness();
    let audio = sine(100.0, AMP, 4800);
    let (src, mut fill) = stream_channel(ClipId(9), 4800, 1.0, 8192);
    let mut next = (0, 0);
    h.send(play(1, 1, src.into(), Retrigger::Restart));
    h.send(op(1, PlaybackOp::Loop(true)));
    // nothing to play in the first frame: source frame 0 plays at output frame 1
    h.run_silent(1, 1);
    for _ in 0..100 {
        feed(&mut fill, &audio, &mut next, 64);
        h.run_silent(512, 512);
    }
    let ph = playhead(&h, 1).unwrap();
    assert_eq!(ph.underruns, 0);
    assert!(ph.looping);
    // after the fade-in the output is the tone repeating
    let out = &h.out.mic[0];
    for (i, s) in out.iter().enumerate().skip(1 + LAT + 1000) {
        let want = audio[(i - 1 - LAT) % 4800];
        assert!((s - want).abs() < 1e-5, "frame {i}");
    }
}

#[test]
fn fade_out_ramps_down_over_the_requested_time_and_ends() {
    let mut h = harness();
    h.send(play(
        1,
        7,
        clip(1, vec![AMP; 96_000]).into(),
        Retrigger::Overlap,
    ));
    h.run_silent(4800, 128);
    let start = h.out.mic[0].len();
    h.send(op(7, PlaybackOp::FadeOut { frames: 9600 }));
    h.run_silent(4800, 128);
    let half = *h.out.mic[0].last().unwrap();
    assert!(
        half > 0.3 * AMP && half < 0.7 * AMP,
        "halfway through the fade: {half}"
    );
    h.run_silent(9600, 128);
    assert!(playheads(&h).is_empty(), "the instance ended");
    assert!(h.out.mic[0].last().unwrap().abs() < 1e-6);
    let fade = &h.out.mic[0][start..];
    assert!(max_step(fade) < 0.001, "the fade clicked");
    assert!(
        fade.windows(2).all(|w| w[1] <= w[0] + 1e-6),
        "the fade only goes down"
    );
}
