//! Mico's patch: what the call and your headphones hear (ADR 0002).
//!
//! A [`Graph`] is a set of [`Node`]s joined by [`Link`]s from an output port to an input port.
//! It is the persisted routing (`routing.toml`), the protocol type (`get_graph`,
//! `apply_graph`) and what the daemon compiles into its audio engine. Node positions on the
//! canvas are presentation and live in the window's own file, so moving a module never
//! changes the sound.
//!
//! ```text
//!  Microphone ──────────────► Mico Mic
//!  Soundboard ──┬───────────► Mico Mic
//!               └───────────► Headphones
//! ```
//!
//! Rules (checked by [`validate`]):
//! - Every output feeds any number of inputs, and every input sums any number of cables, each
//!   with its own gain. Mixer, Adder and the outputs (Mico Mic, Output) sum them themselves;
//!   for the other nodes the engine sums them first ([`summed`]).
//! - Every node has `enabled`: off bypasses what sound passes through (effects, Vocoder,
//!   Gain, Pan: [`NodeKind::bypasses`]) and silences the rest (sources, Mixer, Adder, outputs).
//!   Node settings (gains, pan, plugin params) live on the node.
//! - Exactly one Mico Mic ([`CALL`]). At most one Microphone ([`MIC`]) and one Output
//!   ([`HEADPHONES`]) until the backend opens one stream per device node. Up to
//!   [`MAX_BOARDS`] Soundboards; each clip plays out of the board it belongs to.
//! - No cycles; every link joins an existing output port to an existing input port.
//! - Size limits keep the graph within the real-time budget.
//!
//! Channels: the Microphone is mono, every other port stereo. Mono into stereo is duplicated.
//!
//! The *default mic chain* ([`mic_chain`]) is the run of Plugin nodes that starts at the
//! Microphone; the legacy `mico fx` commands edit it ([`chain_insert`], [`chain_remove`],
//! [`chain_move`]). Routing files of version 1 load into these types and are converted by
//! [`migrate_v1`].

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Version of the routing file format.
pub const ROUTING_VERSION: u32 = 2;

/// The Microphone (singleton for now).
pub const MIC: &str = "mic";
/// The default Soundboard.
pub const BOARD: &str = "board";
/// Mico Mic, what apps record.
pub const CALL: &str = "call";
/// The device Output (singleton for now), "Headphones" by default.
pub const HEADPHONES: &str = "headphones";
/// The board that migration creates for clips that played only in your headphones.
pub const BOARD_PRIVATE: &str = "board-private";
/// The board that migration creates for clips that played only on the call.
pub const BOARD_CALL_ONLY: &str = "board-call";

pub const MAX_PLUGINS: usize = 16;
pub const MAX_MIXES: usize = 16;
pub const MAX_VOCODERS: usize = 8;
pub const MAX_APPLICATIONS: usize = 16;
pub const MAX_BOARDS: usize = 8;
/// Gain, Pan and Meter nodes together.
pub const MAX_UTILITIES: usize = 32;
pub const MAX_NOTES: usize = 64;
pub const MAX_LINKS: usize = 128;
/// Gains (cables and nodes) are at most this (dB); -inf (`null` in JSON) is silence.
pub const MAX_GAIN_DB: f32 = 24.0;
/// Kept for clients of protocol 1.x.
pub const MAX_LINK_GAIN_DB: f32 = MAX_GAIN_DB;

/// What a node does.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NodeKind {
    /// Your real microphone after its level. Output `out` (mono).
    Microphone {
        #[serde(default, with = "db_or_null")]
        gain_db: f32,
    },
    /// Clips: every clip of this board, after its level. Output `out`.
    Soundboard {
        #[serde(default, with = "db_or_null")]
        gain_db: f32,
    },
    /// Plays its clips one after another, like a music player: a board ([`NodeKind::is_board`])
    /// whose clips are its playlist, in library order. Output `out`.
    Player {
        #[serde(default, with = "db_or_null")]
        gain_db: f32,
        #[serde(flatten)]
        settings: PlayerSettings,
    },
    /// Stereo playback from a desktop application. Output `out`. `exclusive`: the app plays
    /// only into Mico, not to its usual output (where the platform allows it).
    Application {
        application: Application,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        exclusive: bool,
    },
    /// An effect or instrument plugin run by the effects host. Input `in` (and `sidechain`),
    /// output `out`; an instrument (`source`) has no audio input. A plugin that takes notes
    /// (`notes`) has a `notes` input.
    Plugin {
        /// Plugin reference (`clap:…`, `lv2:…`, `ladspa:…`, `vst3:…`).
        plugin: String,
        /// Persisted port layout so an unavailable plugin keeps its routing.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<bool>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sidechain: bool,
        /// Takes notes (from a Keyboard) on its `notes` input.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        notes: bool,
        /// Control values by key. Live changes update these without a new revision.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        params: BTreeMap<String, f32>,
    },
    /// Shapes its stereo carrier by the frequency envelopes of its voice input.
    Vocoder {
        #[serde(flatten)]
        settings: VocoderSettings,
    },
    /// Sums any number of cables into `in`; output `out`.
    Mix,
    /// An element that only adds: any number of cables into `in`, their sum at `out`. No
    /// level and no settings; it groups cables (drawn as a small round element).
    Add,
    /// A level. Input `in`, output `out`.
    Gain {
        #[serde(default, with = "db_or_null")]
        gain_db: f32,
    },
    /// Stereo balance, -1 (left) to 1 (right). Input `in`, output `out`.
    Pan {
        #[serde(default)]
        pan: f32,
    },
    /// Shows its input: levels, a scope, a spectrum or the stereo image ([`MeterView`]).
    /// Input `in`.
    Meter {
        #[serde(default, skip_serializing_if = "MeterView::is_default")]
        view: MeterView,
    },
    /// Plays notes (an on-screen piano or the computer keyboard). Output `notes`, to
    /// instruments.
    Keyboard,
    /// Moves a plugin control back and forth over time. No ports.
    Lfo {
        #[serde(flatten)]
        target: ModTarget,
        rate_hz: f32,
        #[serde(default)]
        shape: LfoShape,
        /// Where the wave starts, as a share of a cycle (0..1).
        #[serde(default, skip_serializing_if = "is_zero")]
        phase: f32,
        /// Where in a cycle the wave turns (0..1, 0.5 even): a triangle's slope, a square's
        /// duty, a sine's lean.
        #[serde(default = "half")]
        skew: f32,
    },
    /// Moves a plugin control with the level of its input `in`.
    Follower {
        #[serde(flatten)]
        target: ModTarget,
        attack_ms: f32,
        release_ms: f32,
    },
    /// A comment on the canvas. No ports, no sound.
    Note {
        #[serde(default)]
        text: String,
    },
    /// What apps hear as Mico Mic: the sum of its cables, its level, then the safety
    /// limiter. Input `in` (any number of cables).
    MicoMic {
        #[serde(default, with = "db_or_null")]
        gain_db: f32,
    },
    /// A playback device (your headphones): the sum of its cables, its level, then a
    /// limiter. Input `in` (any number of cables).
    #[serde(alias = "headphones")]
    Output {
        #[serde(default, with = "db_or_null")]
        gain_db: f32,
    },
}

/// The band count and the center frequencies of the first and last filters.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VocoderSettings {
    pub bands: u8,
    pub low_hz: u16,
    pub high_hz: u16,
}

impl VocoderSettings {
    pub const MIN_BANDS: u8 = 4;
    pub const MAX_BANDS: u8 = 32;
    pub const MIN_HZ: u16 = 50;
    pub const MAX_HZ: u16 = 16_000;
    pub const MIN_SPAN_HZ: u16 = 100;

