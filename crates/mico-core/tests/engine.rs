//! Behavioural tests of the mixer engine.

mod common;

use std::sync::Arc;

use common::*;
use mico_core::dsp::{LimiterConfig, db_to_lin};
use mico_core::engine::{
    Command, EngineConfig, Event, GainTarget, Retrigger, Route, Source, VoiceKey, new_engine,
};
use mico_core::fx::builtin::{Gain, Limiter};
use mico_core::fx::{ChainId, Processor};

const LAT: usize = 72; // default limiter lookahead

fn harness() -> Harness {
    Harness::new(new_engine(EngineConfig::default()))
}

fn play(key: u64, clip: Arc<mico_core::clip::ClipData>) -> Command {
    Command::Play {
        key: VoiceKey(key),
        playback: 0,
        source: clip.into(),
        gain: 1.0,
        retrigger: Retrigger::Restart,
        route: Route::BOTH,
    }
}

#[test]
fn mic_passes_through_to_virtual_mic_on_both_channels() {
    let mut h = harness();
    let mic = sine(440.0, 0.5, 4800);
    h.run(&mic, 256);
    for ch in &h.out.mic {
        for i in LAT..mic.len() {
            assert!((ch[i] - mic[i - LAT]).abs() < 1e-6, "frame {i}");
        }
    }
    // the monitor does not contain your own voice by default
    assert_eq!(peak(&h.out.mon[0]), 0.0);
    assert_eq!(h.ctl.latency_frames(), LAT as u32);
}

#[test]
fn clip_reaches_mic_and_monitor_then_is_returned() {
    let mut h = harness();
    let c = clip(1, sine(1000.0, 0.25, 2400));
    h.send(play(7, c.clone()));
    h.run_silent(4800, 128);
    assert!((peak(&h.out.mic[0]) - 0.25).abs() < 0.01);
    assert!((peak(&h.out.mon[1]) - 0.25).abs() < 0.01);
    // clip ends at frame 2400 (+ limiter delay on both buses)
    assert!(peak(&h.out.mic[0][2400 + LAT..]) == 0.0);
    assert!(matches!(
        h.events[0],
        Event::VoiceStarted {
            key: VoiceKey(7),
            ..
        }
    ));
    assert!(matches!(
        h.events.last(),
        Some(Event::VoiceEnded {
            key: VoiceKey(7),
            ..
        })
    ));
    assert_eq!(
        Arc::strong_count(&c),
        1,
        "engine returned its clip reference"
    );
}

#[test]
fn routes_select_destination() {
    let mut h = harness();
    let c = clip(1, vec![0.5; 1000]);
    h.send(Command::Play {
        key: VoiceKey(1),
        playback: 0,
        source: c.clone().into(),
        gain: 1.0,
        retrigger: Retrigger::Overlap,
        route: Route::MONITOR_ONLY,
    });
    h.run_silent(2000, 256);
    assert_eq!(peak(&h.out.mic[0]), 0.0);
    assert!(peak(&h.out.mon[0]) > 0.49);

    let mut h = harness();
    h.send(Command::Play {
        key: VoiceKey(1),
        playback: 0,
        source: c.into(),
        gain: 1.0,
        retrigger: Retrigger::Overlap,
        route: Route::MIC_ONLY,
    });
    h.run_silent(2000, 256);
    assert!(peak(&h.out.mic[0]) > 0.49);
    assert_eq!(peak(&h.out.mon[0]), 0.0);
}

#[test]
fn output_never_exceeds_limiter_ceiling() {
    let mut h = harness();
    let ceiling = db_to_lin(LimiterConfig::default().ceiling_db);
    h.send(play(1, clip(1, vec![1.0; 9600])));
    h.send(play(2, clip(2, noise(3, 1.0, 9600))));
    h.run(&noise(9, 1.0, 9600), 512);
    for ch in h.out.mic.iter().chain(h.out.mon.iter()) {
        assert!(peak(ch) <= ceiling + 1e-6);
    }
    let m = h.ctl.meters();
    assert!(m.limiter_gr_db < -3.0);
}

