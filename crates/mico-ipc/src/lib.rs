//! The protocol between `micod` and its clients (`mico` CLI, `mico-gui`, scripts).
//!
//! Transport: a Unix stream socket at `$XDG_RUNTIME_DIR/mico/micod.sock`. Every message is
//! one JSON object on one line:
//!
//! ```text
//! → {"v":1,"id":1,"req":{"type":"hello","proto":{"major":1,"minor":0},"client":"mico-cli/0.1.0"}}
//! ← {"v":1,"id":1,"ok":{"type":"welcome","proto":{"major":1,"minor":0},"daemon":"0.1.0","backend":"pipewire"}}
//! → {"v":1,"id":2,"req":{"type":"play","clip":"airhorn"}}
//! ← {"v":1,"id":2,"err":{"code":"clip_not_found","message":"no clip named 'airhorn'"}}
//! ← {"v":1,"ev":{"type":"meters", ...}}
//! ```
//!
//! Compatibility: adding fields or variants bumps `minor`; clients ignore unknown fields and
//! unknown event types. A different `major` is refused during `hello`.

pub mod client;
pub mod fx;
pub mod local;
pub mod playback;
pub mod routing;
pub mod settings;

use serde::{Deserialize, Serialize};

pub use client::{Client, ClientError, SharedClient, Welcome};
pub use fx::{
    EffectInfo, EffectMeters, EffectStatus, MeterInfo, ParamInfo, ParamKind, PluginFormat,
    PluginInfo, PluginPick, PluginPreset, PluginSource, Widget,
};
pub use playback::{PlaybackId, PlaybackInfo, PlaybackState, Position, Preparing, Transport};
pub use routing::{GraphInfo, NodePatch};
pub use settings::{Settings, SettingsPatch};

/// Envelope version (`"v"`).
pub const ENVELOPE_VERSION: u32 = 1;
/// Protocol version spoken by this crate.
pub const PROTO: Proto = Proto { major: 2, minor: 2 };
/// Longest line the daemon accepts from a client (a request).
pub const MAX_LINE: usize = 1 << 20;
/// Longest line a client accepts from the daemon. Replies can be large: one effect from a
/// big plugin carries hundreds of controls (LSP's multiband processor has 514).
pub const MAX_SERVER_LINE: usize = 64 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proto {
    pub major: u32,
    pub minor: u32,
}

/// The levels of protocol 1, kept for scripts and the CLI: each names a node or cable of the
/// patch (see the daemon's shims).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    /// Your microphone.
    Mic,
    /// Clips sent to the call.
    ClipsToMic,
    /// Clips in your headphones.
    ClipsToMonitor,
    /// Your own voice in your headphones.
    MicToMonitor,
    /// Final level of the virtual microphone.
    Master,
    /// Final level of your headphones.
    Monitor,
}

impl Target {
    pub const ALL: [Target; 6] = [
        Target::Mic,
        Target::ClipsToMic,
        Target::ClipsToMonitor,
        Target::MicToMonitor,
        Target::Master,
        Target::Monitor,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Target::Mic => "mic",
            Target::ClipsToMic => "clips_to_mic",
            Target::ClipsToMonitor => "clips_to_monitor",
            Target::MicToMonitor => "mic_to_monitor",
            Target::Master => "master",
            Target::Monitor => "monitor",
        }
    }

    pub fn parse(s: &str) -> Option<Target> {
        let s = s.replace('-', "_").to_lowercase();
        Target::ALL
            .into_iter()
            .find(|t| t.key() == s)
            .or(match s.as_str() {
                "clips" => Some(Target::ClipsToMic),
                "out" | "output" => Some(Target::Master),
                _ => None,
            })
    }
}

/// Mute switches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MuteTarget {
    Mic,
    Clips,
    Monitor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Switch {
    On,
    Off,
    Toggle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetriggerName {
    Restart,
    Overlap,
    Toggle,
}

/// Event streams a client can subscribe to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Topic {
    /// Level meters, about 30 times per second.
    Meters,
    /// Mixer state, devices and library changes.
    State,
    /// Clip start/stop, playback snapshots and positions.
    Voices,
}

