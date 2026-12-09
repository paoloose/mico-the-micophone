//! A Soundboard's tab: a strip with the board's level, the level for the next pads, fade and
//! stop for everything; the deck of what is playing; banks as tiles; and large pads.

use std::sync::mpsc;

use egui::{Color32, RichText, Ui, Vec2};
use mico_graph::Graph;
use mico_ipc::{ClipInfo, Request, Transport};

use crate::app::{MicoApp, board_label};
use crate::icons::Icon;
use crate::link::pick_audio_files;
use crate::theme::{self, Category};
use crate::widgets::ValueBar;

/// Below this width the deck goes above the pads.
const NARROW: f32 = 760.0;

impl MicoApp {
    pub(crate) fn board_view(&mut self, ui: &mut Ui, board: &str) {
        let graph = self.patch.graph().cloned();
        self.board_strip(ui, graph.as_ref(), board);
        ui.add_space(8.0);
        if ui.available_width() < NARROW {
            egui::ScrollArea::vertical().show(ui, |ui| {
                self.deck(ui, board);
                ui.add_space(8.0);
                self.pads(ui, board);
            });
            return;
        }
        egui::Panel::left(("deck", board))
            .resizable(true)
            .default_size(340.0)
            .size_range(260.0..=560.0)
            .frame(egui::Frame::new().inner_margin(egui::Margin {
                right: 10,
                ..Default::default()
            }))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("deck")
                    .show(ui, |ui| self.deck(ui, board));
            });
        egui::CentralPanel::no_frame().show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("pads")
                .show(ui, |ui| self.pads(ui, board));
        });
    }

    /// The strip across the top: name, level and meter, next-play level, fade, stop, add.
    fn board_strip(&mut self, ui: &mut Ui, graph: Option<&Graph>, board: &str) {
        let node = graph.and_then(|g| g.node(board)).cloned();
        let title = board_label(graph, board);
        let color = Category::Sources.color();
        egui::Frame::new()
            .fill(theme::CARD)
            .stroke(egui::Stroke::new(1.0, theme::LINE))
            .corner_radius(theme::RADIUS)
            .inner_margin(egui::Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&title).size(18.0).strong());
                    ui.add_space(12.0);
                    if let (Some(graph), Some(node)) = (graph, node.as_ref()) {
                        ui.allocate_ui(Vec2::new(200.0, 30.0), |ui| {
                            ui.vertical(|ui| {
                                self.gain_bar(ui, node, "Level", 12.0);
                                self.port_meter(ui, graph, node, "out", true, "level");
                            });
                        });
                    }
                    ui.allocate_ui(Vec2::new(170.0, 18.0), |ui| {
                        ValueBar::db("Next play", &mut self.board.next_gain_db, -30.0, 12.0)
                            .color(color)
                            .show(ui)
                            .on_hover_text("Added to each clip's level for the pads you play next");
                    });
                    ui.allocate_ui(Vec2::new(150.0, 18.0), |ui| {
                        ValueBar::new("Fade time", &mut self.board.fade_secs, 0.2, 10.0)
                            .unit("s")
                            .default_value(2.0)
                            .color(color)
                            .show(ui)
                            .on_hover_text("How long Fade and Fade all take");
                    });
                    let ids = self.now_playing.ids(board);
                    let fade = self.board.fade_secs as f64;
                    if ui
                        .add_enabled(!ids.is_empty(), egui::Button::new("Fade all"))
                        .clicked()
                    {
                        for playback in &ids {
                            self.link.send(Request::Transport {
                                playback: *playback,
                                action: Transport::FadeOut { secs: fade },
                            });
                        }
                    }
                    // always available: the window's idea of what plays may lag
                    if ui.button("Stop all").clicked() {
                        self.link.send(Request::StopAll);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if Icon::Import.button(ui, "Add clips…").clicked() && self.picker.is_none()
                        {
                            let (tx, rx) = mpsc::channel();
                            let ctx = ui.ctx().clone();
                            std::thread::spawn(move || {
                                let _ = tx.send(pick_audio_files());
                                ctx.request_repaint();
                            });
                            self.picker = Some(rx);
                        }
                        self.board.search(ui);
                    });
                });
            });
        if self.picker_missing {
            ui.label(
                RichText::new(
                    "No file chooser found (zenity/kdialog). Drag audio files onto this window instead.",
                )
                .color(theme::DIM),
            );
        }
    }

    /// What is playing out of this board.
    fn deck(&mut self, ui: &mut Ui, board: &str) {
        ui.label(theme::caption("Now playing"));
        ui.add_space(4.0);
        let requests = self
            .now_playing
            .draw(ui, &self.clips, board, self.board.fade_secs);
        for r in requests {
            self.link.send(r);
        }
    }

    pub(crate) fn pads(&mut self, ui: &mut Ui, board: &str) {
        let clips: Vec<ClipInfo> = self.board_clips(board).cloned().collect();
        let mut actions = Vec::new();
        self.board.tabs(ui, &clips, &mut actions);
        ui.add_space(8.0);
        if clips.is_empty() {
            for request in actions {
                self.link.send(request);
            }
            egui::Frame::new()
                .stroke(egui::Stroke::new(1.0, theme::LINE))
                .corner_radius(theme::RADIUS)
                .inner_margin(20)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new(
                                "No clips yet. Click “Add clips…” or drop WAV / MP3 / OGG / FLAC files here.",
                            )
                            .color(theme::DIM),
                        );
                    });
                });
            return;
        }
        self.board.preparation(ui, &clips, &mut actions);
        let visible = self.board.visible(&clips);
        let bank_clips: Vec<_> = clips
            .iter()
            .filter(|c| c.bank == self.board.active)
            .collect();
        if visible.is_empty() {
            ui.label(RichText::new("No matching clips in this bank.").color(theme::DIM));
        }
        ui.horizontal_wrapped(|ui| {
            let gap = 8.0;
            ui.spacing_mut().item_spacing = Vec2::splat(gap);
            let width = ui.available_width();
            let columns = ((width + gap) / (150.0 + gap)).floor().clamp(1.0, 8.0);
            let pad_width = ((width - gap * (columns - 1.0)) / columns).floor();
            for c in visible {
                let progress = self.now_playing.progress(&c.id);
                let r = ui
                    .push_id(&c.id, |ui| pad(ui, c, pad_width, progress))
                    .inner;
                self.board.configure_pad(ui, &r, c, &mut actions);
                let mut tip = format!(
                    "{:.1} s — {}",
                    c.duration_secs,
                    board_label(self.patch.graph(), &c.board)
                );
                if let Some(h) = &c.hotkey {
                    tip.push_str(&format!("\nShortcut: {h}"));
                }
                if let Some(e) = &c.error {
                    tip.push_str(&format!("\nProblem: {e}"));
                }
                tip.push_str("\nRight-click or press Shift+F10 for pad actions");
                let r = r.on_hover_text(tip);
                if r.clicked() {
                    let next = self.board.next_gain_db;
                    self.link.send(Request::Play {
                        clip: c.id.clone(),
                        gain_db: (next.abs() > 0.05).then_some(next),
                        board: None,
                    });
                }
                crate::board::context_menu(&r, |ui| {
                    if ui.button("Edit…").clicked() {
                        self.edit_clip(&c.id);
                        ui.close();
                    }
                    if ui.button("Stop").clicked() {
                        self.link.send(Request::Stop { clip: c.id.clone() });
                        ui.close();
                    }
                    self.board.pad_menu(ui, c, &bank_clips, &mut actions);
                    if ui.button("Remove clip…").clicked() {
                        self.confirm_remove = Some(c.id.clone());
                        ui.close();
                    }
                });
            }
        });
        for request in actions {
            self.link.send(request);
        }
    }
}

