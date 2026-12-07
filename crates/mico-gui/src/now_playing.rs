use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use egui::{RichText, Ui};
use mico_ipc::{
    ClipInfo, PlaybackId, PlaybackInfo, PlaybackState, Position, Request, RouteName, Transport,
};

use crate::{app::route_label, icons::Icon, theme};

struct Row {
    info: PlaybackInfo,
    sampled: Instant,
    seek: Option<f64>,
    gain: Option<f32>,
}

#[derive(Default)]
pub(crate) struct NowPlaying {
    rows: BTreeMap<PlaybackId, Row>,
}

impl NowPlaying {
    pub fn clear(&mut self) {
        self.rows.clear();
    }

    pub fn snapshot(&mut self, snapshot: Vec<PlaybackInfo>) {
        let mut previous = std::mem::take(&mut self.rows);
        let sampled = Instant::now();
        self.rows = snapshot
            .into_iter()
            .map(|info| {
                let old = previous.remove(&info.id);
                let (seek, gain) = old.map_or((None, None), |row| (row.seek, row.gain));
                (
                    info.id,
                    Row {
                        info,
                        sampled,
                        seek,
                        gain,
                    },
                )
            })
            .collect();
    }

    pub fn positions(&mut self, positions: Vec<Position>) {
        let sampled = Instant::now();
        for p in positions {
            if let Some(row) = self.rows.get_mut(&p.id) {
                row.info.position_secs = p.secs;
                row.sampled = sampled;
            }
        }
    }

    pub fn draw(&mut self, ui: &mut Ui, clips: &[ClipInfo]) -> Vec<Request> {
        if self.rows.is_empty() {
            ui.label(
                RichText::new("Nothing playing. Clips you play show up here.").color(theme::DIM),
            );
            return Vec::new();
        }
        let mut requests = Vec::new();
        for (&id, row) in &mut self.rows {
            ui.push_id(id, |ui| {
                let mut send = |action| {
                    requests.push(Request::Transport {
                        playback: id,
                        action,
                    })
                };
                let name = clips
                    .iter()
                    .find(|c| c.id == row.info.clip)
                    .map_or("Clip", |c| c.name.as_str());
                let duration = row.info.duration_secs.max(0.0);
                let position = predict(&row.info, row.sampled.elapsed());
                let mut seek = row.seek.unwrap_or(position);
                let mut gain = row.gain.unwrap_or(row.info.gain_db);
                let paused = row.info.state == PlaybackState::Paused;
                let stopping = row.info.state == PlaybackState::Stopping;
                let r = ui
                    .add_enabled_ui(!stopping, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.add(egui::Label::new(RichText::new(name).strong()).truncate())
                                .on_hover_text(name);
                            let state = match row.info.state {
                                PlaybackState::Playing => "Playing",
                                PlaybackState::Paused => "Paused",
                                PlaybackState::Buffering => "Buffering",
                                PlaybackState::Stopping => "Stopping",
                            };
                            ui.label(RichText::new(state).color(
                                if row.info.state == PlaybackState::Playing {
                                    theme::OK
                                } else {
                                    theme::DIM
                                },
                            ));
                            if row.info.underruns > 0 {
                                ui.label(
                                    RichText::new(format!(
                                        "{} buffer underruns",
                                        row.info.underruns
                                    ))
                                    .color(theme::WARN),
                                );
                            }
                        });
                        ui.horizontal(|ui| {
                            let label = ui.label(
                                RichText::new(format!("{} / {}", stamp(seek), stamp(duration)))
                                    .monospace(),
                            );
                            ui.spacing_mut().slider_width = ui.available_width().max(12.0);
                            ui.add(egui::Slider::new(&mut seek, 0.0..=duration).show_value(false))
                                .labelled_by(label.id)
                                .on_hover_text("Seek")
                        })
                        .inner
                    })
                    .inner;
                if r.dragged() {
                    row.seek = Some(seek);
                }
                if r.drag_stopped() || (r.changed() && !r.is_pointer_button_down_on()) {
                    send(Transport::Seek { secs: seek });
                    row.info.position_secs = seek;
                    row.sampled = Instant::now();
                    row.seek = None;
                }
                ui.add_enabled_ui(!stopping, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let (icon, label) = if paused {
                            (Icon::Play, "Resume")
                        } else {
                            (Icon::Pause, "Pause")
                        };
                        if icon.button(ui, label).clicked() {
                            send(if paused {
                                Transport::Resume
                            } else {
                                Transport::Pause
                            });
                        }
                        if Icon::Repeat
                            .toggle(
                                ui,
                                "Loop",
                                row.info.looping,
                                if row.info.looping {
                                    theme::ACCENT
                                } else {
                                    theme::TEXT
                                },
                            )
                            .clicked()
                        {
                            send(Transport::Loop {
                                on: !row.info.looping,
                            });
                        }
                        if Icon::Stop.button(ui, "Stop").clicked() {
                            send(Transport::Stop);
                        }
                        let mut route = row.info.route;
                        egui::ComboBox::from_label("Route")
                            .selected_text(route_label(route))
                            .show_ui(ui, |ui| {
                                for destination in
                                    [RouteName::Both, RouteName::Mic, RouteName::Monitor]
                                {
                                    ui.selectable_value(
                                        &mut route,
                                        destination,
                                        route_label(destination),
                                    );
                                }
                            });
                        if route != row.info.route {
                            send(Transport::Route { route });
                        }
                        ui.spacing_mut().slider_width = 70.0;
                        let g = ui.add(
                            egui::Slider::new(&mut gain, -60.0..=24.0)
                                .text("Gain")
                                .suffix(" dB"),
                        );
                        if g.dragged() {
                            row.gain = Some(gain);
                        }
                        if g.drag_stopped() || (g.changed() && !g.is_pointer_button_down_on()) {
                            send(Transport::Gain { db: gain });
                            row.gain = None;
                            row.info.gain_db = gain;
                        }
                    })
                });
                if row.info.state == PlaybackState::Playing {
                    ui.ctx().request_repaint_after(Duration::from_millis(40));
                }
                ui.separator();
            });
        }
        requests
    }
}