    pub fn valid(self) -> bool {
        (Self::MIN_BANDS..=Self::MAX_BANDS).contains(&self.bands)
            && self.low_hz >= Self::MIN_HZ
            && self.high_hz <= Self::MAX_HZ
            && self.high_hz.saturating_sub(self.low_hz) >= Self::MIN_SPAN_HZ
    }
}

impl Default for VocoderSettings {
    fn default() -> Self {
        Self {
            bands: 18,
            low_hz: 140,
            high_hz: 7200,
        }
    }
}

/// The plugin control a modulator (LFO, Follower) moves, and the range it moves it over (in the
/// control's own units; `min` may be above `max` to move it the other way).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ModTarget {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_node: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_param: Option<String>,
    pub min: f32,
    pub max: f32,
}

/// How a Player goes on at the end of a track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Repeat {
    /// Stops after the last track.
    #[default]
    Off,
    /// Starts again from the first.
    All,
    /// Plays the same track again.
    One,
}

/// A Player's playback settings. Live: changing them never touches the sound already playing.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlayerSettings {
    pub repeat: Repeat,
    pub shuffle: bool,
    /// The next track starts this long before the current one ends, which fades out (0: one
    /// after the other).
    pub crossfade_secs: f32,
}

impl PlayerSettings {
    pub const MAX_CROSSFADE_SECS: f32 = 12.0;
}

impl Default for PlayerSettings {
    fn default() -> Self {
        Self {
            repeat: Repeat::All,
            shuffle: false,
            crossfade_secs: 0.0,
        }
    }
}

/// What a Meter shows. A live setting: changing it never touches the sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeterView {
    /// Level bar, its recent history and the numbers.
    #[default]
    Levels,
    /// The waveform, held steady on rising zero crossings.
    Scope,
    /// Level per frequency band (20 Hz–20 kHz), with a slow-falling peak hold.
    Spectrum,
    /// Left against right (a vectorscope), their correlation and their levels.
    Stereo,
}

impl MeterView {
    pub const ALL: [MeterView; 4] = [Self::Levels, Self::Scope, Self::Spectrum, Self::Stereo];

    pub fn is_default(&self) -> bool {
        *self == Self::Levels
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Levels => "Levels",
            Self::Scope => "Scope",
            Self::Spectrum => "Spectrum",
            Self::Stereo => "Stereo",
        }
    }
}

/// The wave an LFO follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LfoShape {
    #[default]
    Sine,
    Triangle,
    Square,
    Saw,
}

impl LfoShape {
    pub const ALL: [LfoShape; 4] = [Self::Sine, Self::Triangle, Self::Square, Self::Saw];

    /// The wave at `phase` (0..1) bent by `skew` (0..1; 0.5 leaves it as is): the first half
    /// of the wave takes `skew` of the cycle. From 0 to 1.
    pub fn skewed(self, phase: f64, skew: f64) -> f64 {
        let p = phase.rem_euclid(1.0);
        let k = skew.clamp(0.02, 0.98);
        let q = if p < k {
            0.5 * p / k
        } else {
            0.5 + 0.5 * (p - k) / (1.0 - k)
        };
        self.at(q)
    }

    /// The wave at `phase` (0..1), from 0 to 1.
    pub fn at(self, phase: f64) -> f64 {
        let p = phase.rem_euclid(1.0);
        match self {
            Self::Sine => 0.5 - 0.5 * (p * std::f64::consts::TAU).cos(),
            Self::Triangle => 1.0 - (2.0 * p - 1.0).abs(),
            Self::Square => f64::from(u8::from(p >= 0.5)),
            Self::Saw => p,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Sine => "Sine",
            Self::Triangle => "Triangle",
            Self::Square => "Square",
            Self::Saw => "Saw",
        }
    }
}

/// Where a node kind is offered (spawn menu) and how it is colored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Group {
    Inputs,
    Sources,
    Effects,
    Utilities,
    Outputs,
}

fn yes() -> bool {
    true
}

fn half() -> f32 {
    0.5
}

fn is_zero(x: &f32) -> bool {
    *x == 0.0
}

fn is_true(b: &bool) -> bool {
    *b
}

impl NodeKind {
    /// The control a modulator moves, for LFO and Follower nodes.
    pub fn mod_target(&self) -> Option<&ModTarget> {
        match self {
            NodeKind::Lfo { target, .. } | NodeKind::Follower { target, .. } => Some(target),
            _ => None,
        }
    }

    pub fn mod_target_mut(&mut self) -> Option<&mut ModTarget> {
        match self {
            NodeKind::Lfo { target, .. } | NodeKind::Follower { target, .. } => Some(target),
            _ => None,
        }
    }

    pub const fn microphone() -> Self {
        Self::Microphone { gain_db: 0.0 }
    }

    pub const fn soundboard() -> Self {
        Self::Soundboard { gain_db: 0.0 }
    }

    pub fn player() -> Self {
        Self::Player {
            gain_db: 0.0,
            settings: PlayerSettings::default(),
        }
    }

    /// Clips play out of it: a Soundboard or a Player.
    pub fn is_board(&self) -> bool {
        matches!(self, NodeKind::Soundboard { .. } | NodeKind::Player { .. })
    }

    pub const fn mico_mic() -> Self {
        Self::MicoMic { gain_db: 0.0 }
    }

    pub const fn output() -> Self {
        Self::Output { gain_db: 0.0 }
    }

    pub const fn meter() -> Self {
        Self::Meter {
            view: MeterView::Levels,
        }
    }

    pub const fn gain() -> Self {
        Self::Gain { gain_db: 0.0 }
    }

    pub fn plugin(plugin: impl Into<String>) -> Self {
        Self::Plugin {
            plugin: plugin.into(),
            source: None,
            sidechain: false,
            notes: false,
            params: BTreeMap::new(),
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            NodeKind::Microphone { .. } => "Microphone",
            NodeKind::Soundboard { .. } => "Soundboard",
            NodeKind::Player { .. } => "Player",
            NodeKind::Application { .. } => "Application",
            NodeKind::Plugin { .. } => "Plugin",
            NodeKind::Mix => "Mixer",
            NodeKind::Add => "Adder",
            NodeKind::Gain { .. } => "Gain",
            NodeKind::Pan { .. } => "Pan",
            NodeKind::Meter { .. } => "Meter",
            NodeKind::Keyboard => "Keyboard",
            NodeKind::Lfo { .. } => "LFO",
            NodeKind::Follower { .. } => "Envelope Follower",
            NodeKind::Note { .. } => "Note",
            NodeKind::Vocoder { .. } => "Vocoder",
            NodeKind::MicoMic { .. } => "Mico Mic",
            NodeKind::Output { .. } => "Output",
        }
    }