#[test]
fn retrigger_restart_keeps_one_voice() {
    let mut h = harness();
    let c = clip(1, vec![0.1; 48_000]);
    h.send(play(1, c.clone()));
    h.run_silent(256, 256);
    h.send(play(1, c.clone()));
    h.run_silent(1024, 256); // old one faded out
    assert_eq!(h.rt.active_voices(), 1);
}

#[test]
fn retrigger_overlap_stacks_voices() {
    let mut h = harness();
    let c = clip(1, vec![0.1; 48_000]);
    for _ in 0..3 {
        h.send(Command::Play {
            key: VoiceKey(1),
            playback: 0,
            source: c.clone().into(),
            gain: 1.0,
            retrigger: Retrigger::Overlap,
            route: Route::BOTH,
        });
    }
    h.run_silent(1024, 256);
    assert_eq!(h.rt.active_voices(), 3);
    assert!((h.out.mic[0][1000] - 0.3).abs() < 1e-5);
}

#[test]
fn retrigger_toggle_stops_playing_voice() {
    let mut h = harness();
    let c = clip(1, vec![0.1; 48_000]);
    let toggle = |c: &Arc<_>| Command::Play {
        key: VoiceKey(1),
        playback: 0,
        source: Source::Clip(Arc::clone(c)),
        gain: 1.0,
        retrigger: Retrigger::Toggle,
        route: Route::BOTH,
    };
    h.send(toggle(&c));
    h.run_silent(512, 256);
    assert_eq!(h.rt.active_voices(), 1);
    h.send(toggle(&c));
    h.run_silent(1024, 256);
    assert_eq!(h.rt.active_voices(), 0);
    assert_eq!(Arc::strong_count(&c), 1);
}

#[test]
fn stop_fades_out_within_10ms() {
    let mut h = harness();
    h.send(play(1, clip(1, vec![0.5; 48_000])));
    h.run_silent(1000, 1000);
    h.send(Command::Stop { key: VoiceKey(1) });
    h.run_silent(1000, 1000);
    let out = &h.out.mic[0];
    // fade starts at 1000 (+LAT) and is complete 480 frames later
    assert!(out[1000 + LAT + 10] < 0.5 && out[1000 + LAT + 10] > 0.4);
    assert_eq!(peak(&out[1000 + LAT + 481..]), 0.0);
    // monotonic fade
    let fade = &out[1000 + LAT..1000 + LAT + 480];
    assert!(fade.windows(2).all(|w| w[1] <= w[0]));
}

#[test]
fn stop_all_stops_everything() {
    let mut h = harness();
    for k in 0..5 {
        h.send(play(k, clip(k, vec![0.05; 48_000])));
    }
    h.run_silent(256, 256);
    assert_eq!(h.rt.active_voices(), 5);
    h.send(Command::StopAll);
    h.run_silent(1024, 256);
    assert_eq!(h.rt.active_voices(), 0);
}

#[test]
fn polyphony_limit_steals_oldest_voice() {
    let cfg = EngineConfig {
        max_voices: 2,
        reserve_voices: 2,
        ..EngineConfig::default()
    };
    let mut h = Harness::new(new_engine(cfg));
    for k in 0..3 {
        h.send(play(k, clip(k, vec![0.01; 48_000])));
    }
    h.run_silent(1024, 256);
    assert!(h.events.contains(&Event::VoiceStolen {
        key: VoiceKey(0),
        voice: 1,
        playback: 0
    }));
    assert_eq!(h.rt.active_voices(), 2);
}

#[test]
fn request_dropped_when_no_slot_is_free() {
    let cfg = EngineConfig {
        max_voices: 1,
        reserve_voices: 0,
        ..EngineConfig::default()
    };
    let mut h = Harness::new(new_engine(cfg));
    let c = clip(1, vec![0.01; 48_000]);
    h.send(Command::Play {
        key: VoiceKey(1),
        playback: 0,
        source: c.clone().into(),
        gain: 1.0,
        retrigger: Retrigger::Overlap,
        route: Route::BOTH,
    });
    h.send(Command::Play {
        key: VoiceKey(2),
        playback: 0,
        source: c.clone().into(),
        gain: 1.0,
        retrigger: Retrigger::Overlap,
        route: Route::BOTH,
    });
    h.run_silent(256, 256);
    assert!(h.events.contains(&Event::VoiceDropped {
        key: VoiceKey(2),
        playback: 0
    }));
    assert_eq!(
        Arc::strong_count(&c),
        2,
        "dropped request's clip returned, one voice playing"
    );
}

