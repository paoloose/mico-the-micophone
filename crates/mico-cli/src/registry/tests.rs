use std::io::Write;

use super::*;

fn zip_with(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    let mut zip = zip::ZipWriter::new(&mut out);
    for (name, data) in files {
        zip.start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap();
    out.into_inner()
}

fn tar_gz_with(files: &[(&str, &[u8])]) -> Vec<u8> {
    let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut tar = tar::Builder::new(gz);
    for (name, data) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, name, *data).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

fn download(
    url: String,
    bytes: &[u8],
    archive: Archive,
    path: &str,
    files: &[&str],
) -> PluginDownload {
    PluginDownload {
        platform: PluginDownload::THIS_PLATFORM.into(),
        url,
        upstream: None,
        sha256: sha256(bytes),
        archive,
        path: path.into(),
        files: files.iter().map(|f| f.to_string()).collect(),
    }
}

fn file_url(dir: &Path, name: &str, bytes: &[u8]) -> String {
    let path = dir.join(name);
    fs::write(&path, bytes).unwrap();
    format!("file://{}", path.display())
}

#[test]
fn extracts_only_the_reviewed_bundle_members() {
    let tmp = tempfile::tempdir().unwrap();
    let bytes = zip_with(&[
        ("pkg/x.lv2/manifest.ttl", b"m"),
        ("pkg/x.lv2/x.so", b"so"),
        ("pkg/x.lv2/extra.sh", b"#!/bin/sh"),
        ("pkg/other.so", b"o"),
    ]);
    let d = download(
        String::new(),
        &bytes,
        Archive::Zip,
        "pkg/x.lv2",
        &["manifest.ttl", "x.so"],
    );
    let artifact = unpack(&bytes, &d, tmp.path()).unwrap();
    assert_eq!(artifact, tmp.path().join("x.lv2"));
    assert_eq!(fs::read(artifact.join("x.so")).unwrap(), b"so");
    assert!(!artifact.join("extra.sh").exists());
    assert!(!tmp.path().join("other.so").exists());

    let missing = download(
        String::new(),
        &bytes,
        Archive::Zip,
        "pkg/x.lv2",
        &["manifest.ttl", "y.so"],
    );
    let error = unpack(&bytes, &missing, &tmp.path().join("again")).unwrap_err();
    assert!(error.to_string().contains("not in the archive"), "{error}");
}

#[test]
fn reads_tar_gz_and_bare_files() {
    let tmp = tempfile::tempdir().unwrap();
    let bytes = tar_gz_with(&[("./dist/README", b"r"), ("./dist/fx.clap", b"clap")]);
    let d = download(String::new(), &bytes, Archive::TarGz, "dist/fx.clap", &[]);
    let artifact = unpack(&bytes, &d, tmp.path()).unwrap();
    assert_eq!(fs::read(&artifact).unwrap(), b"clap");

    let bare = download(String::new(), b"ladspa", Archive::None, "libfx.so", &[]);
    let dir = tmp.path().join("bare");
    fs::create_dir(&dir).unwrap();
    assert_eq!(
        fs::read(unpack(b"ladspa", &bare, &dir).unwrap()).unwrap(),
        b"ladspa"
    );
}

#[test]
fn refuses_changed_bytes_and_falls_back_to_the_identical_upstream() {
    let tmp = tempfile::tempdir().unwrap();
    let good = b"reviewed build";
    let mut d = download(
        file_url(tmp.path(), "changed", b"tampered"),
        good,
        Archive::None,
        "a.so",
        &[],
    );
    let error = fetch_verified(&d).unwrap_err();
    assert!(error.to_string().contains("SHA-256 mismatch"), "{error}");

    d.url = format!("file://{}", tmp.path().join("missing").display());
    d.upstream = Some(file_url(tmp.path(), "upstream", good));
    assert_eq!(fetch_verified(&d).unwrap(), good);
}

#[test]
fn installs_records_and_compares_versions() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, state) = (tmp.path().join("plugins"), tmp.path().join("state"));
    let bytes = zip_with(&[("linux/libfx.so", b"fx")]);
    let mut pick = mico_registry::bundled()
        .get("rnnoise-ladspa")
        .unwrap()
        .clone();
    pick.downloads = vec![download(
        file_url(tmp.path(), "fx.zip", &bytes),
        &bytes,
        Archive::Zip,
        "linux/libfx.so",
        &[],
    )];
    let index = mico_registry::bundled();
    let installed = install(&root, &state, &index, &pick).unwrap();
    assert_eq!(installed, root.join("libfx.so"));
    let record = &Installed::load(&state).plugins["rnnoise-ladspa"];
    assert_eq!(record.artifact, "libfx.so");
    assert_eq!(record.version, pick.tested_version);

    let bundled = index.plugins.iter().find(|p| p.bundled).unwrap();
    assert!(install(&root, &state, &index, bundled).is_err());

    assert!(newer("1.10", "1.9.2"));
    assert!(!newer("1.22", "1.22"));
}