    /// Prefix of generated node ids.
    pub fn id_prefix(&self) -> &'static str {
        match self {
            NodeKind::Microphone { .. } => MIC,
            NodeKind::Soundboard { .. } => BOARD,
            NodeKind::Player { .. } => "player",
            NodeKind::Application { .. } => "app",
            NodeKind::Plugin { .. } => "plugin",
            NodeKind::Mix => "mix",
            NodeKind::Add => "add",
            NodeKind::Gain { .. } => "gain",
            NodeKind::Pan { .. } => "pan",
            NodeKind::Meter { .. } => "meter",
            NodeKind::Keyboard => "keys",
            NodeKind::Lfo { .. } => "lfo",
            NodeKind::Follower { .. } => "follower",
            NodeKind::Note { .. } => "note",
            NodeKind::Vocoder { .. } => "vocoder",
            NodeKind::MicoMic { .. } => CALL,
            NodeKind::Output { .. } => "output",
        }
    }

    pub fn group(&self) -> Group {
        match self {
            NodeKind::Microphone { .. } | NodeKind::Application { .. } | NodeKind::Keyboard => {
                Group::Inputs
            }
            NodeKind::Soundboard { .. } | NodeKind::Player { .. } => Group::Sources,
            NodeKind::Plugin { .. } if self.is_plugin_source() => Group::Sources,
            NodeKind::Plugin { .. } | NodeKind::Vocoder { .. } => Group::Effects,
            NodeKind::Mix
            | NodeKind::Add
            | NodeKind::Gain { .. }
            | NodeKind::Pan { .. }
            | NodeKind::Meter { .. }
            | NodeKind::Lfo { .. }
            | NodeKind::Follower { .. }
            | NodeKind::Note { .. } => Group::Utilities,
            NodeKind::MicoMic { .. } | NodeKind::Output { .. } => Group::Outputs,
        }
    }

    /// Off lets sound through this node unchanged instead of silencing it: effects (a
    /// Vocoder passes its voice), Gain and Pan. Sources, Mixers, Adders and outputs go
    /// silent.
    pub fn bypasses(&self) -> bool {
        matches!(
            self,
            NodeKind::Plugin { .. }
                | NodeKind::Vocoder { .. }
                | NodeKind::Gain { .. }
                | NodeKind::Pan { .. }
        ) && !self.is_plugin_source()
    }

    pub fn is_plugin_source(&self) -> bool {
        match self {
            Self::Plugin { source, plugin, .. } => {
                // Graphs saved by the first VST3 build only contain instruments.
                source.unwrap_or_else(|| plugin.starts_with("vst3:"))
            }
            _ => false,
        }
    }

    /// The node's own level, for kinds that have one.
    pub fn gain_db(&self) -> Option<f32> {
        match *self {
            NodeKind::Microphone { gain_db }
            | NodeKind::Soundboard { gain_db }
            | NodeKind::Player { gain_db, .. }
            | NodeKind::Gain { gain_db }
            | NodeKind::MicoMic { gain_db }
            | NodeKind::Output { gain_db } => Some(gain_db),
            _ => None,
        }
    }

    /// Sets the node's own level; false if this kind has none.
    pub fn set_gain_db(&mut self, db: f32) -> bool {
        match self {
            NodeKind::Microphone { gain_db }
            | NodeKind::Soundboard { gain_db }
            | NodeKind::Player { gain_db, .. }
            | NodeKind::Gain { gain_db }
            | NodeKind::MicoMic { gain_db }
            | NodeKind::Output { gain_db } => {
                *gain_db = db;
                true
            }
            _ => false,
        }
    }

    /// Input ports.
    pub fn inputs(&self) -> &'static [PortSpec] {
        // every input sums its cables: Mixer and the outputs natively, the rest through a
        // mixer the engine puts in front of them ([`summed`])
        const IN: PortSpec = PortSpec {
            name: "in",
            channels: 2,
            multi: true,
        };
        const SUM: PortSpec = IN;
        const NOTES: PortSpec = PortSpec {
            name: "notes",
            channels: 0,
            multi: true,
        };
        match self {
            NodeKind::Microphone { .. }
            | NodeKind::Soundboard { .. }
            | NodeKind::Player { .. }
            | NodeKind::Application { .. }
            | NodeKind::Keyboard
            | NodeKind::Lfo { .. }
            | NodeKind::Note { .. } => &[],
            NodeKind::Plugin { notes: true, .. } if self.is_plugin_source() => &[NOTES],
            NodeKind::Plugin { .. } if self.is_plugin_source() => &[],
            NodeKind::Plugin {
                sidechain: true, ..
            } => &[
                IN,
                PortSpec {
                    name: "sidechain",
                    ..IN
                },
            ],
            NodeKind::Plugin { notes: true, .. } => &[IN, NOTES],
            NodeKind::Mix | NodeKind::Add | NodeKind::MicoMic { .. } | NodeKind::Output { .. } => {
                &[SUM]
            }
            NodeKind::Vocoder { .. } => &[
                PortSpec {
                    name: "voice",
                    ..IN
                },
                PortSpec {
                    name: "carrier",
                    ..IN
                },
            ],
            NodeKind::Plugin { .. }
            | NodeKind::Gain { .. }
            | NodeKind::Pan { .. }
            | NodeKind::Follower { .. }
            | NodeKind::Meter { .. } => &[IN],
        }
    }

    /// Sums the cables into its inputs itself (with a gain and meter per cable).
    pub fn sums(&self) -> bool {
        matches!(
            self,
            NodeKind::Mix | NodeKind::Add | NodeKind::MicoMic { .. } | NodeKind::Output { .. }
        )
    }

    /// Has an input for sound (not only notes).
    pub fn takes_sound(&self) -> bool {
        self.inputs().iter().any(|p| p.channels > 0)
    }

    /// Output ports. Every output feeds any number of cables.
    pub fn outputs(&self) -> &'static [PortSpec] {
        const OUT: PortSpec = PortSpec {
            name: "out",
            channels: 2,
            multi: true,
        };
        match self {
            NodeKind::Microphone { .. } => &[PortSpec {
                name: "out",
                channels: 1,
                multi: true,
            }],
            NodeKind::Soundboard { .. }
            | NodeKind::Player { .. }
            | NodeKind::Plugin { .. }
            | NodeKind::Mix
            | NodeKind::Add
            | NodeKind::Gain { .. }
            | NodeKind::Pan { .. }
            | NodeKind::Vocoder { .. }
            | NodeKind::Application { .. } => &[OUT],
            NodeKind::Keyboard => &[PortSpec {
                name: "notes",
                channels: 0,
                multi: true,
            }],
            NodeKind::Meter { .. }
            | NodeKind::Note { .. }
            | NodeKind::Lfo { .. }
            | NodeKind::Follower { .. }
            | NodeKind::MicoMic { .. }
            | NodeKind::Output { .. } => &[],
        }
    }

    /// The id a node of this kind must have, for kinds limited to one.
    pub fn singleton_id(&self) -> Option<&'static str> {
        match self {
            NodeKind::Microphone { .. } => Some(MIC),
            NodeKind::MicoMic { .. } => Some(CALL),
            NodeKind::Output { .. } => Some(HEADPHONES),
            _ => None,
        }
    }
}

/// A desktop application with a playback stream on the sound server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Application {
    /// Stable identity across playback stream and sound-server restarts.
    pub id: String,
    pub name: String,
    /// Preferred title or playback stream name within this application.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

impl Application {
    /// Match identity shared by the graph and its capture feed.
    pub fn source_key(&self) -> String {
        format!(
            "{}:{}{}",
            self.id.len(),
            self.id,
            self.title.as_deref().unwrap_or_default()
        )
    }

    pub fn display_name(&self) -> String {
        self.title.as_ref().map_or_else(
            || self.name.clone(),
            |title| format!("{} · {title}", self.name),
        )
    }
}

/// A port of a node kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortSpec {
    pub name: &'static str,
    /// Audio channels; 0 for a notes port.
    pub channels: u8,
    /// Takes (input) or feeds (output) more than one link.
    pub multi: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Node {
    /// Stable id: letters, digits, `-` and `_`. Plugin nodes use the effect's id.
    pub id: String,
    #[serde(flatten)]
    pub kind: NodeKind,
    /// Name shown instead of the kind's (e.g. "Headphones").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Off bypasses an effect, Vocoder, Gain or Pan and silences the rest
    /// ([`NodeKind::bypasses`]). A live setting.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub enabled: bool,
}

impl Node {
    pub fn new(id: impl Into<String>, kind: NodeKind) -> Self {
        Self {
            id: id.into(),
            kind,
            label: None,
            enabled: true,
        }
    }

    pub fn labelled(mut self, label: &str) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn title(&self) -> &str {
        self.label.as_deref().unwrap_or_else(|| match &self.kind {
            NodeKind::Application { application, .. } => &application.name,
            kind => kind.label(),
        })
    }
}

