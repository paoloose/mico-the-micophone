//! Effects: installed plugins, their controls, and the effects inserted on the microphone.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Plugin format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginFormat {
    Clap,
    Lv2,
    Ladspa,
    Vst3,
}

impl PluginFormat {
    pub fn prefix(self) -> &'static str {
        match self {
            PluginFormat::Clap => "clap",
            PluginFormat::Lv2 => "lv2",
            PluginFormat::Ladspa => "ladspa",
            PluginFormat::Vst3 => "vst3",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            PluginFormat::Clap => "CLAP",
            PluginFormat::Lv2 => "LV2",
            PluginFormat::Ladspa => "LADSPA",
            PluginFormat::Vst3 => "VST3",
        }
    }
}

/// What kind of value a control holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParamKind {
    #[default]
    Float,
    Int,
    Toggle,
    /// Integer index into `choices`.
    Enum,
}

/// A richer way to draw a control than a plain slider.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Widget {
    /// A level bar with a draggable threshold (in dB). The bar shows the level measured at
    /// the effect's input.
    Threshold,
}

/// One input control of a plugin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParamInfo {
    /// Stable key: the CLAP param id, the LV2 port symbol, or the LADSPA port index.
    pub key: String,
    pub name: String,
    pub min: f32,
    pub max: f32,
    pub default: f32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub unit: String,
    #[serde(default)]
    pub kind: ParamKind,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub widget: Option<Widget>,
    /// Logarithmic scale (frequencies, times).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub log: bool,
    /// The end of the slider when the useful range is much smaller than the allowed one
    /// (a delay time): dragging stays there, a typed value may go up to `max`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slider_max: Option<f32>,
}

/// A read-only value a plugin reports (LV2 / LADSPA output control ports).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeterInfo {
    pub key: String,
    pub name: String,
    pub min: f32,
    pub max: f32,
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

/// An installed plugin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginInfo {
    /// `clap:<id>`, `lv2:<uri>` or `ladspa:<unique id>`.
    pub reference: String,
    pub format: PluginFormat,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub vendor: String,
    /// File or bundle the plugin comes from.
    pub path: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub note_input: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub native_editor: bool,
    pub audio_inputs: u32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub sidechain_inputs: u32,
    pub audio_outputs: u32,
    pub params: Vec<ParamInfo>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub meters: Vec<MeterInfo>,
    /// Why Mico cannot run this plugin, if it cannot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsupported: Option<String>,
}

impl PluginInfo {
    pub fn param(&self, key: &str) -> Option<&ParamInfo> {
        self.params.iter().find(|p| p.key == key)
    }
}

/// A reviewed entry in Mico's plugin registry (`plugins/<id>/plugin.toml`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginPick {
    #[serde(default)]
    pub id: String,
    pub reference: String,
    pub name: String,
    pub publisher: String,
    pub description: String,
    pub tested_version: String,
    #[serde(default)]
    pub bundled: bool,
    /// Where it comes from: `crate` (built by Mico), `mirror` (an upstream build hosted on
    /// Mico's releases) or `external` (installed by the user's package manager).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub category: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub license: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub homepage: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub featured: bool,
    #[serde(default)]
    pub sources: Vec<PluginSource>,
    /// Reviewed downloads, at most one per platform.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub downloads: Vec<PluginDownload>,
    #[serde(default)]
    pub presets: Vec<PluginPreset>,
}

impl PluginPick {
    /// The reviewed download for the platform this runs on.
    pub fn download(&self) -> Option<&PluginDownload> {
        self.downloads
            .iter()
            .find(|d| d.platform == PluginDownload::THIS_PLATFORM)
    }
}

/// A reviewed archive for one platform. Only the named artifact and bundle members are
/// installed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginDownload {
    /// One of [`PluginDownload::PLATFORMS`].
    pub platform: String,
    /// Where Mico hosts it (its GitHub release).
    pub url: String,
    /// The publisher's original, byte-identical to `url`; tried when `url` is unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Archive::is_zip")]
    pub archive: Archive,
    pub path: String,
    #[serde(default)]
    pub files: Vec<String>,
}

/// How a download is packed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Archive {
    #[default]
    #[serde(rename = "zip")]
    Zip,
    #[serde(rename = "tar.gz")]
    TarGz,
    /// The download is the artifact itself (a `.so`, `.dll`, `.dylib` or `.clap` file).
    #[serde(rename = "none")]
    None,
}

impl Archive {
    pub fn is_zip(&self) -> bool {
        *self == Archive::Zip
    }
}

impl PluginDownload {
    /// Platforms a download can be for: x86-64 Linux, macOS (universal binaries), and x86-64
    /// and ARM64 Windows.
    pub const PLATFORMS: [&str; 4] = ["linux-x86_64", "macos", "windows-x86_64", "windows-arm64"];
    /// The platform this build runs on ("other" matches no download).
    pub const THIS_PLATFORM: &str = if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "linux-x86_64"
    } else if cfg!(all(windows, target_arch = "x86_64")) {
        "windows-x86_64"
    } else if cfg!(all(windows, target_arch = "aarch64")) {
        "windows-arm64"
    } else {
        "other"
    };
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginSource {
    pub label: String,
    pub url: String,
    /// A command that installs it, such as a distribution package.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

impl PluginSource {
    /// URLs are handed off to the desktop browser only after a user clicks.
    pub fn https_url(&self) -> Option<url::Url> {
        https_url(&self.url)
    }
}

pub fn https_url(raw: &str) -> Option<url::Url> {
    if !raw.starts_with("https://")
        || raw.contains('\\')
        || raw.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let url = url::Url::parse(raw).ok()?;
    (url.domain().is_some() && url.username().is_empty() && url.password().is_none()).then_some(url)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginPreset {
    pub id: String,
    pub name: String,
    pub values: BTreeMap<String, f32>,
}

/// Health of an inserted effect.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum EffectStatus {
    Starting,
    Running,
    /// The effects process stopped; it is being restarted. Your mic passes through unprocessed.
    Restarting,
    /// The effect was turned off after it failed.
    Failed {
        reason: String,
    },
    /// The plugin is not installed (any more).
    Missing,
}

/// One effect on the microphone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EffectInfo {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub note_input: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub native_editor: bool,
    /// Stable id of this instance.
    pub id: String,
    pub plugin: String,
    pub name: String,
    pub enabled: bool,
    pub status: EffectStatus,
    /// Notes the instrument holds now (MIDI pitches): played and not yet released, by any
    /// client or Keyboard. A note whose sound has ended is released.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held_notes: Vec<u8>,
    /// Controls with their current values.
    pub params: Vec<ParamInfo>,
    pub values: Vec<f32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub meters: Vec<MeterInfo>,
}

/// Live readings of one effect, sent with the meters.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct EffectMeters {
    pub id: String,
    /// Level at the effect's input, dBFS (`null` = silence).
    #[serde(with = "crate::db_or_null")]
    pub input_rms: f32,
    #[serde(with = "crate::db_or_null")]
    pub input_peak: f32,
    /// Level leaving this effect slot, after applying bypass and the crossfade.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<crate::MeterPair>,
    /// Values of the plugin's meters, in the order of [`EffectInfo::meters`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub meters: Vec<f32>,
}
