use std::path::Path;

use super::*;

fn plugins_dir() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../plugins"))
}

fn manifest(id: &str) -> String {
    std::fs::read_to_string(plugins_dir().join(id).join("plugin.toml")).unwrap()
}

fn build(sources: &[String]) -> Result<Index, Error> {
    let manifests = sources
        .iter()
        .map(|s| Manifest::parse(s))
        .collect::<Result<Vec<_>, _>>()?;
    Index::from_manifests(&manifests)
}

#[test]
fn the_repository_registry_is_valid_and_bundled() {
    let manifests = load_dir(plugins_dir()).unwrap();
    let index = Index::from_manifests(&manifests).unwrap();
    assert_eq!(index, *bundled());
    assert!(index.plugins[0].bundled, "bundled plugins come first");
    let rnnoise = index.get("rnnoise-lv2").unwrap();
    let linux = rnnoise
        .downloads
        .iter()
        .find(|d| d.platform == "linux-x86_64")
        .unwrap();
    assert_eq!(
        linux.url,
        format!("{RELEASE_BASE}rnnoise-lv2-1.22-linux-x86_64.zip")
    );
    assert!(linux.upstream.as_deref().unwrap().contains("werman"));
}

#[test]
fn a_published_index_round_trips() {
    let mut index = (*bundled()).clone();
    index.generated_at = "2026-12-09T00:00:00Z".into();
    let json = serde_json::to_string(&index).unwrap();
    assert_eq!(Index::parse(&json).unwrap(), index);
    let newer = json.replacen("\"schema\":2", "\"schema\":3", 1);
    assert!(Index::parse(&newer).is_err());
}

#[test]
fn rejects_invalid_entries() {
    let lv2 = manifest("rnnoise-lv2");
    let ladspa = manifest("rnnoise-ladspa");
    let lsp = manifest("lsp-compressor-mono");
    let gate = manifest("input-sensitivity");
    let dfn = manifest("deepfilternet-ladspa");
    assert!(
        build(&[
            lv2.clone(),
            ladspa.clone(),
            lsp.clone(),
            gate.clone(),
            dfn.clone()
        ])
        .is_ok()
    );
    for (source, from, to) in [
        (&lv2, "schema = 2", "schema = 3"),
        (&ladspa, "id = \"rnnoise-ladspa\"", "id = \"rnnoise-lv2\""),
        (&ladspa, "linux-rnnoise/ladspa", "../ladspa"),
        (&lv2, "\"manifest.ttl\"", "\"*/manifest.ttl\""),
        (&lv2, "df97df45", "zz97df45"),
        (&ladspa, "0.0 }", "nan }"),
        (&lsp, "https://packages.debian.org", "file:///tmp"),
        (
            &lsp,
            "https://packages.debian.org",
            "https://someone@packages.debian.org",
        ),
        (&lsp, "clap:in.lsp-plug.compressor_mono", "ladspa:9354877"),
        (&lsp, "kind = \"external\"", "kind = \"mirror\""),
        (&lv2, "category = \"noise\"", "category = \"loud\""),
        (&lv2, "rnnoise-lv2-1.22-linux", "rnnoise-lv2-1.21-linux"),
        (
            &lv2,
            "asset = \"rnnoise-lv2-1.22-macos.zip\"",
            "asset = \"../x.zip\"",
        ),
        (&gate, "kind = \"crate\"", "kind = \"external\""),
        (&gate, "\"windows-arm64\"", "\"amiga\""),
        (
            &dfn,
            "path = \"libdeep_filter_ladspa.so\"",
            "path = \"lib/x.so\"",
        ),
        (&lv2, "tags = [", "unknown = 1\ntags = ["),
    ] {
        let changed = source.replacen(from, to, 1);
        assert_ne!(&changed, source, "{from} not found");
        let all: Vec<String> = [&lv2, &ladspa, &lsp, &gate, &dfn]
            .into_iter()
            .map(|s| {
                if s == source {
                    changed.clone()
                } else {
                    s.clone()
                }
            })
            .collect();
        assert!(build(&all).is_err(), "accepted {to}");
    }
}

#[test]
fn folders_must_match_their_manifest() {
    let dir = tempfile::tempdir().unwrap();
    let plugin = dir.path().join("wrong-name");
    std::fs::create_dir(&plugin).unwrap();
    std::fs::write(plugin.join("plugin.toml"), manifest("lsp-compressor-mono")).unwrap();
    std::fs::write(plugin.join("README.md"), "x").unwrap();
    assert!(load_dir(dir.path()).unwrap_err().0.contains("named after"));

    let plugin = dir.path().join("lsp-compressor-mono");
    std::fs::rename(dir.path().join("wrong-name"), &plugin).unwrap();
    assert_eq!(load_dir(dir.path()).unwrap().len(), 1);
    std::fs::remove_file(plugin.join("README.md")).unwrap();
    assert!(load_dir(dir.path()).unwrap_err().0.contains("README"));
}

#[test]
fn current_follows_the_cache() {
    let dir = tempfile::tempdir().unwrap();
    set_cache_dir(dir.path().into());
    assert_eq!(current(), bundled());
    let mut index = (*bundled()).clone();
    index.plugins.retain(|p| p.bundled);
    let file = cache_file(dir.path());
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, serde_json::to_string(&index).unwrap()).unwrap();
    assert_eq!(*current(), index);
    std::fs::write(&file, "{ not json").unwrap();
    // A broken cache falls back to the snapshot (mtime may tick at coarse resolution).
    let later = SystemTime::now() + std::time::Duration::from_secs(5);
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(later)
        .unwrap();
    assert_eq!(current(), bundled());
}