#[test]
fn mute_ramps_and_unmute_restores() {
    let mut h = harness();
    let mic = vec![0.5f32; 4800];
    h.send(Command::SetMute {
        target: GainTarget::MicIn,
        muted: true,
    });
    h.run(&mic, 480);
    assert_eq!(peak(&h.out.mic[0][LAT + 480..]), 0.0);
    h.send(Command::SetMute {
        target: GainTarget::MicIn,
        muted: false,
    });
    h.run(&mic, 480);
    assert!((h.out.mic[0].last().unwrap() - 0.5).abs() < 1e-6);
}

#[test]
fn gain_changes_are_ramped() {
    let mut h = harness();
    h.send(Command::SetGain {
        target: GainTarget::Master,
        linear: 0.5,
        ramp_frames: 960,
    });
    h.run(&vec![0.5f32; 4800], 100);
    let out = &h.out.mic[0];
    assert!(out[LAT + 480] < 0.5 && out[LAT + 480] > 0.25);
    assert!((out[4799] - 0.25).abs() < 1e-6);
}

#[test]
fn missing_mic_is_silence_but_clips_still_play() {
    let mut h = harness();
    h.send(play(1, clip(1, vec![0.2; 2000])));
    h.run_silent(4000, 333);
    assert!((peak(&h.out.mic[0]) - 0.2).abs() < 1e-6);
}

#[test]
fn mic_presence_fades_instead_of_cutting() {
    let mut h = harness();
    let mic = vec![0.5f32; 4800];
    h.run(&mic[..2400], 2400);
    h.send(Command::SetMicPresent(false));
    h.run(&mic[2400..], 2400);
    let out = &h.out.mic[0];
    assert!(out[2400 + LAT + 100] > 0.0 && out[2400 + LAT + 100] < 0.5);
    assert_eq!(peak(&out[2400 + LAT + 481..]), 0.0);
}

#[test]
fn monitor_can_include_dry_mic() {
    let mut h = harness();
    h.send(Command::SetGain {
        target: GainTarget::MicToMonitor,
        linear: 1.0,
        ramp_frames: 0,
    });
    h.run(&vec![0.3f32; 2400], 256);
    assert!((h.out.mon[0][2000] - 0.3).abs() < 1e-6);
}

fn gain_proc(db: f32) -> Box<dyn Processor> {
    let mut g = Gain::default();
    g.set_param(Gain::PARAM_GAIN_DB, db);
    g.snap();
    Box::new(g)
}

#[test]
fn mic_pre_insert_affects_sent_voice_but_not_monitor_dry() {
    let mut h = harness();
    h.send(Command::SetGain {
        target: GainTarget::MicToMonitor,
        linear: 1.0,
        ramp_frames: 0,
    });
    h.ctl
        .insert(ChainId::MicPre, 0, Some(gain_proc(-6.0206)))
        .unwrap();
    h.run(&vec![0.5f32; 4800], 256);
    assert!(
        (h.out.mic[0][4799] - 0.25).abs() < 1e-4,
        "wet on the virtual mic"
    );
    assert!(
        (h.out.mon[0][4799] - 0.5).abs() < 1e-4,
        "dry in the monitor"
    );
}

#[test]
fn inserted_processor_latency_is_reported() {
    let mut h = harness();
    h.ctl
        .insert(ChainId::MicBus, 2, Some(Box::new(Limiter::default())))
        .unwrap();
    h.run_silent(256, 256);
    assert_eq!(h.ctl.latency_frames(), (LAT * 2) as u32);
    h.send(Command::SetBypass {
        chain: ChainId::MicBus,
        slot: 2,
        bypass: true,
    });
    h.run_silent(256, 256);
    assert_eq!(h.ctl.latency_frames(), LAT as u32);
}

