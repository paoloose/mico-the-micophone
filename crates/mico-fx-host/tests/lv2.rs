//! LV2 through lilv (skipped when liblilv is not installed). Own test binary: lilv's world is
//! created once per process, after LV2_PATH is set.

mod common;

use std::collections::BTreeMap;

use mico_fx_host::bridge::{load, load_with_state};
use mico_fx_host::lv2;

#[test]
fn lv2_gain_with_atom_port() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = dir.path().join("mico-test.lv2");
    std::fs::create_dir(&bundle).unwrap();
    for f in [
        "manifest.ttl",
        "gain.ttl",
        "latch.ttl",
        "synth.ttl",
        "tempo.ttl",
        "worker.ttl",
    ] {
        std::fs::copy(common::lv2_bundle_src().join(f), bundle.join(f)).unwrap();
    }
    std::fs::copy(
        common::testplugins(),
        bundle.join("libmico_fx_testplugins.so"),
    )
    .unwrap();
    // SAFETY: set before any thread of this test binary uses lilv.
    unsafe { std::env::set_var("LV2_PATH", dir.path()) };
    // lilv's C runtime on Windows keeps the environment it started with and never sees
    // LV2_PATH set now: give the folder as one of Mico's own, loaded bundle by bundle
    #[cfg(windows)]
    // SAFETY: as above.
    unsafe {
        std::env::set_var("MICO_PLUGIN_PATH", dir.path())
    };
    if let Err(e) = lv2::available() {
        eprintln!("skipping: {e}");
        return;
    }
    let all = lv2::scan().unwrap();
    let info = all
        .iter()
        .find(|p| p.reference == "lv2:urn:mico:test:gain")
        .expect("test plugin found");
    assert_eq!(info.unsupported, None);
    assert_eq!(info.params[0].key, "gain");
    assert_eq!(info.meters[0].key, "peak");

    let params = BTreeMap::from([("gain".to_string(), 3.0)]);
    let mut e = load("lv2:urn:mico:test:gain", "", &params).unwrap();
    let mut out = [0.0f32; 2];
    let mut m = [0.0f32; 1];
    e.process(&[0.1, -0.2], &mut out, &mut m);
    assert!((out[0] - 0.3).abs() < 1e-6 && (out[1] + 0.6).abs() < 1e-6);
    assert!((m[0] - 0.2).abs() < 1e-6);

    // LV2 State: a module's state is saved and comes back when it loads again
    let state = dir.path().join("fx-1-lv2.state");
    let none = BTreeMap::new();
    let latch = "lv2:urn:mico:test:latch";
    let run = |e: &mut dyn mico_fx_host::effect::Effect, x: f32| {
        let mut out = [0.0f32; 4];
        e.process(&[x; 4], &mut out, &mut []);
        out[0]
    };
    let (mut e, _) = load_with_state(latch, "", &none, state.clone()).unwrap();
    let main = e.take_main_thread_handle().expect("a state saver");
    assert_eq!(run(&mut *e, 0.2), 0.2);
    run(&mut *e, 0.9);
    assert_eq!(run(&mut *e, 0.2), 0.0, "latched");
    drop(main);
    drop(e);
    assert!(state.is_file(), "the state was saved");
    let (mut e, _) = load_with_state(latch, "", &none, state.clone()).unwrap();
    assert_eq!(run(&mut *e, 0.2), 0.0, "still latched after a reload");
    drop(e);
    // the gain has no state: nothing to save
    let (mut e, _) = load_with_state(
        "lv2:urn:mico:test:gain",
        "",
        &none,
        dir.path().join("g.state"),
    )
    .unwrap();
    assert!(e.take_main_thread_handle().is_none());
    drop(e);

    // an LV2 instrument: notes as MIDI on its atom port, several at once
    let synth = all
        .iter()
        .find(|p| p.reference == "lv2:urn:mico:test:synth")
        .expect("the synth");
    assert!(synth.note_input && synth.audio_inputs == 0 && synth.unsupported.is_none());
    let mut e = load("lv2:urn:mico:test:synth", "", &none).unwrap();
    let peak = |e: &mut dyn mico_fx_host::effect::Effect| {
        let mut out = [0.0f32; 2048];
        e.process(&[0.0; 2048], &mut out, &mut []);
        out.iter().fold(0.0f32, |m, v| m.max(v.abs()))
    };
    assert_eq!(peak(&mut *e), 0.0);
    e.play_note(69, 100);
    e.play_note(76, 100);
    let two = peak(&mut *e);
    assert!(two > 0.15, "two notes: {two}");
    e.play_note(69, 0);
    let one = peak(&mut *e);
    assert!((one - 0.1).abs() < 0.01, "one note left: {one}");
    e.release_notes();
    assert_eq!(peak(&mut *e), 0.0, "all released");
    drop(e);

    // the musical clock reaches LV2 plugins as time:Position (120 BPM by default)
    let mut e = load("lv2:urn:mico:test:tempo", "", &none).unwrap();
    let mut out = [0.0f32; 64];
    e.process(&[0.0; 64], &mut out, &mut []);
    assert!((out[0] - 0.12).abs() < 1e-6, "{}", out[0]);
    drop(e);

    // a plugin that needs LV2 Worker loads, and its worker's replies reach it
    let w = all
        .iter()
        .find(|p| p.reference == "lv2:urn:mico:test:worker")
        .expect("the worker plugin");
    assert_eq!(w.unsupported, None);
    let mut e = load("lv2:urn:mico:test:worker", "", &none).unwrap();
    let mut out = [0.0f32; 64];
    e.process(&[0.2; 64], &mut out, &mut []);
    assert_eq!(out[0], 0.2);
    e.process(&[0.9; 64], &mut out, &mut []);
    let start = std::time::Instant::now();
    loop {
        e.process(&[0.2; 64], &mut out, &mut []);
        if out[0] == 0.0 {
            break;
        }
        assert!(start.elapsed().as_secs() < 5, "the worker never replied");
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}
