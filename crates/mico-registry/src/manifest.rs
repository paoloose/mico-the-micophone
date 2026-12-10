//! `plugins/<id>/plugin.toml`, the reviewed source of every registry entry.

use std::path::Path;

use mico_ipc::fx::{Archive, PluginDownload, PluginPick, PluginPreset, PluginSource};
use serde::{Deserialize, Serialize};

use crate::{Error, RELEASE_BASE};

/// The manifest schema this Mico reads.
pub const SCHEMA: u32 = 2;

/// Categories a plugin can be listed under.
pub const CATEGORIES: [&str; 9] = [
    "noise",
    "gate",
    "dynamics",
    "eq",
    "time",
    "modulation",
    "pitch",
    "instrument",
    "utility",
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub schema: u32,
    pub id: String,
    pub name: String,
    /// `clap:…`, `lv2:…`, `ladspa:…` or `vst3:…`, as `mico plugins --json` prints it.
    pub reference: String,
    pub publisher: String,
    pub summary: String,
    pub category: String,
    /// The reviewed upstream version.
    pub version: String,
    pub license: String,
    pub homepage: String,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Shown on the website's home page.
    #[serde(default)]
    pub featured: bool,
    /// Ships inside every Mico package.
    #[serde(default)]
    pub bundled: bool,
    pub source: Source,
    /// Mirrored builds, at most one per platform.
    #[serde(default)]
    pub artifacts: Vec<Artifact>,
    /// Release pages, package links and package commands.
    #[serde(default)]
    pub links: Vec<PluginSource>,
    #[serde(default)]
    pub presets: Vec<PluginPreset>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub kind: Kind,
    /// For `crate`: the Cargo package in this folder.
    #[serde(default, rename = "crate", skip_serializing_if = "Option::is_none")]
    pub crate_name: Option<String>,
    /// For `crate`: the platforms Mico's CI builds it for.
    #[serde(default)]
    pub platforms: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// Source in this folder, built by Mico's CI.
    Crate,
    /// A publisher's build, copied byte for byte to Mico's `plugins` release.
    Mirror,
    /// Not redistributable: installed from a package manager or the publisher's site.
    External,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Crate => "crate",
            Kind::Mirror => "mirror",
            Kind::External => "external",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Artifact {
    pub platform: String,
    /// The publisher's download.
    pub upstream: String,
    /// The file name on Mico's `plugins` release. Never reused for different bytes.
    pub asset: String,
    pub sha256: String,
    #[serde(default)]
    pub archive: Archive,
    /// The plugin inside the archive (the file itself for `archive = "none"`).
    pub path: String,
    /// For an LV2 bundle: its files, relative to the bundle.
    #[serde(default)]
    pub files: Vec<String>,
}

impl Manifest {
    pub fn parse(source: &str) -> Result<Self, Error> {
        let manifest: Self = toml::from_str(source).map_err(|e| Error(e.message().into()))?;
        if manifest.schema != SCHEMA {
            return Err(Error(format!(
                "{}: unsupported schema {} (this Mico reads {SCHEMA})",
                manifest.id, manifest.schema
            )));
        }
        Ok(manifest)
    }

    /// Reads `<dir>/plugin.toml` and checks the folder around it.
    pub fn load(dir: &Path) -> Result<Self, Error> {
        let at = |e: std::io::Error| Error(format!("{}: {e}", dir.display()));
        let manifest = Self::parse(&std::fs::read_to_string(dir.join("plugin.toml")).map_err(at)?)
            .map_err(|e| Error(format!("{}: {}", dir.display(), e.0)))?;
        let folder = dir.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        if folder != manifest.id {
            return Err(Error(format!(
                "plugins/{folder}: the folder must be named after the id '{}'",
                manifest.id
            )));
        }
        if !dir.join("README.md").is_file() {
            return Err(Error(format!("plugins/{folder}: missing README.md")));
        }
        if manifest.source.kind == Kind::Mirror && !dir.join("LICENSE").is_file() {
            return Err(Error(format!(
                "plugins/{folder}: a mirrored plugin ships its LICENSE"
            )));
        }
        if manifest.source.kind == Kind::Crate && !dir.join("Cargo.toml").is_file() {
            return Err(Error(format!(
                "plugins/{folder}: a crate plugin needs its Cargo.toml"
            )));
        }
        Ok(manifest)
    }

    /// The entry as Mico's clients see it, downloading from Mico's release first.
    pub fn to_pick(&self) -> PluginPick {
        PluginPick {
            id: self.id.clone(),
            reference: self.reference.clone(),
            name: self.name.clone(),
            publisher: self.publisher.clone(),
            description: self.summary.clone(),
            tested_version: self.version.clone(),
            bundled: self.bundled,
            kind: self.source.kind.as_str().into(),
            category: self.category.clone(),
            license: self.license.clone(),
            homepage: self.homepage.clone(),
            tags: self.tags.clone(),
            featured: self.featured,
            sources: self.links.clone(),
            downloads: self
                .artifacts
                .iter()
                .map(|a| PluginDownload {
                    platform: a.platform.clone(),
                    url: format!("{RELEASE_BASE}{}", a.asset),
                    upstream: Some(a.upstream.clone()),
                    sha256: a.sha256.to_ascii_lowercase(),
                    archive: a.archive,
                    path: a.path.clone(),
                    files: a.files.clone(),
                })
                .collect(),
            presets: self.presets.clone(),
        }
    }
}
