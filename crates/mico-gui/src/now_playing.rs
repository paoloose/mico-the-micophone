use std::{
    collections::{BTreeMap, HashMap, HashSet},
    time::{Duration, Instant},
};

use egui::{Color32, RichText, Sense, Ui, Vec2};
use mico_ipc::{ClipInfo, PlaybackId, PlaybackInfo, PlaybackState, Position, Request, Transport};

use crate::{icons::Icon, theme, widgets::ValueBar};

struct Row {
    info: PlaybackInfo,
    sampled: Instant,
    seek: Option<f64>,
    gain: Option<f32>,
}

#[derive(Default)]
pub(crate) struct NowPlaying {
    rows: BTreeMap<PlaybackId, Row>,
    /// Waveform overviews by clip id, and the clips already asked for.
    waveforms: HashMap<String, Vec<u8>>,
    asked: HashSet<String>,
}

impl NowPlaying {
    pub fn clear(&mut self) {
        self.rows.clear();
        self.asked.clear();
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

    /// Takes a waveform the daemon sent.
    pub fn waveform(&mut self, clip: String, peaks: Vec<u8>) {
        self.waveforms.insert(clip, peaks);
    }

    /// The instances playing out of `board`.
    pub fn ids(&self, board: &str) -> Vec<PlaybackId> {
        self.rows
            .iter()
            .filter(|(_, r)| r.info.board == board && r.info.state != PlaybackState::Stopping)
            .map(|(&id, _)| id)
            .collect()
    }

    /// The state of instance `id`, while it exists.
    pub fn state(&self, id: PlaybackId) -> Option<PlaybackState> {
        self.rows.get(&id).map(|r| r.info.state)
    }

    /// How far the furthest instance of `clip` has played (0..1), for its pad.
    pub fn progress(&self, clip: &str) -> Option<f32> {
        self.rows
            .values()
            .filter(|r| r.info.clip == clip && r.info.duration_secs > 0.0)
            .map(|r| (predict(&r.info, r.sampled.elapsed()) / r.info.duration_secs) as f32)
            .reduce(f32::max)
    }

    /// The queue of `board` as dense rows, for its module on the Patch: emoji, name, state,
    /// times and gain on one line, then a waveform to seek on; pause, loop and stop.
    pub fn compact(&mut self, ui: &mut Ui, clips: &[ClipInfo], board: &str) -> Vec<Request> {
        let mut requests = Vec::new();
        for (&id, row) in &mut self.rows {
            if row.info.board != board {
                continue;
            }
            let clip = clips.iter().find(|c| c.id == row.info.clip);
            if !self.waveforms.contains_key(&row.info.clip)
                && self.asked.insert(row.info.clip.clone())
            {
                requests.push(Request::Waveform {
                    clip: row.info.clip.clone(),
                });
            }
            let peaks = self.waveforms.get(&row.info.clip).map(Vec::as_slice);
            ui.push_id(("compact", id), |ui| {
                compact_row(ui, id, row, clip, peaks, &mut requests)
            });
        }
        requests
    }

    /// The deck: a card per instance playing out of `board`.
    pub fn draw(
        &mut self,
        ui: &mut Ui,
        clips: &[ClipInfo],
        board: &str,
        fade: f32,
    ) -> Vec<Request> {
        let mut requests = Vec::new();
        let mut any = false;
        for (&id, row) in &mut self.rows {
            if row.info.board != board {
                continue;
            }
            any = true;
            let clip = clips.iter().find(|c| c.id == row.info.clip);
            if !self.waveforms.contains_key(&row.info.clip)
                && self.asked.insert(row.info.clip.clone())
            {
                requests.push(Request::Waveform {
                    clip: row.info.clip.clone(),
                });
            }
            let peaks = self.waveforms.get(&row.info.clip).map(Vec::as_slice);
            ui.push_id(id, |ui| card(ui, id, row, clip, peaks, fade, &mut requests));
            ui.add_space(6.0);
        }
        if !any {
            ui.add_space(8.0);
            ui.label(RichText::new("Nothing playing. Click a pad to play it.").color(theme::DIM));
        }
        requests
    }
}

fn compact_row(
    ui: &mut Ui,
    id: PlaybackId,
    row: &mut Row,
    clip: Option<&ClipInfo>,
    peaks: Option<&[u8]>,
    requests: &mut Vec<Request>,
) {
    let mut send = |action| {
        requests.push(Request::Transport {
            playback: id,
            action,
        })
    };
    let name = clip.map_or("Clip", |c| c.name.as_str());
    let color = clip_color(clip);
    let duration = row.info.duration_secs.max(0.0);
    let position = predict(&row.info, row.sampled.elapsed());
    let shown = row.seek.unwrap_or(position);
    let state = row.info.state;
    ui.spacing_mut().item_spacing = Vec2::new(3.0, 1.0);
    let mut tail = format!("{}/{}", stamp(shown), stamp(duration));
    match state {
        PlaybackState::Paused => tail.insert_str(0, "paused "),
        PlaybackState::Buffering => tail.insert_str(0, "buffering "),
        _ => {}
    }
    if row.info.gain_db.abs() > 0.05 {
        tail.push_str(&format!(" {:+.0}dB", row.info.gain_db));
    }
    if row.info.underruns > 0 {
        tail.push_str(&format!(" {}×underrun", row.info.underruns));
    }
    ui.add_enabled_ui(state != PlaybackState::Stopping, |ui| {
        ui.horizontal(|ui| {
            ui.set_height(18.0);
            if let Some(e) = clip.and_then(|c| c.emoji.as_deref()) {
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                crate::emoji::glyph(ui, rect, e);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if Icon::Stop
                    .mini(ui, &format!("Stop {name}"), theme::TEXT)
                    .clicked()
                {
                    send(Transport::Stop);
                }
                let paused = state == PlaybackState::Paused;
                let (icon, what) = if paused {
                    (Icon::Play, "Resume")
                } else {
                    (Icon::Pause, "Pause")
                };
                if icon
                    .mini(ui, &format!("{what} {name}"), theme::TEXT)
                    .clicked()
                {
                    send(if paused {
                        Transport::Resume
                    } else {
                        Transport::Pause
                    });
                }
                let looping = row.info.looping;
                if Icon::Repeat
                    .mini(
                        ui,
                        &format!("Loop {name}"),
                        if looping { theme::ACCENT } else { theme::DIM },
                    )
                    .clicked()
                {
                    send(Transport::Loop { on: !looping });
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(egui::Label::new(RichText::new(name).size(11.0)).truncate())
                        .on_hover_text(name);
                });
            });
        });
        let mut seek = shown;
        let w = waveform(ui, name, peaks, color, &mut seek, duration, 16.0);
        // the times on the waveform, so the name keeps the line above
        let font = egui::FontId::monospace(10.0);
        let galley = ui.painter().layout_no_wrap(tail.clone(), font, theme::TEXT);
        let at = w.rect.right_center() - Vec2::new(galley.size().x + 3.0, galley.size().y / 2.0);
        ui.painter().rect_filled(
            egui::Rect::from_min_size(
                at - Vec2::new(2.0, 0.0),
                galley.size() + Vec2::new(4.0, 0.0),
            ),
            2.0,
            Color32::from_black_alpha(170),
        );
        ui.painter().galley(at, galley, theme::TEXT);
        let w = w.on_hover_text(format!("{name}: {tail}"));
        if w.dragged() {
            row.seek = Some(seek);
        }
        if w.drag_stopped() || (w.changed() && !w.dragged()) {
            send(Transport::Seek { secs: seek });
            row.info.position_secs = seek;
            row.sampled = Instant::now();
            row.seek = None;
        }
    });
    ui.add_space(3.0);
    if state == PlaybackState::Playing {
        ui.ctx().request_repaint_after(Duration::from_millis(40));
    }
}

