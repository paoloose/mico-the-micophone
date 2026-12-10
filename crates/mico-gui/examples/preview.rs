//! The window with made-up data and no daemon, for working on the look:
//! `cargo run -p mico-gui --example preview [-- MODE]`.
//!
//! Modes: `live` (two apps on air), `muted`, `off`, `nofx` (no effects), `apps` (an
//! application source on the Patch), `meter` (a Meter module on the microphone; `scope`, `spectrum` or `stereo` for its other
//! views), `keys` (a Keyboard module), `adder` (an Adder grouping two cables), `lfo` (an LFO on a plugin control), `player` (a Player with a
//! playlist), `spawn` (the add menu open), `board` (the Soundboard
//! tab), `settings` (the Settings tab), `session` (Session details), `inspector` (the first
//! plugin in its own window), `editor` (pad editor), `missingmic` (Windows endpoint unavailable),
//! `library` (the plugin library window, reading the real registry through the `mico` CLI).
//! Combine them with commas, e.g.
//! `live,spawn`. The fixtures: two devices, five clips (one playing), two Input Sensitivity
//! instances with different thresholds (the second bypassed). Edits on the Patch apply to a
//! fake daemon in memory; nothing here touches the sound server.

use std::time::Instant;

use mico_gui::{DaemonLink, Incoming, LinkState, MicoApp};
use mico_ipc::{
    ClipInfo, Device, EffectInfo, EffectMeters, EffectStatus, Event, Level, MeterPair, Meters,
    ParamInfo, ParamKind, Request, Response, RetriggerName, Status, Target, Widget,
};

struct Fake {
    mode: Vec<String>,
    started: Instant,
    sent_initial: bool,
    on: bool,
    replies: Vec<Incoming>,
    /// The patch as edited in this preview.
    patch: Option<mico_ipc::GraphInfo>,
}

fn dev(name: &str, desc: &str, class: &str, api: &str) -> Device {
    Device {
        name: name.into(),
        description: desc.into(),
        class: class.into(),
        api: api.into(),
        is_default: false,
    }
}

fn clip(id: &str, name: &str, secs: f64, color: Option<&str>, playing: bool) -> ClipInfo {
    ClipInfo {
        bank: String::new(),
        emoji: match id {
            "1" => Some("📣"),
            "2" => Some("😮"),
            "3" => Some("👏🏽"),
            "4" => Some("🎺"),
            "5" => Some("🥁"),
            _ => None,
        }
        .map(str::to_owned),
        id: id.into(),
        name: name.into(),
        file: format!("{id}.wav"),
        gain_db: 0.0,
        retrigger: RetriggerName::Overlap,
        board: "board".into(),
        hotkey: None,
        color: color.map(Into::into),
        duration_secs: secs,
        loaded: true,
        error: None,
        playing,
        preparing: None,
        streamed: false,
        // airhorn, drumroll and bruh are favorites, in that order
        favorite: match id {
            "1" => Some(0),
            "5" => Some(1),
            "2" => Some(2),
            _ => None,
        },
    }
}

impl Fake {
    fn current(&mut self) -> mico_ipc::GraphInfo {
        if self.patch.is_none() {
            self.patch = Some(self.graph());
        }
        self.patch.clone().expect("just set")
    }

