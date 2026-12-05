//! A real community plugin, loaded as-is: RNNoise "noise-suppression-for-voice" v1.22
//! (werman), in its LADSPA and LV2 builds. Run `sh scripts/fetch-test-plugins.sh` first;
//! skipped otherwise.
//!
//! Signal: public-domain speech with white noise at 10 dB SNR and noise-only gaps.

use std::collections::BTreeMap;
use std::path::PathBuf;

use mico_fx_host::offline::{Report, process};

const SR: usize = 48_000;
const LV2_MONO: &str = "lv2:https://github.com/werman/noise-suppression-for-voice#mono";
const LADSPA_MONO: &str = "ladspa:9354877";

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-plugins")
}

fn plugin_dir() -> Option<PathBuf> {
    let d = root().join("rnnoise-1.22/extracted/linux-rnnoise");
    if d.join("ladspa/librnnoise_ladspa.so").exists() {
        Some(d)
    } else {
        eprintln!("RNNoise not fetched (sh scripts/fetch-test-plugins.sh); skipping");
        None
    }
}

/// (noisy mix, clean speech) — 2 s noise, 8 s speech, 2 s noise, 8 s speech, 2 s noise.
fn signals() -> (Vec<f32>, Vec<f32>) {
    let (clip, _) = mico_clip::load(
        &root().join("speech/src/speech.ogg"),
        mico_core_id(),
        None,
        &mico_clip::ImportOptions {
            normalize: false,
            max_seconds: 600.0,
            ..Default::default()
        },
    )
    .expect("speech decodes");
    let sp = &clip.left[10 * SR..26 * SR];
    let gap = vec![0.0f32; 2 * SR];
    let mut clean = gap.clone();
    clean.extend_from_slice(&sp[..8 * SR]);
    clean.extend_from_slice(&gap);
    clean.extend_from_slice(&sp[8 * SR..]);
    clean.extend_from_slice(&gap);
    let voiced: Vec<f32> = clean.iter().copied().filter(|v| *v != 0.0).collect();
    let srms = (voiced.iter().map(|v| v * v).sum::<f32>() / voiced.len() as f32).sqrt();
    let nrms = srms / 10f32.powf(10.0 / 20.0);
    // deterministic Gaussian noise (LCG + Box–Muller)
    let mut state = 0x1234_5678_u64;
    let mut uni = || {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((state >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    };
    let mix = clean
        .iter()
        .map(|c| {
            let g = (-2.0 * uni().ln()).sqrt() * (2.0 * std::f64::consts::PI * uni()).cos();
            c + (g as f32) * nrms
        })
        .collect();
    (mix, clean)
}

fn mico_core_id() -> mico_core_clip_id::ClipId {
    mico_core_clip_id::ClipId(0)
}
mod mico_core_clip_id {
    pub use mico_core::clip::ClipId;
}

fn db(x: &[f32]) -> f32 {
    let p = x.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / x.len().max(1) as f64;
    10.0 * (p + 1e-24).log10() as f32
}

/// Delay of `out` relative to `inp` by brute-force cross-correlation over a speech window.
fn delay(out: &[f32], inp: &[f32]) -> usize {
    let (a, n) = (3 * SR, SR / 2);
    (0..4800)
        .max_by(|&x, &y| {
            let c = |l: usize| -> f64 {
                (0..n)
                    .map(|i| out[a + l + i] as f64 * inp[a + i] as f64)
                    .sum()
            };
            c(x).partial_cmp(&c(y)).unwrap()
        })
        .unwrap()
}

struct Measured {
    report: Report,
    delay: usize,
    noise_atten_db: f32,
    speech_change_db: f32,
}

fn measure(reference: &str, path: &str, params: &[(&str, f32)], block: usize) -> Measured {
    let (mix, clean) = signals();
    let p: BTreeMap<String, f32> = params.iter().map(|(k, v)| (k.to_string(), *v)).collect();
    let (out, report) = process(reference, path, &p, &mix, block).expect("plugin runs");
    let d = delay(&out, &mix);
    let y: Vec<f32> = out[d..]
        .iter()
        .copied()
        .chain(std::iter::repeat_n(0.0, d))
        .collect();
    // first noise-only gap after adaptation (1–2 s)
    let noise_atten_db = db(&y[SR..2 * SR]) - db(&mix[SR..2 * SR]);
    let speech_change_db = db(&y[2 * SR..10 * SR]) - db(&clean[2 * SR..10 * SR]);
    Measured {
        report,
        delay: d,
        noise_atten_db,
        speech_change_db,
    }
}

fn check(m: &Measured, what: &str) {
    eprintln!(
        "{what}: delay {} (reported {}), noise {:.1} dB, speech {:+.1} dB, rtf {:.4}",
        m.delay, m.report.latency, m.noise_atten_db, m.speech_change_db, m.report.realtime_factor
    );
    assert_eq!(m.report.non_finite_samples, 0, "{what}: NaN/inf");
    assert!(
        m.noise_atten_db < -20.0,
        "{what}: noise only {:.1} dB",
        m.noise_atten_db
    );
    assert!(
        m.speech_change_db.abs() < 1.5,
        "{what}: speech {:+.1} dB",
        m.speech_change_db
    );
    assert!(m.report.realtime_factor < 0.2, "{what}: too slow");
}

#[test]
fn rnnoise_lv2_loads_as_is_and_denoises() {
    let Some(dir) = plugin_dir() else { return };
    // SAFETY: set before lilv starts in this test binary (tests below share the value).
    unsafe {
        std::env::set_var("MICO_PLUGIN_PATH", &dir);
        std::env::set_var("MICO_PLUGIN_PATH_ONLY", "1");
    }
    mico_fx_host::scan::prepare_lv2_path();
    let info = mico_fx_host::lv2::scan()
        .unwrap()
        .into_iter()
        .find(|p| p.reference == LV2_MONO)
        .expect("RNNoise LV2 found");
    assert_eq!(info.unsupported, None);
    let keys: Vec<&str> = info.params.iter().map(|p| p.key.as_str()).collect();
    assert_eq!(
        keys,
        [
            "mix",
            "vad_grace_period",
            "vad_retroactive_grace_period",
            "vad_threshold"
        ],
        "LV2 Parameters exposed, host-driven ports hidden"
    );
    for block in [64, 256, 1024] {
        let m = measure(LV2_MONO, "", &[], block);
        check(&m, &format!("LV2 block {block}"));
        assert_eq!(m.delay, 1440, "30 ms, independent of block size");
        assert_eq!(m.report.latency, 1440, "reported latency is the real one");
    }
    // controls reach the plugin (patch:Set): mix 0 is the dry signal
    let dry = measure(LV2_MONO, "", &[("mix", 0.0)], 256);
    assert!(
        dry.noise_atten_db.abs() < 0.5,
        "mix 0: {:.1} dB",
        dry.noise_atten_db
    );
}

#[test]
fn rnnoise_ladspa_loads_as_is_and_denoises() {
    let Some(dir) = plugin_dir() else { return };
    let lib = dir.join("ladspa/librnnoise_ladspa.so");
    // retroactive VAD grace 0 (its default, 100 ms, adds 100 ms of look-ahead delay)
    let m = measure(LADSPA_MONO, lib.to_str().unwrap(), &[("4", 0.0)], 256);
    check(&m, "LADSPA");
    assert_eq!(m.delay, 1440);
    let dry = measure(
        LADSPA_MONO,
        lib.to_str().unwrap(),
        &[("4", 0.0), ("6", 1.0)],
        256,
    );
    assert!(
        dry.noise_atten_db.abs() < 0.5,
        "dry mix 1: {:.1} dB",
        dry.noise_atten_db
    );
}
