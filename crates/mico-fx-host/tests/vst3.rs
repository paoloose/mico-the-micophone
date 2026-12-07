//! Run with `MICO_TEST_VITAL_VST3=/path/to/Vital.vst3 cargo test -p mico-fx-host --test vst3 -- --ignored`.

use std::process::Command;

#[test]
#[ignore = "requires a local native Vital VST3 bundle"]
fn vital_renders_a_note_and_releases_it() {
    let bundle = std::path::PathBuf::from(
        std::env::var_os("MICO_TEST_VITAL_VST3").expect("set this to the native Vital.vst3 bundle"),
    );
    let exe = env!("CARGO_BIN_EXE_mico-fx-host");
    let scan = Command::new(exe)
        .arg("--scan")
        .env("MICO_PLUGIN_PATH", bundle.parent().unwrap())
        .env("MICO_PLUGIN_PATH_ONLY", "1")
        .output()
        .unwrap();
    assert!(scan.status.success(), "{scan:?}");
    let catalog: mico_bridge::Catalog = serde_json::from_slice(&scan.stdout).unwrap();
    let vital = catalog
        .plugins
        .iter()
        .find(|plugin| {
            plugin.format == mico_ipc::PluginFormat::Vst3
                && plugin.name == "Vital"
                && std::path::Path::new(&plugin.path) == bundle
        })
        .expect("Vital VST3 discovered");
    let temp = tempfile::tempdir().unwrap();
    let output = temp.path().join("vital.wav");
    let render = Command::new(exe)
        .args(["--render-vst3-note", &vital.reference])
        .arg(bundle)
        .arg("60")
        .arg(&output)
        .output()
        .unwrap();
    assert!(render.status.success(), "{render:?}");
    let mut wav = hound::WavReader::open(&output).unwrap();
    assert_eq!(wav.spec().channels, 2);
    assert_eq!(wav.spec().sample_rate, 48_000);
    let samples: Vec<f32> = wav.samples().map(Result::unwrap).collect();
    assert_eq!(samples.len(), 96_000);
    assert!(samples.iter().all(|sample| sample.is_finite()));
    let rms = |window: &[f32]| {
        (window.iter().map(|sample| sample * sample).sum::<f32>() / window.len() as f32).sqrt()
    };
    let held = rms(&samples[10_000..30_000]);
    let released = rms(&samples[80_000..]);
    assert!(held > 0.001, "held note was silent ({held})");
    assert!(released < held * 0.5, "note did not release ({released})");
}
