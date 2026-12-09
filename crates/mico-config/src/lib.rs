//! Settings (`config.toml`), the clip library (`library.toml`) and where files live.
//!
//! Only the daemon writes these files (atomically); the GUI and CLI change settings through
//! the daemon. Files carry a version number and are migrated forward on load; a file written
//! by a *newer* Mico is never overwritten.

pub mod paths;
pub mod plugins;
pub mod routing;

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub use paths::Paths;
pub use routing::{load_routing, save_routing};

/// Current version of `config.toml`.
pub const CONFIG_VERSION: u32 = 4;
/// Current version of `library.toml`.
pub const LIBRARY_VERSION: u32 = 4;

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read {path}: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("cannot write {path}: {source}")]
    Write {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{path} is not valid: {message}")]
    Parse { path: PathBuf, message: String },
    #[error(
        "{path} was written by a newer version of Mico (format {found}, this version understands up to {supported}); it will not be modified"
    )]
    TooNew {
        path: PathBuf,
        found: u32,
        supported: u32,
    },
}

// ---------------------------------------------------------------- config.toml

/// Which device to use: `"default"`, `"none"`, or a device name.
pub type DeviceSetting = String;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub config_version: u32,
    pub audio: AudioConfig,
    /// Mixer levels before routing version 2. Since config version 4 they live on the patch's
    /// nodes and cables; this is read once to migrate them and then removed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mix: Option<MixConfig>,
    pub clips: ClipsConfig,
    pub hotkeys: HotkeysConfig,
    pub effects: EffectsConfig,
    pub transport: TransportConfig,
}

/// The musical clock tempo-synced plugins follow (Mico has no play / stop: it always runs).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TransportConfig {
    pub tempo_bpm: f64,
    pub beats_per_bar: u8,
    /// The note value of a beat: 2, 4, 8 or 16.
    pub beat_unit: u8,
}

impl Default for TransportConfig {
    fn default() -> Self {
        Self {
            tempo_bpm: 120.0,
            beats_per_bar: 4,
            beat_unit: 4,
        }
    }
}

impl TransportConfig {
    /// Tempos Mico accepts.
    pub const TEMPO: std::ops::RangeInclusive<f64> = 20.0..=300.0;

    pub fn valid(&self) -> bool {
        Self::TEMPO.contains(&self.tempo_bpm)
            && (1..=16).contains(&self.beats_per_bar)
            && matches!(self.beat_unit, 2 | 4 | 8 | 16)
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            config_version: CONFIG_VERSION,
            audio: AudioConfig::default(),
            mix: None,
            clips: ClipsConfig::default(),
            hotkeys: HotkeysConfig::default(),
            effects: EffectsConfig::default(),
            transport: TransportConfig::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AudioConfig {
    /// `auto`, `pipewire` or `pulse`.
    pub backend: String,
    /// Real microphone: `default`, `none` or a device name.
    pub mic: DeviceSetting,
    /// `mono-mix`, `left` or `right`.
    pub mic_channel_mode: String,
    /// `on-demand` or `always`.
    pub mic_open: String,
    /// Where you hear clips: `default`, `none` or a device name.
    pub monitor: DeviceSetting,
    /// Processing block in frames at 48 kHz.
    pub latency_frames: u32,
    /// Name other apps show for the virtual microphone.
    pub virtual_mic_name: String,
    /// Let the virtual microphone become the system default input.
    pub make_default: bool,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            backend: "auto".into(),
            mic: "default".into(),
            mic_channel_mode: "mono-mix".into(),
            mic_open: "on-demand".into(),
            monitor: "default".into(),
            latency_frames: 256,
            virtual_mic_name: "Mico Mic".into(),
            make_default: false,
        }
    }
}

/// Levels in dB before routing version 2; `-inf` means silent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MixConfig {
    pub mic_db: f32,
    pub mic_muted: bool,
    pub clips_to_mic_db: f32,
    pub clips_to_monitor_db: f32,
    pub clips_muted: bool,
    pub mic_to_monitor_db: f32,
    pub master_db: f32,
    pub monitor_db: f32,
    pub monitor_muted: bool,
}