/// A pad: the clip's color, a large emoji, its name and length; while playing, a lighter fill
/// shows how far it got.
fn pad(ui: &mut Ui, clip: &ClipInfo, width: f32, progress: Option<f32>) -> egui::Response {
    let color = clip
        .color
        .as_deref()
        .and_then(|hex| Color32::from_hex(hex).ok())
        .unwrap_or(theme::ACCENT);
    let (rect, r) = ui.allocate_exact_size(Vec2::new(width, 96.0), egui::Sense::click_and_drag());
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, clip.loaded, &clip.name));
    let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    let base = theme::mix(theme::CARD, color, if r.hovered() { 0.5 } else { 0.42 });
    painter.rect_filled(rect, theme::RADIUS, base);
    if let Some(f) = progress.filter(|_| clip.playing) {
        let done = egui::Rect::from_min_max(
            rect.min,
            egui::pos2(
                rect.left() + rect.width() * f.clamp(0.0, 1.0),
                rect.bottom(),
            ),
        );
        painter.rect_filled(done, theme::RADIUS, theme::mix(base, Color32::WHITE, 0.14));
    }
    painter.rect_stroke(
        rect,
        theme::RADIUS,
        if clip.playing {
            egui::Stroke::new(2.0, theme::OK)
        } else if r.has_focus() {
            egui::Stroke::new(1.5, theme::ACCENT)
        } else {
            egui::Stroke::new(1.0, theme::mix(base, Color32::BLACK, 0.35))
        },
        egui::StrokeKind::Inside,
    );
    let icon_rect = egui::Rect::from_min_size(rect.min + Vec2::new(10.0, 10.0), Vec2::splat(30.0));
    if !clip
        .emoji
        .as_deref()
        .is_some_and(|emoji| crate::emoji::glyph(ui, icon_rect, emoji))
    {
        Icon::Signal
            .image(ui, theme::TEXT, 24.0)
            .paint_at(ui, icon_rect.shrink(3.0));
    }
    painter.text(
        rect.right_top() + Vec2::new(-10.0, 10.0),
        egui::Align2::RIGHT_TOP,
        format!("{:.1}s", clip.duration_secs),
        egui::FontId::monospace(10.0),
        theme::TEXT,
    );
    let mut job = egui::text::LayoutJob::simple(
        clip.name.clone(),
        egui::FontId::proportional(13.0),
        if clip.loaded { theme::TEXT } else { theme::DIM },
        (rect.width() - 20.0).max(1.0),
    );
    job.wrap.max_rows = 2;
    let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
    painter.galley(
        rect.left_bottom() + Vec2::new(10.0, -9.0 - galley.size().y),
        galley,
        theme::TEXT,
    );
    r
}
