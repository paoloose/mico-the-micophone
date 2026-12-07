//! Finding installed plugins. LV2 metadata is read by lilv without running plugin code; CLAP
//! and LADSPA libraries have to be loaded, so each file is scanned in its own short-lived
//! process (`--scan-file`), and a plugin that crashes or hangs while being scanned only shows
//! up as a problem. Results are cached by file modification time.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, UNIX_EPOCH};

use mico_bridge::{Catalog, ScanProblem};
use mico_ipc::{PluginFormat, PluginInfo};
use serde::{Deserialize, Serialize};

use crate::{clap, ladspa, lv2, vst3};

const SCAN_TIMEOUT: Duration = Duration::from_secs(10);

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

fn split_env(var: &str) -> Vec<PathBuf> {
    std::env::var_os(var)
        .map(|v| std::env::split_paths(&v).collect())
        .unwrap_or_default()
}

/// Extra directories from `MICO_PLUGIN_PATH` (all formats).
pub fn extra_dirs() -> Vec<PathBuf> {
    split_env("MICO_PLUGIN_PATH")
}

/// `MICO_PLUGIN_PATH_ONLY=1`: look only in `MICO_PLUGIN_PATH` (tests, debugging).
fn only_extra() -> bool {
    std::env::var_os("MICO_PLUGIN_PATH_ONLY").is_some_and(|v| v == "1")
}

pub fn clap_dirs() -> Vec<PathBuf> {
    if only_extra() {
        return extra_dirs();
    }
    let mut d = split_env("CLAP_PATH");
    if let Some(h) = home() {
        d.push(h.join(".clap"));
    }
    d.extend(
        ["/usr/lib/clap", "/usr/local/lib/clap", "/usr/lib64/clap"]
            .iter()
            .map(PathBuf::from),
    );
    d.extend(extra_dirs());
    d
}

pub fn ladspa_dirs() -> Vec<PathBuf> {
    if only_extra() {
        return extra_dirs();
    }
    let mut d = split_env("LADSPA_PATH");
    if d.is_empty() {
        if let Some(h) = home() {
            d.push(h.join(".ladspa"));
        }
        d.extend(
            [
                "/usr/lib/ladspa",
                "/usr/local/lib/ladspa",
                "/usr/lib64/ladspa",
                "/usr/lib/x86_64-linux-gnu/ladspa",
            ]
            .iter()
            .map(PathBuf::from),
        );
    }
    d.extend(extra_dirs());
    d
}

/// Makes lilv also look in Mico's extra directories and the multiarch path.
pub fn prepare_lv2_path() {
    let mut d = if only_extra() {
        Vec::new()
    } else {
        split_env("LV2_PATH")
    };
    if d.is_empty() && !only_extra() {
        if let Some(h) = home() {
            d.push(h.join(".lv2"));
        }
        d.extend(
            [
                "/usr/local/lib/lv2",
                "/usr/lib/lv2",
                "/usr/lib64/lv2",
                "/usr/lib/x86_64-linux-gnu/lv2",
            ]
            .iter()
            .map(PathBuf::from),
        );
    }
    // MICO_PLUGIN_PATH bundles are loaded one by one (see lv2::world)
    if let Ok(v) = std::env::join_paths(d) {
        // SAFETY: called at start-up of the host process, before any other thread exists.
        unsafe { std::env::set_var("LV2_PATH", v) };
    }
}

fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>, keep: &dyn Fn(&Path) -> bool) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if keep(&p) {
            out.push(p);
        } else if p.is_dir() && depth > 0 && !p.extension().is_some_and(|e| e == "lv2") {
            walk(&p, depth - 1, out, keep);
        }
    }
}

/// Files and bundles that can be scanned independently.
pub fn candidates() -> Vec<(PluginFormat, PathBuf)> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for d in clap_dirs() {
        let mut files = Vec::new();
        walk(&d, 4, &mut files, &|p| {
            p.is_file() && p.extension().is_some_and(|e| e == "clap")
        });
        for f in files {
            let canon = f.canonicalize().unwrap_or(f.clone());
            if seen.insert(canon) {
                out.push((PluginFormat::Clap, f));
            }
        }
    }
    for d in ladspa_dirs() {
        let mut files = Vec::new();
        walk(&d, 0, &mut files, &|p| {
            p.is_file() && p.extension().is_some_and(|e| e == "so")
        });
        for f in files {
            let canon = f.canonicalize().unwrap_or(f.clone());
            if seen.insert(canon) {
                out.push((PluginFormat::Ladspa, f));
            }
        }
    }
    for d in vst3_dirs() {
        let mut bundles = Vec::new();
        walk(&d, 4, &mut bundles, &|p| {
            p.extension().is_some_and(|e| e == "vst3")
        });
        for bundle in bundles {
            let canon = bundle.canonicalize().unwrap_or(bundle.clone());
            if seen.insert(canon) {
                out.push((PluginFormat::Vst3, bundle));
            }
        }
    }
    out
}

fn vst3_dirs() -> Vec<PathBuf> {
    if only_extra() {
        return extra_dirs();
    }
    let mut dirs = split_env("VST3_PATH");
    if let Some(home) = home() {
        dirs.push(home.join(".vst3"));
    }
    dirs.extend(
        ["/usr/lib/vst3", "/usr/local/lib/vst3", "/usr/lib64/vst3"]
            .into_iter()
            .map(PathBuf::from),
    );
    dirs.extend(extra_dirs());
    dirs
}

/// Keeps the first of repeated folders.
fn dedup(dirs: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = std::collections::HashSet::new();
    dirs.into_iter()
        .filter(|d| seen.insert(d.clone()))
        .collect()
}

