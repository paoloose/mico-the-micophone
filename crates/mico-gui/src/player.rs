//! Player modules and tabs. A Player is a board whose clips play one after another: its module
//! on the Patch has the transport (previous, play/pause, stop, next), what plays now with a
//! waveform to seek on, and repeat, shuffle and crossfade; its tab has the playlist, where a
//! click plays a track and a drag reorders it.

use std::sync::mpsc;

use egui::{Color32, Pos2, RichText, Sense, Stroke, Ui, Vec2, pos2, vec2};
use mico_graph::{Graph, Node, NodeKind, PlayerSettings, Repeat};
use mico_ipc::{ClipInfo, PlaybackState, PlayerAction, Request};

use crate::app::MicoApp;
use crate::icons::Icon;
use crate::link::pick_audio_files;
use crate::theme::{self, Category};
use crate::widgets::ValueBar;

#[derive(Clone, Copy)]
enum Glyph {
    Previous,
    Play,
    Pause,
    Stop,
    Next,
}

/// A transport button drawn as shapes (the fonts lack the symbols).
fn transport(ui: &mut Ui, glyph: Glyph, label: &str, size: f32) -> egui::Response {
    let (rect, r) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    let name = label.to_string();
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &name));
    let p = ui.painter();
    if r.hovered() {
        p.rect_filled(rect, theme::RADIUS, theme::CONTROL_HOVER);
    }
    let c = rect.center();
    let s = size * 0.28;
    let ink = if r.hovered() {
        theme::TEXT
    } else {
        theme::DIM.gamma_multiply(1.3)
    };
    let tri = |p: &egui::Painter, at: Pos2, dir: f32| {
        p.add(egui::Shape::convex_polygon(
            vec![
                at + vec2(-s * 0.8 * dir, -s),
                at + vec2(s * 0.8 * dir, 0.0),
                at + vec2(-s * 0.8 * dir, s),
            ],
            ink,
            Stroke::NONE,
        ));
    };
    let bar = |p: &egui::Painter, x: f32| {
        p.rect_filled(
            egui::Rect::from_center_size(pos2(x, c.y), vec2(s * 0.35, s * 2.0)),
            0.0,
            ink,
        );
    };
    match glyph {
        Glyph::Play => tri(p, c + vec2(s * 0.15, 0.0), 1.0),
        Glyph::Pause => {
            bar(p, c.x - s * 0.4);
            bar(p, c.x + s * 0.4);
        }
        Glyph::Stop => {
            p.rect_filled(
                egui::Rect::from_center_size(c, Vec2::splat(s * 1.6)),
                1.0,
                ink,
            );
        }
        Glyph::Next => {
            tri(p, c - vec2(s * 0.3, 0.0), 1.0);
            bar(p, c.x + s * 0.75);
        }
        Glyph::Previous => {
            tri(p, c + vec2(s * 0.3, 0.0), -1.0);
            bar(p, c.x - s * 0.75);
        }
    }
    r.on_hover_text(label)
}

fn repeat_label(r: Repeat) -> &'static str {
    match r {
        Repeat::Off => "Repeat off",
        Repeat::All => "Repeat all",
        Repeat::One => "Repeat one",
    }
}

