//! Embeds every `plugins/<id>/plugin.toml` so Mico knows its registry offline.
use std::fmt::Write;
use std::path::Path;

fn main() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut entries: Vec<_> = std::fs::read_dir(&dir)
        .expect("plugins directory")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.join("plugin.toml").is_file())
        .collect();
    entries.sort();
    let mut out = String::from("&[\n");
    for path in entries {
        let manifest = path.join("plugin.toml");
        println!("cargo:rerun-if-changed={}", manifest.display());
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let manifest = manifest.canonicalize().unwrap();
        writeln!(
            out,
            "    ({name:?}, include_str!({:?})),",
            manifest.display()
        )
        .unwrap();
    }
    out.push(']');
    let target = Path::new(&std::env::var("OUT_DIR").unwrap()).join("bundled.rs");
    std::fs::write(target, out).unwrap();
}
