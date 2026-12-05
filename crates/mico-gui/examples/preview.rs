//! The window with made-up data and no daemon, for working on the look:
//! `cargo run -p mico-gui --example preview [-- off|live|muted]`.
//! Nothing here touches the sound server.

use std::time::Instant;

use mico_gui::{DaemonLink, Incoming, LinkState, MicoApp};
use mico_ipc::{
    ClipInfo, Device, Event, Level, MeterPair, Meters, Request, RetriggerName, RouteName, Status,
    Target,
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
            Ok(Box::new(MicoApp::new(Box::new(Fake {
                on: mode != "off",
                mode,
                started: Instant::now(),
                sent_initial: false,
            }))))
        }),
    )
}
