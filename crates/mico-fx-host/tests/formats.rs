//! Loads the test plugins through each format and runs audio through them.

mod common;

use std::collections::BTreeMap;

use mico_fx_host::bridge::load;
use mico_fx_host::effect::Effect;

fn run(e: &mut dyn Effect, input: &[f32]) -> (Vec<f32>, Vec<f32>) {
    let mut out = vec![0.0; input.len()];
    let mut meters = vec![0.0; e.info().meters.len()];
    e.process(input, &mut out, &mut meters);
    (out, meters)
}

#[test]
fn ladspa_gain_and_meter() {
    let lib = common::testplugins();
    let params = BTreeMap::from([("0".to_string(), 2.0)]);
    let mut e = load("ladspa:4242", lib.to_str().unwrap(), &params).unwrap();
    assert_eq!(e.info().name, "Mico test gain (LADSPA)");
    assert_eq!(e.values(), vec![2.0]);
    let (out, meters) = run(&mut *e, &[0.25, -0.5, 0.1]);
    assert_eq!(out, vec![0.5, -1.0, 0.2]);
    assert_eq!(meters, vec![0.5]);
    e.set_param(0, 100.0); // clamped to the max (4)
    let (out, _) = run(&mut *e, &[0.25]);
    assert_eq!(out, vec![1.0]);
}

#[test]
fn clap_gain_with_initial_value_and_changes() {
    let lib = common::testplugins();
    let params = BTreeMap::from([("0".to_string(), -6.0206)]);
    let mut e = load("clap:mico.test.gain", lib.to_str().unwrap(), &params).unwrap();
    assert!((e.values()[0] + 6.0206).abs() < 1e-3);
    let (out, _) = run(&mut *e, &[1.0; 64]);
    assert!((out[0] - 0.5).abs() < 1e-3, "{}", out[0]);
    e.set_param(0, 0.0);
    let (out, _) = run(&mut *e, &[1.0; 64]);
    assert!((out[0] - 1.0).abs() < 1e-6);
    e.stop();
}

#[test]
fn clap_latency_is_reported_and_real() {
    let lib = common::testplugins();
    let mut e = load(
        "clap:mico.test.delay",
        lib.to_str().unwrap(),
        &BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(e.latency(), 64);
    let input: Vec<f32> = (1..=128).map(|i| i as f32).collect();
    let (out, _) = run(&mut *e, &input);
    assert_eq!(&out[..64], &[0.0; 64]);
    assert_eq!(out[64], 1.0);
    e.stop();
}

#[test]
fn unknown_plugins_fail_cleanly() {
    let lib = common::testplugins();
    let p = lib.to_str().unwrap();
    assert!(load("clap:does.not.exist", p, &BTreeMap::new()).is_err());
    assert!(load("ladspa:1", p, &BTreeMap::new()).is_err());
    assert!(load("vst3:x", p, &BTreeMap::new()).is_err());
    assert!(load("clap:mico.test.gain", "/nonexistent.clap", &BTreeMap::new()).is_err());
}

#[test]
fn input_sensitivity_gates_through_the_clap_host() {
    let lib = common::input_sensitivity();
    let params = BTreeMap::from([("0".to_string(), -45.0)]);
    let mut e = load(
        "clap:site.paoloose.apps.mico.input-sensitivity",
        lib.to_str().unwrap(),
        &params,
    )
    .unwrap();
    assert_eq!(e.info().name, "Input Sensitivity");
    assert_eq!(e.values(), vec![-45.0, 0.0]);
    let tone = |db: f32| -> Vec<f32> {
        let a = 10f32.powf(db / 20.0) * std::f32::consts::SQRT_2;
        (0..4800).map(|i| a * (i as f32 * 0.0576).sin()).collect()
    };
    let (quiet, _) = run(&mut *e, &tone(-60.0));
    assert!(quiet.iter().all(|&v| v == 0.0));
    let loud = tone(-20.0);
    let (out, _) = run(&mut *e, &loud);
    assert_eq!(&out[1000..], &loud[1000..]);
    // lower the threshold below the quiet tone: it now passes
    e.set_param(0, -70.0);
    let (_, _) = run(&mut *e, &tone(-60.0));
    let (out, _) = run(&mut *e, &tone(-60.0));
    assert!(out.iter().any(|&v| v != 0.0));
    e.stop();
}

#[test]
fn clap_state_is_saved_and_restored_for_the_same_plugin_only() {
    use mico_fx_host::bridge::load_with_state;

    let lib = common::testplugins();
    let lib = lib.to_str().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fx-1-clap.state");
    let none = BTreeMap::new();

    let (mut e, restored) =
        load_with_state("clap:mico.test.latch", lib, &none, path.clone()).unwrap();
    assert!(!restored);
    let mut main = e.take_main_thread_handle().expect("a main-thread handle");
    assert_eq!(
        run(&mut *e, &[0.2; 64]).0[0],
        0.2,
        "passes audio until it latches"
    );
    run(&mut *e, &[0.9; 64]);
    assert_eq!(run(&mut *e, &[0.2; 64]).0[0], 0.0, "latched");
    main.idle();
    drop(main);
    e.stop();
    drop(e);
    assert!(path.is_file(), "the state was saved");

    let (mut e, restored) =
        load_with_state("clap:mico.test.latch", lib, &none, path.clone()).unwrap();
    assert!(restored);
    assert_eq!(
        run(&mut *e, &[0.2; 64]).0[0],
        0.0,
        "still latched after a reload"
    );
    e.stop();
    drop(e);

    // a state saved for another plugin is not given to this one
    let bytes = std::fs::read(&path).unwrap();
    let text = String::from_utf8_lossy(&bytes).replace("mico.test.latch", "mico.test.latcX");
    std::fs::write(&path, text.as_bytes()).unwrap();
    let (mut e, restored) = load_with_state("clap:mico.test.latch", lib, &none, path).unwrap();
    assert!(!restored);
    assert_eq!(run(&mut *e, &[0.2; 64]).0[0], 0.2);
    e.stop();
}

#[test]
fn a_clap_instrument_plays_several_notes_and_releases_them() {
    let lib = common::testplugins();
    let mut e = load(
        "clap:mico.test.synth",
        lib.to_str().unwrap(),
        &BTreeMap::new(),
    )
    .unwrap();
    assert!(e.info().note_input && e.info().audio_inputs == 0);
    assert_eq!(e.info().unsupported, None);
    let peak = |x: &[f32]| x.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    assert_eq!(
        peak(&run(&mut *e, &[0.0; 512]).0),
        0.0,
        "silent without notes"
    );
    e.play_note(69, 100);
    let one = peak(&run(&mut *e, &[0.0; 512]).0);
    assert!((one - 0.1).abs() < 0.01, "one note: {one}");
    e.play_note(76, 100);
    let two = peak(&run(&mut *e, &[0.0; 2048]).0);
    assert!(two > 0.15, "two notes sound together: {two}");
    e.play_note(69, 0);
    let after = peak(&run(&mut *e, &[0.0; 512]).0);
    assert!((after - 0.1).abs() < 0.01, "one note left: {after}");
    e.release_notes();
    assert_eq!(peak(&run(&mut *e, &[0.0; 512]).0), 0.0, "all released");
    e.stop();
}