fn clip_color(clip: Option<&ClipInfo>) -> Color32 {
    clip.and_then(|c| c.color.as_deref())
        .and_then(|hex| Color32::from_hex(hex).ok())
        .unwrap_or(theme::ACCENT)
}

/// One playing instance: name and state, the waveform to seek on, times and controls.
fn card(
    ui: &mut Ui,
    id: PlaybackId,
    row: &mut Row,
    clip: Option<&ClipInfo>,
    peaks: Option<&[u8]>,
    fade: f32,
    requests: &mut Vec<Request>,
) {
    let mut send = |action| {
        requests.push(Request::Transport {
            playback: id,
            action,
        })
    };
    let name = clip.map_or("Clip", |c| c.name.as_str());
    let color = clip_color(clip);
    let duration = row.info.duration_secs.max(0.0);
    let position = predict(&row.info, row.sampled.elapsed());
    let paused = row.info.state == PlaybackState::Paused;
    let stopping = row.info.state == PlaybackState::Stopping;
    let frame = egui::Frame::new()
        .fill(theme::CARD)
        .stroke(egui::Stroke::new(1.0, theme::LINE))
        .corner_radius(theme::RADIUS)
        .inner_margin(egui::Margin {
            left: 12,
            right: 10,
            top: 8,
            bottom: 8,
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add_enabled_ui(!stopping, |ui| {
                ui.horizontal(|ui| {
                    if let Some(e) = clip.and_then(|c| c.emoji.as_deref()) {
                        let (rect, _) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
                        crate::emoji::glyph(ui, rect, e);
                    }
                    ui.add(egui::Label::new(RichText::new(name).strong()).truncate())
                        .on_hover_text(name);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let state = match row.info.state {
                            PlaybackState::Playing => "Playing",
                            PlaybackState::Paused => "Paused",
                            PlaybackState::Buffering => "Buffering",
                            PlaybackState::Stopping => "Stopping",
                        };
                        ui.label(RichText::new(state).size(11.0).color(
                            if row.info.state == PlaybackState::Playing {
                                theme::OK
                            } else {
                                theme::DIM
                            },
                        ));
                    });
                });
                if row.info.underruns > 0 {
                    ui.label(
                        RichText::new(format!("{} buffer underruns", row.info.underruns))
                            .size(11.0)
                            .color(theme::WARN),
                    );
                }
                let shown = row.seek.unwrap_or(position);
                let mut seek = shown;
                let w = waveform(ui, name, peaks, color, &mut seek, duration, 40.0);
                if w.dragged() {
                    row.seek = Some(seek);
                }
                if w.drag_stopped() || (w.changed() && !w.dragged()) {
                    send(Transport::Seek { secs: seek });
                    row.info.position_secs = seek;
                    row.sampled = Instant::now();
                    row.seek = None;
                }
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("{} / {}", stamp(shown), stamp(duration)))
                            .monospace()
                            .size(11.0),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("-{}", stamp(duration - shown)))
                                .monospace()
                                .size(11.0)
                                .color(theme::DIM),
                        );
                    });
                });
                ui.horizontal(|ui| {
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
                    let looping = row.info.looping;
                    if Icon::Repeat
                        .toggle(
                            ui,
                            "Loop",
                            looping,
                            if looping { theme::ACCENT } else { theme::TEXT },
                        )
                        .clicked()
                    {
                        send(Transport::Loop { on: !looping });
                    }
                    if ui
                        .button("Fade")
                        .on_hover_text(format!("Fade out over {fade:.1} s and stop"))
                        .clicked()
                    {
                        send(Transport::FadeOut { secs: fade as f64 });
                    }
                    if Icon::Stop.button(ui, "Stop").clicked() {
                        send(Transport::Stop);
                    }
                    let mut gain = row.gain.unwrap_or(row.info.gain_db);
                    let g = ValueBar::db("Gain", &mut gain, -60.0, 24.0)
                        .color(color)
                        .show(ui);
                    if g.dragged() {
                        row.gain = Some(gain);
                    }
                    if g.drag_stopped() || (g.changed() && !g.dragged()) {
                        send(Transport::Gain { db: gain });
                        row.gain = None;
                        row.info.gain_db = gain;
                    }
                });
            });
        });
    // the clip's color as a stripe down the left edge
    let r = frame.response.rect;
    ui.painter().rect_filled(
        egui::Rect::from_min_size(r.min, Vec2::new(4.0, r.height())),
        egui::CornerRadius {
            nw: theme::RADIUS,
            sw: theme::RADIUS,
            ..Default::default()
        },
        color,
    );
    if row.info.state == PlaybackState::Playing {
        ui.ctx().request_repaint_after(Duration::from_millis(40));
    }
}

