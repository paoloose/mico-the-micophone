//! Mico's plugin registry.
//!
//! Every plugin is a folder `plugins/<id>/` in Mico's repository with a reviewed
//! `plugin.toml` ([`Manifest`]). CI builds or mirrors the binaries to the `plugins` GitHub
//! release and publishes an [`Index`] next to them. Clients read the index cached by
//! `mico plugin`, or the snapshot compiled into this build when there is none.

mod manifest;
mod validate;

use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::SystemTime;

use mico_ipc::fx::PluginPick;
use serde::{Deserialize, Serialize};

pub use manifest::{Artifact, CATEGORIES, Kind, Manifest, SCHEMA, Source};

/// Where Mico hosts plugin binaries and the index: a GitHub release tagged `plugins`.
pub const RELEASE_BASE: &str =
    "https://github.com/paoloose/mico-the-micophone/releases/download/plugins/";
/// The published index.
pub const INDEX_URL: &str =
    "https://github.com/paoloose/mico-the-micophone/releases/download/plugins/index.json";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

/// The published registry, as clients read it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Index {
    pub schema: u32,
    /// The oldest Mico that can install everything listed.
    pub min_mico: String,
    /// When CI built it (RFC 3339); empty for the bundled snapshot.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub generated_at: String,
    pub plugins: Vec<PluginPick>,
}

impl Index {
    /// Builds and validates an index from manifests.
    pub fn from_manifests(manifests: &[Manifest]) -> Result<Self, Error> {
        for m in manifests {
            validate::manifest(m)?;
        }
        let mut plugins: Vec<_> = manifests.iter().map(Manifest::to_pick).collect();
        // Bundled plugins first, then by name: the order the picker and website show.
        plugins.sort_by(|a, b| {
            b.bundled
                .cmp(&a.bundled)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        let index = Self {
            schema: SCHEMA,
            min_mico: env!("CARGO_PKG_VERSION").into(),
            generated_at: String::new(),
            plugins,
        };
        index.validate()?;
        Ok(index)
    }

    /// Parses and validates a published index.
    pub fn parse(json: &str) -> Result<Self, Error> {
        let index: Self = serde_json::from_str(json).map_err(|e| Error(e.to_string()))?;
        index.validate()?;
        Ok(index)
    }

    pub fn validate(&self) -> Result<(), Error> {
        if self.schema != SCHEMA {
            return Err(Error(format!(
                "unsupported registry schema {} (this Mico reads {SCHEMA})",
                self.schema
            )));
        }
        validate::picks(&self.plugins)
    }

    pub fn get(&self, id: &str) -> Option<&PluginPick> {
        self.plugins.iter().find(|p| p.id == id)
    }
}

/// Reads every `plugins/*/plugin.toml` under `dir`, checking each folder.
pub fn load_dir(dir: &Path) -> Result<Vec<Manifest>, Error> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| Error(format!("{}: {e}", dir.display())))?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    let mut manifests = Vec::new();
    for d in dirs {
        if d.join("plugin.toml").is_file() {
            manifests.push(Manifest::load(&d)?);
        } else if d.join("Cargo.toml").is_file() {
            return Err(Error(format!(
                "{}: a plugin crate needs a plugin.toml",
                d.display()
            )));
        }
    }
    Ok(manifests)
}

const BUNDLED_SOURCES: &[(&str, &str)] = include!(concat!(env!("OUT_DIR"), "/bundled.rs"));

static BUNDLED: LazyLock<Arc<Index>> = LazyLock::new(|| {
    let manifests: Vec<_> = BUNDLED_SOURCES
        .iter()
        .map(|(dir, src)| {
            let m = Manifest::parse(src).unwrap_or_else(|e| panic!("plugins/{dir}: {e}"));
            assert_eq!(&m.id, dir, "plugins/{dir}: folder and id differ");
            m
        })
        .collect();
    Arc::new(Index::from_manifests(&manifests).expect("valid bundled registry"))
});

/// The registry as it was when this Mico was built.
pub fn bundled() -> Arc<Index> {
    BUNDLED.clone()
}

/// Where `mico plugin` caches the published index, under Mico's cache directory.
pub fn cache_file(cache_dir: &Path) -> PathBuf {
    cache_dir.join("registry").join("index.json")
}

static CACHE_DIR: OnceLock<PathBuf> = OnceLock::new();
static CURRENT: Mutex<Option<(SystemTime, Arc<Index>)>> = Mutex::new(None);

/// Lets [`current`] read the index cached under `cache_dir`. Set once, at startup.
pub fn set_cache_dir(cache_dir: PathBuf) {
    let _ = CACHE_DIR.set(cache_dir);
}

/// The newest valid registry: the cached published index, or the bundled snapshot.
/// Re-reads the cache when `mico plugin` has refreshed it.
pub fn current() -> Arc<Index> {
    let Some(file) = CACHE_DIR.get().map(|d| cache_file(d)) else {
        return bundled();
    };
    let Some(modified) = std::fs::metadata(&file).and_then(|m| m.modified()).ok() else {
        return bundled();
    };
    let mut current = CURRENT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, index)) = &*current
        && *at == modified
    {
        return index.clone();
    }
    let index = std::fs::read_to_string(&file)
        .ok()
        .and_then(|json| Index::parse(&json).ok())
        .map(Arc::new)
        .unwrap_or_else(bundled);
    *current = Some((modified, index.clone()));
    index
}

#[cfg(test)]
mod tests;
