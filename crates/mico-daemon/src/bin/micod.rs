//! `micod` launcher: detects the sound server and replaces itself with the matching daemon
//! variant (`micod-pipewire` or `micod-pulse` on Linux, `micod-coreaudio` on macOS,
//! `micod-wasapi` on Windows, where it starts the variant and waits for it). It links no audio
//! library, so it runs even where one of them is missing.

// no console window when it starts at sign-in (output still reaches a parent that reads it)
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};

use mico_backend::BackendKind;
use mico_backend::detect::{decide, probe_system};
use mico_daemon::exit;

const USAGE: &str = "\
micod — Mico the Micophone audio daemon

USAGE: micod [--backend auto|pipewire|pulse|coreaudio|wasapi] [--print-backend] [--cleanup-stale] [--version]

  --backend X       use a specific sound-server backend (default: auto, or $MICO_BACKEND)
  --print-backend   print which backend would be used and why, then exit
  --cleanup-stale   remove leftovers of a crashed daemon (PulseAudio modules), then exit
  --version         print the version
";

fn parse_backend(s: &str) -> Result<Option<BackendKind>, String> {
    match s {
        "auto" | "" => Ok(None),
        "pipewire" | "pw" => Ok(Some(BackendKind::PipeWire)),
        "pulse" | "pulseaudio" => Ok(Some(BackendKind::Pulse)),
        "coreaudio" => Ok(Some(BackendKind::CoreAudio)),
        "wasapi" => Ok(Some(BackendKind::Wasapi)),
        o => Err(format!(
            "unknown backend '{o}' (use auto, pipewire, pulse, coreaudio or wasapi)"
        )),
    }
}

/// Where variant executables are looked for, in order.
fn search_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(d) = std::env::var_os("MICO_LIBEXEC") {
        v.push(PathBuf::from(d));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        v.push(dir.to_path_buf());
        v.push(dir.join("../libexec/mico"));
        v.push(dir.join("../lib/mico"));
    }
    v.push("/usr/libexec/mico".into());
    v.push("/usr/lib/mico".into());
    v
}

fn find_variant(name: &str) -> Option<PathBuf> {
    search_dirs()
        .into_iter()
        .map(|d| d.join(name))
        .find(|p| is_executable(p))
}

#[cfg(windows)]
fn is_executable(p: &Path) -> bool {
    p.is_file()
}

#[cfg(unix)]
fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mut forced = std::env::var("MICO_BACKEND").ok();
    let mut print_only = false;
    let mut cleanup = false;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--backend" => forced = args.next(),
            s if s.starts_with("--backend=") => forced = Some(s["--backend=".len()..].to_string()),
            "--print-backend" => print_only = true,
            "--cleanup-stale" => cleanup = true,
            "--version" | "-V" => {
                println!("micod {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            "--help" | "-h" => {
                print!("{USAGE}");
                return;
            }
            other => {
                eprintln!("micod: unknown argument '{other}'\n\n{USAGE}");
                std::process::exit(exit::USAGE);
            }
        }
    }
    let forced = match parse_backend(forced.as_deref().unwrap_or("auto")) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("micod: {e}");
            std::process::exit(exit::USAGE);
        }
    };

    let probe = probe_system(forced);
    let decision = match decide(&probe) {
        Ok(d) => d,
        Err(why) => {
            if cleanup {
                return; // nothing to clean without a server
            }
            eprintln!("micod: no usable sound server: {why}");
            std::process::exit(exit::NO_BACKEND);
        }
    };
    if print_only {
        println!("{} ({})", decision.backend, decision.reason);
        return;
    }
    if cleanup
        && matches!(
            decision.backend,
            BackendKind::PipeWire | BackendKind::CoreAudio
        )
    {
        // PipeWire removes a client's objects when it exits, and Core Audio its private
        // aggregate devices: nothing can be left behind.
        return;
    }

    let name = match decision.backend {
        BackendKind::PipeWire => "micod-pipewire",
        BackendKind::Pulse => "micod-pulse",
        BackendKind::CoreAudio => "micod-coreaudio",
        BackendKind::Wasapi => "micod-wasapi.exe",
    };
    let Some(path) = find_variant(name) else {
        eprintln!(
            "micod: {} backend selected ({}) but {name} is not installed (searched: {})",
            decision.backend,
            decision.reason,
            search_dirs()
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        );
        std::process::exit(exit::NO_BACKEND);
    };
    let mut cmd = std::process::Command::new(&path);
    if cleanup {
        cmd.arg("--cleanup-stale");
    }
    cmd.env("MICO_BACKEND_REASON", &decision.reason);
    // Windows cannot replace a process: run the variant and end as it ends
    #[cfg(windows)]
    match cmd.status() {
        Ok(status) => std::process::exit(status.code().unwrap_or(exit::FAILURE)),
        Err(err) => {
            eprintln!("micod: cannot start {}: {err}", path.display());
            std::process::exit(exit::FAILURE);
        }
    }
    #[cfg(unix)]
    {
        let err = cmd.exec();
        eprintln!("micod: cannot start {}: {err}", path.display());
        std::process::exit(exit::FAILURE);
    }
}
