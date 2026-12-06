//! Offline Unicode emoji names and a Noto atlas. Egui's text renderer does not shape color
//! emoji ligatures, so each display sequence occupies a single atlas cell.

use std::sync::LazyLock;

use egui::{Color32, Rect, Ui, Vec2, pos2};

static ENTRIES: LazyLock<Vec<(&str, &str)>> = LazyLock::new(|| {
    include_str!("../assets/emoji/names.tsv")
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .collect()
});

fn paint(ui: &Ui, rect: Rect, index: usize) {
    let id = egui::Id::unique("mico-emoji-atlas");
    let texture = ui
        .ctx()
        .data(|d| d.get_temp::<egui::TextureHandle>(id))
        .unwrap_or_else(|| {
            let icon =
                eframe::icon_data::from_png_bytes(include_bytes!("../assets/emoji/atlas.png"))
                    .expect("embedded emoji atlas");
            let texture = ui.ctx().load_texture(
                "emoji-atlas",
                egui::ColorImage::from_rgba_unmultiplied(
                    [icon.width as usize, icon.height as usize],
                    &icon.rgba,
                ),
                egui::TextureOptions::LINEAR,
            );
            ui.ctx().data_mut(|d| d.insert_temp(id, texture.clone()));
            texture
        });
    let u = 1.0 / 64.0;
    let v = 1.0 / ENTRIES.len().div_ceil(64) as f32;
    let x = (index % 64) as f32 * u;
    let y = (index / 64) as f32 * v;
    ui.painter().image(
        texture.id(),
        rect,
        Rect::from_min_max(pos2(x, y), pos2(x + u, y + v)),
        Color32::WHITE,
    );
}

pub(crate) fn glyph(ui: &Ui, rect: Rect, value: &str) -> bool {
    let index = ENTRIES
        .iter()
        .position(|(sequence, _)| *sequence == value)
        .or_else(|| {
            let base: String = value.chars().filter(|&c| c != '\u{fe0f}').collect();
            ENTRIES.iter().position(|(sequence, _)| {
                sequence
                    .chars()
                    .filter(|&c| c != '\u{fe0f}')
                    .eq(base.chars())
            })
        });
    let Some(index) = index else {
        return false;
    };
    paint(ui, rect, index);
    true
}

pub(crate) fn editor(ui: &mut Ui, name: &str, value: &mut String, query: &mut String) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(30.0), egui::Sense::hover());
        if !glyph(ui, rect, value) && !value.is_empty() {
            ui.label(value.as_str());
        }
        ui.label(egui::RichText::new(name).strong());
        ui.add(
            egui::TextEdit::singleline(value)
                .desired_width(110.0)
                .char_limit(40)
                .hint_text("Paste emoji"),
        );
        if ui.button("Clear emoji").clicked() {
            value.clear();
        }
    });
    ui.menu_button("Choose emoji…", |ui| {
        ui.add(egui::TextEdit::singleline(query).hint_text("Search emoji by name"));
        let query = query.trim().to_lowercase();
        let matches: Vec<_> = ENTRIES
            .iter()
            .enumerate()
            .filter(|(_, (sequence, name))| {
                let name = name.to_lowercase();
                query
                    .split_whitespace()
                    .all(|word| name.contains(word) || sequence.contains(word))
            })
            .collect();
        if matches.is_empty() {
            ui.label("No matching emoji");
        }
        egui::ScrollArea::vertical().max_height(220.0).show_rows(
            ui,
            32.0,
            matches.len().div_ceil(7),
            |ui, rows| {
                for row in rows {
                    ui.horizontal(|ui| {
                        for &(index, &(sequence, name)) in matches.iter().skip(row * 7).take(7) {
                            let r = ui.add(
                                egui::Button::new("")
                                    .min_size(Vec2::splat(30.0))
                                    .selected(value == sequence),
                            );
                            r.widget_info(|| {
                                egui::WidgetInfo::labeled(egui::Role::Button, true, name)
                            });
                            paint(
                                ui,
                                Rect::from_center_size(r.rect.center(), Vec2::splat(24.0)),
                                index,
                            );
                            if r.on_hover_text(name).clicked() {
                                *value = sequence.into();
                                ui.close();
                            }
                        }
                    });
                }
            },
        );
    });
}
