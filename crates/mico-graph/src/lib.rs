//! Mico's routing graph: what the call and your headphones hear.
//!
//! A [`Graph`] is a set of [`Node`]s joined by [`Link`]s from an output port to an input port.
//! It is the persisted routing (`routing.toml`), the protocol type (`get_graph`,
//! `apply_graph`) and what the daemon compiles into its audio engine. Node positions on the
//! Routing canvas and the Workspace layout are presentation and live elsewhere (the window's
//! own file), so moving a card never changes the sound.
//!
//! ```text
//!  Microphone ──out──┬─► [Plugin] ─► … ─┬─► Mix (call) ───────► Mico Mic
//!                    │                  └─► Mix (headphones) ─► Headphones   ("hear myself")
//!  Soundboard ─call──┴──────────────────────► Mix (call)
//!             ─headphones─────────────────────► Mix (headphones)
//! ```
//!
//! Rules (checked by [`validate`]):
//! - Exactly one Microphone, Soundboard, Mico Mic and Headphones node, with the fixed ids
//!   [`MIC`], [`BOARD`], [`CALL`], [`HEADPHONES`].
//! - Outputs fan out freely (splits). An input takes one link, except a Mix input, which sums
//!   any number of links, each with its own gain (merges).
//! - No cycles; every link joins an existing output port to an existing input port.
//! - Size limits ([`MAX_PLUGINS`], [`MAX_MIXES`], [`MAX_LINKS`]) keep the graph within the
//!   real-time budget.
//! - A path from the Soundboard's private `headphones` port to Mico Mic is a *warning*: it
//!   would put headphones-only clips on the call. The daemon applies such a graph only when
//!   the client confirms it.
//!
//! Channels: the Microphone is mono, every other port stereo. Mono into stereo is duplicated;
//! stereo into a mono input (none exist yet) would be averaged.
//!
//! The *default mic chain* ([`mic_chain`]) is the run of Plugin nodes that starts at the
//! Microphone; the legacy `mico fx` commands edit it ([`chain_insert`], [`chain_remove`],
//! [`chain_move`]).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Version of the routing file format.
pub const ROUTING_VERSION: u32 = 1;

pub const MIC: &str = "mic";
pub const BOARD: &str = "board";
pub const CALL: &str = "call";
pub const HEADPHONES: &str = "headphones";
pub const CALL_MIX: &str = "call-mix";
pub const HEADPHONES_MIX: &str = "headphones-mix";
/// The default "hear myself" link (Microphone or last mic effect → headphones mix).
pub const HEAR_MYSELF: &str = "hear-myself";

pub const MAX_PLUGINS: usize = 16;
pub const MAX_MIXES: usize = 16;
pub const MAX_VOCODERS: usize = 8;
pub const MAX_APPLICATIONS: usize = 16;
pub const MAX_LINKS: usize = 96;
/// Gains on links are clamped to this range (dB); -inf (`null` in JSON) is silence.
pub const MAX_LINK_GAIN_DB: f32 = 24.0;

/// What a node does.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NodeKind {
    /// Your real microphone after its input level and mute. Output `out` (mono).
    Microphone,
    /// Clips. Outputs `call` and `headphones` (stereo): each clip goes to one or both
    /// according to its own route, after the clip levels.
    Soundboard,
    /// Stereo playback from a desktop application. Output `out`.
    Application { application: Application },
    /// An effect plugin run by the effects host. Input `in`, output `out`.
    Plugin {
        /// Plugin reference (`clap:…`, `lv2:…`, `ladspa:…`).
        plugin: String,
        /// Persisted port layout so an unavailable plugin keeps its routing.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<bool>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sidechain: bool,
        /// Off = bypassed (audio passes through unprocessed).
        #[serde(default = "yes")]
        enabled: bool,
        /// Control values by key. Live changes update these without a new revision.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        params: BTreeMap<String, f32>,
    },
    /// Shapes its stereo carrier by the frequency envelopes of its voice input.
    Vocoder {
        #[serde(flatten)]
        settings: VocoderSettings,
    },
    /// Sums any number of links into `in`; output `out`.
    Mix,
    /// What apps hear as Mico Mic: master level, then the safety limiter. Input `in`.
    MicoMic,
    /// Your headphones: monitor level, then a limiter. Input `in`.
    Headphones,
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

