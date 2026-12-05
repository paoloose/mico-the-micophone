//! `mico-fx-host` entry point.
//!
//! - started by `micod` (with `MICO_BRIDGE` set): hosts the effect chain;
//! - `--scan [--cache FILE]`: prints the plugin catalogue as JSON;
//! - `--scan-file FORMAT PATH`: scans one CLAP/LADSPA file (used by `--scan`, one process per
//!   file so a broken plugin cannot spoil the whole scan).

use std::path::PathBuf;
use std::process::ExitCode;

use mico_fx_host::{bridge, scan};
use mico_ipc::PluginFormat;

fn main() -> ExitCode {
    scan::prepare_lv2_path();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--scan") => {
            let cache = args
                .iter()
                .position(|a| a == "--cache")
                .and_then(|i| args.get(i + 1))
                .map(PathBuf::from);
            let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("mico-fx-host"));
            let cat = scan::scan_all(&exe, cache.as_deref());
            println!(
                "{}",
                serde_json::to_string(&cat).expect("catalog serialises")
            );
            ExitCode::SUCCESS
        }
        Some("--scan-file") => {
            let format = match args.get(1).map(String::as_str) {
                Some("clap") => PluginFormat::Clap,
                Some("ladspa") => PluginFormat::Ladspa,
                _ => return usage(),
            };
            let Some(path) = args.get(2) else {
                return usage();
            };
            let r = scan::scan_file(format, std::path::Path::new(path));
            println!("{}", serde_json::to_string(&r).expect("result serialises"));
            // skip library destructors of the scanned plugin
            std::process::exit(0);
        }
        Some("--version") => {
            println!("mico-fx-host {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        None if std::env::var_os(mico_bridge::ENV_BRIDGE).is_some() => match bridge::run() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("mico-fx-host: {e}");
                ExitCode::FAILURE
            }
        },
        _ => usage(),
    }
}

fn usage() -> ExitCode {
    eprintln!(
        "mico-fx-host runs effect plugins for the Mico daemon; it is started by micod.\n\
         usage: mico-fx-host --scan [--cache FILE] | --scan-file clap|ladspa PATH | --version"
    );
    ExitCode::from(2)
}