impl Default for MixConfig {
    fn default() -> Self {
        Self {
            mic_db: 0.0,
            mic_muted: false,
            clips_to_mic_db: -3.0,
            clips_to_monitor_db: -6.0,
            clips_muted: false,
            mic_to_monitor_db: f32::NEG_INFINITY,
            master_db: 0.0,
            monitor_db: 0.0,
            monitor_muted: false,
        }
    }
}

impl From<&MixConfig> for mico_graph::LegacyLevels {
    fn from(m: &MixConfig) -> Self {
        Self {
            mic_db: m.mic_db,
            mic_muted: m.mic_muted,
            clips_to_mic_db: m.clips_to_mic_db,
            clips_to_monitor_db: m.clips_to_monitor_db,
            clips_muted: m.clips_muted,
            mic_to_monitor_db: m.mic_to_monitor_db,
            master_db: m.master_db,
            monitor_db: m.monitor_db,
            monitor_muted: m.monitor_muted,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ClipsConfig {
    pub normalize: bool,
    pub target_lufs: f64,
    /// Simultaneous clips.
    pub max_voices: usize,
}

impl Default for ClipsConfig {
    fn default() -> Self {
        Self {
            normalize: true,
            target_lufs: -18.0,
            max_voices: 32,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HotkeysConfig {
    /// `auto`, `portal`, `x11`, `evdev` or `off`.
    pub backend: String,
    pub stop_all: Option<String>,
    pub mute_mic: Option<String>,
}

impl Default for HotkeysConfig {
    fn default() -> Self {
        Self {
            backend: "auto".into(),
            stop_all: None,
            mute_mic: None,
        }
    }
}

/// v0.1 mic effects, in processing order. Since config version 3 they live in the routing
/// graph (`routing.toml`); this is read once to migrate them and then left empty.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EffectsConfig {
    /// On your microphone, before it is mixed with the clips.
    pub mic: Vec<EffectEntry>,
}

/// One inserted effect.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EffectEntry {
    pub id: String,
    /// `clap:<id>`, `lv2:<uri>` or `ladspa:<unique id>`.
    pub plugin: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Control values by key; controls not listed keep the plugin's default.
    #[serde(default)]
    pub params: std::collections::BTreeMap<String, f32>,
}

fn yes() -> bool {
    true
}

// ---------------------------------------------------------------- library.toml

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Library {
    pub library_version: u32,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub banks: Vec<String>,
    #[serde(rename = "clip")]
    pub clips: Vec<ClipEntry>,
}

impl Default for Library {
    fn default() -> Self {
        Self {
            library_version: LIBRARY_VERSION,
            banks: Vec::new(),
            clips: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emoji: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub bank: String,

    /// Stable id (ULID).
    pub id: String,
    pub name: String,
    /// File name inside the clips directory (or an absolute path).
    pub file: String,
    #[serde(default)]
    pub gain_db: f32,
    /// `restart`, `overlap` or `toggle`.
    #[serde(default = "default_retrigger")]
    pub retrigger: String,
    /// The Soundboard node this clip plays out of.
    #[serde(default = "default_board", skip_serializing_if = "is_default_board")]
    pub board: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hotkey: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// A favorite, and its place among the favorites (lower first).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub favorite: Option<u32>,
}

fn default_retrigger() -> String {
    "overlap".into()
}

fn default_board() -> String {
    mico_graph::BOARD.into()
}

fn is_default_board(b: &String) -> bool {
    b == mico_graph::BOARD
}

impl ClipEntry {
    pub fn new(name: impl Into<String>, file: impl Into<String>) -> Self {
        Self {
            emoji: None,
            bank: String::new(),
            id: ulid::Ulid::generate().to_string(),
            name: name.into(),
            file: file.into(),
            gain_db: 0.0,
            retrigger: default_retrigger(),
            board: default_board(),
            hotkey: None,
            color: None,
            favorite: None,
        }
    }
}

impl Library {
    /// The per-clip routes this library used before version 4, as boards ([`load_library`]
    /// moved one-sided clips to the migration's boards).
    pub fn legacy_routes(&self) -> mico_graph::LegacyRoutes {
        let uses = |b: &str| self.clips.iter().any(|c| c.board == b);
        mico_graph::LegacyRoutes {
            mic_only: uses(mico_graph::BOARD_CALL_ONLY),
            monitor_only: uses(mico_graph::BOARD_PRIVATE),
        }
    }

    /// Finds a clip by id, exact name (case-insensitive) or unique name/id prefix.
    pub fn find(&self, key: &str) -> Option<&ClipEntry> {
        if let Some(c) = self.clips.iter().find(|c| c.id == key) {
            return Some(c);
        }
        if let Some(c) = self.clips.iter().find(|c| c.name.eq_ignore_ascii_case(key)) {
            return Some(c);
        }
        let lower = key.to_lowercase();
        let mut it = self.clips.iter().filter(|c| {
            c.name.to_lowercase().starts_with(&lower) || c.id.to_lowercase().starts_with(&lower)
        });
        let first = it.next()?;
        if it.next().is_some() {
            None
        } else {
            Some(first)
        }
    }

    /// A name not used by any clip, derived from `base`.
    pub fn unique_name(&self, base: &str) -> String {
        let base = if base.trim().is_empty() {
            "clip"
        } else {
            base.trim()
        };
        if !self.clips.iter().any(|c| c.name.eq_ignore_ascii_case(base)) {
            return base.to_string();
        }
        (2..)
            .map(|i| format!("{base} {i}"))
            .find(|n| !self.clips.iter().any(|c| c.name.eq_ignore_ascii_case(n)))
            .expect("infinite iterator")
    }
}

// ---------------------------------------------------------------- loading & saving

/// One migration step: rewrites a document of version N into version N + 1.
type Step = fn(&mut toml::Table);

/// Migrations of `config.toml`, index i upgrades version i to i + 1.
/// Version 0 = files written before versioning (none were released; kept as the template).
const CONFIG_STEPS: &[Step] = &[
    |_t| {},
    // 1 → 2: added [effects] (defaults to none)
    |_t| {},
    // 2 → 3: effects moved to routing.toml. The daemon migrates `effects.mic` into the graph
    // (`load_routing`) before saving, then clears it; nothing to change in the table.
    |_t| {},
    // 3 → 4: levels moved onto the patch. The daemon migrates `mix` into the graph
    // (`load_routing`) before saving, then removes it.
    |_t| {},
];
const LIBRARY_STEPS: &[Step] = &[
    |_t| {},
    |_t| {},
    |table| {
        if let Some(clips) = table.get_mut("clip").and_then(toml::Value::as_array_mut) {
            for clip in clips.iter_mut().filter_map(toml::Value::as_table_mut) {
                // Older libraries wrote the default on every pad, including untouched ones.
                if clip.get("retrigger").and_then(toml::Value::as_str) == Some("restart") {
                    clip.insert("retrigger".into(), toml::Value::String(default_retrigger()));
                }
            }
        }
    },
    // 3 → 4: a clip plays out of a board; one-sided routes get the migration's boards
    |table| {
        if let Some(clips) = table.get_mut("clip").and_then(toml::Value::as_array_mut) {
            for clip in clips.iter_mut().filter_map(toml::Value::as_table_mut) {
                let board = match clip.remove("route").as_ref().and_then(toml::Value::as_str) {
                    Some("mic") => mico_graph::BOARD_CALL_ONLY,
                    Some("monitor") => mico_graph::BOARD_PRIVATE,
                    _ => continue,
                };
                clip.insert("board".into(), toml::Value::String(board.into()));
            }
        }
    },
];

fn migrate(
    path: &Path,
    table: &mut toml::Table,
    key: &str,
    current: u32,
    steps: &[Step],
) -> Result<bool, ConfigError> {
    let found = match table.get(key) {
        None => 0,
        Some(v) => v
            .as_integer()
            .filter(|v| *v >= 0)
            .ok_or_else(|| ConfigError::Parse {
                path: path.to_owned(),
                message: format!("`{key}` must be a non-negative integer"),
            })? as u32,
    };
    if found > current {
        return Err(ConfigError::TooNew {
            path: path.to_owned(),
            found,
            supported: current,
        });
    }
    for step in &steps[found as usize..current as usize] {
        step(table);
    }
    table.insert(key.into(), toml::Value::Integer(current as i64));
    Ok(found != current)
}

/// Result of loading a versioned file.
#[derive(Debug, Clone, PartialEq)]
pub struct Loaded<T> {
    pub value: T,
    /// The file did not exist (defaults were used).
    pub created: bool,
    /// The file was migrated from an older version and should be saved.
    pub migrated: bool,
}

fn load_versioned<T: serde::de::DeserializeOwned + Default>(
    path: &Path,
    key: &str,
    current: u32,
    steps: &[Step],
) -> Result<Loaded<T>, ConfigError> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Loaded {
                value: T::default(),
                created: true,
                migrated: false,
            });
        }
        Err(source) => {
            return Err(ConfigError::Read {
                path: path.to_owned(),
                source,
            });
        }
    };
    let parse_err = |message: String| ConfigError::Parse {
        path: path.to_owned(),
        message,
    };
    let mut table: toml::Table = toml::from_str(&text).map_err(|e| parse_err(e.to_string()))?;
    let migrated = migrate(path, &mut table, key, current, steps)?;
    let value = T::deserialize(table).map_err(|e| parse_err(e.to_string()))?;
    Ok(Loaded {
        value,
        created: false,
        migrated,
    })
}

pub fn load_config(path: &Path) -> Result<Loaded<Config>, ConfigError> {
    load_versioned(path, "config_version", CONFIG_VERSION, CONFIG_STEPS)
}

pub fn load_library(path: &Path) -> Result<Loaded<Library>, ConfigError> {
    load_versioned(path, "library_version", LIBRARY_VERSION, LIBRARY_STEPS)
}

/// Serialises to TOML. `-inf` levels are written as `-inf`.
pub fn to_toml<T: Serialize>(v: &T) -> String {
    toml::to_string_pretty(v).expect("config types always serialise")
}

/// Writes `contents` atomically (temp file + fsync + rename), keeping a backup of the
/// previous version as `<name>.bak` when `backup` is set.
pub fn write_atomic(path: &Path, contents: &str, backup: bool) -> Result<(), ConfigError> {
    use std::io::Write;
    let werr = |source| ConfigError::Write {
        path: path.to_owned(),
        source,
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(werr)?;
    }
    if backup && path.exists() {
        let mut bak = path.as_os_str().to_owned();
        bak.push(".bak");
        std::fs::copy(path, PathBuf::from(bak)).map_err(werr)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".tmp-{}", std::process::id()));
    let tmp = PathBuf::from(tmp);
    let mut f = std::fs::File::create(&tmp).map_err(werr)?;
    f.write_all(contents.as_bytes()).map_err(werr)?;
    f.sync_all().map_err(werr)?;
    std::fs::rename(&tmp, path).map_err(werr)
}

pub fn save_config(path: &Path, c: &Config) -> Result<(), ConfigError> {
    write_atomic(path, &to_toml(c), false)
}

pub fn save_library(path: &Path, l: &Library) -> Result<(), ConfigError> {
    write_atomic(path, &to_toml(l), false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_gives_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let l = load_config(&dir.path().join("config.toml")).unwrap();
        assert!(l.created);
        assert_eq!(l.value, Config::default());
    }

    #[test]
    fn default_config_round_trips_including_neg_inf() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("config.toml");
        let c = Config::default();
        save_config(&p, &c).unwrap();
        let back = load_config(&p).unwrap();
        assert_eq!(back.value, c);
        assert!(!back.migrated && !back.created);
    }

