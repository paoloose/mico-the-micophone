//! Installs plugins from Mico's registry: the index and binaries on Mico's `plugins` GitHub
//! release. Everything runs in this binary (HTTPS, SHA-256, zip and tar.gz), so no tools or
//! runtimes are needed on the user's system.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail, ensure};
use mico_ipc::PluginPick;
use mico_ipc::fx::{Archive, PluginDownload};
use mico_registry::Index;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Largest download Mico accepts.
const MAX_DOWNLOAD: u64 = 64 * 1024 * 1024;
/// How long a fetched index is used before asking GitHub again.
const FRESH: Duration = Duration::from_secs(60 * 60);

/// Where the index comes from: `MICO_REGISTRY_URL` (https:// or file://) or Mico's release.
fn index_url() -> String {
    std::env::var("MICO_REGISTRY_URL").unwrap_or_else(|_| mico_registry::INDEX_URL.into())
}

/// `MICO_REGISTRY_MIRROR` replaces Mico's release URL in downloads (https:// or file://), for
/// mirrors and tests.
fn resolve(url: &str) -> String {
    match std::env::var("MICO_REGISTRY_MIRROR") {
        Ok(base) => match url.strip_prefix(mico_registry::RELEASE_BASE) {
            Some(asset) => format!("{}/{asset}", base.trim_end_matches('/')),
            None => url.into(),
        },
        Err(_) => url.into(),
    }
}

pub struct Options {
    pub offline: bool,
    pub refresh: bool,
}

/// Which index a command used.
pub enum Origin {
    Fetched,
    Cached,
    Bundled,
}

/// The index to act on: a fresh cache, a new download, a stale cache when GitHub cannot be
/// reached, or the snapshot compiled into Mico.
pub fn index(cache_dir: &Path, opts: &Options) -> (Arc<Index>, Origin) {
    if opts.offline {
        return (mico_registry::bundled(), Origin::Bundled);
    }
    let file = mico_registry::cache_file(cache_dir);
    let cached = || {
        fs::read_to_string(&file)
            .ok()
            .and_then(|json| Index::parse(&json).ok())
    };
    let age = fs::metadata(&file)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok());
    if !opts.refresh
        && age.is_some_and(|a| a < FRESH)
        && let Some(index) = cached()
    {
        return (Arc::new(index), Origin::Cached);
    }
    match fetch_index(&file) {
        Ok(index) => (Arc::new(index), Origin::Fetched),
        Err(e) => {
            eprintln!("mico: cannot refresh the plugin registry ({e:#})");
            match cached() {
                Some(index) => {
                    eprintln!("mico: using the copy fetched before");
                    (Arc::new(index), Origin::Cached)
                }
                None => (mico_registry::bundled(), Origin::Bundled),
            }
        }
    }
}

fn agent() -> ureq::Agent {
    let builder = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout(Duration::from_secs(180))
        .https_only(true)
        .user_agent(concat!("mico/", env!("CARGO_PKG_VERSION")));
    // Windows and macOS: the system's TLS and certificate store (no C toolchain needed to
    // build); Linux: rustls with the Mozilla roots.
    #[cfg(not(target_os = "linux"))]
    let builder = match native_tls::TlsConnector::new() {
        Ok(tls) => builder.tls_connector(std::sync::Arc::new(tls)),
        Err(_) => builder,
    };
    builder.build()
}

/// GET with 4xx and 5xx answers as values rather than errors.
fn get(request: ureq::Request) -> Result<ureq::Response> {
    match request.call() {
        Ok(response) | Err(ureq::Error::Status(_, response)) => Ok(response),
        Err(e) => Err(e.into()),
    }
}

/// Fetches and validates the index, keeping its ETag to make the next check cheap.
fn fetch_index(file: &Path) -> Result<Index> {
    let url = index_url();
    let etag_file = file.with_extension("etag");
    let body = if let Some(path) = url.strip_prefix("file://") {
        fs::read_to_string(path).with_context(|| format!("read {path}"))?
    } else {
        let mut request = agent().get(&url);
        if file.exists()
            && let Ok(etag) = fs::read_to_string(&etag_file)
        {
            request = request.set("If-None-Match", etag.trim());
        }
        let response = get(request).with_context(|| format!("GET {url}"))?;
        match response.status() {
            304 => {
                let index = Index::parse(&fs::read_to_string(file)?)?;
                // Fresh again for the next hour.
                fs::File::options()
                    .append(true)
                    .open(file)?
                    .set_modified(SystemTime::now())?;
                return Ok(index);
            }
            200 => {}
            status => bail!("GET {url}: HTTP {status}"),
        }
        let etag = response.header("etag").map(str::to_owned);
        let mut body = String::new();
        response
            .into_reader()
            .take(MAX_DOWNLOAD)
            .read_to_string(&mut body)?;
        if let Some(etag) = etag {
            let _ = fs::create_dir_all(file.parent().context("cache path")?);
            let _ = fs::write(&etag_file, etag);
        }
        body
    };
    let index = Index::parse(&body)?;
    let dir = file.parent().context("cache path")?;
    fs::create_dir_all(dir)?;
    let tmp = tempfile::NamedTempFile::new_in(dir)?;
    fs::write(tmp.path(), &body)?;
    tmp.persist(file)?;
    Ok(index)
}

/// Compares dotted versions numerically ("0.10.0" > "0.9.1").
pub fn newer(a: &str, b: &str) -> bool {
    let parse = |v: &str| -> Vec<u64> { v.split('.').map(|p| p.parse().unwrap_or(0)).collect() };
    parse(a) > parse(b)
}