/// One end of a link: `node:port`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Endpoint {
    pub node: String,
    pub port: String,
}

impl Endpoint {
    pub fn new(node: &str, port: &str) -> Self {
        Self {
            node: node.into(),
            port: port.into(),
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        let (n, p) = s.split_once(':')?;
        (!n.is_empty() && !p.is_empty()).then(|| Self::new(n, p))
    }
}

impl fmt::Display for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.node, self.port)
    }
}

impl Serialize for Endpoint {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Endpoint {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Endpoint::parse(&s)
            .ok_or_else(|| serde::de::Error::custom(format!("'{s}' is not node:port")))
    }
}

/// A mixer level bound to a link in routing version 1 (read only by [`migrate_v1`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkLevel {
    /// The v1 "hear myself" level.
    MicToMonitor,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Link {
    pub id: String,
    pub from: Endpoint,
    pub to: Endpoint,
    /// Gain of this cable (dB; `null` = silence).
    #[serde(default, with = "db_or_null")]
    pub gain_db: f32,
    /// Version 1 only; [`migrate_v1`] folds it into `gain_db`.
    #[serde(default, rename = "level", skip_serializing)]
    pub v1_level: Option<LinkLevel>,
}

impl Link {
    pub fn new(id: &str, from: (&str, &str), to: (&str, &str)) -> Self {
        Self {
            id: id.into(),
            from: Endpoint::new(from.0, from.1),
            to: Endpoint::new(to.0, to.1),
            gain_db: 0.0,
            v1_level: None,
        }
    }

    pub fn with_gain(mut self, db: f32) -> Self {
        self.gain_db = db;
        self
    }
}

/// Adds two levels in dB, where -inf is silence.
pub fn add_db(a: f32, b: f32) -> f32 {
    if a.is_finite() && b.is_finite() {
        a + b
    } else {
        f32::NEG_INFINITY
    }
}

mod db_or_null {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &f32, s: S) -> Result<S::Ok, S::Error> {
        if v.is_finite() {
            s.serialize_f32(*v)
        } else {
            // TOML has no null: -inf is written as a very low number and read back as silence.
            s.serialize_f32(-1000.0)
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<f32, D::Error> {
        Ok(match Option::<f32>::deserialize(d)? {
            Some(v) if v > -999.0 => v,
            _ => f32::NEG_INFINITY,
        })
    }
}

/// The routing graph.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Graph {
    /// Bumped by the daemon on every structural change (nodes, links, cable gains). Live
    /// settings ([`Graph::structure`] leaves them out) keep it. `apply_graph` names the
    /// revision it edits.
    #[serde(default)]
    pub revision: u64,
    #[serde(default, rename = "node")]
    pub nodes: Vec<Node>,
    #[serde(default, rename = "link")]
    pub links: Vec<Link>,
}

impl Graph {
    pub fn node(&self, id: &str) -> Option<&Node> {
        self.nodes.iter().find(|n| n.id == id)
    }

    pub fn node_mut(&mut self, id: &str) -> Option<&mut Node> {
        self.nodes.iter_mut().find(|n| n.id == id)
    }

    pub fn link(&self, id: &str) -> Option<&Link> {
        self.links.iter().find(|l| l.id == id)
    }

    pub fn link_mut(&mut self, id: &str) -> Option<&mut Link> {
        self.links.iter_mut().find(|l| l.id == id)
    }

    /// Links leaving `node` (any port).
    pub fn links_from<'a>(&'a self, node: &'a str) -> impl Iterator<Item = &'a Link> + 'a {
        self.links.iter().filter(move |l| l.from.node == node)
    }

    /// Links entering `node` (any port).
    pub fn links_to<'a>(&'a self, node: &'a str) -> impl Iterator<Item = &'a Link> + 'a {
        self.links.iter().filter(move |l| l.to.node == node)
    }

    /// Plugin nodes in graph order.
    pub fn plugins(&self) -> impl Iterator<Item = &Node> {
        self.nodes
            .iter()
            .filter(|n| matches!(n.kind, NodeKind::Plugin { .. }))
    }

    /// Soundboard and Player nodes (what clips play out of) in graph order.
    pub fn boards(&self) -> impl Iterator<Item = &Node> {
        self.nodes.iter().filter(|n| n.kind.is_board())
    }

    /// An unused link id (`link-<n>`).
    pub fn new_link_id(&self) -> String {
        let n = self
            .links
            .iter()
            .filter_map(|l| l.id.strip_prefix("link-")?.parse::<u64>().ok())
            .max()
            .unwrap_or(0);
        format!("link-{}", n + 1)
    }

    /// An unused node id with this prefix (`mix-<n>`).
    pub fn new_node_id(&self, prefix: &str) -> String {
        (1..)
            .map(|n| format!("{prefix}-{n}"))
            .find(|id| self.node(id).is_none())
            .expect("unbounded")
    }

    /// Adds `kind` unconnected and returns its id: the kind's fixed id for singletons,
    /// otherwise a new one from its prefix.
    pub fn add_node(&mut self, kind: NodeKind) -> String {
        let id = match kind.singleton_id() {
            Some(id) if self.node(id).is_none() => id.to_string(),
            _ => self.new_node_id(kind.id_prefix()),
        };
        self.nodes.push(Node::new(&id, kind));
        id
    }

    /// Connects `from` to `to` and returns the cable's id. An input that takes one cable
    /// loses its previous one (inputs of sound and notes all sum); an existing identical
    /// cable is reused.
    pub fn connect(&mut self, from: &Endpoint, to: &Endpoint) -> String {
        if let Some(l) = self.links.iter().find(|l| &l.from == from && &l.to == to) {
            return l.id.clone();
        }
        let multi = self
            .node(&to.node)
            .and_then(|n| n.kind.inputs().iter().find(|p| p.name == to.port))
            .is_some_and(|p| p.multi);
        if !multi {
            self.links.retain(|l| &l.to != to);
        }
        let id = self.new_link_id();
        self.links.push(Link {
            id: id.clone(),
            from: from.clone(),
            to: to.clone(),
            gain_db: 0.0,
            v1_level: None,
        });
        id
    }

    /// Removes node `id` and its cables. An effect that had an input is bridged: what it fed
    /// is fed from its input instead, so removing it keeps the signal flowing.
    pub fn remove_node(&mut self, id: &str) -> Option<Node> {
        let i = self.nodes.iter().position(|n| n.id == id)?;
        // modulators aimed at it lose their target
        for n in &mut self.nodes {
            if let Some(t) = n.kind.mod_target_mut()
                && t.target_node.as_deref() == Some(id)
            {
                t.target_node = None;
                t.target_param = None;
            }
        }
        let bridge = matches!(
            self.nodes[i].kind,
            NodeKind::Plugin { .. } | NodeKind::Gain { .. } | NodeKind::Pan { .. }
        );
        let inputs: Vec<Endpoint> = if bridge {
            self.links_to(id)
                .filter(|l| l.to.port == "in")
                .map(|l| l.from.clone())
                .collect()
        } else {
            Vec::new()
        };
        self.links.retain(|l| l.to.node != id);
        // every cable in now feeds what the node fed
        let outs: Vec<Link> = self.links_from(id).cloned().collect();
        self.links.retain(|l| l.from.node != id);
        for out in outs {
            for (k, from) in inputs.iter().enumerate() {
                if self.links.iter().any(|l| &l.from == from && l.to == out.to) {
                    continue;
                }
                let mut l = out.clone();
                l.from = from.clone();
                if k > 0 {
                    l.id = self.new_link_id();
                }
                self.links.push(l);
            }
        }
        Some(self.nodes.remove(i))
    }

    /// The graph without its live settings (node `enabled`, node gains, pan, notes, labels
    /// and plugin params): two graphs with the same structure differ only in settings that
    /// apply without recompiling.
    pub fn structure(&self) -> Graph {
        let mut s = self.clone();
        s.revision = 0;
        for n in &mut s.nodes {
            n.enabled = true;
            n.label = None;
            n.kind.set_gain_db(0.0);
            match &mut n.kind {
                NodeKind::Plugin { params, .. } => params.clear(),
                NodeKind::Pan { pan } => *pan = 0.0,
                NodeKind::Note { text } => text.clear(),
                NodeKind::Meter { view } => *view = MeterView::Levels,
                NodeKind::Player { settings, .. } => *settings = PlayerSettings::default(),
                _ => {}
            }
        }
        s
    }

    /// Nodes in processing order (sources first), or the problem if there is a cycle.
    pub fn order(&self) -> Result<Vec<usize>, Problem> {
        let index: HashMap<&str, usize> = self
            .nodes
            .iter()
            .enumerate()
            .map(|(i, n)| (n.id.as_str(), i))
            .collect();
        let mut indegree = vec![0usize; self.nodes.len()];
        let mut next: Vec<Vec<usize>> = vec![Vec::new(); self.nodes.len()];
        for l in &self.links {
            if let (Some(&a), Some(&b)) = (
                index.get(l.from.node.as_str()),
                index.get(l.to.node.as_str()),
            ) {
                next[a].push(b);
                indegree[b] += 1;
            }
        }
        let mut ready: Vec<usize> = (0..self.nodes.len())
            .filter(|&i| indegree[i] == 0)
            .collect();
        ready.reverse();
        let mut order = Vec::with_capacity(self.nodes.len());
        while let Some(i) = ready.pop() {
            order.push(i);
            for &j in next[i].iter().rev() {
                indegree[j] -= 1;
                if indegree[j] == 0 {
                    ready.push(j);
                }
            }
        }
        if order.len() == self.nodes.len() {
            return Ok(order);
        }
        let stuck = (0..self.nodes.len())
            .find(|&i| indegree[i] > 0)
            .expect("cycle");
        let node = &self.nodes[stuck];
        let link = self.links_to(&node.id).find(|l| {
            index
                .get(l.from.node.as_str())
                .is_some_and(|&a| indegree[a] > 0)
        });
        Err(Problem {
            severity: Severity::Error,
            code: ProblemCode::Cycle,
            node: Some(node.id.clone()),
            link: link.map(|l| l.id.clone()),
            message: format!(
                "'{}' feeds back into itself; remove the cable that closes the loop",
                node.title()
            ),
        })
    }

    /// Whether audio from `from` can reach node `to`.
    pub fn reaches(&self, from: &Endpoint, to: &str) -> bool {
        self.reaches_through(from, to, |_| true)
    }

    /// Follows only cables accepted by the caller.
    pub fn reaches_through(
        &self,
        from: &Endpoint,
        to: &str,
        passes: impl Fn(&Link) -> bool,
    ) -> bool {
        let mut seen = BTreeSet::new();
        let mut stack: Vec<&str> = self
            .links_from(&from.node)
            .filter(|l| &l.from == from && passes(l))
            .map(|l| l.to.node.as_str())
            .collect();
        while let Some(n) = stack.pop() {
            if n == to {
                return true;
            }
            if seen.insert(n) {
                stack.extend(
                    self.links_from(n)
                        .filter(|l| passes(l))
                        .map(|l| l.to.node.as_str()),
                );
            }
        }
        false
    }

    /// Whether `from` is heard at node `to`: every node on the way is enabled or bypassed
    /// when off ([`NodeKind::bypasses`]), and every cable and node level is above silence.
    pub fn audible(&self, from: &Endpoint, to: &str) -> bool {
        let open = |id: &str, port: &str| {
            self.node(id).is_some_and(|n| {
                if n.enabled {
                    n.kind.gain_db().is_none_or(f32::is_finite)
                } else {
                    // an off Vocoder passes its voice, not its carrier
                    n.kind.bypasses() && port != "carrier"
                }
            })
        };
        open(&from.node, &from.port)
            && self.reaches_through(from, to, |l| {
                l.gain_db.is_finite() && open(&l.to.node, &l.to.port)
            })
    }
}

