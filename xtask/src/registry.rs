//! `cargo xtask registry …`: checks `plugins/`, stages release assets and writes the index.
//!
//! - `check [--upstream] [--published FILE]` validates every `plugins/<id>/` folder. With
//!   `--upstream` it downloads each mirrored artifact and checks its SHA-256. With
//!   `--published` it refuses to give a published asset name different bytes.
//! - `mirror DIR` downloads every mirrored artifact into `DIR` under its asset name.
//! - `build-crates DIR PLATFORM` builds the crate plugins that are not bundled with Mico, for
//!   this host's PLATFORM, into `DIR/<id>-<version>-<platform>.clap`.
//! - `index OUT [--assets DIR]` writes the index. Crate plugins that are not bundled take their
//!   downloads from `DIR/<id>-<version>-<platform>.clap`, built by CI.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use mico_ipc::fx::{Archive, PluginDownload};
use mico_registry::{Index, Kind, Manifest, RELEASE_BASE};
use sha2::{Digest, Sha256};

fn plugins_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../plugins")
}

pub fn run(args: &[std::ffi::OsString]) -> Result<()> {
    let args: Vec<&str> = args
        .iter()
        .map(|a| a.to_str().context("non-UTF-8 argument"))
        .collect::<Result<_>>()?;
    let manifests = mico_registry::load_dir(&plugins_dir())?;
    let index = Index::from_manifests(&manifests)?;
    match args.as_slice() {
        ["check", flags @ ..] => {
            let mut flags = flags.iter();
            while let Some(flag) = flags.next() {
                match *flag {
                    "--upstream" => verify_upstream(&manifests)?,
                    "--published" => {
                        let file = flags.next().context("--published needs a file")?;
                        let published = Index::parse(&std::fs::read_to_string(file)?)?;
                        compare_published(&published, &index)?;
                    }
                    other => bail!("unknown flag {other}"),
                }
            }
            check_crates(&manifests)?;
            println!(
                "Validated {} plugins ({} bundled).",
                index.plugins.len(),
                index.plugins.iter().filter(|p| p.bundled).count()
            );
        }
        ["mirror", dir] => mirror(&manifests, Path::new(dir))?,
        ["build-crates", dir, platform] => build_crates(&manifests, Path::new(dir), platform)?,
        ["index", out, rest @ ..] => {
            let assets = match rest {
                [] => None,
                ["--assets", dir] => Some(Path::new(*dir)),
                _ => bail!("usage: registry index OUT [--assets DIR]"),
            };
            let mut index = index;
            add_crate_downloads(&manifests, &mut index, assets)?;
            index.generated_at = std::env::var("GENERATED_AT").unwrap_or_default();
            index.validate()?;
            let out = Path::new(out);
            if let Some(parent) = out.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(out, format!("{}\n", serde_json::to_string_pretty(&index)?))?;
            println!(
                "Wrote {} with {} plugins.",
                out.display(),
                index.plugins.len()
            );
        }
        _ => bail!(
            "usage: cargo xtask registry check [--upstream] [--published FILE] | mirror DIR | build-crates DIR PLATFORM | index OUT [--assets DIR]"
        ),
    }
    Ok(())
}

/// Every crate plugin is a workspace member that `xtask build` knows how to package.
fn check_crates(manifests: &[Manifest]) -> Result<()> {
    for m in manifests.iter().filter(|m| m.source.kind == Kind::Crate) {
        let name = m.source.crate_name.as_deref().unwrap_or_default();
        let cargo = std::fs::read_to_string(plugins_dir().join(&m.id).join("Cargo.toml"))?;
        ensure!(
            cargo.contains(&format!("name = \"{name}\"")),
            "plugins/{}: Cargo.toml does not define package {name}",
            m.id
        );
        ensure!(
            crate::build::packages().contains(&name),
            "plugins/{}: add {name} to xtask's PLUGINS table so releases build it",
            m.id
        );
    }
    Ok(())
}

/// A published asset name keeps its bytes forever; new bytes need a new version.
fn compare_published(published: &Index, next: &Index) -> Result<()> {
    let old: HashMap<&str, &str> = published
        .plugins
        .iter()
        .flat_map(|p| &p.downloads)
        .map(|d| (d.url.as_str(), d.sha256.as_str()))
        .collect();
    for d in next.plugins.iter().flat_map(|p| &p.downloads) {
        if let Some(sha) = old.get(d.url.as_str()) {
            ensure!(
                sha.eq_ignore_ascii_case(&d.sha256),
                "{} was published with other bytes; bump the plugin's version",
                d.url
            );
        }
    }
    Ok(())
}

