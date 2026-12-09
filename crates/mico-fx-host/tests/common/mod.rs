#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::OnceLock;

/// Builds the test plugins once and returns the library path.
pub fn testplugins() -> PathBuf {
    static P: OnceLock<PathBuf> = OnceLock::new();
    P.get_or_init(|| {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let st = std::process::Command::new(env!("CARGO"))
            .args([
                "build",
                "-q",
                "-p",
                "mico-fx-testplugins",
                "-p",
                "mico-input-sensitivity",
            ])
            .current_dir(&root)
            .status()
            .expect("cargo runs");
        assert!(st.success(), "building test plugins failed");
        let target = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join("target"));
        let p = target.join(format!(
            "debug/{}mico_fx_testplugins{}",
            std::env::consts::DLL_PREFIX,
            std::env::consts::DLL_SUFFIX
        ));
        assert!(p.exists(), "{} missing", p.display());
        p
    })
    .clone()
}

pub fn lv2_bundle_src() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../mico-fx-testplugins/lv2/mico-test.lv2")
}

/// The Input Sensitivity plugin library (built by [`testplugins`]).
pub fn input_sensitivity() -> PathBuf {
    testplugins().with_file_name(format!(
        "{}mico_input_sensitivity{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    ))
}