/// How bad a [`Problem`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Applied only when the client confirms (`accept_warnings`).
    Warning,
    /// Never applied.
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProblemCode {
    BadId,
    BadApplication,
    DuplicateId,
    MissingNode,
    DuplicateNode,
    UnknownNode,
    UnknownPort,
    InputTaken,
    SelfLink,
    Cycle,
    ChannelMismatch,
    BadGain,
    BadLevel,
    BadVocoder,
    TooLarge,
    /// Headphones-only audio would reach Mico Mic (routing version 1 only).
    PrivateToCall,
    /// The draft was made from an older revision.
    Stale,
    #[serde(other)]
    Other,
}

/// Something wrong with a graph, pointing at the node or cable to fix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Problem {
    pub severity: Severity,
    pub code: ProblemCode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    pub message: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)?;
        match (&self.link, &self.node) {
            (Some(l), _) => write!(f, " (cable {l})"),
            (None, Some(n)) => write!(f, " (node {n})"),
            (None, None) => Ok(()),
        }
    }
}

fn err(code: ProblemCode, node: Option<&str>, link: Option<&str>, message: String) -> Problem {
    Problem {
        severity: Severity::Error,
        code,
        node: node.map(Into::into),
        link: link.map(Into::into),
        message,
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn bad_gain(db: f32) -> bool {
    db.is_nan() || db > MAX_GAIN_DB
}

/// Every problem with `g`, errors first. Empty means it can be applied as is.
pub fn validate(g: &Graph) -> Vec<Problem> {
    use ProblemCode as C;
    let mut out = Vec::new();
    let mut ids = BTreeSet::new();
    let count = |f: fn(&NodeKind) -> bool| g.nodes.iter().filter(|n| f(&n.kind)).count();
    for n in &g.nodes {
        match &n.kind {
            NodeKind::Application { application, .. }
                if application.id.trim().is_empty()
                    || application.id.len() > 512
                    || application.name.trim().is_empty() =>
            {
                out.push(err(
                    C::BadApplication,
                    Some(&n.id),
                    None,
                    "invalid application id".into(),
                ));
            }
            NodeKind::Vocoder { settings } if !settings.valid() => {
                out.push(err(
                    C::BadVocoder,
                    Some(&n.id),
                    None,
                    format!(
                        "Choose {}–{} bands and frequencies {}–{} Hz, at least {} Hz apart",
                        VocoderSettings::MIN_BANDS,
                        VocoderSettings::MAX_BANDS,
                        VocoderSettings::MIN_HZ,
                        VocoderSettings::MAX_HZ,
                        VocoderSettings::MIN_SPAN_HZ,
                    ),
                ));
            }
            NodeKind::Lfo { rate_hz, .. } if !(0.01..=40.0).contains(rate_hz) => {
                out.push(err(
                    C::BadLevel,
                    Some(&n.id),
                    None,
                    "an LFO's rate must be 0.01–40 Hz".into(),
                ));
            }
            NodeKind::Lfo { phase, skew, .. }
                if !(0.0..=1.0).contains(phase) || !(0.0..=1.0).contains(skew) =>
            {
                out.push(err(
                    C::BadLevel,
                    Some(&n.id),
                    None,
                    "an LFO's phase and skew must be 0–1".into(),
                ));
            }
            NodeKind::Follower {
                attack_ms,
                release_ms,
                ..
            } if !(1.0..=10_000.0).contains(attack_ms)
                || !(1.0..=10_000.0).contains(release_ms) =>
            {
                out.push(err(
                    C::BadLevel,
                    Some(&n.id),
                    None,
                    "attack and release must be 1–10000 ms".into(),
                ));
            }
            NodeKind::Pan { pan } if !(-1.0..=1.0).contains(pan) => {
                out.push(err(
                    C::BadLevel,
                    Some(&n.id),
                    None,
                    "pan must be between -1 (left) and 1 (right)".into(),
                ));
            }
            _ => {}
        }
        if let Some(t) = n.kind.mod_target() {
            let target_ok = t.target_node.as_deref().is_none_or(|id| {
                g.node(id)
                    .is_some_and(|x| matches!(x.kind, NodeKind::Plugin { .. }))
            });
            if !target_ok || !t.min.is_finite() || !t.max.is_finite() {
                out.push(err(
                    C::UnknownNode,
                    Some(&n.id),
                    None,
                    format!("'{}' must move a plugin control of this patch", n.title()),
                ));
            }
        }
        if n.kind.gain_db().is_some_and(bad_gain) {
            out.push(err(
                C::BadGain,
                Some(&n.id),
                None,
                format!("'{}' level must be at most +{MAX_GAIN_DB} dB", n.title()),
            ));
        }
        if !valid_id(&n.id) {
            out.push(err(
                C::BadId,
                Some(&n.id),
                None,
                format!("'{}' is not a valid node id", n.id),
            ));
        }
        if !ids.insert(n.id.as_str()) {
            out.push(err(
                C::DuplicateId,
                Some(&n.id),
                None,
                format!("two nodes are called '{}'", n.id),
            ));
        }
        if let Some(want) = n.kind.singleton_id()
            && n.id != want
        {
            out.push(err(
                C::DuplicateNode,
                Some(&n.id),
                None,
                format!(
                    "Mico supports one {} node for now (id '{want}')",
                    n.kind.label()
                ),
            ));
        }
    }
    if !g
        .nodes
        .iter()
        .any(|n| n.id == CALL && matches!(n.kind, NodeKind::MicoMic { .. }))
    {
        out.push(err(
            C::MissingNode,
            Some(CALL),
            None,
            "the Mico Mic node is missing".into(),
        ));
    }
    let limits: [(usize, usize, &str); 7] = [
        (g.plugins().count(), MAX_PLUGINS, "plugins"),
        (
            count(|k| matches!(k, NodeKind::Mix | NodeKind::Add)),
            MAX_MIXES,
            "mixers and adders",
        ),
        (
            count(|k| matches!(k, NodeKind::Vocoder { .. })),
            MAX_VOCODERS,
            "vocoders",
        ),
        (
            count(|k| matches!(k, NodeKind::Application { .. })),
            MAX_APPLICATIONS,
            "application nodes",
        ),
        (g.boards().count(), MAX_BOARDS, "soundboards and players"),
        (
            count(|k| {
                matches!(
                    k,
                    NodeKind::Gain { .. } | NodeKind::Pan { .. } | NodeKind::Meter { .. }
                )
            }),
            MAX_UTILITIES,
            "gain, pan and meter nodes",
        ),
        (
            count(|k| matches!(k, NodeKind::Note { .. })),
            MAX_NOTES,
            "notes",
        ),
    ];
    for (n, max, what) in limits {
        if n > max {
            out.push(err(
                C::TooLarge,
                None,
                None,
                format!("{n} {what}; Mico runs at most {max}"),
            ));
        }
    }
    if g.links.len() > MAX_LINKS {
        out.push(err(
            C::TooLarge,
            None,
            None,
            format!("{} cables; Mico runs at most {MAX_LINKS}", g.links.len()),
        ));
    }

    let mut link_ids = BTreeSet::new();
    let mut taken: HashMap<&Endpoint, &str> = HashMap::new();
    for l in &g.links {
        let lid = Some(l.id.as_str());
        if !valid_id(&l.id) {
            out.push(err(
                C::BadId,
                None,
                lid,
                format!("'{}' is not a valid cable id", l.id),
            ));
        }
        if !link_ids.insert(l.id.as_str()) {
            out.push(err(
                C::DuplicateId,
                None,
                lid,
                format!("two cables are called '{}'", l.id),
            ));
        }
        if bad_gain(l.gain_db) {
            out.push(err(
                C::BadGain,
                None,
                lid,
                format!("cable gain must be at most +{MAX_GAIN_DB} dB"),
            ));
        }
        if l.v1_level.is_some() {
            out.push(err(
                C::BadLevel,
                None,
                lid,
                "levels bound to cables were replaced by cable gains".into(),
            ));
        }
        if l.from.node == l.to.node {
            out.push(err(
                C::SelfLink,
                Some(&l.from.node),
                lid,
                "a node cannot feed itself".into(),
            ));
            continue;
        }
        let Some(from) = g.node(&l.from.node) else {
            out.push(err(
                C::UnknownNode,
                None,
                lid,
                format!("cable starts at missing node '{}'", l.from.node),
            ));
            continue;
        };
        let Some(to) = g.node(&l.to.node) else {
            out.push(err(
                C::UnknownNode,
                None,
                lid,
                format!("cable ends at missing node '{}'", l.to.node),
            ));
            continue;
        };
        let Some(out_port) = from.kind.outputs().iter().find(|p| p.name == l.from.port) else {
            out.push(err(
                C::UnknownPort,
                Some(&from.id),
                lid,
                format!("'{}' has no output '{}'", from.title(), l.from.port),
            ));
            continue;
        };
        let Some(in_port) = to.kind.inputs().iter().find(|p| p.name == l.to.port) else {
            out.push(err(
                C::UnknownPort,
                Some(&to.id),
                lid,
                format!("'{}' has no input '{}'", to.title(), l.to.port),
            ));
            continue;
        };
        let notes = (out_port.channels == 0, in_port.channels == 0);
        if notes.0 != notes.1 {
            out.push(err(
                C::ChannelMismatch,
                Some(&to.id),
                lid,
                "notes go to an instrument's notes input, and sound to sound inputs".into(),
            ));
        } else if !notes.0
            && !(matches!(out_port.channels, 1 | 2) && matches!(in_port.channels, 1 | 2))
        {
            out.push(err(
                C::ChannelMismatch,
                Some(&to.id),
                lid,
                format!(
                    "cannot connect {} channels to {} channels",
                    out_port.channels, in_port.channels
                ),
            ));
        }
        if !in_port.multi
            && let Some(other) = taken.insert(&l.to, &l.id)
        {
            out.push(err(
                C::InputTaken,
                Some(&to.id),
                lid,
                format!(
                    "'{}' already has an input (cable {other}); merge them with a Mixer",
                    to.title()
                ),
            ));
        }
    }
    if let Err(p) = g.order() {
        out.push(p);
    }
    out.sort_by_key(|p| std::cmp::Reverse(p.severity));
    out
}

/// Whether `problems` lets a graph be applied (`accept_warnings`: the user confirmed).
pub fn applicable(problems: &[Problem], accept_warnings: bool) -> bool {
    problems
        .iter()
        .all(|p| p.severity == Severity::Warning && accept_warnings)
}

/// The patch of a fresh install: the microphone and the clips into Mico Mic, the clips into
/// your headphones.
pub fn default_graph() -> Graph {
    Graph {
        revision: 1,
        nodes: vec![
            Node::new(MIC, NodeKind::microphone()),
            Node::new(BOARD, NodeKind::soundboard()),
            Node::new(CALL, NodeKind::mico_mic()),
            Node::new(HEADPHONES, NodeKind::output()).labelled("Headphones"),
        ],
        links: vec![
            Link::new("mic-call", (MIC, "out"), (CALL, "in")),
            Link::new("board-call", (BOARD, "out"), (CALL, "in")).with_gain(-3.0),
            Link::new("board-headphones", (BOARD, "out"), (HEADPHONES, "in")).with_gain(-6.0),
        ],
    }
}

/// An effect from a v0.1 configuration (`[[effects.mic]]`).
#[derive(Debug, Clone, PartialEq)]
pub struct LegacyEffect {
    pub id: String,
    pub plugin: String,
    pub enabled: bool,
    pub params: BTreeMap<String, f32>,
}

/// The mixer levels of `config.toml` before routing version 2 (dB; -inf is silence).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LegacyLevels {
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

impl Default for LegacyLevels {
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

/// Which per-clip routes the library used before routing version 2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LegacyRoutes {
    /// Some clip played only on the call (`route = "mic"`).
    pub mic_only: bool,
    /// Some clip played only in the headphones (`route = "monitor"`).
    pub monitor_only: bool,
}

const V1_CALL_MIX: &str = "call-mix";
const V1_HEADPHONES_MIX: &str = "headphones-mix";

/// The default graph of routing version 1, in the current types: the starting point of a
/// v0.1 profile, which [`from_legacy`] then migrates.
fn v1_default_graph() -> Graph {
    let mut hear = Link::new("hear-myself", (MIC, "out"), (V1_HEADPHONES_MIX, "in"));
    hear.v1_level = Some(LinkLevel::MicToMonitor);
    Graph {
        revision: 1,
        nodes: vec![
            Node::new(MIC, NodeKind::microphone()),
            Node::new(BOARD, NodeKind::soundboard()),
            Node::new(V1_CALL_MIX, NodeKind::Mix).labelled("Call mix"),
            Node::new(V1_HEADPHONES_MIX, NodeKind::Mix).labelled("Headphones mix"),
            Node::new(CALL, NodeKind::mico_mic()),
            Node::new(HEADPHONES, NodeKind::output()),
        ],
        links: vec![
            Link::new("mic-call", (MIC, "out"), (V1_CALL_MIX, "in")),
            Link::new("board-call", (BOARD, "call"), (V1_CALL_MIX, "in")),
            Link::new("call-out", (V1_CALL_MIX, "out"), (CALL, "in")),
            Link::new(
                "board-headphones",
                (BOARD, "headphones"),
                (V1_HEADPHONES_MIX, "in"),
            ),
            hear,
            Link::new(
                "headphones-out",
                (V1_HEADPHONES_MIX, "out"),
                (HEADPHONES, "in"),
            ),
        ],
    }
}

/// The patch that sounds like a v0.1 profile: its mic effects in order on the mic chain,
/// with its levels and clip routes ([`migrate_v1`]). As in v0.1, "hear myself" plays the
/// processed voice when there are effects.
pub fn from_legacy(effects: &[LegacyEffect], levels: &LegacyLevels, routes: LegacyRoutes) -> Graph {
    let mut g = v1_default_graph();
    for (i, e) in effects.iter().enumerate() {
        let mut node = Node::new(&e.id, NodeKind::plugin(&e.plugin));
        if let NodeKind::Plugin { params, .. } = &mut node.kind {
            params.clone_from(&e.params);
        }
        node.enabled = e.enabled;
        chain_insert(&mut g, i, node).expect("default graph has an unambiguous chain");
    }
    migrate_v1(&mut g, levels, routes);
    g.revision = 1;
    g
}

/// An input that accepts one more cable at `to`: `to` itself when it sums, otherwise a new
/// Mixer put in front of it.
fn summing_input(g: &mut Graph, to: &Endpoint) -> Endpoint {
    let multi = g
        .node(&to.node)
        .and_then(|n| n.kind.inputs().iter().find(|p| p.name == to.port))
        .is_none_or(|p| p.multi);
    if multi || !g.links.iter().any(|l| &l.to == to) {
        return to.clone();
    }
    let id = g.add_node(NodeKind::Mix);
    for l in g.links.iter_mut().filter(|l| &l.to == to) {
        l.to = Endpoint::new(&id, "in");
    }
    let link = g.new_link_id();
    g.links.push(Link {
        id: link,
        from: Endpoint::new(&id, "out"),
        to: to.clone(),
        gain_db: 0.0,
        v1_level: None,
    });
    Endpoint::new(&id, "in")
}

/// Converts a graph of routing version 1 (loaded into these types) into version 2, with the
/// levels that `config.toml` kept and the per-clip routes of the library:
/// - the Soundboard's `call` and `headphones` ports become its `out`, each cable taking the
///   matching clip level; clips that played on one side only get their own board
///   ([`BOARD_CALL_ONLY`], [`BOARD_PRIVATE`]) wired like that side;
/// - the cable bound to "hear myself" takes its level (and goes when it was off);
/// - mic, master and monitor levels and mutes move onto their nodes;
/// - the default call and headphones mixes fold into the summing outputs.
///
/// A graph without version-1 features comes out unchanged.
pub fn migrate_v1(g: &mut Graph, levels: &LegacyLevels, routes: LegacyRoutes) {
    // levels onto the nodes
    for n in &mut g.nodes {
        match n.kind {
            NodeKind::Microphone { ref mut gain_db } => {
                *gain_db = levels.mic_db;
                n.enabled &= !levels.mic_muted;
            }
            NodeKind::MicoMic { ref mut gain_db } => *gain_db = levels.master_db,
            NodeKind::Output { ref mut gain_db } => {
                *gain_db = levels.monitor_db;
                n.enabled &= !levels.monitor_muted;
            }
            NodeKind::Soundboard { .. } => n.enabled &= !levels.clips_muted,
            _ => {}
        }
    }
    if let Some(n) = g.node_mut(HEADPHONES)
        && n.label.is_none()
    {
        n.label = Some("Headphones".into());
    }

    // the board's two sends become one output; each side may get its own board
    let mut sides: [Vec<Link>; 2] = [Vec::new(), Vec::new()];
    for l in g.links.iter_mut() {
        let side = match (
            g.nodes
                .iter()
                .find(|n| n.id == l.from.node)
                .map(|n| &n.kind),
            l.from.port.as_str(),
        ) {
            (Some(NodeKind::Soundboard { .. }), "call") => 0,
            (Some(NodeKind::Soundboard { .. }), "headphones") => 1,
            _ => continue,
        };
        let level = [levels.clips_to_mic_db, levels.clips_to_monitor_db][side];
        l.gain_db = add_db(l.gain_db, level);
        l.from.port = "out".into();
        sides[side].push(l.clone());
    }
    for (side, wanted, id, label) in [
        (0, routes.mic_only, BOARD_CALL_ONLY, "Call-only board"),
        (1, routes.monitor_only, BOARD_PRIVATE, "Private board"),
    ] {
        if !wanted || g.node(id).is_some() {
            continue;
        }
        let mut board = Node::new(id, NodeKind::soundboard()).labelled(label);
        board.enabled = !levels.clips_muted;
        g.nodes.push(board);
        for l in &sides[side] {
            let to = summing_input(g, &l.to);
            let link = g.new_link_id();
            g.links.push(Link {
                id: link,
                from: Endpoint::new(id, "out"),
                to,
                gain_db: l.gain_db,
                v1_level: None,
            });
        }
    }

    // "hear myself" becomes an ordinary cable gain
    for l in g.links.iter_mut().filter(|l| l.v1_level.is_some()) {
        l.v1_level = None;
        l.gain_db = add_db(l.gain_db, levels.mic_to_monitor_db);
    }
    g.links
        .retain(|l| !(l.id == "hear-myself" && l.gain_db == f32::NEG_INFINITY));

    // fold the default mixes into the outputs, which now sum
    for mix in [V1_CALL_MIX, V1_HEADPHONES_MIX] {
        if !g
            .node(mix)
            .is_some_and(|n| n.kind == NodeKind::Mix && n.enabled)
        {
            continue;
        }
        let outs: Vec<Link> = g.links_from(mix).cloned().collect();
        let [out] = outs.as_slice() else { continue };
        let sums = g.node(&out.to.node).is_some_and(|n| n.kind.sums());
        if !sums {
            continue;
        }
        for l in g.links.iter_mut().filter(|l| l.to.node == mix) {
            l.to = out.to.clone();
            l.gain_db = add_db(l.gain_db, out.gain_db);
        }
        g.links.retain(|l| l.id != out.id);
        g.nodes.retain(|n| n.id != mix);
    }
}

/// `g` as the engine runs it: every input of a node that does not sum by itself (a plugin,
/// Gain, Vocoder…) with more than one cable gets a Mixer in front, `<node>~<port>`, which
/// the cables feed instead. Cable ids are kept, so their meters still apply.
pub fn summed(g: &Graph) -> std::borrow::Cow<'_, Graph> {
    let crowded: Vec<Endpoint> = g
        .nodes
        .iter()
        .filter(|n| !n.kind.sums())
        .flat_map(|n| {
            n.kind
                .inputs()
                .iter()
                .filter(|p| p.channels > 0)
                .map(|p| Endpoint::new(&n.id, p.name))
        })
        .filter(|to| g.links.iter().filter(|l| &l.to == to).count() > 1)
        .collect();
    if crowded.is_empty() {
        return std::borrow::Cow::Borrowed(g);
    }
    let mut g = g.clone();
    for to in crowded {
        let id = format!("{}~{}", to.node, to.port);
        for l in g.links.iter_mut().filter(|l| l.to == to) {
            l.to = Endpoint::new(&id, "in");
        }
        g.nodes.push(Node::new(&id, NodeKind::Mix));
        g.links.push(Link {
            id: format!("{id}~out"),
            from: Endpoint::new(&id, "out"),
            to,
            gain_db: 0.0,
            v1_level: None,
        });
    }
    std::borrow::Cow::Owned(g)
}

/// Why the legacy chain commands cannot edit this graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChainError {
    /// The chain branches; the message says where and how to target a cable instead.
    Ambiguous(String),
    NotInChain(String),
    Invalid(String),
}