/// What `mico plugin install` installed, so update and remove work by id.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Installed {
    #[serde(default)]
    pub plugins: BTreeMap<String, Record>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub version: String,
    pub sha256: String,
    /// The file or bundle name in the plugin directory.
    pub artifact: String,
}

impl Installed {
    pub fn file(state_dir: &Path) -> PathBuf {
        state_dir.join("registry-installed.toml")
    }

    pub fn load(state_dir: &Path) -> Self {
        fs::read_to_string(Self::file(state_dir))
            .ok()
            .and_then(|s| toml::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, state_dir: &Path) -> Result<()> {
        fs::create_dir_all(state_dir)?;
        let tmp = tempfile::NamedTempFile::new_in(state_dir)?;
        fs::write(tmp.path(), toml::to_string(self)?)?;
        tmp.persist(Self::file(state_dir))?;
        Ok(())
    }
}

/// Downloads, verifies and installs the reviewed build of `pick` for this computer.
pub fn install(root: &Path, state_dir: &Path, index: &Index, pick: &PluginPick) -> Result<PathBuf> {
    if pick.bundled {
        bail!("{} ships with Mico; add it on the Patch", pick.name);
    }
    if newer(&index.min_mico, env!("CARGO_PKG_VERSION")) {
        bail!(
            "the plugin registry needs Mico {} or newer; update Mico first",
            index.min_mico
        );
    }
    let d = pick.download().with_context(|| {
        let how = pick
            .sources
            .iter()
            .map(|s| match &s.command {
                Some(c) => format!("\n  {c}"),
                None => format!("\n  {}: {}", s.label, s.url),
            })
            .collect::<String>();
        format!(
            "{} has no reviewed build for this computer. Get it from:{how}",
            pick.name
        )
    })?;
    let bytes = fetch_verified(d)?;
    let staging = tempfile::tempdir()?;
    let artifact = unpack(&bytes, d, staging.path())?;
    let installed = mico_config::plugins::install(root, &artifact)?;
    let mut record = Installed::load(state_dir);
    record.plugins.insert(
        pick.id.clone(),
        Record {
            version: pick.tested_version.clone(),
            sha256: d.sha256.clone(),
            artifact: installed
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        },
    );
    record.save(state_dir)?;
    Ok(installed)
}

/// Mico's copy first, then the publisher's identical original. Both must match the SHA-256.
fn fetch_verified(d: &PluginDownload) -> Result<Vec<u8>> {
    let mut errors = Vec::new();
    for url in std::iter::once(resolve(&d.url)).chain(d.upstream.clone()) {
        match fetch(&url) {
            Ok(bytes) if sha256(&bytes).eq_ignore_ascii_case(&d.sha256) => return Ok(bytes),
            Ok(_) => errors.push(format!("{url}: SHA-256 mismatch")),
            Err(e) => errors.push(format!("{e:#}")),
        }
    }
    bail!(
        "could not download a verified build:\n  {}",
        errors.join("\n  ")
    )
}

fn fetch(url: &str) -> Result<Vec<u8>> {
    if let Some(path) = url.strip_prefix("file://") {
        let len = fs::metadata(path)
            .with_context(|| format!("read {path}"))?
            .len();
        ensure!(len <= MAX_DOWNLOAD, "{url} is larger than 64 MiB");
        return Ok(fs::read(path)?);
    }
    let response = get(agent().get(url)).with_context(|| format!("GET {url}"))?;
    let status = response.status();
    ensure!(status == 200, "GET {url}: HTTP {status}");
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take(MAX_DOWNLOAD + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("GET {url}"))?;
    ensure!(
        bytes.len() as u64 <= MAX_DOWNLOAD,
        "{url} is larger than 64 MiB"
    );
    Ok(bytes)
}

pub fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Writes only the reviewed members into `staging` and returns the artifact path.
fn unpack(bytes: &[u8], d: &PluginDownload, staging: &Path) -> Result<PathBuf> {
    let name = Path::new(&d.path)
        .file_name()
        .context("empty artifact path")?;
    let artifact = staging.join(name);
    let mut wanted: Vec<(String, PathBuf)> = if d.files.is_empty() {
        vec![(d.path.clone(), artifact.clone())]
    } else {
        d.files
            .iter()
            .map(|f| (format!("{}/{f}", d.path), artifact.join(f)))
            .collect()
    };
    match d.archive {
        Archive::None => {
            fs::write(&artifact, bytes)?;
            wanted.clear();
        }
        Archive::Zip => {
            let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes))?;
            for (member, dest) in std::mem::take(&mut wanted) {
                let mut entry = zip
                    .by_name(&member)
                    .with_context(|| format!("{member} is not in the archive"))?;
                ensure!(entry.is_file(), "{member} is not a regular file");
                write_new(&mut entry, &dest)?;
            }
        }
        Archive::TarGz => {
            let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(bytes));
            for entry in tar.entries()? {
                let mut entry = entry?;
                let path = entry
                    .path()?
                    .to_string_lossy()
                    .trim_start_matches("./")
                    .to_owned();
                if let Some(i) = wanted.iter().position(|(m, _)| *m == path) {
                    ensure!(
                        entry.header().entry_type().is_file(),
                        "{path} is not a regular file"
                    );
                    let (_, dest) = wanted.swap_remove(i);
                    write_new(&mut entry, &dest)?;
                }
            }
        }
    }
    if let Some((member, _)) = wanted.first() {
        bail!("{member} is not in the archive");
    }
    Ok(artifact)
}

fn write_new(from: &mut impl Read, dest: &Path) -> Result<()> {
    fs::create_dir_all(dest.parent().context("member path")?)?;
    let mut file = fs::File::create_new(dest)?;
    std::io::copy(&mut from.take(MAX_DOWNLOAD), &mut file)?;
    Ok(())
}

#[cfg(test)]
mod tests;