/// Empty bank identifiers refer to the permanent Library bank.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum BoardEdit {
    Create {
        name: String,
    },
    Delete {
        bank: String,
    },
    MoveBank {
        bank: String,
        before: Option<String>,
    },
    MovePad {
        clip: String,
        bank: String,
        before: Option<String>,
    },
    /// Moves favorite `clip` before favorite `before` (to the end with `None`). Since 2.2.
    MoveFavorite {
        clip: String,
        before: Option<String>,
    },
}

/// Fields of a clip that can be changed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClipPatch {
    #[serde(skip_serializing_if = "Option::is_none", with = "double_option")]
    pub emoji: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gain_db: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retrigger: Option<RetriggerName>,
    /// The Soundboard node the clip plays out of.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub board: Option<String>,
    /// `Some(None)` clears the hotkey.
    #[serde(skip_serializing_if = "Option::is_none", with = "double_option")]
    pub hotkey: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none", with = "double_option")]
    pub color: Option<Option<String>>,
    /// Marks or unmarks a favorite (a new one goes last). Since 2.2.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub favorite: Option<bool>,
}

mod double_option {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(v: &Option<Option<String>>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            Some(inner) => inner.serialize(s),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Option<Option<String>>, D::Error> {
        Ok(Some(Option::deserialize(d)?))
    }
}

/// Client → daemon.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    Hello {
        proto: Proto,
        client: String,
    },
    Status,
    Subscribe {
        topics: Vec<Topic>,
    },
    ListClips,
    EditBoard {
        edit: BoardEdit,
    },
    ImportToBank {
        path: String,
        bank: String,
        /// The Soundboard or Player it goes to (the default board when absent). Since 2.2.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        board: Option<String>,
    },

    /// Copies the file into the library.
    ImportClip {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// The Soundboard or Player it goes to (the default board when absent). Since 2.2.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        board: Option<String>,
    },
    UpdateClip {
        clip: String,
        patch: ClipPatch,
    },
    RemoveClip {
        clip: String,
    },
    /// `clip` is an id, a name or a unique prefix.
    Play {
        clip: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gain_db: Option<f32>,
        /// Plays out of this Soundboard instead of the clip's own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        board: Option<String>,
    },
    /// Stops every instance of a clip.
    Stop {
        clip: String,
    },
    StopAll,
    /// Now Playing: every playback instance (also sent as `playbacks` events).
    ListPlaybacks,
    /// A loaded clip's waveform overview. Since 2.1.
    Waveform {
        clip: String,
    },
    /// Controls Player node `player`: what it plays next. Since 2.2.
    Player {
        player: String,
        #[serde(flatten)]
        action: PlayerAction,
    },
    /// A live change to one playback instance.
    Transport {
        playback: PlaybackId,
        #[serde(flatten)]
        action: Transport,
    },
    /// Stops preparing a clip that is still being imported (long files).
    CancelImport {
        clip: String,
    },
    /// The active routing graph.
    GetGraph,
    /// Checks a draft without applying it (`graph_check` reply).
    CheckGraph {
        graph: mico_graph::Graph,
    },
    /// Replaces the active graph with `graph`, which was edited from `base_revision`.
    ApplyGraph {
        base_revision: u64,
        graph: mico_graph::Graph,
        /// Apply even if there are warnings.
        #[serde(default)]
        accept_warnings: bool,
    },
    /// Changes a node's live settings (level, on/off, pan, name, text) without a new
    /// revision. Replies with the graph.
    SetNode {
        node: String,
        #[serde(flatten)]
        patch: NodePatch,
    },
    SetLevel {
        target: Target,
        /// dB; `null` in JSON for silence (-inf).
        #[serde(with = "db_or_null")]
        db: f32,
    },
    SetMute {
        target: MuteTarget,
        state: Switch,
    },
    ListDevices,
    /// `device` is `default`, `none` or a device name.
    SetMic {
        device: String,
    },
    SetMonitor {
        device: String,
    },
    Doctor,
    Shutdown,
    /// Installed effect plugins (from the last scan).
    ListPlugins,
    /// Looks for newly installed plugins (in the background; `plugins_scanned` follows).
    RescanPlugins,
    ListEffects,
    /// Adds an effect at the end of the mic chain. `plugin` is a reference
    /// (`clap:…`, `lv2:…`, `ladspa:…`) or a unique plugin name.
    AddEffect {
        plugin: String,
    },
    /// Adds an installed effect with initial values from the bundled catalog.
    AddEffectWithPreset {
        plugin: String,
        preset: String,
    },
    /// `effect` is an effect id, a unique id prefix or a unique plugin name.
    RemoveEffect {
        effect: String,
    },
    MoveEffect {
        effect: String,
        to: usize,
    },
    SetEffectEnabled {
        effect: String,
        on: bool,
    },
    /// `key` is the control's key or name.
    SetEffectParam {
        effect: String,
        key: String,
        value: f32,
    },
    /// Velocity zero releases a note on the selected instrument.
    InstrumentNote {
        effect: String,
        pitch: u8,
        velocity: u8,
    },
    OpenPluginEditor {
        effect: String,
    },
    /// A note from Keyboard node `keyboard`, to every instrument its notes cables reach.
    /// Velocity zero releases. Since 2.1.
    KeyboardNote {
        keyboard: String,
        pitch: u8,
        velocity: u8,
    },
    AddVoiceVocoder {
        effect: String,
    },
    /// Keeps the real mic open (and lets you hear it through the effects) while this client is
    /// connected, e.g. to tune Input Sensitivity before a call.
    HoldMic {
        on: bool,
    },
    /// Changes what the daemon logs, e.g. `debug` or `info,mico_fx=trace`.
    SetLogLevel {
        filter: String,
    },
    /// Settings outside the patch. Since 2.1.
    GetSettings,
    /// Changes and saves settings; replies with all of them. Since 2.1.
    SetSettings {
        #[serde(flatten)]
        patch: SettingsPatch,
    },
}

