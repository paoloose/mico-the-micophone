//! Repository rules enforced as tests instead of prose.

use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if p.is_dir() {
            if !matches!(name, "target" | "node_modules" | ".git") {
                files(&p, out);
            }
        } else if matches!(
            p.extension().and_then(|e| e.to_str()),
            Some("rs" | "sh" | "mjs" | "js" | "toml" | "service")
        ) {
            out.push(p);
        }
    }
}

/// Processes are stopped only by the PID of a child we started. Matching by name once killed
/// the user's own WirePlumber (their audio and Bluetooth headset went down).
#[test]
fn no_process_is_killed_by_name() {
    let mut all = Vec::new();
    for d in ["crates", "plugins", "scripts", "e2e", "xtask"] {
        files(&root().join(d), &mut all);
    }
    let this = Path::new(file!()).file_name().unwrap();
    let mut bad = Vec::new();
    for f in all.iter().filter(|f| f.file_name() != Some(this)) {
        let text = std::fs::read_to_string(f).unwrap_or_default();
        for (n, line) in text.lines().enumerate() {
            let l = line.trim_start();
            if l.starts_with("//") || l.starts_with('#') {
                continue;
            }
            let hit = l
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|t| t == "pkill" || t == "killall");
            if hit {
                bad.push(format!("{}:{}: {}", f.display(), n + 1, line.trim()));
            }
        }
    }
    assert!(
        bad.is_empty(),
        "kill by PID, never by name:\n{}",
        bad.join("\n")
    );
}
