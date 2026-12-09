//! Bridge protocol v2 between `micod` and `mico-fx-host`, the process that runs effect
//! plugins (CLAP, LV2, LADSPA) away from the daemon, so a crashing or hanging plugin can never
//! take Mico Mic down.
//!
//! The daemon starts the host with these inherited file descriptors:
//!
//! | fd | what |
//! |----|------|
//! | 3  | control socket (stream): newline-delimited JSON, [`ToHost`] / [`FromHost`] |
//! | 4  | shared memory ([`shm::Region`]): up to 16 stereo lanes and telemetry |
//! | 5  | eventfd: "new audio in an input ring" ([`eventfd::EventFd`]) |
//!
//! On Windows the same three things are inherited handles: two pipes for the control channel
//! ([`Control`]), a file mapping and an auto-reset event, named in `MICO_BRIDGE_HANDLES`
//! ([`ENV_HANDLES`]).
//!
//! A **lane** is a stereo stream through an ordered list of plugin instances: one maximal
//! serial run of plugin nodes of the routing graph. Instances are loaded once (`add`, keyed
//! by the graph's node id) and placed into lanes (`lane`); an instance that moves to another
//! lane keeps its state.
//!
//! Audio flow per block: for each lane in use, the daemon's audio callback pushes the block
//! into the lane's input ring and notifies fd 5; the host's audio thread wakes, runs every
//! lane over everything in its input ring and pushes the result into the lane's output ring;
//! the daemon takes that output one block later. The daemon never waits for the host.
//!
//! The protocol is deliberately independent of plugin formats: a future "executable plugin"
//! (for example a Python noise remover) only has to speak this protocol.

pub mod control;
pub mod eventfd;
pub mod shm;

use std::collections::BTreeMap;

use mico_ipc::PluginInfo;
use serde::{Deserialize, Serialize};

pub use control::Control;
pub use eventfd::EventFd;
pub use shm::Region;

/// Version of the control protocol and shared-memory layout.
pub const API_VERSION: u32 = 7;
pub const CONTROL_FD: i32 = 3;
pub const SHM_FD: i32 = 4;
pub const WAKE_FD: i32 = 5;
/// Set in the host's environment by the daemon; the value is [`API_VERSION`].
pub const ENV_BRIDGE: &str = "MICO_BRIDGE";
/// Windows: the inherited handles, as decimal numbers separated by commas: control read,
/// control write, shared memory, wake-up event (Windows has no fixed descriptor numbers).
pub const ENV_HANDLES: &str = "MICO_BRIDGE_HANDLES";

/// Daemon → host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToHost {
    Hello {
        api: u32,
        sample_rate: u32,
        max_block: u32,
    },
    /// Loads a plugin instance for node `id` (it plays once a `lane` lists it).
    Add {
        id: String,
        plugin: String,
        /// File or bundle the plugin was found in by the last scan.
        #[serde(default)]
        path: String,
        enabled: bool,
        #[serde(default)]
        params: BTreeMap<String, f32>,
    },
    /// Sets the ordered plugin list of lane `lane` (`0..MAX_LANES`). Instances listed here
    /// leave the lane they were in; instances that drop out of every lane stay loaded (silent)
    /// until `remove`. Unknown ids are skipped.
    Lane {
        lane: usize,
        plugins: Vec<String>,
    },
    Remove {
        id: String,
    },
    Enable {
        id: String,
        on: bool,
    },
    Set {
        id: String,
        key: String,
        value: f32,
    },
    Note {
        id: String,
        pitch: u8,
        velocity: u8,
    },
    OpenEditor {
        id: String,
    },
    /// The musical clock every instance sees: tempo and time signature.
    Transport {
        bpm: f64,
        beats_per_bar: u8,
        beat_unit: u8,
    },
    Shutdown,
}

/// Host → daemon.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FromHost {
    Ready {
        api: u32,
        /// Whether the audio thread got real-time priority.
        realtime: bool,
        /// Formats that cannot be loaded on this system, with the reason.
        #[serde(default)]
        unavailable: BTreeMap<String, String>,
    },
    /// About to load a plugin (if the host dies before `Added`, that plugin is to blame).
    Loading {
        id: String,
    },
    Added {
        id: String,
        /// Telemetry slot of this effect in the shared memory.
        slot: usize,
        info: PluginInfo,
        /// Current values of all params, in `info.params` order.
        values: Vec<f32>,
        latency: u32,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        restored_state: bool,
    },
    EditorFailed {
        id: String,
        error: String,
    },
    Failed {
        id: String,
        error: String,
    },
    Removed {
        id: String,
    },
    /// Latency of a lane's plugins changed (frames).
    Latency {
        lane: usize,
        samples: u32,
    },
    Log {
        message: String,
    },
}

/// Result of scanning the system for plugins (`mico-fx-host --scan`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Catalog {
    pub plugins: Vec<PluginInfo>,
    /// Files that could not be scanned.
    #[serde(default)]
    pub problems: Vec<ScanProblem>,
    /// Formats that cannot be used on this system, with the reason (e.g. lilv missing).
    #[serde(default)]
    pub unavailable: BTreeMap<String, String>,
    /// The folders searched, by format (`clap`, `lv2`, `ladspa`, `vst3`).
    #[serde(default)]
    pub folders: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScanProblem {
    pub path: String,
    pub error: String,
}

impl Catalog {
    pub fn find(&self, reference: &str) -> Option<&PluginInfo> {
        self.plugins.iter().find(|p| p.reference == reference)
    }
}

/// Encodes one message as a line (with trailing newline).
pub fn encode<T: Serialize>(msg: &T) -> String {
    let mut s = serde_json::to_string(msg).expect("bridge messages always serialise");
    s.push('\n');
    s
}

pub fn decode<'a, T: Deserialize<'a>>(line: &'a str) -> Result<T, serde_json::Error> {
    serde_json::from_str(line.trim_end())
}

/// Splits a plugin reference (`clap:<id>`, `lv2:<uri>`, `ladspa:<id>`) into format and rest.
pub fn split_reference(r: &str) -> Option<(mico_ipc::PluginFormat, &str)> {
    use mico_ipc::PluginFormat as F;
    let (f, rest) = r.split_once(':')?;
    let f = match f {
        "clap" => F::Clap,
        "lv2" => F::Lv2,
        "ladspa" => F::Ladspa,
        "vst3" => F::Vst3,
        _ => return None,
    };
    (!rest.is_empty()).then_some((f, rest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip() {
        let m = ToHost::Add {
            id: "01J".into(),
            plugin: "clap:site.paoloose.apps.mico.input-sensitivity".into(),
            path: "/usr/lib/clap/mico-input-sensitivity.clap".into(),
            enabled: true,
            params: [("threshold".to_string(), -45.0)].into(),
        };
        let line = encode(&m);
        assert!(line.ends_with('\n'));
        assert_eq!(decode::<ToHost>(&line).unwrap(), m);
        let lane = ToHost::Lane {
            lane: 2,
            plugins: vec!["gate".into(), "eq".into()],
        };
        assert_eq!(
            encode(&lane),
            "{\"type\":\"lane\",\"lane\":2,\"plugins\":[\"gate\",\"eq\"]}\n"
        );
    }

    #[test]
    fn references_split() {
        use mico_ipc::PluginFormat as F;
        assert_eq!(
            split_reference("lv2:http://example.org/gain"),
            Some((F::Lv2, "http://example.org/gain"))
        );
        assert_eq!(split_reference("ladspa:1234"), Some((F::Ladspa, "1234")));
        assert_eq!(split_reference("vst:x"), None);
        assert_eq!(split_reference("clap:"), None);
    }
}