/// Error codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    BadRequest,
    ProtocolMismatch,
    ClipNotFound,
    ImportFailed,
    DeviceNotFound,
    Busy,
    Internal,
    EffectNotFound,
    PluginNotFound,
    /// The feature cannot work on this system (e.g. the effects host is not installed).
    Unavailable,
    /// The request was based on an outdated revision (someone else changed it first).
    Conflict,
    /// The graph does not validate; see `problems`.
    InvalidGraph,
    PlaybackNotFound,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    pub code: ErrorCode,
    pub message: String,
    /// For `invalid_graph`: what to fix, pointing at nodes and cables.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<mico_graph::Problem>,
}

/// A level control's state.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Level {
    pub target: Target,
    /// dB; `null` in JSON for silence (-inf).
    #[serde(with = "db_or_null")]
    pub db: f32,
}

pub(crate) mod db_or_null {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &f32, s: S) -> Result<S::Ok, S::Error> {
        if v.is_finite() {
            s.serialize_f32(*v)
        } else {
            s.serialize_none()
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<f32, D::Error> {
        Ok(Option::<f32>::deserialize(d)?.unwrap_or(f32::NEG_INFINITY))
    }
}

/// A device as reported by the daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub name: String,
    pub description: String,
    /// `source` or `sink`.
    pub class: String,
    pub api: String,
    pub is_default: bool,
}

impl Device {
    pub fn is_bluetooth(&self) -> bool {
        self.api.starts_with("bluez") || self.name.starts_with("bluez_")
    }
}

/// A clip in the library.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClipInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emoji: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub bank: String,

    pub id: String,
    pub name: String,
    pub file: String,
    pub gain_db: f32,
    pub retrigger: RetriggerName,
    /// The Soundboard node the clip plays out of.
    pub board: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hotkey: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    pub duration_secs: f64,
    /// Whether the audio is loaded and playable.
    pub loaded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub playing: bool,
    /// Still being prepared (long files): progress so far.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preparing: Option<Preparing>,
    /// Played from the disk cache instead of memory.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub streamed: bool,
    /// A favorite, and its place among the favorites (lower first). Since 2.2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub favorite: Option<u32>,
}