    #[test]
    fn default_config_snapshot() {
        insta::assert_snapshot!(to_toml(&Config::default()));
    }

    #[test]
    fn partial_files_fill_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("config.toml");
        std::fs::write(&p, "config_version = 1\n[audio]\nmic = \"alsa_input.x\"\n").unwrap();
        let c = load_config(&p).unwrap().value;
        assert_eq!(c.audio.mic, "alsa_input.x");
        assert_eq!(c.audio.monitor, "default");
        assert_eq!(c.mix, None);
    }

    #[test]
    fn unversioned_file_is_migrated() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("config.toml");
        std::fs::write(&p, "[mix]\nmaster_db = -3.0\n").unwrap();
        let l = load_config(&p).unwrap();
        assert!(l.migrated);
        assert_eq!(l.value.config_version, CONFIG_VERSION);
        assert_eq!(l.value.mix.unwrap().master_db, -3.0);
        // -inf levels survive until the migration reads them
        std::fs::write(&p, "config_version = 3\n[mix]\nmic_to_monitor_db = -inf\n").unwrap();
        let mix = load_config(&p).unwrap().value.mix.unwrap();
        assert_eq!(mix.mic_to_monitor_db, f32::NEG_INFINITY);
    }

    #[test]
    fn newer_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("config.toml");
        std::fs::write(&p, "config_version = 99\n").unwrap();
        assert!(matches!(
            load_config(&p),
            Err(ConfigError::TooNew { found: 99, .. })
        ));
    }

    #[test]
    fn typos_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("config.toml");
        std::fs::write(&p, "config_version = 1\n[audio]\nmicc = \"x\"\n").unwrap();
        let e = load_config(&p).unwrap_err().to_string();
        assert!(e.contains("micc"), "{e}");
    }

    #[test]
    fn library_round_trip_and_lookup() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("library.toml");
        let mut lib = Library::default();
        let mut a = ClipEntry::new("Airhorn", "airhorn.wav");
        a.hotkey = Some("Ctrl+Alt+1".into());
        lib.clips.push(a.clone());
        lib.clips.push(ClipEntry::new("Applause", "applause.ogg"));
        lib.clips.push(ClipEntry::new("Bruh", "bruh.mp3"));
        save_library(&p, &lib).unwrap();
        let back = load_library(&p).unwrap().value;
        assert_eq!(back, lib);
        assert_eq!(back.find("airhorn").unwrap().id, a.id);
        assert_eq!(back.find(&a.id).unwrap().name, "Airhorn");
        assert_eq!(back.find("br").unwrap().name, "Bruh");
        assert!(back.find("a").is_none(), "ambiguous prefix");
        assert!(back.find("zzz").is_none());
        assert_eq!(back.unique_name("bruh"), "bruh 2");
        assert_eq!(back.unique_name("new"), "new");
        assert_eq!(back.unique_name("  "), "clip");
    }

    #[test]
    fn old_library_uses_overlap_for_legacy_restart_pads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.toml");
        let mut library = Library::default();
        let mut restart = ClipEntry::new("Restart", "restart.wav");
        restart.retrigger = "restart".into();
        let mut toggle = ClipEntry::new("Toggle", "toggle.wav");
        toggle.retrigger = "toggle".into();
        library.library_version = 2;
        library.clips = vec![restart, toggle];
        save_library(&path, &library).unwrap();

        let loaded = load_library(&path).unwrap();
        assert!(loaded.migrated);
        assert_eq!(loaded.value.library_version, LIBRARY_VERSION);
        assert_eq!(loaded.value.clips[0].retrigger, "overlap");
        assert_eq!(loaded.value.clips[1].retrigger, "toggle");
    }

    #[test]
    fn library_v3_routes_become_boards() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.toml");
        let clip = |id: &str, route: &str| {
            format!(
                "[[clip]]\nid = \"{id}\"\nname = \"{id}\"\nfile = \"{id}.wav\"\nroute = \"{route}\"\n"
            )
        };
        let text = format!(
            "library_version = 3\n{}{}{}",
            clip("a", "both"),
            clip("b", "mic"),
            clip("c", "monitor")
        );
        std::fs::write(&path, text).unwrap();
        let lib = load_library(&path).unwrap();
        assert!(lib.migrated);
        let boards: Vec<&str> = lib.value.clips.iter().map(|c| c.board.as_str()).collect();
        assert_eq!(
            boards,
            [
                mico_graph::BOARD,
                mico_graph::BOARD_CALL_ONLY,
                mico_graph::BOARD_PRIVATE
            ]
        );
        assert_eq!(
            lib.value.legacy_routes(),
            mico_graph::LegacyRoutes {
                mic_only: true,
                monitor_only: true
            }
        );
        save_library(&path, &lib.value).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("route"), "{text}");
        assert_eq!(text.matches("board =").count(), 2, "{text}");
    }

    #[test]
    fn atomic_write_keeps_backup() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("x.toml");
        write_atomic(&p, "a = 1\n", true).unwrap();
        write_atomic(&p, "a = 2\n", true).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "a = 2\n");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("x.toml.bak")).unwrap(),
            "a = 1\n"
        );
        // no temp files left behind
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }
}