fn yes() -> bool {
    true
}

impl NodeKind {
    pub fn label(&self) -> &'static str {
        match self {
            NodeKind::Microphone => "Microphone",
            NodeKind::Soundboard => "Soundboard",
            NodeKind::Application { .. } => "Application",
            NodeKind::Plugin { .. } => "Plugin",
            NodeKind::Mix => "Mix",
            NodeKind::Vocoder { .. } => "Vocoder",
            NodeKind::MicoMic => "Mico Mic",
            NodeKind::Headphones => "Headphones",
        }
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

    /// Input ports.
    pub fn inputs(&self) -> &'static [PortSpec] {
        const IN: PortSpec = PortSpec {
            name: "in",
            channels: 2,
            multi: false,
        };
        const MIX_IN: PortSpec = PortSpec {
            name: "in",
            channels: 2,
            multi: true,
        };
        match self {
            NodeKind::Microphone | NodeKind::Soundboard | NodeKind::Application { .. } => &[],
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
            NodeKind::Mix => &[MIX_IN],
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
            NodeKind::Plugin { .. } | NodeKind::MicoMic | NodeKind::Headphones => &[IN],
        }
    }

    /// Output ports.
    pub fn outputs(&self) -> &'static [PortSpec] {
        const OUT: PortSpec = PortSpec {
            name: "out",
            channels: 2,
            multi: true,
        };
        match self {
            NodeKind::Microphone => &[PortSpec {
                name: "out",
                channels: 1,
                multi: true,
            }],
            NodeKind::Soundboard => &[
                PortSpec {
                    name: "call",
                    channels: 2,
                    multi: true,
                },
                PortSpec {
                    name: "headphones",
                    channels: 2,
                    multi: true,
                },
            ],
            NodeKind::Plugin { .. }
            | NodeKind::Mix
            | NodeKind::Vocoder { .. }
            | NodeKind::Application { .. } => &[OUT],
            NodeKind::MicoMic | NodeKind::Headphones => &[],
        }
    }

    fn singleton_id(&self) -> Option<&'static str> {
        match self {
            NodeKind::Microphone => Some(MIC),
            NodeKind::Soundboard => Some(BOARD),
            NodeKind::MicoMic => Some(CALL),
            NodeKind::Headphones => Some(HEADPHONES),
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
    /// Name shown instead of the kind's (e.g. "Call mix").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl Node {
    pub fn new(id: impl Into<String>, kind: NodeKind) -> Self {
        Self {
            id: id.into(),
            kind,
            label: None,
        }
    }

    pub fn labelled(mut self, label: &str) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn title(&self) -> &str {
        self.label.as_deref().unwrap_or_else(|| match &self.kind {
            NodeKind::Application { application } => &application.name,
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

/// A mixer level bound to a link instead of a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkLevel {
    /// The "hear myself" level (`mico level mic_to_monitor`).
    MicToMonitor,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Link {
    pub id: String,
    pub from: Endpoint,
    pub to: Endpoint,
    /// Gain of this cable (dB; `null` = silence). Applied on top of any bound level.
    #[serde(default, with = "db_or_null")]
    pub gain_db: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<LinkLevel>,
}

impl Link {
    pub fn new(id: &str, from: (&str, &str), to: (&str, &str)) -> Self {
        Self {
            id: id.into(),
            from: Endpoint::new(from.0, from.1),
            to: Endpoint::new(to.0, to.1),
            gain_db: 0.0,
            level: None,
        }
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
    /// Bumped by the daemon on every structural change (nodes, links, gains). Live control
    /// changes (plugin params, bypass) keep it. `apply_graph` names the revision it edits.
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
    /// Headphones-only audio would reach Mico Mic.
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

/// Every problem with `g`, errors first. Empty means it can be applied as is.
pub fn validate(g: &Graph) -> Vec<Problem> {
    use ProblemCode as C;
    let mut out = Vec::new();
    let mut ids = BTreeSet::new();
    let mut applications = 0;
    for n in &g.nodes {
        if let NodeKind::Application { application } = &n.kind {
            applications += 1;
            if application.id.trim().is_empty()
                || application.id.len() > 512
                || application.name.trim().is_empty()
            {
                out.push(err(
                    C::BadApplication,
                    Some(&n.id),
                    None,
                    "invalid application id".into(),
                ));
            }
        }
        if let NodeKind::Vocoder { settings } = n.kind
            && !settings.valid()
        {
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
                    "there can be only one {} node (id '{want}')",
                    n.kind.label()
                ),
            ));
        }
    }
    for (kind, id) in [
        (NodeKind::Microphone, MIC),
        (NodeKind::Soundboard, BOARD),
        (NodeKind::MicoMic, CALL),
        (NodeKind::Headphones, HEADPHONES),
    ] {
        if !g.nodes.iter().any(|n| n.id == id && n.kind == kind) {
            out.push(err(
                C::MissingNode,
                Some(id),
                None,
                format!("the {} node is missing", kind.label()),
            ));
        }
    }
    let plugins = g.plugins().count();
    if plugins > MAX_PLUGINS {
        out.push(err(
            C::TooLarge,
            None,
            None,
            format!("{plugins} plugins; Mico runs at most {MAX_PLUGINS}"),
        ));
    }
    let mixes = g.nodes.iter().filter(|n| n.kind == NodeKind::Mix).count();
    if mixes > MAX_MIXES {
        out.push(err(
            C::TooLarge,
            None,
            None,
            format!("{mixes} mixes; Mico runs at most {MAX_MIXES}"),
        ));
    }
    let vocoders = g
        .nodes
        .iter()
        .filter(|n| matches!(n.kind, NodeKind::Vocoder { .. }))
        .count();
    if vocoders > MAX_VOCODERS {
        out.push(err(
            C::TooLarge,
            None,
            None,
            format!("Mico runs at most {MAX_VOCODERS} vocoders"),
        ));
    }
    if applications > MAX_APPLICATIONS {
        out.push(err(
            C::TooLarge,
            None,
            None,
            format!("{applications} application nodes; Mico supports at most {MAX_APPLICATIONS}"),
        ));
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
    let mut hear_myself = 0;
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
        if l.gain_db.is_nan() || l.gain_db > MAX_LINK_GAIN_DB {
            out.push(err(
                C::BadGain,
                None,
                lid,
                format!("cable gain must be at most +{MAX_LINK_GAIN_DB} dB"),
            ));
        }
        if l.level.is_some() {
            hear_myself += 1;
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
        if !(matches!(out_port.channels, 1 | 2) && matches!(in_port.channels, 1 | 2)) {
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
                    "'{}' already has an input (cable {other}); merge them with a Mix",
                    to.title()
                ),
            ));
        }
    }
    if hear_myself > 1 {
        out.push(err(
            C::BadLevel,
            None,
            None,
            "only one cable can carry the hear-myself level".into(),
        ));
    }
    if let Err(p) = g.order() {
        out.push(p);
    }
    let private = Endpoint::new(BOARD, "headphones");
    if out.is_empty() && g.reaches(&private, CALL) {
        let link = g.links.iter().find(|l| {
            l.from == private
                && (l.to.node == CALL || g.reaches(&Endpoint::new(&l.to.node, "out"), CALL))
        });
        out.push(Problem {
            severity: Severity::Warning,
            code: C::PrivateToCall,
            node: Some(BOARD.into()),
            link: link.map(|l| l.id.clone()),
            message: "headphones-only clips would be heard on the call".into(),
        });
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

/// The graph of a fresh install: the mic and the clips' `call` send into Mico Mic, the
/// clips' `headphones` send and "hear myself" into the headphones.
pub fn default_graph() -> Graph {
    let mut hear = Link::new(HEAR_MYSELF, (MIC, "out"), (HEADPHONES_MIX, "in"));
    hear.level = Some(LinkLevel::MicToMonitor);
    Graph {
        revision: 1,
        nodes: vec![
            Node::new(MIC, NodeKind::Microphone),
            Node::new(BOARD, NodeKind::Soundboard),
            Node::new(CALL_MIX, NodeKind::Mix).labelled("Call mix"),
            Node::new(HEADPHONES_MIX, NodeKind::Mix).labelled("Headphones mix"),
            Node::new(CALL, NodeKind::MicoMic),
            Node::new(HEADPHONES, NodeKind::Headphones),
        ],
        links: vec![
            Link::new("mic-call", (MIC, "out"), (CALL_MIX, "in")),
            Link::new("board-call", (BOARD, "call"), (CALL_MIX, "in")),
            Link::new("call-out", (CALL_MIX, "out"), (CALL, "in")),
            Link::new(
                "board-headphones",
                (BOARD, "headphones"),
                (HEADPHONES_MIX, "in"),
            ),
            hear,
            Link::new(
                "headphones-out",
                (HEADPHONES_MIX, "out"),
                (HEADPHONES, "in"),
            ),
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

/// The graph that sounds like a v0.1 configuration: its mic effects in order on the default
/// mic chain. As in v0.1, "hear myself" plays the processed voice when there are effects.
pub fn from_legacy(effects: &[LegacyEffect]) -> Graph {
    let mut g = default_graph();
    for (i, e) in effects.iter().enumerate() {
        let node = Node::new(
            &e.id,
            NodeKind::Plugin {
                plugin: e.plugin.clone(),
                source: None,
                sidechain: false,
                enabled: e.enabled,
                params: e.params.clone(),
            },
        );
        chain_insert(&mut g, i, node).expect("default graph has an unambiguous chain");
    }
    g.revision = 1;
    g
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
    let Some(pos) = chain.iter().position(|c| c == id) else {
        return Err(ChainError::NotInChain(format!(
            "'{id}' is not in the mic chain"
        )));
    };
    let prev = if pos == 0 {
        MIC.to_string()
    } else {
        chain[pos - 1].clone()
    };
    g.links.retain(|l| l.to.node != id);
    for l in g.links.iter_mut().filter(|l| l.from.node == id) {
        l.from = Endpoint::new(&prev, "out");
    }
    let i = g.nodes.iter().position(|n| n.id == id).expect("in chain");
    Ok(g.nodes.remove(i))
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

/// Inserts a new plugin `node` on cable `link`: `a → b` becomes `a → node → b`.
pub fn insert_on_link(g: &mut Graph, link: &str, node: Node) -> Result<(), ChainError> {
    if node.kind.is_plugin_source() {
        return Err(ChainError::Invalid(
            "an instrument is an audio source and cannot be inserted on a cable".into(),
        ));
    }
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
    let to = std::mem::replace(&mut g.links[i].to, Endpoint::new(&id, "in"));
    let mut out = Link::new(&g.new_link_id(), (&id, "out"), (&to.node, &to.port));
    out.to = to;
    g.links.push(out);
    Ok(())
}

/// Sends a source to Headphones while keeping any existing headphone feed.
pub fn send_to_headphones(g: &mut Graph, from: &Endpoint) -> Result<(), ChainError> {
    if g.reaches(from, HEADPHONES) {
        return Ok(());
    }
    let feed = g.links_to(HEADPHONES).next().cloned();
    let target = match feed {
        None => HEADPHONES.to_owned(),
        Some(link)
            if g.node(&link.from.node)
                .is_some_and(|n| n.kind == NodeKind::Mix) =>
        {
            link.from.node
        }
        Some(link) => {
            let id = g.new_node_id(HEADPHONES_MIX);
            insert_on_link(
                g,
                &link.id,
                Node::new(&id, NodeKind::Mix).labelled("Headphones mix"),
            )?;
            id
        }
    };
    let link = Link::new(&g.new_link_id(), (&from.node, &from.port), (&target, "in"));
    g.links.push(link);
    Ok(())
}

#[cfg(test)]
mod tests;