#[test]
fn replaced_processor_is_returned_to_control_thread() {
    let mut h = harness();
    h.ctl
        .insert(ChainId::MonitorBus, 0, Some(gain_proc(0.0)))
        .unwrap();
    h.run_silent(1024, 256);
    h.ctl
        .insert(ChainId::MonitorBus, 0, Some(gain_proc(-3.0)))
        .unwrap();
    h.run_silent(1024, 256);
    h.send(Command::SetParam {
        chain: ChainId::MonitorBus,
        slot: 0,
        param: Gain::PARAM_GAIN_DB,
        value: -6.0,
    });
    h.ctl.insert(ChainId::MonitorBus, 0, None).unwrap();
    h.run_silent(2048, 256);
    assert_eq!(h.ctl.leaked(), 0);
}

#[test]
fn blocks_larger_than_max_block_are_split() {
    let mut h = harness();
    let n = mico_core::MAX_BLOCK * 2 + 123;
    let mic = sine(300.0, 0.4, n);
    h.run(&mic, n);
    assert_eq!(h.out.len(), n);
    assert!((h.out.mic[0][n - 1] - mic[n - 1 - LAT]).abs() < 1e-6);
}

#[test]
fn mic_shorter_than_block_is_treated_as_missing() {
    let mut h = harness();
    let mic = vec![0.5f32; 100];
    h.block(Some(&mic), 256);
    assert_eq!(h.out.len(), 256);
    assert!(h.out.all_finite());
}

#[test]
fn garbage_queue_overflow_parks_values_instead_of_freeing() {
    let cfg = EngineConfig {
        garbage_capacity: 2,
        ..EngineConfig::default()
    };
    let (mut ctl, mut rt) = new_engine(cfg);
    let c = clip(1, vec![0.1; 64]);
    for k in 0..4 {
        ctl.send(Command::Play {
            key: VoiceKey(k),
            playback: 0,
            source: c.clone().into(),
            gain: 1.0,
            retrigger: Retrigger::Overlap,
            route: Route::BOTH,
        })
        .unwrap();
    }
    let mut buf = [
        vec![0.0f32; 256],
        vec![0.0; 256],
        vec![0.0; 256],
        vec![0.0; 256],
    ];
    let [a, b, x, y] = &mut buf;
    rt.process(mico_core::engine::EngineIo {
        mic: None,
        out_mic: [a, b],
        out_monitor: [x, y],
    });
    // 4 finished voices, queue holds 2, 2 parked; none freed on the RT side
    assert_eq!(Arc::strong_count(&c), 5);
    assert_eq!(ctl.collect_garbage(), 2);
    let [a, b, x, y] = &mut buf;
    rt.process(mico_core::engine::EngineIo {
        mic: None,
        out_mic: [a, b],
        out_monitor: [x, y],
    });
    ctl.collect_garbage();
    assert_eq!(Arc::strong_count(&c), 1);
    assert_eq!(ctl.leaked(), 0);
}

#[test]
fn meters_report_levels() {
    let mut h = harness();
    h.ctl.meters(); // start a fresh period
    h.send(play(1, clip(1, vec![0.5; 4800])));
    h.run(&vec![0.25f32; 4800], 480);
    let m = h.ctl.meters();
    assert!((m.mic.peak_db[0] - (-12.04)).abs() < 0.1);
    assert!((m.clips.peak_db[0] - (-6.02)).abs() < 0.1);
    assert!(m.output.peak_db[0] <= -1.0 + 1e-3);
    assert!(m.monitor.peak_db[0] > -7.0);
}

#[test]
fn non_finite_gains_are_sanitised() {
    let mut h = harness();
    h.send(Command::SetGain {
        target: GainTarget::MicIn,
        linear: f32::NAN,
        ramp_frames: 10,
    });
    h.send(Command::Play {
        key: VoiceKey(1),
        playback: 0,
        source: clip(1, vec![0.5; 100]).into(),
        gain: f32::INFINITY,
        retrigger: Retrigger::Restart,
        route: Route::BOTH,
    });
    h.run(&vec![0.5f32; 1000], 100);
    assert!(h.out.all_finite());
}