impl fmt::Display for ChainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ChainError::Ambiguous(m) | ChainError::NotInChain(m) | ChainError::Invalid(m) => {
                f.write_str(m)
            }
        }
    }
}

impl std::error::Error for ChainError {}

fn is_plugin(g: &Graph, id: &str) -> bool {
    g.node(id)
        .is_some_and(|n| matches!(n.kind, NodeKind::Plugin { .. }))
}

/// The default mic chain: plugin ids from the Microphone onwards, following cables into
/// plugins. Fails when a node in it feeds more than one plugin.
pub fn mic_chain(g: &Graph) -> Result<Vec<String>, ChainError> {
    let mut chain = Vec::new();
    let mut at = MIC.to_string();
    loop {
        let next: Vec<&Link> = g
            .links_from(&at)
            .filter(|l| l.to.port == "in" && is_plugin(g, &l.to.node))
            .collect();
        match next.as_slice() {
            [] => return Ok(chain),
            [l] => {
                if chain.contains(&l.to.node) {
                    return Err(ChainError::Invalid("the mic chain loops".into()));
                }
                at = l.to.node.clone();
                chain.push(at.clone());
            }
            many => {
                let ids: Vec<&str> = many.iter().map(|l| l.id.as_str()).collect();
                let name = g.node(&at).map_or(at.as_str(), |n| n.title());
                return Err(ChainError::Ambiguous(format!(
                    "the mic chain splits after '{name}' (cables {}); \
                     use `mico route insert <plugin> --on <cable>` to choose one",
                    ids.join(", ")
                )));
            }
        }
    }
}