    fn graph(&self) -> mico_ipc::GraphInfo {
        let mut graph = mico_graph::default_graph();
        if !self.has("nofx") {
            for (index, effect) in effects().into_iter().enumerate() {
                let mut node =
                    mico_graph::Node::new(effect.id, mico_graph::NodeKind::plugin(effect.plugin))
                        .labelled(&effect.name);
                node.enabled = effect.enabled;
                mico_graph::chain_insert(&mut graph, index, node).unwrap();
            }
        }
        let applications = vec![mico_graph::Application {
            id: "app:Browser".into(),
            name: "Browser".into(),
            title: Some("Music tab".into()),
        }];
        if self.has("apps") {
            graph.nodes.push(mico_graph::Node::new(
                "browser",
                mico_graph::NodeKind::Application {
                    application: applications[0].clone(),
                    exclusive: true,
                },
            ));
            graph.links.push(mico_graph::Link::new(
                "browser-call",
                ("browser", "out"),
                (mico_graph::CALL, "in"),
            ));
        }
        if self.has("lfo") {
            graph.nodes.push(mico_graph::Node::new(
                "lfo-1",
                mico_graph::NodeKind::Lfo {
                    target: mico_graph::ModTarget {
                        target_node: Some("B".into()),
                        target_param: Some("0".into()),
                        min: -60.0,
                        max: -30.0,
                    },
                    rate_hz: 0.5,
                    shape: mico_graph::LfoShape::Triangle,
                    phase: 0.0,
                    skew: 0.5,
                },
            ));
        }
        if self.has("player") {
            graph.nodes.push(mico_graph::Node::new(
                "player-1",
                mico_graph::NodeKind::Player {
                    gain_db: 0.0,
                    settings: mico_graph::PlayerSettings {
                        shuffle: true,
                        crossfade_secs: 3.0,
                        ..Default::default()
                    },
                },
            ));
            graph.links.push(mico_graph::Link::new(
                "player-call",
                ("player-1", "out"),
                (mico_graph::CALL, "in"),
            ));
        }
        if self.has("keys") {
            graph.nodes.push(mico_graph::Node::new(
                "keys-1",
                mico_graph::NodeKind::Keyboard,
            ));
        }
        if self.has("adder") {
            // the Soundboard and the microphone grouped by an Adder on the way to Mico Mic
            let sum = mico_graph::Node::new("sum", mico_graph::NodeKind::Add);
            mico_graph::insert_on_link(&mut graph, "board-call", sum).unwrap();
            graph.connect(
                &mico_graph::Endpoint::new(mico_graph::MIC, "out"),
                &mico_graph::Endpoint::new("sum", "in"),
            );
        }
        if self.has("meter") || self.meter_view().is_some() {
            let view = self.meter_view().unwrap_or_default();
            graph.nodes.push(mico_graph::Node::new(
                "meter",
                mico_graph::NodeKind::Meter { view },
            ));
            graph.links.push(mico_graph::Link::new(
                "mic-meter",
                (mico_graph::MIC, "out"),
                ("meter", "in"),
            ));
        }
        mico_ipc::GraphInfo {
            graph,
            latency_ms: 6.8,
            problems: vec![],
            applications,
        }
    }

    fn has(&self, mode: &str) -> bool {
        self.mode.iter().any(|m| m == mode)
    }

    fn status(&self) -> Status {
        Status {
            daemon_version: "0.1.0".into(),
            backend: "pipewire".into(),
            server: "PipeWire 1.4.2".into(),
            virtual_mic: "Mico Mic".into(),
            virtual_mic_node: "mico_mic".into(),
            virtual_mic_available: self.has("missingmic").then_some(false),
            mic: Some(dev("snowball", "Blue Snowball Mono", "source", "alsa")),
            monitor: Some(dev("hdmi", "HDMI / DisplayPort", "sink", "alsa")),
            mic_muted: self.has("muted"),
            clips_muted: false,
            monitor_muted: false,
            levels: Target::ALL
                .iter()
                .map(|t| Level {
                    target: *t,
                    db: match t {
                        Target::ClipsToMic => -3.0,
                        Target::ClipsToMonitor => -6.0,
                        Target::MicToMonitor => f32::NEG_INFINITY,
                        _ => 0.0,
                    },
                })
                .collect(),
            consumers: if self.has("live") { 2 } else { 0 },
            latency_ms: 6.8,
            playing: vec![],
            warnings: vec![],
            mic_held: false,
        }
    }
}

fn param(key: &str, name: &str, min: f32, max: f32, unit: &str, kind: ParamKind) -> ParamInfo {
    ParamInfo {
        slider_max: None,
        key: key.into(),
        name: name.into(),
        min,
        max,
        default: min,
        unit: unit.into(),
        kind,
        choices: vec![],
        widget: None,
        log: false,
    }
}