/// Overall daemon state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub daemon_version: String,
    pub backend: String,
    pub server: String,
    /// Name other apps show.
    pub virtual_mic: String,
    pub virtual_mic_node: String,
    /// Endpoint availability when the backend reports it independently of the audio server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_mic_available: Option<bool>,
    /// The real microphone in use (None = none available).
    pub mic: Option<Device>,
    /// The monitor output in use.
    pub monitor: Option<Device>,
    pub mic_muted: bool,
    pub clips_muted: bool,
    pub monitor_muted: bool,
    pub levels: Vec<Level>,
    /// Applications currently recording the virtual mic.
    pub consumers: u32,
    pub latency_ms: f32,
    pub playing: Vec<String>,
    pub warnings: Vec<String>,
    /// Some client holds the mic open ("Test mic").
    #[serde(default)]
    pub mic_held: bool,
}

impl Status {
    pub fn level(&self, t: Target) -> f32 {
        self.levels
            .iter()
            .find(|l| l.target == t)
            .map_or(0.0, |l| l.db)
    }
}

/// Peak/RMS readings in dBFS (`null` = silence).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct MeterPair {
    #[serde(with = "db_or_null")]
    pub peak: f32,
    #[serde(with = "db_or_null")]
    pub rms: f32,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Meters {
    pub mic: MeterPair,
    pub clips: MeterPair,
    pub output: MeterPair,
    pub monitor: MeterPair,
    pub limiter_gr_db: f32,
    /// Per effect: input and output levels and its own meters.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effects: Vec<EffectMeters>,
    /// Summed signal of each Mixer, Mico Mic and Output after its level, keyed by node ID.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub mixes: std::collections::BTreeMap<String, MeterPair>,
    /// Level contributed by each cable into a sum, keyed by cable ID.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub mix_inputs: std::collections::BTreeMap<String, MeterPair>,
    /// Routing ports whose levels cannot be read from the mix and effect meters.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub ports: std::collections::BTreeMap<mico_graph::Endpoint, MeterPair>,
    /// Each running LFO and Envelope Follower, keyed by node ID.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub modulators: std::collections::BTreeMap<String, ModulatorMeter>,
    /// What each Meter node set to a view other than levels shows, keyed by node ID. Since
    /// 2.2.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub views: std::collections::BTreeMap<String, MeterViewData>,
}

/// The data of a Meter's view ([`mico_graph::MeterView`]). Levels in dBFS, -120 for silence.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "view", rename_all = "snake_case")]
pub enum MeterViewData {
    /// The waveform (mono, -1..1), oldest first, starting on a rising zero crossing.
    Scope { wave: Vec<f32> },
    /// Level per log-spaced band from 20 Hz to 20 kHz.
    Spectrum { bands: Vec<f32> },
    /// (side, mid) points for a vectorscope, the correlation of left and right (-1..1) and
    /// each side's RMS level.
    Stereo {
        points: Vec<[f32; 2]>,
        correlation: f32,
        rms_db: [f32; 2],
    },
}

/// What a modulator does now.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct ModulatorMeter {
    /// An LFO's place in its cycle (0..1, phase offset included), a Follower's envelope (0..1).
    pub phase: f32,
    /// The value it gives its control now, in the control's units.
    pub value: f32,
}

/// Daemon → client replies.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    Welcome {
        proto: Proto,
        daemon: String,
        backend: String,
    },
    Ok,
    Status(Status),
    Settings(Settings),
    Clips {
        clips: Vec<ClipInfo>,
    },
    Clip(ClipInfo),
    Devices {
        devices: Vec<Device>,
    },
    Doctor {
        report: serde_json::Value,
    },
    Plugins(PluginList),
    Effects {
        effects: Vec<EffectInfo>,
    },
    Effect(EffectInfo),
    /// Reply to `play`: the new instance (`None` when a toggle stopped the clip instead).
    Played {
        playback: Option<PlaybackId>,
    },
    Playbacks {
        playbacks: Vec<PlaybackInfo>,
    },
    /// The peak level of each of 256 equal slices of a clip, 0 (silent) to 255 (full scale).
    Waveform {
        clip: String,
        peaks: Vec<u8>,
    },
    Graph(GraphInfo),
    GraphCheck {
        problems: Vec<mico_graph::Problem>,
    },
}