/// Scans one file in this process (used by the `--scan-file` child).
pub fn scan_file(format: PluginFormat, path: &Path) -> Result<Vec<PluginInfo>, String> {
    match format {
        PluginFormat::Clap => clap::scan_file(path),
        PluginFormat::Ladspa => ladspa::scan_file(path),
        PluginFormat::Lv2 => Err("LV2 is scanned through lilv".into()),
        PluginFormat::Vst3 => vst3::scan_file(path),
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Cache {
    #[serde(default)]
    vst3_version: u32,
    files: BTreeMap<String, CachedFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedFile {
    mtime: u128,
    size: u64,
    result: Result<Vec<PluginInfo>, String>,
}

fn stamp(p: &Path) -> (u128, u64) {
    std::fs::metadata(p)
        .map(|m| {
            (
                m.modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_nanos()),
                m.len(),
            )
        })
        .unwrap_or((0, 0))
}

fn scan_in_child(exe: &Path, format: PluginFormat, path: &Path) -> Result<Vec<PluginInfo>, String> {
    let mut child = Command::new(exe)
        .arg("--scan-file")
        .arg(format.prefix())
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("could not start scanner: {e}"))?;
    // Read the output while the scanner runs: a big plugin bundle (LSP: 198 plugins, 10 MB
    // of JSON) fills the pipe, and a scanner blocked on a full pipe never exits.
    let reader = child.stdout.take().map(|mut so| {
        std::thread::spawn(move || {
            use std::io::Read;
            let mut out = String::new();
            let _ = so.read_to_string(&mut out);
            out
        })
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if start.elapsed() > SCAN_TIMEOUT => {
                // our own child, by PID
                let _ = child.kill();
                let _ = child.wait();
                return Err("plugin hung while being scanned".into());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => return Err(e.to_string()),
        }
    };
    let out = reader.and_then(|r| r.join().ok()).unwrap_or_default();
    if !status.success() {
        return Err(match status.code() {
            Some(c) => format!("scanner exited with code {c}"),
            None => "plugin crashed while being scanned".into(),
        });
    }
    serde_json::from_str::<Result<Vec<PluginInfo>, String>>(&out)
        .map_err(|e| format!("bad scanner output: {e}"))?
}

/// Scans everything, reusing `cache_path` entries for files that did not change.
pub fn scan_all(exe: &Path, cache_path: Option<&Path>) -> Catalog {
    let mut cat = Catalog::default();
    let shown = |dirs: Vec<PathBuf>| dirs.iter().map(|d| d.display().to_string()).collect();
    let mut lv2 = split_env("LV2_PATH");
    lv2.extend(extra_dirs());
    cat.folders = [
        ("clap", clap_dirs()),
        ("lv2", lv2),
        ("ladspa", ladspa_dirs()),
        ("vst3", vst3_dirs()),
    ]
    .into_iter()
    .map(|(f, dirs)| (f.to_string(), shown(dedup(dirs))))
    .collect();
    let old: Cache = cache_path
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let mut new = Cache {
        vst3_version: 3,
        ..Cache::default()
    };
    for (format, path) in candidates() {
        let key = path.display().to_string();
        let binary = (format == PluginFormat::Vst3)
            .then(|| vst3::binary_path(&path).ok())
            .flatten();
        let (mtime, size) = stamp(binary.as_deref().unwrap_or(&path));
        let result = match old.files.get(&key) {
            Some(c)
                if c.mtime == mtime
                    && c.size == size
                    && (format != PluginFormat::Vst3 || old.vst3_version == new.vst3_version) =>
            {
                c.result.clone()
            }
            _ => scan_in_child(exe, format, &path),
        };
        match &result {
            Ok(list) => cat.plugins.extend(list.iter().cloned()),
            // a random .so in a LADSPA dir is not worth reporting
            Err(e) if e == "not a LADSPA library" => {}
            Err(e) => cat.problems.push(ScanProblem {
                path: key.clone(),
                error: e.clone(),
            }),
        }
        new.files.insert(
            key,
            CachedFile {
                mtime,
                size,
                result,
            },
        );
    }
    match lv2::scan() {
        Ok(list) => cat.plugins.extend(list),
        Err(e) => {
            cat.unavailable.insert("lv2".into(), e);
        }
    }
    // plugins sharing a name (e.g. mono and stereo builds): tell them apart
    let mut count: HashMap<String, usize> = HashMap::new();
    for p in &cat.plugins {
        *count.entry(p.name.clone()).or_default() += 1;
    }
    for p in &mut cat.plugins {
        if count[&p.name] > 1 {
            let suffix = match p.audio_inputs {
                1 => "Mono".to_string(),
                2 => "Stereo".to_string(),
                n => format!("{n} ch"),
            };
            if !p.name.to_lowercase().contains(&suffix.to_lowercase()) {
                p.name = format!("{} ({suffix}, {})", p.name, p.format.label());
            }
        }
    }
    // the same plugin installed twice: keep the first (user directories come first)
    let mut seen = HashMap::new();
    cat.plugins
        .retain(|p| seen.insert(p.reference.clone(), ()).is_none());
    cat.plugins.sort_by_cached_key(|p| p.name.to_lowercase());
    if let Some(p) = cache_path {
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(b) = serde_json::to_vec(&new) {
            let tmp = p.with_extension("tmp");
            if std::fs::write(&tmp, b).is_ok() {
                let _ = std::fs::rename(tmp, p);
            }
        }
    }
    cat
}
