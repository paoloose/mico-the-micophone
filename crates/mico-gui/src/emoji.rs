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

pub(crate) fn editor(ui: &mut Ui, ed: &mut crate::app::ClipEditor) {
    ui.horizontal_wrapped(|ui| {
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(30.0), egui::Sense::hover());
        if !glyph(ui, rect, &ed.emoji) && !ed.emoji.is_empty() {
            ui.label(&ed.emoji);
        }
        ui.label(egui::RichText::new(&ed.name).strong());
        ui.add(
            egui::TextEdit::singleline(&mut ed.emoji)
                .desired_width(95.0)
                .char_limit(40)
                .hint_text("Paste emoji"),
        );
        if ui.button("Clear").on_hover_text("Clear emoji").clicked() {
            ed.emoji.clear();
        }
    });

    let search_id = ui.scope_id().with("emoji-search");
    if ui
        .button(if ed.emoji_picker_open {
            "Hide emoji picker"
        } else {
            "Choose emoji…"
        })
        .clicked()
    {
        ed.emoji_picker_open = !ed.emoji_picker_open;
        if ed.emoji_picker_open {
            ui.memory_mut(|mem| mem.request_focus(search_id));
        }
    }
    if !ed.emoji_picker_open {
        return;
    }

    let (delta, enter) = if ui.memory(|mem| mem.has_focus(search_id)) {
        ui.input_mut(|input| {
            let none = egui::Modifiers::NONE;
            let delta = [
                (egui::Key::ArrowLeft, -1),
                (egui::Key::ArrowRight, 1),
                (egui::Key::ArrowUp, -7),
                (egui::Key::ArrowDown, 7),
            ]
            .into_iter()
            .find_map(|(key, step)| input.consume_key(none, key).then_some(step));
            (delta, input.consume_key(none, egui::Key::Enter))
        })
    } else {
        (None, false)
    };
    let search = ui.add(
        egui::TextEdit::singleline(&mut ed.emoji_search)
            .id(search_id)
            .hint_text("Search emoji by name"),
    );
    let query = ed.emoji_search.trim().to_lowercase();
    let mut matches: Vec<_> = ENTRIES
        .iter()
        .enumerate()
        .filter(|(_, (sequence, name))| {
            let name = name.to_lowercase();
            query
                .split_whitespace()
                .all(|word| name.contains(word) || sequence.contains(word))
        })
        .collect();
    if let Some(exact) = matches
        .iter()
        .position(|(_, (sequence, name))| name.eq_ignore_ascii_case(&query) || *sequence == query)
    {
        matches[..=exact].rotate_right(1);
    }
    if matches.is_empty() {
        ui.label("No matching emoji");
        return;
    }
    if search.changed() {
        ed.emoji_cursor = 0;
    }
    ed.emoji_cursor = ed
        .emoji_cursor
        .saturating_add_signed(delta.unwrap_or(0))
        .min(matches.len() - 1);
    let cursor = ed.emoji_cursor;
    let (_, &(sequence, name)) = matches[cursor];
    if enter {
        ed.emoji = sequence.into();
        ed.emoji_picker_open = false;
        return;
    }
    ui.label(name);
    let mut scroller = egui::ScrollArea::vertical().max_height(120.0);
    if search.changed() || delta.is_some() {
        scroller =
            scroller.vertical_scroll_offset(cursor.div_euclid(7).saturating_sub(1) as f32 * 35.0);
    }
    scroller.show_rows(ui, 30.0, matches.len().div_ceil(7), |ui, rows| {
        for row in rows {
            ui.horizontal(|ui| {
                for (col, &(index, &(sequence, name))) in
                    matches.iter().skip(row * 7).take(7).enumerate()
                {
                    let r = ui.add(
                        egui::Button::new("")
                            .min_size(Vec2::splat(30.0))
                            .selected(ed.emoji == sequence || row * 7 + col == cursor),
                    );
                    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
                    paint(
                        ui,
                        Rect::from_center_size(r.rect.center(), Vec2::splat(24.0)),
                        index,
                    );
                    if r.on_hover_text(name).clicked() {
                        ed.emoji = sequence.into();
                        ed.emoji_picker_open = false;
                    }
                }
            });
        }
    });
}