/// Installed plugins and what went wrong while looking for them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PluginList {
    /// Without their controls (`params` and `meters` are empty), so the list stays small
    /// with big bundles (LSP: 198 plugins, 10 MB of controls). An added effect lists its
    /// controls in [`EffectInfo`].
    pub plugins: Vec<PluginInfo>,
    /// Includes recommendations that have yet to be installed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub picks: Vec<PluginPick>,
    #[serde(default)]
    pub problems: Vec<PluginProblem>,
    /// Formats that cannot be used here, with the reason.
    #[serde(default)]
    pub unavailable: std::collections::BTreeMap<String, String>,
    /// A scan is running; the list may grow.
    #[serde(default)]
    pub scanning: bool,
    /// The folders searched, by format. Since 2.1.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub folders: std::collections::BTreeMap<String, Vec<String>>,
}

impl PluginList {
    pub fn installed(&self, reference: &str) -> Option<&PluginInfo> {
        self.plugins.iter().find(|p| p.reference == reference)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginProblem {
    pub path: String,
    pub error: String,
}

/// Daemon → client notifications.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    Banks {
        names: Vec<String>,
    },
    Meters(Meters),
    Status(Status),
    Clips {
        clips: Vec<ClipInfo>,
    },
    Devices {
        devices: Vec<Device>,
    },
    ClipStarted {
        clip: String,
    },
    ClipEnded {
        clip: String,
    },
    ImportFailed {
        path: String,
        error: String,
    },
    /// The effect list or an effect's state changed.
    Effects {
        effects: Vec<EffectInfo>,
    },
    PluginEditorFailed {
        plugin: String,
        error: String,
    },
    /// A plugin scan finished (ask `list_plugins` for the result).
    PluginsScanned,
    /// Every playback instance, after any start, end or change.
    Playbacks {
        playbacks: Vec<PlaybackInfo>,
    },
    /// Rate-limited playheads of the playing instances.
    Positions {
        positions: Vec<Position>,
    },
    /// What each Player plays now (Topic::Voices), after any change. Since 2.2.
    Players {
        players: std::collections::BTreeMap<String, PlayerStatus>,
    },
    /// A clip is being prepared (long files).
    ImportProgress {
        clip: String,
        progress: Preparing,
    },
    /// The active routing graph changed.
    Graph(GraphInfo),
    /// Any event type this client does not know about.
    #[serde(other)]
    Unknown,
}

/// What a Player is told to do.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum PlayerAction {
    /// Plays `clip` (one of its tracks) from the start, or, without one, resumes what is
    /// paused or starts the first track.
    Play {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        clip: Option<String>,
    },
    Pause,
    Stop,
    Next,
    /// The start of this track, or the one before when it has barely started.
    Previous,
}

/// What a Player plays: its track and that playback instance (see `playbacks` for where it
/// is), or nothing.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PlayerStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playback: Option<PlaybackId>,
}

/// A client → daemon line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequestEnvelope {
    pub v: u32,
    pub id: u64,
    pub req: Request,
}

/// A daemon → client line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServerEnvelope {
    pub v: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ok: Option<Response>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub err: Option<ErrorBody>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ev: Option<Event>,
}

impl ServerEnvelope {
    pub fn ok(id: u64, r: Response) -> Self {
        Self {
            v: ENVELOPE_VERSION,
            id: Some(id),
            ok: Some(r),
            err: None,
            ev: None,
        }
    }

    pub fn err(id: u64, code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            v: ENVELOPE_VERSION,
            id: Some(id),
            ok: None,
            err: Some(ErrorBody {
                code,
                message: message.into(),
                problems: Vec::new(),
            }),
            ev: None,
        }
    }

    pub fn event(e: Event) -> Self {
        Self {
            v: ENVELOPE_VERSION,
            id: None,
            ok: None,
            err: None,
            ev: Some(e),
        }
    }
}