fn predict(info: &PlaybackInfo, elapsed: Duration) -> f64 {
    let elapsed = if info.state == PlaybackState::Playing {
        elapsed.as_secs_f64().min(0.35)
    } else {
        0.0
    };
    let t = info.position_secs + elapsed;
    if info.looping && info.duration_secs > 0.0 {
        t.rem_euclid(info.duration_secs)
    } else {
        t.clamp(0.0, info.duration_secs.max(0.0))
    }
}

fn stamp(seconds: f64) -> String {
    let s = seconds.max(0.0) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updates_instances_independently_and_snaps_on_seek() {
        let voice = PlaybackInfo {
            id: 1,
            clip: "shared".into(),
            state: PlaybackState::Playing,
            position_secs: 20.0,
            duration_secs: 3600.0,
            looping: false,
            gain_db: 0.0,
            route: RouteName::Both,
            underruns: 0,
        };
        let mut player = NowPlaying::default();
        player.snapshot(vec![
            voice.clone(),
            PlaybackInfo {
                id: 2,
                position_secs: 1900.0,
                ..voice.clone()
            },
        ]);
        player.positions(vec![Position {
            id: 2,
            secs: 2000.0,
        }]);
        assert_eq!(player.rows[&1].info.position_secs, 20.0);
        assert_eq!(player.rows[&2].info.position_secs, 2000.0);
        player.snapshot(vec![PlaybackInfo {
            state: PlaybackState::Paused,
            position_secs: 5.0,
            ..voice
        }]);
        assert!(!player.rows.contains_key(&2));
        assert_eq!(predict(&player.rows[&1].info, Duration::from_secs(1)), 5.0);
    }
}