/// Inserts a new plugin `node` at `index` of the default mic chain (clamped to its end).
/// The chain's last node carries the chain's outgoing cables, so appending moves them to
/// the new plugin.
pub fn chain_insert(g: &mut Graph, index: usize, node: Node) -> Result<(), ChainError> {
    if !matches!(node.kind, NodeKind::Plugin { .. }) || node.kind.is_plugin_source() {
        return Err(ChainError::Invalid(
            "only plugins go in the mic chain".into(),
        ));
    }
    if g.node(&node.id).is_some() {
        return Err(ChainError::Invalid(format!(
            "'{}' is already in the graph",
            node.id
        )));
    }
    if g.node(MIC).is_none() {
        return Err(ChainError::Invalid(
            "the patch has no Microphone; add one first".into(),
        ));
    }
    let chain = mic_chain(g)?;
    let index = index.min(chain.len());
    let id = node.id.clone();
    g.nodes.push(node);
    let prev = if index == 0 {
        MIC.to_string()
    } else {
        chain[index - 1].clone()
    };
    if let Some(next) = chain.get(index) {
        // prev → next becomes prev → new → next
        let l = g
            .links
            .iter_mut()
            .find(|l| l.from.node == prev && l.to.node == *next && l.to.port == "in")
            .expect("chain cable");
        l.to = Endpoint::new(&id, "in");
        let out = Link::new(&g.new_link_id(), (&id, "out"), (next, "in"));
        g.links.push(out);
    } else {
        // the tail's other cables move to the new tail
        for l in g
            .links
            .iter_mut()
            .filter(|l| l.from.node == prev && l.to.port != "sidechain")
        {
            l.from = Endpoint::new(&id, "out");
        }
        let link = Link::new(&g.new_link_id(), (&prev, "out"), (&id, "in"));
        g.links.push(link);
    }
    Ok(())
}

