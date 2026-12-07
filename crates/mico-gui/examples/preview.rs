//! The window with made-up data and no daemon, for working on the look:
//! `cargo run -p mico-gui --example preview [-- MODE]`.
//!
//! Modes: `live` (two apps on air), `muted`, `off`, `nofx` (no effects), `picker` (plugin
//! picker open), `session` (Session details), `inspector` (the first
//! plugin in its own window), `routing` (Routing view, with an application source), `detached` (Routing in its own window),
//! `editor` (pad editor). Combine them with commas, e.g. `live,picker,inspector`. The fixtures: two microphones' worth of devices, five clips (one
//! playing), two Input Sensitivity instances with different thresholds (the second
//! bypassed). The layout is kept in memory only. Nothing here touches the sound server.

use std::time::Instant;

use mico_gui::{DaemonLink, Incoming, LinkState, MicoApp};
use mico_ipc::{
    ClipInfo, Device, EffectInfo, EffectMeters, EffectStatus, Event, Level, MeterPair, Meters,
    ParamInfo, ParamKind, Request, Response, RetriggerName, RouteName, Status, Target, Widget,
};

struct Fake {
    mode: Vec<String>,
    started: Instant,
    sent_initial: bool,
    on: bool,
    replies: Vec<Incoming>,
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
        route: RouteName::Both,
        hotkey: None,
        color: color.map(Into::into),
        duration_secs: secs,
        loaded: true,
        error: None,
        playing,
        preparing: None,
        streamed: false,
    }
}

impl Fake {
    fn graph(&self) -> mico_ipc::GraphInfo {
        let mut graph = mico_graph::default_graph();
        if !self.has("nofx") {
            for (index, effect) in effects().into_iter().enumerate() {
                let node = mico_graph::Node::new(
                    effect.id,
                    mico_graph::NodeKind::Plugin {
                        plugin: effect.plugin,
                        source: None,
                        sidechain: false,
                        enabled: effect.enabled,
                        params: Default::default(),
                    },
                )
                .labelled(&effect.name);
                mico_graph::chain_insert(&mut graph, index, node).unwrap();
            }
        }
        let applications = vec![mico_graph::Application {
            id: "app:Browser".into(),
            name: "Browser".into(),
            title: Some("Music tab".into()),
        }];
        if self.has("routing") || self.has("detached") {
            graph.nodes.push(mico_graph::Node::new(
                "browser",
                mico_graph::NodeKind::Application {
                    application: applications[0].clone(),
                },
            ));
            graph.links.push(mico_graph::Link::new(
                "browser-call",
                ("browser", "out"),
                (mico_graph::CALL_MIX, "in"),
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
        picks: mico_fx::picks::bundled().picks.clone(),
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
            Request::GetGraph => self
                .replies
                .push(Incoming::Reply(Response::Graph(self.graph()))),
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
                ],
            }));
            out.push(Incoming::Event(Event::Graph(self.graph())));
            out.push(Incoming::Event(Event::Banks {
                names: vec!["Cues".into(), "Music".into()],
            }));
            out.push(Incoming::Event(Event::Playbacks {
                playbacks: vec![mico_ipc::PlaybackInfo {
                    id: 1,
                    clip: "3".into(),
                    state: mico_ipc::PlaybackState::Playing,
                    position_secs: 32.0,
                    duration_secs: 125.0,
                    looping: false,
                    gain_db: -3.0,
                    route: RouteName::Monitor,
                    underruns: 0,
                }],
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
                    mico_graph::CALL_MIX.into(),
                    MeterPair {
                        peak: mic + 7.0,
                        rms: mic + 1.0,
                    },
                ),
                (
                    mico_graph::HEADPHONES_MIX.into(),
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
                (
                    mico_graph::HEAR_MYSELF.into(),
                    MeterPair {
                        peak: mic,
                        rms: mic - 6.0,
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
            }));
            for mode in &modes {
                match mode.as_str() {
                    "picker" => {
                        app.fx.picker_open = true;
                        app.fx.plugins = Some(plugin_list());
                    }
                    "session" => app.session_open = true,
                    "inspector" => {
                        app.fx.inspectors.insert("B".into());
                    }
                    "routing" => app.view = mico_gui::shell::View::Routing,
                    "detached" => {
                        app.view = mico_gui::shell::View::Routing;
                        app.routing_detached = true;
                    }
                    _ => {}
                }
            }
            let edit = modes.iter().any(|m| m == "editor").then(|| "2".to_string());
            Ok(Box::new(Preview { app, edit }))
        }),
    )
}
