//! `mico-fx-host --scan` over a private plugin directory.

mod common;

use mico_bridge::Catalog;

fn scan(dir: &std::path::Path, cache: &std::path::Path) -> Catalog {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_mico-fx-host"))
        .args(["--scan", "--cache"])
        .arg(cache)
        .env("MICO_PLUGIN_PATH", dir)
        .env("MICO_PLUGIN_PATH_ONLY", "1")
        .output()
        .unwrap();
    assert!(out.status.success());
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn finds_clap_and_ladspa_plugins_and_reports_junk() {
    let dir = tempfile::tempdir().unwrap();
    let lib = common::testplugins();
    std::fs::copy(&lib, dir.path().join("mico-tests.clap")).unwrap();
    // a LADSPA library as the platform names it (.so on Linux, .dll on Windows)
    let ladspa = format!("mico-tests{}", std::env::consts::DLL_SUFFIX);
    std::fs::copy(&lib, dir.path().join(ladspa)).unwrap();
    std::fs::write(dir.path().join("broken.clap"), b"not a library").unwrap();
    let cache = dir.path().join("cache.json");

    let cat = scan(dir.path(), &cache);
    let refs: Vec<&str> = cat.plugins.iter().map(|p| p.reference.as_str()).collect();
    for r in [
        "clap:mico.test.gain",
        "clap:mico.test.delay",
        "clap:mico.test.crash",
        "clap:mico.test.big",
        "ladspa:4242",
    ] {
        assert!(refs.contains(&r), "{r} missing from {refs:?}");
    }
    assert_eq!(cat.problems.len(), 1, "{:?}", cat.problems);
    assert!(cat.problems[0].path.ends_with("broken.clap"));
    assert!(cache.exists());

    // second scan comes from the cache and gives the same answer
    let again = scan(dir.path(), &cache);
    assert_eq!(again.plugins, cat.plugins);
}

/// A plugin file whose scan output is larger than a pipe buffer (big real bundles: LSP prints
/// 10 MB for its 198 plugins) is read completely instead of being reported as hung.
#[test]
fn a_bundle_with_huge_scan_output_is_scanned() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::copy(common::testplugins(), dir.path().join("mico-tests.clap")).unwrap();
    let started = std::time::Instant::now();
    let cat = scan(dir.path(), &dir.path().join("cache.json"));
    assert!(cat.problems.is_empty(), "{:?}", cat.problems);
    let big = cat
        .plugins
        .iter()
        .find(|p| p.reference == "clap:mico.test.big")
        .expect("big plugin listed");
    assert_eq!(big.params.len(), 2000);
    let json = serde_json::to_string(big).unwrap();
    // a Linux pipe holds 64 KiB
    assert!(json.len() > 128 * 1024, "output is {} bytes", json.len());
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
}