fn plugin_list() -> mico_ipc::PluginList {
    use mico_ipc::{PluginFormat, PluginInfo};
    let p = |r: &str, f: PluginFormat, name: &str, vendor: &str, bad: Option<&str>| PluginInfo {
        reference: r.into(),
        format: f,
        name: name.into(),
        vendor: vendor.into(),
        path: String::new(),
        note_input: false,
        native_editor: false,
        sidechain_inputs: 0,
        audio_inputs: 1,
        audio_outputs: 1,
        params: vec![],
        meters: vec![],
        unsupported: bad.map(Into::into),
    };
    mico_ipc::PluginList {
        picks: mico_fx::picks::bundled().plugins.clone(),
        plugins: vec![
            p(
                "clap:site.paoloose.apps.mico.input-sensitivity",
                PluginFormat::Clap,
                "Input Sensitivity",
                "Mico the Micophone",
                None,
            ),
            p(
                "lv2:https://github.com/werman/noise-suppression-for-voice#mono",
                PluginFormat::Lv2,
                "RNNoise suppression for voice",
                "werman",
                None,
            ),
            p("lv2:lsp-gate", PluginFormat::Lv2, "Gate Mono", "LSP", None),
            p(
                "lv2:x42-eq",
                PluginFormat::Lv2,
                "x42-eq Parametric Equalizer",
                "x42",
                None,
            ),
            p(
                "lv2:synth",
                PluginFormat::Lv2,
                "Helm",
                "Matt Tytel",
                Some("not an audio effect (needs audio input and output)"),
            ),
            p(
                "ladspa:1",
                PluginFormat::Ladspa,
                "DeepFilterNet Mono",
                "Rikorose",
                None,
            ),
        ],
        folders: [
            (
                "clap",
                vec!["~/.clap", "/usr/lib/clap", "/usr/local/lib/clap"],
            ),
            ("lv2", vec!["~/.lv2", "/usr/local/lib/lv2", "/usr/lib/lv2"]),
            ("vst3", vec!["~/.vst3", "/usr/lib/vst3"]),
            ("ladspa", vec!["~/.ladspa", "/usr/lib/ladspa"]),
        ]
        .into_iter()
        .map(|(f, d)| (f.to_string(), d.into_iter().map(String::from).collect()))
        .collect(),
        ..Default::default()
    }
}

fn doctor() -> serde_json::Value {
    serde_json::json!({
        "checks": [
            {"level": "ok", "what": "Audio server", "detail": "PipeWire 1.4.2"},
            {"level": "ok", "what": "Mico Mic", "detail": "mico_mic is published"},
            {"level": "warn", "what": "Headphones", "detail": "HDMI / DisplayPort has 40 ms of latency"},
            {"level": "ok", "what": "Effects host", "detail": "running, 0 underruns"},
        ],
        "log_file": "/tmp/mico-preview.log",
    })
}

fn input_sensitivity(id: &str, threshold: f32, enabled: bool) -> EffectInfo {
    let mut thr = param("0", "Threshold", -80.0, 0.0, "dB", ParamKind::Float);
    thr.widget = Some(Widget::Threshold);
    EffectInfo {
        note_input: false,
        native_editor: false,
        id: id.into(),
        plugin: "clap:site.paoloose.apps.mico.input-sensitivity".into(),
        name: "Input Sensitivity".into(),
        enabled,
        status: EffectStatus::Running,
        held_notes: vec![],
        params: vec![
            thr,
            param("1", "Automatic", 0.0, 1.0, "", ParamKind::Toggle),
        ],
        values: vec![threshold, 0.0],
        meters: vec![],
    }
}

fn effects() -> Vec<EffectInfo> {
    vec![
        input_sensitivity("B", -38.0, true),
        input_sensitivity("C", -50.0, false),
    ]
}

