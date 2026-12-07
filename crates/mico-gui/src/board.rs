use std::collections::HashMap;

use egui::{Color32, RichText, Ui, Vec2};
use mico_ipc::{BoardEdit, ClipInfo, Preparing, Request};

use crate::theme;

pub(crate) struct Board {
    pub names: Vec<String>,
    pub active: String,
    pub progress: HashMap<String, Preparing>,
    query: String,
    new_name: String,
    creating: bool,
    /// Added to the clip's level for the next pads played (dB).
    pub next_gain_db: f32,
    /// How long Fade takes (seconds).
    pub fade_secs: f32,
}

impl Default for Board {
    fn default() -> Self {
        Self {
            names: Vec::new(),
            active: String::new(),
            progress: HashMap::new(),
            query: String::new(),
            new_name: String::new(),
            creating: false,
            next_gain_db: 0.0,
            fade_secs: 2.0,
        }
    }
}

const TILE: Vec2 = Vec2::new(132.0, 52.0);

/// A bank as a large tile: its name and how many pads it holds.
fn tile(ui: &mut Ui, active: bool, name: &str, count: usize) -> egui::Response {
    let (rect, r) = ui.allocate_exact_size(TILE, egui::Sense::click_and_drag());
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Tab, true, active, name));
    let hover = r.hovered() || r.dragged();
    let fill = if active {
        theme::mix(theme::CONTROL, theme::ACCENT, 0.22)
    } else if hover {
        theme::mix(theme::CONTROL, theme::TEXT, 0.06)
    } else {
        theme::CONTROL
    };
    let p = ui.painter_at(rect);
    p.rect_filled(rect, theme::RADIUS, fill);
    p.rect_stroke(
        rect,
        theme::RADIUS,
        egui::Stroke::new(1.0, if active { theme::ACCENT } else { theme::LINE }),
        egui::StrokeKind::Inside,
    );
    p.text(
        rect.left_top() + Vec2::new(10.0, 8.0),
        egui::Align2::LEFT_TOP,
        name,
        egui::FontId::proportional(14.0),
        theme::TEXT,
    );
    p.text(
        rect.left_bottom() + Vec2::new(10.0, -8.0),
        egui::Align2::LEFT_BOTTOM,
        if count == 1 {
            "1 pad".to_string()
        } else {
            format!("{count} pads")
        },
        egui::FontId::proportional(11.0),
        theme::DIM,
    );
    r
}

#[derive(Clone)]
enum Drag {
    Bank(String),
    Pad(String),
}

pub(crate) fn bank_label(bank: &str) -> &str {
    if bank.is_empty() { "Library" } else { bank }
}

impl Board {
    /// The search field for the shown bank.
    pub fn search(&mut self, ui: &mut Ui) {
        ui.add(
            egui::TextEdit::singleline(&mut self.query)
                .hint_text("Search bank")
                .desired_width(180.0),
        );
    }