/// Encodes one message as a JSON line (with trailing `\n`).
pub fn encode<T: Serialize>(msg: &T) -> String {
    let mut s = serde_json::to_string(msg).expect("protocol types always serialise");
    s.push('\n');
    s
}

/// Decodes one line.
pub fn decode<'a, T: Deserialize<'a>>(line: &'a str) -> Result<T, serde_json::Error> {
    serde_json::from_str(line.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip_req(r: Request) {
        let env = RequestEnvelope {
            v: 1,
            id: 7,
            req: r,
        };
        let line = encode(&env);
        assert!(line.ends_with('\n') && !line[..line.len() - 1].contains('\n'));
        let back: RequestEnvelope = decode(&line).unwrap();
        assert_eq!(back, env);
    }

    #[test]
    fn playback_and_routing_round_trip() {
        roundtrip_req(Request::Transport {
            playback: 3,
            action: Transport::Seek { secs: 61.5 },
        });
        roundtrip_req(Request::SetNode {
            node: "board".into(),
            patch: NodePatch {
                enabled: Some(false),
                gain_db: Some(f32::NEG_INFINITY),
                label: Some(None),
                ..NodePatch::default()
            },
        });
        let line = r#"{"type":"set_node","node":"mic","gain_db":-3.0}"#;
        assert_eq!(
            serde_json::from_str::<Request>(line).unwrap(),
            Request::SetNode {
                node: "mic".into(),
                patch: NodePatch {
                    gain_db: Some(-3.0),
                    ..NodePatch::default()
                }
            }
        );
        let line = encode(&RequestEnvelope {
            v: 1,
            id: 1,
            req: Request::Transport {
                playback: 9,
                action: Transport::Pause,
            },
        });
        assert!(
            line.contains(r#""type":"transport","playback":9,"action":"pause""#),
            "{line}"
        );
        roundtrip_req(Request::ApplyGraph {
            base_revision: 4,
            graph: mico_graph::default_graph(),
            accept_warnings: false,
        });
        let ev = ServerEnvelope::event(Event::Playbacks {
            playbacks: vec![PlaybackInfo {
                id: 1,
                clip: "01J".into(),
                state: PlaybackState::Paused,
                position_secs: 12.0,
                duration_secs: 3600.0,
                looping: true,
                gain_db: -3.0,
                board: "board".into(),
                underruns: 0,
            }],
        });
        let back: ServerEnvelope = decode(&encode(&ev)).unwrap();
        assert_eq!(back, ev);
        let mut e = ServerEnvelope::err(2, ErrorCode::InvalidGraph, "graph has problems");
        e.err.as_mut().unwrap().problems = mico_graph::validate(&mico_graph::Graph {
            revision: 1,
            nodes: vec![],
            links: vec![],
        });
        let back: ServerEnvelope = decode(&encode(&e)).unwrap();
        assert_eq!(back, e);
        // a 1.1 client sees new event types as Unknown
        let ev: ServerEnvelope =
            decode(r#"{"v":1,"ev":{"type":"positions","positions":[{"id":1,"secs":2.0}]}}"#)
                .unwrap();
        assert!(matches!(ev.ev, Some(Event::Positions { .. })));
    }

    #[test]
    fn requests_round_trip() {
        roundtrip_req(Request::Hello {
            proto: PROTO,
            client: "t".into(),
        });
        roundtrip_req(Request::Play {
            clip: "airhorn".into(),
            gain_db: Some(-3.0),
            board: Some("board-private".into()),
        });
        roundtrip_req(Request::Play {
            clip: "x".into(),
            gain_db: None,
            board: None,
        });
        roundtrip_req(Request::SetMute {
            target: MuteTarget::Mic,
            state: Switch::Toggle,
        });
        roundtrip_req(Request::UpdateClip {
            clip: "a".into(),
            patch: ClipPatch {
                hotkey: Some(None),
                gain_db: Some(2.0),
                ..Default::default()
            },
        });
        roundtrip_req(Request::ImportClip {
            path: "/x.wav".into(),
            name: None,
            board: None,
        });
        roundtrip_req(Request::Subscribe {
            topics: vec![Topic::Meters, Topic::State],
        });
    }

    #[test]
    fn wire_format_is_stable() {
        let lines = [
            encode(&RequestEnvelope {
                v: 1,
                id: 1,
                req: Request::Hello {
                    proto: PROTO,
                    client: "mico-cli/0.1.0".into(),
                },
            }),
            encode(&RequestEnvelope {
                v: 1,
                id: 2,
                req: Request::Play {
                    clip: "airhorn".into(),
                    gain_db: None,
                    board: None,
                },
            }),
            encode(&RequestEnvelope {
                v: 1,
                id: 3,
                req: Request::SetLevel {
                    target: Target::ClipsToMic,
                    db: -6.0,
                },
            }),
            encode(&RequestEnvelope {
                v: 1,
                id: 4,
                req: Request::UpdateClip {
                    clip: "a".into(),
                    patch: ClipPatch {
                        hotkey: Some(None),
                        ..Default::default()
                    },
                },
            }),
            encode(&ServerEnvelope::err(
                2,
                ErrorCode::ClipNotFound,
                "no clip named 'airhorn'",
            )),
            encode(&ServerEnvelope::ok(3, Response::Ok)),
            encode(&ServerEnvelope::event(Event::Meters(Meters {
                mic: MeterPair {
                    peak: -12.0,
                    rms: f32::NEG_INFINITY,
                },
                ..Default::default()
            }))),
        ];
        insta::assert_snapshot!(lines.concat());
    }

    #[test]
    fn hotkey_patch_distinguishes_clear_from_unchanged() {
        let clear: ClipPatch = decode(r#"{"hotkey":null}"#).unwrap();
        assert_eq!(clear.hotkey, Some(None));
        let unchanged: ClipPatch = decode(r#"{}"#).unwrap();
        assert_eq!(unchanged.hotkey, None);
        let set: ClipPatch = decode(r#"{"hotkey":"Ctrl+1"}"#).unwrap();
        assert_eq!(set.hotkey, Some(Some("Ctrl+1".into())));
    }

    #[test]
    fn unknown_events_and_fields_are_tolerated() {
        let e: ServerEnvelope =
            decode(r#"{"v":1,"ev":{"type":"from_the_future","x":1},"extra":true}"#).unwrap();
        assert_eq!(e.ev, Some(Event::Unknown));
        let c: ErrorBody = decode(r#"{"code":"new_code","message":"m"}"#).unwrap();
        assert_eq!(c.code, ErrorCode::Unknown);
    }

    #[test]
    fn silence_levels_are_null_in_json() {
        let l = Level {
            target: Target::MicToMonitor,
            db: f32::NEG_INFINITY,
        };
        let s = serde_json::to_string(&l).unwrap();
        assert_eq!(s, r#"{"target":"mic_to_monitor","db":null}"#);
        let back: Level = serde_json::from_str(&s).unwrap();
        assert_eq!(back.db, f32::NEG_INFINITY);
    }

    #[test]
    fn setting_a_level_to_silence_round_trips() {
        // a slider dragged to its minimum sends -inf, which JSON can only carry as null
        let r = Request::SetLevel {
            target: Target::ClipsToMic,
            db: f32::NEG_INFINITY,
        };
        let line = encode(&RequestEnvelope {
            v: ENVELOPE_VERSION,
            id: 1,
            req: r.clone(),
        });
        assert!(line.contains(r#""db":null"#), "{line}");
        let back: RequestEnvelope = decode(&line).unwrap();
        assert_eq!(back.req, r);
    }

    #[test]
    fn target_names_parse() {
        assert_eq!(
            Target::parse("clips-to-monitor"),
            Some(Target::ClipsToMonitor)
        );
        assert_eq!(Target::parse("MIC"), Some(Target::Mic));
        assert_eq!(Target::parse("clips"), Some(Target::ClipsToMic));
        assert_eq!(Target::parse("nope"), None);
    }

    proptest::proptest! {
        #[test]
        fn decoding_arbitrary_text_never_panics(s in ".{0,200}") {
            let _ = decode::<RequestEnvelope>(&s);
            let _ = decode::<ServerEnvelope>(&s);
        }
    }
}
