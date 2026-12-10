use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

/// (package, library stem, installed name)
const PLUGINS: &[(&str, &str, &str)] = &[
    (
        "mico-input-sensitivity",
        "libmico_input_sensitivity",
        "mico-input-sensitivity.clap",
    ),
    ("mico-delay", "libmico_delay", "mico-delay.clap"),
];

/// The Cargo packages of Mico's own plugins.
pub fn packages() -> Vec<&'static str> {
    PLUGINS.iter().map(|(package, _, _)| *package).collect()
}

/// Whether the build is for macOS: the target named by `CARGO_BUILD_TARGET`, else this host.
fn macos() -> bool {
    std::env::var("CARGO_BUILD_TARGET").map_or(cfg!(target_os = "macos"), |t| t.contains("apple"))
}

/// Whether the build is for Windows.
fn windows() -> bool {
    std::env::var("CARGO_BUILD_TARGET").map_or(cfg!(windows), |t| t.contains("windows"))
}

fn app_binaries() -> &'static [&'static str] {
    if windows() {
        &[
            "mico.exe",
            "mico-gui.exe",
            "micod.exe",
            "micod-wasapi.exe",
            "mico-fx-host.exe",
        ]
    } else if macos() {
        &[
            "mico",
            "mico-gui",
            "micod",
            "micod-coreaudio",
            "mico-fx-host",
        ]
    } else {
        &[
            "mico",
            "mico-gui",
            "micod",
            "micod-pipewire",
            "mico-fx-host",
        ]
    }
}

pub fn library(stem: &str) -> String {
    if windows() {
        // Windows libraries have no "lib" prefix
        let stem = stem.strip_prefix("lib").unwrap_or(stem);
        return format!("{stem}.dll");
    }
    format!("{stem}.{}", if macos() { "dylib" } else { "so" })
}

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
        if macos() {
            cargo.args(["-p", "mico-mic-driver"]);
        }
    }
    anyhow::ensure!(cargo.status()?.success(), "Mico compilation failed");
    // a cross build puts its output below the target triple
    let target = match std::env::var("CARGO_BUILD_TARGET") {
        Ok(triple) => target.join(triple),
        Err(_) => target,
    }
    .join(if release { "release" } else { "debug" });
    let mut files = Vec::new();
    let plugins = if app {
        Path::new("plugins")
    } else {
        Path::new("")
    };
    std::fs::create_dir_all(output.join(plugins))?;
    for (_, lib, name) in PLUGINS {
        let path = plugins.join(name);
        std::fs::copy(target.join(library(lib)), output.join(&path))?;
        files.push(path);
    }
    if app {
        for bin in app_binaries() {
            std::fs::copy(target.join(bin), output.join(bin))?;
            files.push(PathBuf::from(bin));
        }
        if macos() {
            // the Mico Mic driver's binary; package-macos.sh puts it into its bundle
            let name = PathBuf::from("MicoMic");
            std::fs::copy(
                target.join(library("libmico_mic_driver")),
                output.join(&name),
            )?;
            files.push(name);
        }
    }
    if cfg!(windows) {
        // no sha256sum: certutil prints each file's hash on the line after a heading
        let mut text = String::new();
        for f in &files {
            let out = Command::new("certutil")
                .arg("-hashfile")
                .arg(output.join(f))
                .arg("SHA256")
                .output()?;
            let stdout = String::from_utf8_lossy(&out.stdout);
            let hash: String = stdout
                .lines()
                .nth(1)
                .unwrap_or_default()
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect();
            anyhow::ensure!(
                out.status.success() && hash.len() == 64,
                "could not hash {}",
                f.display()
            );
            let name = f.display().to_string().replace('\\', "/");
            text.push_str(&format!("{}  {name}\n", hash.to_lowercase()));
        }
        std::fs::write(output.join("SHA256SUMS"), text)?;
        println!("Mico build artifacts are in {}", output.display());
        return Ok(());
    }
    let mut hash = if cfg!(target_os = "macos") {
        let mut c = Command::new("shasum");
        c.args(["-a", "256"]);
        c
    } else {
        Command::new("sha256sum")
    };
    let sums = hash.current_dir(output).args(files).output()?;
    anyhow::ensure!(sums.status.success(), "could not hash build artifacts");
    std::fs::write(output.join("SHA256SUMS"), sums.stdout)?;
    println!("Mico build artifacts are in {}", output.display());
    Ok(())
}