    /// The banks as tiles; `clips` are the board's clips (for the counts).
    pub fn tabs(&mut self, ui: &mut Ui, clips: &[ClipInfo], actions: &mut Vec<Request>) {
        if !self.active.is_empty() && !self.names.contains(&self.active) {
            self.active.clear();
        }
        let bank_name = ui.scope_id().with("bank-name");
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::splat(6.0);
            for (index, name) in std::iter::once(&String::new())
                .chain(self.names.iter())
                .enumerate()
            {
                let count = clips.iter().filter(|c| &c.bank == name).count();
                let tab = tile(ui, self.active == *name, bank_label(name), count);
                if tab.clicked() {
                    self.active = name.clone();
                    self.query.clear();
                }
                if index > 0 {
                    tab.dnd_set_drag_payload(Drag::Bank(name.clone()));
                }
                if let Some(drag) = tab.dnd_release_payload::<Drag>() {
                    let edit = match &*drag {
                        Drag::Pad(clip) => Some(BoardEdit::MovePad {
                            clip: clip.clone(),
                            bank: name.clone(),
                            before: None,
                        }),
                        Drag::Bank(bank) if index > 0 => Some(BoardEdit::MoveBank {
                            bank: bank.clone(),
                            before: Some(name.clone()),
                        }),
                        Drag::Bank(_) => None,
                    };
                    if let Some(edit) = edit {
                        actions.push(Request::EditBoard { edit });
                    }
                }
                if index > 0 {
                    let before = index.checked_sub(2).and_then(|i| self.names.get(i));
                    let after = self.names.get(index + 1);
                    context_menu(&tab, |ui| {
                        if let Some(before) = before
                            && ui.button("Move bank left").clicked()
                        {
                            actions.push(Request::EditBoard {
                                edit: BoardEdit::MoveBank {
                                    bank: name.clone(),
                                    before: Some(before.clone()),
                                },
                            });
                            ui.close();
                        }
                        if index < self.names.len() && ui.button("Move bank right").clicked() {
                            actions.push(Request::EditBoard {
                                edit: BoardEdit::MoveBank {
                                    bank: name.clone(),
                                    before: after.cloned(),
                                },
                            });
                            ui.close();
                        }
                        if ui.button("Delete bank · move pads to Library").clicked() {
                            actions.push(Request::EditBoard {
                                edit: BoardEdit::Delete { bank: name.clone() },
                            });
                            ui.close();
                        }
                    });
                }
            }
            if ui
                .add_sized(
                    TILE,
                    egui::Button::new("New bank…").corner_radius(theme::RADIUS),
                )
                .clicked()
            {
                self.creating = true;
                ui.memory_mut(|mem| mem.request_focus(bank_name));
            }
        });
        if self.creating {
            ui.horizontal(|ui| {
                let field = ui.add(
                    egui::TextEdit::singleline(&mut self.new_name)
                        .id(bank_name)
                        .hint_text("Bank name"),
                );
                let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let has_name = !self.new_name.trim().is_empty();
                if ui
                    .add_enabled(has_name, egui::Button::new("Create bank"))
                    .clicked()
                    || (enter && has_name)
                {
                    actions.push(Request::EditBoard {
                        edit: BoardEdit::Create {
                            name: std::mem::take(&mut self.new_name),
                        },
                    });
                    self.creating = false;
                }
                if ui.button("Cancel").clicked() {
                    self.creating = false;
                }
            });
        }
    }

    pub fn visible<'a>(&self, clips: &'a [ClipInfo]) -> Vec<&'a ClipInfo> {
        let query = self.query.trim().to_lowercase();
        clips
            .iter()
            .filter(|c| {
                c.bank == self.active
                    && c.preparing.is_none()
                    && (c.name.to_lowercase().contains(&query)
                        || c.emoji.as_deref().is_some_and(|e| e.contains(&query)))
            })
            .collect()
    }

    pub fn configure_pad(
        &self,
        ui: &mut Ui,
        r: &egui::Response,
        clip: &ClipInfo,
        actions: &mut Vec<Request>,
    ) {
        r.dnd_set_drag_payload(Drag::Pad(clip.id.clone()));
        if let Some(drag) = r.dnd_hover_payload::<Drag>()
            && matches!(&*drag, Drag::Pad(id) if id != &clip.id)
        {
            ui.painter().rect_stroke(
                r.rect,
                8,
                egui::Stroke::new(2.0, theme::ACCENT),
                egui::StrokeKind::Inside,
            );
        }
        if let Some(drag) = r.dnd_release_payload::<Drag>()
            && let Drag::Pad(id) = &*drag
            && id != &clip.id
        {
            actions.push(Request::EditBoard {
                edit: BoardEdit::MovePad {
                    clip: id.clone(),
                    bank: clip.bank.clone(),
                    before: Some(clip.id.clone()),
                },
            });
        }
    }

    pub fn pad_menu(
        &self,
        ui: &mut Ui,
        clip: &ClipInfo,
        bank_clips: &[&ClipInfo],
        actions: &mut Vec<Request>,
    ) {
        let request = |bank: &str, before: Option<String>| Request::EditBoard {
            edit: BoardEdit::MovePad {
                clip: clip.id.clone(),
                bank: bank.into(),
                before,
            },
        };
        if let Some(i) = bank_clips.iter().position(|c| c.id == clip.id) {
            if i > 0 && ui.button("Move pad earlier").clicked() {
                actions.push(request(&clip.bank, Some(bank_clips[i - 1].id.clone())));
                ui.close();
            }
            if i + 1 < bank_clips.len() && ui.button("Move pad later").clicked() {
                actions.push(request(
                    &clip.bank,
                    bank_clips.get(i + 2).map(|c| c.id.clone()),
                ));
                ui.close();
            }
        }
        ui.menu_button("Move to bank", |ui| {
            for bank in std::iter::once("")
                .chain(self.names.iter().map(String::as_str))
                .filter(|b| *b != clip.bank)
            {
                if ui.button(bank_label(bank)).clicked() {
                    actions.push(request(bank, None));
                    ui.close();
                }
            }
        });
        if let Some(progress) = self.progress.get(&clip.id).or(clip.preparing.as_ref()) {
            ui.add(egui::ProgressBar::new(progress.fraction).text(&progress.stage));
            if ui.button("Cancel import").clicked() {
                actions.push(Request::CancelImport {
                    clip: clip.id.clone(),
                });
                ui.close();
            }
        }
    }

    pub fn preparation(&self, ui: &mut Ui, clips: &[ClipInfo], actions: &mut Vec<Request>) {
        for c in clips
            .iter()
            .filter(|c| c.preparing.is_some() && c.bank == self.active)
        {
            ui.horizontal(|ui| {
                ui.label(RichText::new(&c.name).color(theme::DIM));
                if let Some(p) = self.progress.get(&c.id).or(c.preparing.as_ref()) {
                    ui.add(
                        egui::ProgressBar::new(p.fraction)
                            .desired_width(110.0)
                            .text(&p.stage),
                    );
                } else {
                    ui.spinner();
                }
                if ui.button("Cancel import").clicked() {
                    actions.push(Request::CancelImport { clip: c.id.clone() });
                }
            });
        }
    }
}

pub(crate) fn edit_color(ui: &mut Ui, color: &mut String) {
    let mut picked = Color32::from_hex(color).unwrap_or(theme::ACCENT);
    if ui.color_edit_button_srgba(&mut picked).changed() {
        *color = format!("#{:02x}{:02x}{:02x}", picked.r(), picked.g(), picked.b());
    }
}

/// Opens the same pad or bank menu with a secondary click or Shift+F10.
pub(crate) fn context_menu(response: &egui::Response, body: impl FnOnce(&mut Ui)) {
    let keyboard = response.has_focus()
        && response
            .ctx
            .input_mut(|i| i.consume_key(egui::Modifiers::SHIFT, egui::Key::F10));
    egui::Popup::menu(response)
        .open_memory(if keyboard || response.secondary_clicked() {
            Some(egui::SetOpenCommand::Bool(true))
        } else if response.clicked() {
            Some(egui::SetOpenCommand::Bool(false))
        } else {
            None
        })
        .show(body);
}
