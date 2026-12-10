//! Command-line arguments of `mico` (kept separate so tests can check documented commands).

use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};
use mico_ipc::{MuteTarget, RetriggerName, Switch};

#[derive(Parser, Debug)]
#[command(
    name = "mico",
    version,
    about = "Control Mico the Micophone: a virtual microphone with a soundboard"
)]
pub struct Cli {
    /// Print machine-readable JSON.
    #[arg(long, global = true)]
    pub json: bool,
    /// Do not start the daemon automatically.
    #[arg(long, global = true)]
    pub no_start: bool,
    #[command(subcommand)]
    pub cmd: Cmd,
}

#[derive(Subcommand, Debug)]
pub enum Cmd {
    /// Play a clip (by name, id or unique prefix).
    Play {
        clip: String,
        /// Extra gain in dB for this play.
        #[arg(long, allow_hyphen_values = true)]
        gain: Option<f32>,
        /// Play out of this Soundboard node instead of the clip's own (see `mico node`).
        #[arg(long)]
        board: Option<String>,
    },
    /// List individual sounds currently playing or paused.
    Playing,
    /// Control one playback instance (see `mico playing` for IDs).
    Transport {
        playback: u64,
        #[command(subcommand)]
        action: TransportCmd,
    },
    /// Cancel a clip that is still being prepared.
    CancelImport { clip: String },
    /// Stop a clip, or every clip when none is given.
    Stop { clip: Option<String> },
    /// List clips in the library.
    #[command(alias = "ls")]
    List,
    /// Import audio files into the library.
    Import {
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// Name for the clip (only with a single file).
        #[arg(long)]
        name: Option<String>,
    },
    /// Remove a clip from the library.
    #[command(alias = "rm")]
    Remove { clip: String },
    /// Change a clip's settings.
    Set {
        clip: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long, allow_hyphen_values = true)]
        gain: Option<f32>,
        /// The Soundboard node the clip plays out of (see `mico node`).
        #[arg(long)]
        board: Option<String>,
        #[arg(long, value_enum)]
        retrigger: Option<RetriggerArg>,
        /// Hotkey such as "Ctrl+Alt+1"; empty string clears it.
        #[arg(long)]
        hotkey: Option<String>,
        /// Pad colour such as "#ff8800"; empty string clears it.
        #[arg(long)]
        color: Option<String>,
    },
    /// Show or set a level in dB (mic, clips, clips-to-monitor, mic-to-monitor, master, monitor).
    Level {
        target: Option<String>,
        /// Level in dB, or "off".
        #[arg(allow_hyphen_values = true)]
        db: Option<String>,
    },
    /// Mute mic, clips or monitor (on, off or toggle; default toggle).
    Mute {
        #[arg(value_enum)]
        target: MuteArg,
        #[arg(value_enum, default_value = "toggle")]
        state: SwitchArg,
    },
    /// Unmute mic, clips or monitor.
    Unmute {
        #[arg(value_enum)]
        target: MuteArg,
    },
    /// List audio devices.
    Devices,
    /// Choose the real microphone: a device name, "default" or "none".
    Mic { device: String },
    /// Choose where you hear clips: a device name, "default" or "none".
    Monitor { device: String },
    /// Show the daemon state.
    Status,
    /// Show settings, or change them: when the mic opens, which channel of a stereo mic.
    Settings {
        /// `on-demand` (while an app records Mico Mic) or `always`.
        #[arg(long, value_parser = ["on-demand", "always"])]
        mic_open: Option<String>,
        /// `mono-mix`, `left` or `right`.
        #[arg(long, value_parser = ["mono-mix", "left", "right"])]
        mic_channel: Option<String>,
        /// Tempo for tempo-synced plugins, in BPM (20–300).
        #[arg(long)]
        tempo: Option<f64>,
        /// Time signature for tempo-synced plugins, e.g. `3/4` or `6/8`.
        #[arg(long)]
        meter: Option<String>,
    },
    /// Print events as they happen (meters with --meters).
    Watch {
        #[arg(long)]
        meters: bool,
    },
    /// List installed effect plugins (CLAP, LV2, LADSPA).
    Plugins {
        /// Only plugins whose name contains this.
        query: Option<String>,
        /// Look for newly installed plugins first.
        #[arg(long)]
        rescan: bool,
        /// Also list plugins Mico cannot use, with the reason.
        #[arg(long)]
        all: bool,
        /// Show Mico Picks and where to get missing plugins.
        #[arg(long)]
        catalog: bool,
    },
    /// Install plugins from Mico's registry and manage Mico's plugin folder.
    Plugin {
        #[command(subcommand)]
        action: PluginCmd,
    },
    /// Effects on your microphone (list them when no action is given).
    Fx {
        #[command(subcommand)]
        action: Option<FxCmd>,
    },
    /// The routing graph: what the call and your headphones hear (shown when no action is
    /// given; `--json` prints it in the form `mico route apply` reads).
    Route {
        #[command(subcommand)]
        action: Option<RouteCmd>,
    },
    /// The patch's nodes and their settings (listed when no action is given).
    Node {
        #[command(subcommand)]
        action: Option<NodeCmd>,
    },
    /// Diagnose problems (a checklist; --report writes everything to one file for a bug report).
    Doctor {
        /// Write a full report (checks, settings, recent log, sound-server state) to FILE.
        #[arg(long, value_name = "FILE", num_args = 0..=1)]
        report: Option<Option<PathBuf>>,
    },
    /// Show the daemon's log.
    Logs {
        /// Keep printing new lines.
        #[arg(short, long)]
        follow: bool,
        /// How many lines to show.
        #[arg(short = 'n', long, default_value_t = 50)]
        lines: usize,
    },
    /// Debugging tools.
    Debug {
        #[command(subcommand)]
        action: DebugCmd,
    },
    /// Start, stop or restart the daemon.
    Daemon {
        #[arg(value_enum)]
        action: DaemonAction,
    },
}