impl DaemonLink for Fake {
    fn send(&mut self, req: Request) {
        eprintln!("-> {req:?}");
        match req {
            Request::ListPlugins => self
                .replies
                .push(Incoming::Reply(Response::Plugins(plugin_list()))),
            Request::GetSettings | Request::SetSettings { .. } => {
                let mut settings = mico_ipc::Settings {
                    mic_open: "on-demand".into(),
                    mic_channel_mode: "mono-mix".into(),
                    log_level: "info".into(),
                    config_file: "~/.config/mico/config.toml".into(),
                    log_file: Some("~/.local/state/mico/micod.log".into()),
                    tempo_bpm: 120.0,
                    beats_per_bar: 4,
                    beat_unit: 4,
                };
                if let Request::SetSettings { patch } = req {
                    settings.mic_open = patch.mic_open.unwrap_or(settings.mic_open);
                    settings.mic_channel_mode =
                        patch.mic_channel_mode.unwrap_or(settings.mic_channel_mode);
                    settings.tempo_bpm = patch.tempo_bpm.unwrap_or(settings.tempo_bpm);
                }
                self.replies
                    .push(Incoming::Reply(Response::Settings(settings)))
            }
            Request::Waveform { clip } => {
                // a made-up shape: a swell with some texture
                let peaks = (0..256)
                    .map(|i| {
                        let t = i as f32 / 255.0;
                        let swell = (t * std::f32::consts::PI).sin();
                        let grain = ((i * 37 % 23) as f32 / 23.0) * 0.35 + 0.65;
                        (swell * grain * 230.0) as u8 + 12
                    })
                    .collect();
                self.replies
                    .push(Incoming::Reply(Response::Waveform { clip, peaks }))
            }
            Request::GetGraph => {
                let g = self.current();
                self.replies.push(Incoming::Reply(Response::Graph(g)))
            }
            Request::ApplyGraph { mut graph, .. } => {
                let mut info = self.current();
                graph.revision = info.graph.revision + 1;
                info.graph = graph;
                self.patch = Some(info.clone());
                self.replies.push(Incoming::GraphApplied(Ok(info)));
            }
            Request::SetNode { node, patch } => {
                let mut info = self.current();
                if let Some(n) = info.graph.node_mut(&node) {
                    if let Some(on) = patch.enabled {
                        n.enabled = on;
                    }
                    if let Some(db) = patch.gain_db {
                        n.kind.set_gain_db(db);
                    }
                    if let Some(label) = patch.label {
                        n.label = label;
                    }
                }
                self.patch = Some(info.clone());
                self.replies.push(Incoming::Reply(Response::Graph(info)));
            }
            Request::Doctor => self
                .replies
                .push(Incoming::Reply(Response::Doctor { report: doctor() })),
            _ => {}
        }
    }
    fn poll(&mut self) -> Vec<Incoming> {
        if !self.on {
            return vec![];
        }
        let mut out = std::mem::take(&mut self.replies);
        if !self.sent_initial {
            self.sent_initial = true;
            out.push(Incoming::Event(Event::Status(self.status())));
            out.push(Incoming::Event(Event::Devices {
                devices: vec![
                    dev("snowball", "Blue Snowball Mono", "source", "alsa"),
                    dev("hdmi", "HDMI / DisplayPort", "sink", "alsa"),
                ],
            }));
            out.push(Incoming::Event(Event::Clips {
                clips: vec![
                    clip("1", "airhorn", 2.4, Some("#e8553f"), true),
                    clip("2", "bruh", 0.8, Some("#4f9de8"), false),
                    clip("3", "applause", 6.1, Some("#5fcf7a"), false),
                    clip("4", "sad trombone", 3.9, None, false),
                    clip("5", "drumroll", 4.2, Some("#c47be8"), false),
                ]
                .into_iter()
                .chain(
                    self.has("player")
                        .then(|| {
                            [
                                ("t1", "Lofi intro", 94.0),
                                ("t2", "Rainy afternoon", 187.0),
                                ("t3", "Coffee break", 151.0),
                                ("t4", "Late night drive", 203.0),
                            ]
                            .map(|(id, name, secs)| {
                                let mut c = clip(id, name, secs, Some("#4f9de8"), id == "t2");
                                c.board = "player-1".into();
                                c
                            })
                        })
                        .into_iter()
                        .flatten(),
                )
                .collect(),
            }));
            if self.has("player") {
                out.push(Incoming::Event(Event::Players {
                    players: [(
                        "player-1".to_string(),
                        mico_ipc::PlayerStatus {
                            clip: Some("t2".into()),
                            playback: Some(7),
                        },
                    )]
                    .into(),
                }));
            }
            out.push(Incoming::Event(Event::Graph(self.current())));
            out.push(Incoming::Event(Event::Banks {
                names: vec!["Cues".into(), "Music".into()],
            }));
            out.push(Incoming::Event(Event::Playbacks {
                playbacks: vec![
                    mico_ipc::PlaybackInfo {
                        id: 7,
                        clip: "t2".into(),
                        state: mico_ipc::PlaybackState::Playing,
                        position_secs: 71.0,
                        duration_secs: 187.0,
                        looping: false,
                        gain_db: 0.0,
                        board: "player-1".into(),
                        underruns: 0,
                    },
                    mico_ipc::PlaybackInfo {
                        id: 1,
                        clip: "3".into(),
                        state: mico_ipc::PlaybackState::Playing,
                        position_secs: 32.0,
                        duration_secs: 125.0,
                        looping: false,
                        gain_db: -3.0,
                        board: "board".into(),
                        underruns: 0,
                    },
                    mico_ipc::PlaybackInfo {
                        id: 2,
                        clip: "1".into(),
                        state: mico_ipc::PlaybackState::Paused,
                        position_secs: 0.9,
                        duration_secs: 2.4,
                        looping: true,
                        gain_db: 0.0,
                        board: "board".into(),
                        underruns: 0,
                    },
                ],
            }));
            if !self.has("nofx") {
                out.push(Incoming::Event(Event::Effects { effects: effects() }));
            }
        }
        let t = self.started.elapsed().as_secs_f32();
        let mic = if self.has("muted") {
            f32::NEG_INFINITY
        } else {
            -24.0 + 8.0 * (t * 3.1).sin()
        };
        out.push(Incoming::Event(Event::Meters(Meters {
            mic: MeterPair {
                peak: mic + 6.0,
                rms: mic,
            },
            output: MeterPair {
                peak: -6.0 + 3.0 * (t * 2.3).sin(),
                rms: -12.0 + 3.0 * (t * 2.3).sin(),
            },
            clips: MeterPair {
                rms: -22.0 + 4.0 * (t * 3.0).sin(),
                peak: -14.0,
            },
            ports: [
                (("browser", "out"), -19.0 + 5.0 * (t * 3.4).sin()),
                (
                    (mico_graph::BOARD, "headphones"),
                    -27.0 + 4.0 * (t * 3.0).sin(),
                ),
                ((mico_graph::CALL, "in"), mic + 1.0),
                ((mico_graph::HEADPHONES, "in"), mic - 2.0),
                // speech-like: syllables over a slow phrase
                (
                    ("meter", "in"),
                    -30.0 + 12.0 * (t * 7.0).sin().abs() * (t * 0.9).sin().max(0.2),
                ),
            ]
            .map(|((node, port), rms)| {
                (
                    mico_graph::Endpoint::new(node, port),
                    MeterPair {
                        rms,
                        peak: rms + 6.0,
                    },
                )
            })
            .into(),
            mixes: [
                (
                    "sum".into(),
                    MeterPair {
                        peak: mic + 5.0,
                        rms: mic,
                    },
                ),
                (
                    mico_graph::CALL.into(),
                    MeterPair {
                        peak: mic + 7.0,
                        rms: mic + 1.0,
                    },
                ),
                (
                    mico_graph::HEADPHONES.into(),
                    MeterPair {
                        peak: mic + 4.0,
                        rms: mic - 2.0,
                    },
                ),
            ]
            .into(),
            mix_inputs: [
                (
                    "mic-call".into(),
                    MeterPair {
                        peak: mic + 2.0,
                        rms: mic - 4.0,
                    },
                ),
                (
                    "board-call".into(),
                    MeterPair {
                        peak: -19.0,
                        rms: -24.0 + 3.0 * (t * 2.3).sin(),
                    },
                ),
                (
                    "board-headphones".into(),
                    MeterPair {
                        peak: -25.0,
                        rms: -29.0 + 3.0 * (t * 2.3).sin(),
                    },
                ),
            ]
            .into(),
            effects: vec![
                EffectMeters {
                    id: "B".into(),
                    input_rms: mic,
                    input_peak: mic + 6.0,
                    output: Some(MeterPair {
                        rms: mic - 5.0,
                        peak: mic + 1.0,
                    }),
                    meters: vec![],
                },
                EffectMeters {
                    id: "C".into(),
                    input_rms: mic - 2.0,
                    input_peak: mic + 4.0,
                    output: Some(MeterPair {
                        rms: mic - 2.0,
                        peak: mic + 4.0,
                    }),
                    meters: vec![],
                },
            ],
            views: self.view_data(t),
            modulators: [(
                "lfo-1".to_string(),
                mico_ipc::ModulatorMeter {
                    phase: (t * 0.5).rem_euclid(1.0),
                    value: -60.0
                        + 30.0
                            * mico_graph::LfoShape::Triangle
                                .at(f64::from((t * 0.5).rem_euclid(1.0)))
                                as f32,
                },
            )]
            .into(),
            ..Default::default()
        })));
        out
    }
    fn state(&self) -> LinkState {
        if self.on {
            LinkState::Connected {
                backend: "pipewire".into(),
            }
        } else {
            LinkState::Off
        }
    }
    fn set_power(&mut self, on: bool) {
        self.on = on;
        self.sent_initial = false;
    }
}

