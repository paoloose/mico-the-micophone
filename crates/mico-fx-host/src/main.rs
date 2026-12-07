//! `mico-fx-host` entry point.
//!
//! - started by `micod` (with `MICO_BRIDGE` set): hosts the effect chain;
//! - `--scan [--cache FILE]`: prints the plugin catalogue as JSON;
//! - `--process REF PATH IN.wav OUT.wav [--set k=v]… [--block N]`: runs one plugin over a file
//!   and prints its latency and CPU cost;
//! - `--render-vst3-note REF BUNDLE NOTE OUT.wav`: checks a native instrument offline.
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
                Some("vst3") => PluginFormat::Vst3,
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
        Some("--render-vst3-note") => {
            let [Some(reference), Some(bundle), Some(pitch), Some(output)] =
                [1, 2, 3, 4].map(|index| args.get(index))
            else {
                return usage();
            };
            let Ok(pitch @ 0..=127) = pitch.parse::<u8>() else {
                return usage();
            };
            let result = mico_fx_host::render_vst3_note(
                std::path::Path::new(bundle),
                reference,
                pitch,
                std::path::Path::new(output),
            );
            match result {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    eprintln!("mico-fx-host: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        Some("--process") => {
            let [reference, path, inp, outp] = [1, 2, 3, 4].map(|i| args.get(i).cloned());
            let (Some(reference), Some(path), Some(inp), Some(outp)) = (reference, path, inp, outp)
            else {
                return usage();
            };
            let mut params = std::collections::BTreeMap::new();
            let mut block = 256;
            let mut it = args[5..].iter();
            while let Some(a) = it.next() {
                match a.as_str() {
                    "--set" => {
                        let Some((k, v)) = it.next().and_then(|kv| kv.split_once('=')) else {
                            return usage();
                        };
                        let Ok(v) = v.parse::<f32>() else {
                            return usage();
                        };
                        params.insert(k.to_string(), v);
                    }
                    "--block" => match it.next().and_then(|b| b.parse().ok()) {
                        Some(b) => block = b,
                        None => return usage(),
                    },
                    _ => return usage(),
                }
            }
            let run = || -> Result<mico_fx_host::offline::Report, String> {
                let x = mico_fx_host::offline::read_mono(std::path::Path::new(&inp))?;
                let (y, report) =
                    mico_fx_host::offline::process(&reference, &path, &params, &x, block)?;
                mico_fx_host::offline::write_mono(std::path::Path::new(&outp), &y)?;
                Ok(report)
            };
            match run() {
                Ok(r) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&r).expect("report serialises")
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("mico-fx-host: {e}");
                    ExitCode::FAILURE
                }
            }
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
         usage: mico-fx-host --scan [--cache FILE] | --scan-file clap|ladspa|vst3 PATH | --version\n\
         \x20      mico-fx-host --process REFERENCE PLUGIN_PATH IN.wav OUT.wav [--set KEY=VALUE]… [--block N]"
    );
    eprintln!("       mico-fx-host --render-vst3-note REF BUNDLE NOTE OUT.wav");
    ExitCode::from(2)
}