#[derive(Subcommand, Debug)]
pub enum TransportCmd {
    /// Fade out and hold the playhead.
    Pause,
    /// Resume a paused playback.
    Resume,
    /// Jump to a position in seconds.
    Seek { secs: f64 },
    /// Enable or disable looping.
    Loop {
        #[arg(value_enum)]
        state: LoopArg,
    },
    /// Adjust this playback's volume in dB.
    Gain {
        #[arg(allow_hyphen_values = true)]
        db: f32,
    },
    /// Stop this playback.
    Stop,
    /// Fade this playback out over SECS seconds, then stop it.
    Fade { secs: f64 },
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum LoopArg {
    On,
    Off,
}

#[derive(Subcommand, Debug)]
pub enum DebugCmd {
    /// Change what the daemon logs while it runs: error, warn, info, debug, trace, or a filter
    /// such as "info,mico_fx=debug".
    Level { filter: String },
    /// Record what the call hears (Mico Mic) to a WAV file and measure it.
    Record {
        /// Seconds to record.
        #[arg(long, default_value_t = 5.0)]
        secs: f32,
        /// Output file (default: mico-mic-<time>.wav).
        file: Option<PathBuf>,
    },
}

#[derive(Subcommand, Debug)]
pub enum PluginCmd {
    /// Print the Mico plugin directory.
    Dir,
    /// List plugin files in Mico's plugin directory, with updates from the registry.
    List {
        #[command(flatten)]
        registry: RegistryArgs,
    },
    /// List every plugin in Mico's registry.
    Catalog {
        #[command(flatten)]
        registry: RegistryArgs,
    },
    /// Find registry plugins by name, id, category or tag.
    Search {
        query: String,
        #[command(flatten)]
        registry: RegistryArgs,
    },
    /// Show a registry plugin: what it does, its builds and how to install it.
    Info {
        id: String,
        #[command(flatten)]
        registry: RegistryArgs,
    },
    /// Install a registry plugin by id, or a trusted local .clap, .so or .lv2 artifact.
    Install {
        /// A registry id (`rnnoise-lv2`), or a path to a local plugin file.
        plugin: PathBuf,
        #[command(flatten)]
        registry: RegistryArgs,
    },
    /// Same as `install` with a registry id.
    #[command(hide = true)]
    Get {
        id: String,
        #[command(flatten)]
        registry: RegistryArgs,
    },
    /// Install newer reviewed builds of plugins installed from the registry.
    Update {
        /// One plugin; all of them when omitted.
        id: Option<String>,
        #[command(flatten)]
        registry: RegistryArgs,
    },
    /// Remove a plugin installed from the registry (by id) or a managed file (by filename).
    Remove { name: std::ffi::OsString },
}

#[derive(clap::Args, Debug, Clone, Copy)]
pub struct RegistryArgs {
    /// Use the registry built into this Mico, without the network.
    #[arg(long)]
    pub offline: bool,
    /// Fetch the registry from GitHub even if the copy from the last hour is still fresh.
    #[arg(long, conflicts_with = "offline")]
    pub refresh: bool,
}

#[derive(Subcommand, Debug)]
pub enum RouteCmd {
    /// Check a routing file (TOML like routing.toml, or JSON) without applying it.
    Check { file: PathBuf },
    /// Apply a routing file. It names the revision it was edited from; if the routing changed
    /// since, nothing is applied.
    Apply {
        file: PathBuf,
        /// Apply even with warnings.
        #[arg(long)]
        accept_warnings: bool,
    },
    /// Put a plugin on a cable: `mico route insert "Input Sensitivity" --on mic-call`.
    Insert {
        plugin: String,
        /// The cable's id (see `mico route`).
        #[arg(long)]
        on: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum NodeCmd {
    /// Change a node's level (dB), pan or name: `mico node set board --gain -6`.
    Set {
        node: String,
        #[arg(long, allow_hyphen_values = true)]
        gain: Option<f32>,
        /// -1 (left) to 1 (right), for Pan nodes.
        #[arg(long, allow_hyphen_values = true)]
        pan: Option<f32>,
        /// A new name; an empty name goes back to the default.
        #[arg(long)]
        name: Option<String>,
    },
    /// Turn a node on (unmute a source or output, stop bypassing an effect).
    On { node: String },
    /// Turn a node off (mute a source or output, bypass an effect).
    Off { node: String },
}

#[derive(Subcommand, Debug)]
pub enum FxCmd {
    /// List effects and their controls.
    #[command(alias = "ls")]
    List,
    /// Add an effect at the end of the chain (plugin name or reference, see `mico plugins`).
    Add {
        plugin: String,
        /// Start with a preset from `mico plugins --catalog`.
        #[arg(long)]
        preset: Option<String>,
    },
    /// Remove an effect (by name or id).
    #[command(alias = "rm")]
    Remove { effect: String },
    /// Turn an effect on.
    On { effect: String },
    /// Turn an effect off (bypass).
    Off { effect: String },
    /// Set a control: `mico fx set input-sensitivity threshold -45`.
    Set {
        effect: String,
        key: String,
        #[arg(allow_hyphen_values = true)]
        value: String,
    },
    /// Open the editor for a hosted plugin.
    Editor { effect: String },
    /// Play a MIDI note (velocity 0 releases it).
    Note {
        effect: String,
        pitch: u8,
        velocity: u8,
    },
    /// Patch the microphone and instrument into a vocoder and preview it in headphones.
    Vocoder { effect: String },
    /// Move an effect to a position (1 = first).
    Move { effect: String, position: usize },
    /// Keep the mic open and show the level at each effect until Ctrl+C.
    Test,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum RetriggerArg {
    Restart,
    Overlap,
    Toggle,
}

impl From<RetriggerArg> for RetriggerName {
    fn from(r: RetriggerArg) -> Self {
        match r {
            RetriggerArg::Restart => RetriggerName::Restart,
            RetriggerArg::Overlap => RetriggerName::Overlap,
            RetriggerArg::Toggle => RetriggerName::Toggle,
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum MuteArg {
    Mic,
    Clips,
    Monitor,
}

impl From<MuteArg> for MuteTarget {
    fn from(m: MuteArg) -> Self {
        match m {
            MuteArg::Mic => MuteTarget::Mic,
            MuteArg::Clips => MuteTarget::Clips,
            MuteArg::Monitor => MuteTarget::Monitor,
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum SwitchArg {
    On,
    Off,
    Toggle,
}

impl From<SwitchArg> for Switch {
    fn from(s: SwitchArg) -> Self {
        match s {
            SwitchArg::On => Switch::On,
            SwitchArg::Off => Switch::Off,
            SwitchArg::Toggle => Switch::Toggle,
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum DaemonAction {
    Start,
    Stop,
    Restart,
}