/// The app, plus opening the pad editor once the fake clips have arrived.
struct Preview {
    app: MicoApp,
    edit: Option<String>,
}

impl eframe::App for Preview {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.app.draw(ui);
        if !self.app.clips.is_empty()
            && let Some(id) = self.edit.take()
        {
            self.app.edit_clip(&id);
        }
    }
}

fn main() -> eframe::Result {
    let arg = std::env::args().nth(1).unwrap_or_default();
    let modes: Vec<String> = arg.split(',').map(str::to_string).collect();
    let options = eframe::NativeOptions {
        viewport: mico_gui::shell::main_viewport("Mico the Micophone (preview)"),
        ..Default::default()
    };
    eframe::run_native(
        "mico-preview",
        options,
        Box::new(move |cc| {
            mico_gui::theme::apply(&cc.egui_ctx);
            let mut app = MicoApp::new(Box::new(Fake {
                on: !modes.iter().any(|m| m == "off"),
                mode: modes.clone(),
                started: Instant::now(),
                sent_initial: false,
                replies: vec![],
                patch: None,
            }));
            for mode in &modes {
                match mode.as_str() {
                    "spawn" => {
                        app.fx.plugins = Some(plugin_list());
                        app.open_add_menu(egui::pos2(520.0, 160.0));
                    }
                    "session" => app.session_open = true,
                    // runs the real `mico plugin catalog` (MICO_CLI_BIN, MICO_HOME apply)
                    "library" => app.open_library(&cc.egui_ctx),
                    "inspector" => {
                        app.fx.inspectors.insert("B".into());
                    }
                    "board" => app.view = mico_gui::shell::View::Board("board".into()),
                    "settings" => app.view = mico_gui::shell::View::Settings,
                    _ => {}
                }
            }
            let edit = modes.iter().any(|m| m == "editor").then(|| "2".to_string());
            Ok(Box::new(Preview { app, edit }))
        }),
    )
}

