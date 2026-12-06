//! The window with made-up data and no daemon, for working on the look:
//! `cargo run -p mico-gui --example preview [-- off|live|muted]`.
//! Nothing here touches the sound server.

use std::time::Instant;

use mico_gui::{DaemonLink, Incoming, LinkState, MicoApp};
use mico_ipc::{
    ClipInfo, Device, EffectInfo, EffectMeters, EffectStatus, Event, Level, MeterPair, Meters,
    ParamInfo, ParamKind, Request, RetriggerName, RouteName, Status, Target, Widget,
};

struct Fake {
    mode: String,
    started: Instant,
    sent_initial: bool,
    on: bool,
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
        emoji: None,
        id: id.into(),
        name: name.into(),
        file: format!("{id}.wav"),
        gain_db: 0.0,
        retrigger: RetriggerName::Restart,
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
    fn status(&self) -> Status {
        Status {
            daemon_version: "0.1.0".into(),
            backend: "pipewire".into(),
            server: "PipeWire 1.4.2".into(),
            virtual_mic: "Mico Mic".into(),
            virtual_mic_node: "mico_mic".into(),
            mic: Some(dev("snowball", "Blue Snowball Mono", "source", "alsa")),
            monitor: Some(dev("hdmi", "HDMI / DisplayPort", "sink", "alsa")),
            mic_muted: self.mode == "muted",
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
            consumers: if self.mode == "live" { 2 } else { 0 },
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

fn effects() -> Vec<EffectInfo> {
    let mut thr = param("0", "Threshold", -80.0, 0.0, "dB", ParamKind::Float);
    thr.widget = Some(Widget::Threshold);
    vec![
        EffectInfo {
            id: "A".into(),
            plugin: "lv2:https://github.com/werman/noise-suppression-for-voice#mono".into(),
            name: "RNNoise suppression for voice".into(),
            enabled: true,
            status: EffectStatus::Running,
            params: vec![param(
                "vad",
                "VAD Threshold (%)",
                0.0,
                99.0,
                "%",
                ParamKind::Float,
            )],
            values: vec![50.0],
            meters: vec![],
        },
        EffectInfo {
            id: "B".into(),
            plugin: "clap:site.paoloose.apps.mico.input-sensitivity".into(),
            name: "Input Sensitivity".into(),
            enabled: true,
            status: EffectStatus::Running,
            params: vec![
                thr,
                param("1", "Automatic", 0.0, 1.0, "", ParamKind::Toggle),
            ],
            values: vec![-38.0, 0.0],
            meters: vec![],
        },
    ]
}

impl DaemonLink for Fake {
    fn send(&mut self, req: Request) {
        eprintln!("-> {req:?}");
    }
    fn poll(&mut self) -> Vec<Incoming> {
        if !self.on {
            return vec![];
        }
        let mut out = vec![];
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
            if self.mode != "nofx" {
                out.push(Incoming::Event(Event::Effects { effects: effects() }));
            }
        }
        let t = self.started.elapsed().as_secs_f32();
        let mic = if self.mode == "muted" {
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
            effects: vec![
                EffectMeters {
                    id: "A".into(),
                    input_rms: mic,
                    input_peak: mic + 6.0,
                    meters: vec![],
                },
                EffectMeters {
                    id: "B".into(),
                    input_rms: mic - 2.0,
                    input_peak: mic + 4.0,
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

fn main() -> eframe::Result {
    let mode = std::env::args().nth(1).unwrap_or_default();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Mico the Micophone (preview)")
            .with_inner_size([600.0, 720.0]),
        ..Default::default()
    };
    eframe::run_native(
        "mico-preview",
        options,
        Box::new(move |cc| {
            mico_gui::theme::apply(&cc.egui_ctx);
            let picker = mode == "picker";
            let mut app = MicoApp::new(Box::new(Fake {
                on: mode != "off",
                mode,
                started: Instant::now(),
                sent_initial: false,
            }));
            if picker {
                app.fx.picker_open = true;
                app.fx.plugins = Some(plugin_list());
            }
            Ok(Box::new(app))
        }),
    )
}
