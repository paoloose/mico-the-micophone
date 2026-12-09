//! The real Mico binaries and third-party plugins for end-to-end tests.

use std::path::PathBuf;
use std::sync::OnceLock;

/// The workspace root.
pub fn workspace() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Builds the CLI, daemon, effects host and Mico's own plugin (debug, as users would run a
/// development build) once per test process, and returns the directory holding them.
/// `MICO_BIN_DIR` points at already-built binaries instead (for example installed ones).
pub fn mico_bin_dir() -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        if let Some(dir) = std::env::var_os("MICO_BIN_DIR") {
            return PathBuf::from(dir);
        }
        let st = std::process::Command::new(env!("CARGO"))
            .args(["build", "-q"])
            .args([
                "-p",
                "mico-cli",
                "-p",
                "mico-daemon",
                "-p",
                "mico-fx-host",
                "-p",
                "mico-input-sensitivity",
                "-p",
                "mico-delay",
            ])
            .current_dir(workspace())
            .status()
            .expect("cargo runs");
        assert!(st.success(), "building the Mico binaries failed");
        std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| workspace().join("target"))
            .join("debug")
    })
    .clone()
}

/// The PipeWire daemon binary (`micod-pipewire`).
pub fn micod() -> PathBuf {
    mico_bin_dir().join("micod-pipewire")
}

/// A third-party plugin directory fetched by `scripts/fetch-test-plugins.sh`, below
/// `target/test-plugins/`, or None (with a note on stderr) when it was not fetched.
pub fn fetched(rel: &str) -> Option<PathBuf> {
    let p = workspace().join("target/test-plugins").join(rel);
    if p.exists() {
        Some(p)
    } else {
        eprintln!("{rel} not fetched (sh scripts/fetch-test-plugins.sh); skipping that part");
        None
    }
}