impl Fake {
    /// The Meter view a mode asks for.
    fn meter_view(&self) -> Option<mico_graph::MeterView> {
        use mico_graph::MeterView as V;
        [
            ("scope", V::Scope),
            ("spectrum", V::Spectrum),
            ("stereo", V::Stereo),
        ]
        .into_iter()
        .find(|(mode, _)| self.has(mode))
        .map(|(_, v)| v)
    }

    /// Made-up view data for the Meter: a vowel-like tone, its spectrum, a slightly wide image.
    fn view_data(&self, t: f32) -> std::collections::BTreeMap<String, mico_ipc::MeterViewData> {
        use mico_ipc::MeterViewData as D;
        let Some(view) = self.meter_view() else {
            return Default::default();
        };
        let wave = |i: usize| {
            let x = i as f32 / 256.0 * std::f32::consts::TAU * 3.0;
            0.45 * x.sin() + 0.2 * (2.0 * x + t).sin() + 0.08 * (5.0 * x).sin()
        };
        let data = match view {
            mico_graph::MeterView::Scope => D::Scope {
                wave: (0..256).map(wave).collect(),
            },
            mico_graph::MeterView::Spectrum => D::Spectrum {
                bands: (0..48)
                    .map(|b| {
                        let f = b as f32 / 48.0;
                        -20.0 - 50.0 * (f - 0.3).abs() - 6.0 * (f * 40.0 + t * 3.0).sin().abs()
                    })
                    .collect(),
            },
            mico_graph::MeterView::Stereo => D::Stereo {
                points: (0..256)
                    .map(|i| {
                        let m = wave(i);
                        let s = 0.15 * (i as f32 * 0.37 + t).sin();
                        [s, m]
                    })
                    .collect(),
                correlation: 0.82,
                rms_db: [-14.2, -15.0],
            },
            mico_graph::MeterView::Levels => return Default::default(),
        };
        [("meter".to_string(), data)].into()
    }
}