/// The waveform with the played part lit and a playhead; click or drag to seek.
fn waveform(
    ui: &mut Ui,
    name: &str,
    peaks: Option<&[u8]>,
    color: Color32,
    secs: &mut f64,
    duration: f64,
    height: f32,
) -> egui::Response {
    let size = Vec2::new(ui.available_width(), height);
    let (rect, mut r) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let before = *secs;
    if (r.dragged() || r.clicked())
        && let Some(p) = r.interact_pointer_pos()
    {
        *secs = (((p.x - rect.left()) / rect.width()).clamp(0.0, 1.0) as f64) * duration;
    }
    ui.input(|i| {
        use egui::accesskit::{Action, ActionData};
        for req in i.accesskit_action_requests(r.id, Action::SetValue) {
            if let Some(ActionData::NumericValue(x)) = req.data {
                *secs = x.clamp(0.0, duration);
            }
        }
    });
    if *secs != before {
        r.mark_changed();
    }
    let value = *secs;
    r.widget_info(|| {
        let mut info = egui::WidgetInfo::slider(true, value, format!("Seek {name}"));
        info.value = Some(value);
        info
    });
    let p = ui.painter_at(rect);
    p.rect_filled(rect, theme::RADIUS, theme::CANVAS);
    let played = if duration > 0.0 {
        (*secs / duration) as f32
    } else {
        0.0
    };
    let x_play = rect.left() + rect.width() * played;
    let mid = rect.center().y;
    let half = (rect.height() / 2.0 - 2.0).max(1.0);
    match peaks.filter(|p| !p.is_empty()) {
        Some(peaks) => {
            let n = peaks.len();
            let bars = (rect.width() / 3.0).floor().max(1.0) as usize;
            for b in 0..bars {
                let x = rect.left() + (b as f32 + 0.5) * rect.width() / bars as f32;
                let lo = b * n / bars;
                let hi = ((b + 1) * n / bars).max(lo + 1).min(n);
                let peak = peaks[lo..hi].iter().copied().max().unwrap_or(0) as f32 / 255.0;
                // a square root keeps quiet passages visible
                let h = (peak.sqrt() * half).max(0.5);
                let c = if x <= x_play {
                    color
                } else {
                    theme::mix(theme::CANVAS, color, 0.35)
                };
                p.line_segment(
                    [egui::pos2(x, mid - h), egui::pos2(x, mid + h)],
                    egui::Stroke::new(2.0, c),
                );
            }
        }
        None => {
            p.rect_filled(
                egui::Rect::from_min_max(rect.min, egui::pos2(x_play, rect.bottom())),
                theme::RADIUS,
                theme::mix(theme::CANVAS, color, 0.35),
            );
        }
    }
    p.line_segment(
        [
            egui::pos2(x_play, rect.top()),
            egui::pos2(x_play, rect.bottom()),
        ],
        egui::Stroke::new(1.5, theme::TEXT),
    );
    r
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
            board: "board".into(),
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