fn sha256_file(path: &Path) -> Result<String> {
    let bytes = std::fs::read(path).with_context(|| path.display().to_string())?;
    Ok(Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

fn download(url: &str, to: &Path) -> Result<()> {
    let status = Command::new("curl")
        .args([
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--proto",
            "=https",
        ])
        .args(["--retry", "3", "--output"])
        .arg(to)
        .arg(url)
        .status()
        .context("run curl")?;
    ensure!(status.success(), "download of {url} failed");
    Ok(())
}

fn verify_upstream(manifests: &[Manifest]) -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("mico-registry-{}", std::process::id()));
    std::fs::create_dir_all(&tmp)?;
    let result = mirror(manifests, &tmp);
    let _ = std::fs::remove_dir_all(&tmp);
    result
}

/// Downloads each mirrored artifact once per upstream URL and checks it.
fn mirror(manifests: &[Manifest], dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let mut fetched: HashMap<String, PathBuf> = HashMap::new();
    for m in manifests {
        for a in &m.artifacts {
            let source = match fetched.get(&a.upstream) {
                Some(path) => path.clone(),
                None => {
                    let path = dir.join(format!(".upstream-{}", fetched.len()));
                    download(&a.upstream, &path)?;
                    fetched.insert(a.upstream.clone(), path.clone());
                    path
                }
            };
            let sha = sha256_file(&source)?;
            ensure!(
                sha.eq_ignore_ascii_case(&a.sha256),
                "{}: {} has SHA-256 {sha}, the manifest says {}",
                m.id,
                a.upstream,
                a.sha256
            );
            std::fs::copy(&source, dir.join(&a.asset))?;
            println!("{} {}", a.sha256, a.asset);
        }
    }
    for path in fetched.values() {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

/// Crate plugins outside the app are downloaded from what CI built for each platform.
fn add_crate_downloads(
    manifests: &[Manifest],
    index: &mut Index,
    assets: Option<&Path>,
) -> Result<()> {
    for m in manifests
        .iter()
        .filter(|m| m.source.kind == Kind::Crate && !m.bundled)
    {
        let Some(dir) = assets else {
            bail!("{} is built by CI: pass --assets DIR", m.id);
        };
        let pick = index
            .plugins
            .iter_mut()
            .find(|p| p.id == m.id)
            .expect("indexed manifest");
        for platform in &m.source.platforms {
            let asset = format!("{}-{}-{platform}.clap", m.id, m.version);
            let path = dir.join(&asset);
            ensure!(path.is_file(), "missing CI build {}", path.display());
            let install_name = format!("{}.clap", m.id);
            pick.downloads.push(PluginDownload {
                platform: platform.clone(),
                url: format!("{RELEASE_BASE}{asset}"),
                upstream: None,
                sha256: sha256_file(&path)?,
                archive: Archive::None,
                path: install_name,
                files: vec![],
            });
        }
    }
    Ok(())
}

/// Builds each downloadable crate plugin for this host as a single `.clap` file.
fn build_crates(manifests: &[Manifest], dir: &Path, platform: &str) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let workspace = plugins_dir().join("..");
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(std::path::absolute)
        .transpose()?
        .unwrap_or_else(|| workspace.join("target"));
    for m in manifests.iter().filter(|m| {
        m.source.kind == Kind::Crate
            && !m.bundled
            && m.source.platforms.iter().any(|p| p == platform)
    }) {
        let name = m.source.crate_name.as_deref().unwrap_or_default();
        let status = Command::new(env!("CARGO"))
            .current_dir(&workspace)
            .args(["build", "--locked", "--release", "-p", name, "--target-dir"])
            .arg(&target)
            .status()?;
        ensure!(status.success(), "building {name} failed");
        let lib = crate::build::library(&format!("lib{}", name.replace('-', "_")));
        let asset = dir.join(format!("{}-{}-{platform}.clap", m.id, m.version));
        std::fs::copy(target.join("release").join(lib), &asset)?;
        println!("{}", asset.display());
    }
    Ok(())
}