/// Removes plugin `id` from the default mic chain, reconnecting its neighbours.
pub fn chain_remove(g: &mut Graph, id: &str) -> Result<Node, ChainError> {
    let chain = mic_chain(g)?;
    if !chain.iter().any(|c| c == id) {
        return Err(ChainError::NotInChain(format!(
            "'{id}' is not in the mic chain"
        )));
    }
    Ok(g.remove_node(id).expect("in chain"))
}

/// Moves plugin `id` to `index` of the default mic chain.
pub fn chain_move(g: &mut Graph, id: &str, index: usize) -> Result<(), ChainError> {
    let sidechain = g
        .links_to(id)
        .find(|link| link.to.port == "sidechain")
        .cloned();
    let node = chain_remove(g, id)?;
    chain_insert(g, index, node)?;
    g.links.extend(sidechain);
    Ok(())
}

/// Inserts a new node with an input and an output on cable `link`: `a → b` becomes
/// `a → node → b`.
pub fn insert_on_link(g: &mut Graph, link: &str, node: Node) -> Result<(), ChainError> {
    let ports = (
        node.kind.inputs().iter().find(|p| p.channels > 0),
        node.kind.outputs().iter().find(|p| p.channels > 0),
    );
    let (Some(input), Some(output)) = ports else {
        return Err(ChainError::Invalid(format!(
            "'{}' needs an input and an output to go on a cable",
            node.title()
        )));
    };
    let (input, output) = (input.name, output.name);
    if g.node(&node.id).is_some() {
        return Err(ChainError::Invalid(format!(
            "'{}' is already in the graph",
            node.id
        )));
    }
    let Some(i) = g.links.iter().position(|l| l.id == link) else {
        return Err(ChainError::Invalid(format!("there is no cable '{link}'")));
    };
    let id = node.id.clone();
    g.nodes.push(node);
    let to = std::mem::replace(&mut g.links[i].to, Endpoint::new(&id, input));
    let mut out = Link::new(&g.new_link_id(), (&id, output), (&to.node, &to.port));
    out.to = to;
    g.links.push(out);
    Ok(())
}

/// Sends a source to the Output (Headphones) unless it is heard there already.
pub fn send_to_headphones(g: &mut Graph, from: &Endpoint) -> Result<(), ChainError> {
    if g.node(HEADPHONES).is_none() {
        return Err(ChainError::Invalid(
            "the patch has no Headphones output".into(),
        ));
    }
    if !g.reaches(from, HEADPHONES) {
        g.connect(from, &Endpoint::new(HEADPHONES, "in"));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