fn stamp(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

impl MicoApp {
    /// Whether board `id` is a Player.
    pub(crate) fn is_player(&self, id: &str) -> bool {
        self.patch
            .graph()
            .and_then(|g| g.node(id))
            .is_some_and(|n| matches!(n.kind, NodeKind::Player { .. }))
    }

    fn player_send(&mut self, id: &str, action: PlayerAction) {
        self.link.send(Request::Player {
            player: id.to_string(),
            action,
        });
    }

    /// Whether Player `id` is playing now (not paused or stopped).
    fn player_playing(&self, id: &str) -> bool {
        let Some(playback) = self.players.get(id).and_then(|s| s.playback) else {
            return false;
        };
        self.now_playing
            .state(playback)
            .is_some_and(|s| s != PlaybackState::Paused)
    }

    /// Previous, play/pause, stop and next.
    fn player_transport(&mut self, ui: &mut Ui, id: &str, title: &str, size: f32) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            if transport(ui, Glyph::Previous, &format!("{title} previous"), size).clicked() {
                self.player_send(id, PlayerAction::Previous);
            }
            let playing = self.player_playing(id);
            let (glyph, what) = if playing {
                (Glyph::Pause, "pause")
            } else {
                (Glyph::Play, "play")
            };
            if transport(ui, glyph, &format!("{title} {what}"), size).clicked() {
                self.player_send(
                    id,
                    if playing {
                        PlayerAction::Pause
                    } else {
                        PlayerAction::Play { clip: None }
                    },
                );
            }
            if transport(ui, Glyph::Stop, &format!("{title} stop"), size).clicked() {
                self.player_send(id, PlayerAction::Stop);
            }
            if transport(ui, Glyph::Next, &format!("{title} next"), size).clicked() {
                self.player_send(id, PlayerAction::Next);
            }
        });
    }

    /// Repeat, shuffle and crossfade (a patch edit: they are the node's settings).
    fn player_settings_row(&mut self, ui: &mut Ui, node: &Node, settings: PlayerSettings) {
        let mut s = settings;
        ui.horizontal(|ui| {
            if ui
                .selectable_label(s.repeat != Repeat::Off, repeat_label(s.repeat))
                .on_hover_text("Click to go through off, all and one")
                .clicked()
            {
                s.repeat = match s.repeat {
                    Repeat::Off => Repeat::All,
                    Repeat::All => Repeat::One,
                    Repeat::One => Repeat::Off,
                };
            }
            if ui.selectable_label(s.shuffle, "Shuffle").clicked() {
                s.shuffle = !s.shuffle;
            }
        });
        let mut fade = s.crossfade_secs;
        let r = ValueBar::new(
            "Crossfade",
            &mut fade,
            0.0,
            PlayerSettings::MAX_CROSSFADE_SECS,
        )
        .unit("s")
        .default_value(0.0)
        .color(Category::Sources.color())
        .show(ui)
        .on_hover_text("The next track starts this long before the end, as this one fades out");
        if r.drag_stopped() || (r.changed() && !r.dragged()) {
            s.crossfade_secs = fade.clamp(0.0, PlayerSettings::MAX_CROSSFADE_SECS);
        }
        if s != settings {
            let id = node.id.clone();
            let req = self.patch.edit(|g| {
                if let Some(NodeKind::Player { settings, .. }) =
                    g.node_mut(&id).map(|n| &mut n.kind)
                {
                    *settings = s;
                }
            });
            self.send(req);
        }
    }

    /// The track Player `id` plays now, if any.
    fn player_track(&self, id: &str) -> Option<ClipInfo> {
        let clip = self.players.get(id)?.clip.as_deref()?;
        self.clips.iter().find(|c| c.id == clip).cloned()
    }

    /// The Player module on the Patch.
    pub(crate) fn player_body(&mut self, ui: &mut Ui, graph: &Graph, node: &Node) {
        let NodeKind::Player { settings, .. } = node.kind else {
            return;
        };
        let title = self.title(node);
        self.gain_bar(ui, node, "Level", 12.0);
        self.port_meter(ui, graph, node, "out", true, "level");
        let tracks = self.board_clips(&node.id).count();
        let now = self.player_track(&node.id);
        ui.label(
            RichText::new(match (&now, tracks) {
                (_, 0) => "No tracks yet: open the playlist to add some".to_string(),
                (Some(c), n) => format!("{} · {n} tracks", c.name),
                (None, n) => format!("Stopped · {n} tracks"),
            })
            .size(11.0)
            .color(theme::DIM),
        );
        // what plays (and what still fades out), to seek
        let clips: Vec<_> = self.board_clips(&node.id).cloned().collect();
        for r in self.now_playing.compact(ui, &clips, &node.id) {
            self.link.send(r);
        }
        self.player_transport(ui, &node.id, &title, 24.0);
        self.player_settings_row(ui, node, settings);
        if ui.button("Open playlist").clicked() {
            self.open_board(&node.id);
        }
    }

    /// A Player's tab: its strip (level, transport, settings, add tracks) and the playlist.
    pub(crate) fn player_view(&mut self, ui: &mut Ui, id: &str) {
        let Some(graph) = self.patch.graph().cloned() else {
            return;
        };
        let Some(node) = graph.node(id).cloned() else {
            return;
        };
        let NodeKind::Player { settings, .. } = node.kind else {
            return;
        };
        let title = self.title(&node);
        egui::Frame::new()
            .fill(theme::CARD)
            .stroke(Stroke::new(1.0, theme::LINE))
            .corner_radius(theme::RADIUS)
            .inner_margin(egui::Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&title).size(18.0).strong());
                    ui.add_space(12.0);
                    ui.allocate_ui(Vec2::new(200.0, 30.0), |ui| {
                        ui.vertical(|ui| {
                            self.gain_bar(ui, &node, "Level", 12.0);
                            self.port_meter(ui, &graph, &node, "out", true, "level");
                        });
                    });
                    self.player_transport(ui, id, &title, 30.0);
                    ui.allocate_ui(Vec2::new(260.0, 44.0), |ui| {
                        ui.vertical(|ui| self.player_settings_row(ui, &node, settings));
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if Icon::Import.button(ui, "Add tracks…").clicked() && self.picker.is_none()
                        {
                            let (tx, rx) = mpsc::channel();
                            let ctx = ui.ctx().clone();
                            std::thread::spawn(move || {
                                let _ = tx.send(pick_audio_files());
                                ctx.request_repaint();
                            });
                            self.picker = Some(rx);
                        }
                    });
                });
            });
        ui.add_space(8.0);
        let clips: Vec<_> = self.board_clips(id).cloned().collect();
        for r in self.now_playing.compact(ui, &clips, id) {
            self.link.send(r);
        }
        ui.add_space(6.0);
        if clips.is_empty() {
            ui.label(
                RichText::new("No tracks yet. Click “Add tracks…” or drop audio files here.")
                    .color(theme::DIM),
            );
            return;
        }
        egui::ScrollArea::vertical()
            .id_salt(("playlist", id))
            .show(ui, |ui| self.playlist(ui, id, &clips));
    }

    /// The tracks: click to play, drag to move (a line shows where it lands), right-click to
    /// edit or remove.
    fn playlist(&mut self, ui: &mut Ui, id: &str, clips: &[ClipInfo]) {
        let current = self.players.get(id).and_then(|s| s.clip.clone());
        let row_h = 30.0;
        let mut rows = Vec::new();
        for (i, c) in clips.iter().enumerate() {
            let (rect, r) =
                ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click_and_drag());
            let name = c.name.clone();
            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, c.loaded, &name));
            let playing = current.as_deref() == Some(c.id.as_str());
            let p = ui.painter();
            let fill = if playing {
                theme::mix(theme::CARD, Category::Sources.color(), 0.3)
            } else if r.hovered() {
                theme::CONTROL_HOVER
            } else if i % 2 == 0 {
                theme::CARD
            } else {
                theme::mix(theme::CARD, theme::BG, 0.4)
            };
            p.rect_filled(rect, theme::RADIUS, fill);
            if playing && let Some(f) = self.now_playing.progress(&c.id) {
                let mut done = rect;
                done.set_width(rect.width() * f.clamp(0.0, 1.0));
                p.rect_filled(done, theme::RADIUS, Color32::from_white_alpha(10));
            }
            p.text(
                rect.left_center() + vec2(10.0, 0.0),
                egui::Align2::LEFT_CENTER,
                format!("{}", i + 1),
                egui::FontId::monospace(11.0),
                theme::DIM,
            );
            let icon = egui::Rect::from_center_size(
                rect.left_center() + vec2(46.0, 0.0),
                Vec2::splat(20.0),
            );
            if let Some(e) = c.emoji.as_deref() {
                crate::emoji::glyph(ui, icon, e);
            }
            let p = ui.painter();
            p.text(
                rect.left_center() + vec2(64.0, 0.0),
                egui::Align2::LEFT_CENTER,
                &c.name,
                egui::FontId::proportional(13.0),
                if c.loaded { theme::TEXT } else { theme::DIM },
            );
            p.text(
                rect.right_center() - vec2(10.0, 0.0),
                egui::Align2::RIGHT_CENTER,
                stamp(c.duration_secs),
                egui::FontId::monospace(11.0),
                theme::DIM,
            );
            if r.clicked() {
                self.player_send(
                    id,
                    PlayerAction::Play {
                        clip: Some(c.id.clone()),
                    },
                );
            }
            if r.drag_started() {
                self.track_drag = Some((c.id.clone(), i));
            }
            let clip_id = c.id.clone();
            crate::board::context_menu(&r, |ui| {
                if ui.button("Edit…").clicked() {
                    self.edit_clip(&clip_id);
                    ui.close();
                }
                if ui.button("Remove track…").clicked() {
                    self.confirm_remove = Some(clip_id.clone());
                    ui.close();
                }
            });
            rows.push((rect, r));
        }
        // moving a track: the line shows where it lands
        let Some((dragged, _)) = self.track_drag.clone() else {
            return;
        };
        let pointer = ui.input(|i| i.pointer.interact_pos());
        let released = rows.iter().any(|(_, r)| r.drag_stopped());
        let slot = pointer.map_or(0, |p| {
            rows.iter()
                .position(|(rect, _)| p.y < rect.center().y)
                .unwrap_or(rows.len())
        });
        if let Some((first, _)) = rows.first() {
            let y = rows.get(slot).map_or_else(
                || rows.last().map_or(first.bottom(), |(r, _)| r.bottom()),
                |(r, _)| r.top(),
            );
            ui.painter().line_segment(
                [pos2(first.left(), y), pos2(first.right(), y)],
                Stroke::new(2.0, theme::ACCENT),
            );
        }
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        if released {
            self.track_drag = None;
            let from = clips.iter().position(|c| c.id == dragged);
            // dropping it just before or after itself leaves it where it was
            if from.is_some_and(|f| slot != f && slot != f + 1) {
                self.link.send(Request::EditBoard {
                    edit: mico_ipc::BoardEdit::MovePad {
                        clip: dragged,
                        bank: clips[0].bank.clone(),
                        before: clips.get(slot).map(|c| c.id.clone()),
                    },
                });
            }
        }
    }
}
