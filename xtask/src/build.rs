use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

const PLUGINS: &[(&str, &str, &str)] = &[
    (
        "mico-input-sensitivity",
        "libmico_input_sensitivity.so",
        "mico-input-sensitivity.clap",
    ),
    ("mico-delay", "libmico_delay.so", "mico-delay.clap"),
];
const APP: &[&str] = &[
    "mico",
    "mico-gui",
    "micod",
    "micod-pipewire",
    "mico-fx-host",
];

pub fn run(kind: &OsStr, output: &Path, release: bool) -> anyhow::Result<()> {
    let app = kind == "app";
    anyhow::ensure!(
        app || kind == "plugins",
        "build kind must be app or plugins"
    );
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(std::path::absolute)
        .transpose()?
        .unwrap_or_else(|| workspace.join("target"));
    let mut cargo = Command::new(env!("CARGO"));
    cargo
        .current_dir(workspace)
        .args(["build", "--locked", "--target-dir"])
        .arg(&target);
    if release {
        cargo.arg("--release");
    }
    for (package, _, _) in PLUGINS {
        cargo.args(["-p", package]);
    }
    if app {
        for package in ["mico-cli", "mico-gui", "mico-daemon", "mico-fx-host"] {
            cargo.args(["-p", package]);
        }
    }
    anyhow::ensure!(cargo.status()?.success(), "Mico compilation failed");
    let target = target.join(if release { "release" } else { "debug" });
    let mut files = Vec::new();
    let plugins = if app {
        Path::new("plugins")
    } else {
        Path::new("")
    };
    std::fs::create_dir_all(output.join(plugins))?;
    for (_, lib, name) in PLUGINS {
        let path = plugins.join(name);
        std::fs::copy(target.join(lib), output.join(&path))?;
        files.push(path);
    }
    if app {
        for bin in APP {
            std::fs::copy(target.join(bin), output.join(bin))?;
            files.push(PathBuf::from(bin));
        }
    }
    let sums = Command::new("sha256sum")
        .current_dir(output)
        .args(files)
        .output()?;
    anyhow::ensure!(sums.status.success(), "could not hash build artifacts");
    std::fs::write(output.join("SHA256SUMS"), sums.stdout)?;
    println!("Mico build artifacts are in {}", output.display());
    Ok(())
}
