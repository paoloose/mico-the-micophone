//! The Keyboard module: two octaves of piano to click, or the computer keyboard while the
//! module is selected (A W S E D F T G Y H U J K O L, Z / X for the octave). Notes go to the
//! instruments its notes cables reach.

use std::collections::BTreeSet;

use egui::{Color32, Rect, Sense, Ui, Vec2, pos2, vec2};
use mico_graph::Node;
use mico_ipc::Request;

use crate::app::MicoApp;
use crate::theme::{self, Category};

/// A Keyboard module's notes and octave.
#[derive(Default)]
pub(crate) struct Keys {
    /// The lowest C shown, as an octave number (C4 = 60).
    pub octave: i8,
    pub held: BTreeSet<u8>,
}

const NAMES: [&str; 12] = [
    "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
];
/// Semitones of the white keys in an octave, and where black keys sit (after white key `i`).
const WHITE: [u8; 7] = [0, 2, 4, 5, 7, 9, 11];
const BLACK_AFTER: [(usize, u8); 5] = [(0, 1), (1, 3), (3, 6), (4, 8), (5, 10)];
/// Computer keys, from the lowest C up.
const COMPUTER: [egui::Key; 15] = {
    use egui::Key::*;
    [A, W, S, E, D, F, T, G, Y, H, U, J, K, O, L]
};
const VELOCITY: u8 = 100;

pub(crate) fn note_name(pitch: u8) -> String {
    format!(
        "{}{}",
        NAMES[(pitch % 12) as usize],
        i32::from(pitch / 12) - 1
    )
}

impl MicoApp {
    pub(crate) fn keyboard_body(&mut self, ui: &mut Ui, node: &Node) {
        let name = self.title(node);
        let keys = self.patch.keys.entry(node.id.clone()).or_insert(Keys {
            octave: 4,
            ..Keys::default()
        });
        let mut octave = keys.octave;
        ui.horizontal(|ui| {
            if ui
                .small_button("−")
                .on_hover_text("Octave down (Z)")
                .clicked()
            {
                octave -= 1;
            }
            ui.label(
                egui::RichText::new(format!("C{octave}–B{}", octave + 1))
                    .monospace()
                    .size(11.0),
            );
            if ui
                .small_button("+")
                .on_hover_text("Octave up (X)")
                .clicked()
            {
                octave += 1;
            }
        });
        let base = |octave: i8| (i16::from(octave) + 1) * 12;
        let selected = self.patch.selected.contains(&node.id) && !ui.ctx().text_edit_focused();
        let mut want: BTreeSet<u8> = BTreeSet::new();
        if selected {
            ui.input(|i| {
                if i.key_pressed(egui::Key::Z) {
                    octave -= 1;
                }
                if i.key_pressed(egui::Key::X) {
                    octave += 1;
                }
            });
        }
        octave = octave.clamp(0, 8);
        let low = base(octave);
        if selected {
            ui.input(|i| {
                for (k, key) in COMPUTER.iter().enumerate() {
                    if i.key_down(*key)
                        && let Ok(p) = u8::try_from(low + k as i16)
                    {
                        want.insert(p.min(127));
                    }
                }
            });
        }

        // the piano: 14 white keys, black ones on top
        let width = ui.available_width();
        let (area, _) = ui.allocate_exact_size(vec2(width, 54.0), Sense::hover());
        let white_w = area.width() / 14.0;
        let held = self.patch.keys[&node.id].held.clone();
        let mut taps = Vec::new();
        let mut key_widget = |ui: &mut Ui, rect: Rect, pitch: u8, black: bool| {
            let r = ui.interact(
                rect,
                ui.scope_id().with(("key", &node.id, pitch)),
                Sense::click_and_drag(),
            );
            let label = format!("{name} {}", note_name(pitch));
            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &label));
            if r.is_pointer_button_down_on() {
                want.insert(pitch);
            } else if r.clicked() && !ui.input(|i| i.pointer.any_released()) {
                // activated without a pointer (a screen reader): a short tap; a mouse click
                // already played while the button was down
                taps.push(pitch);
            }
            let down = held.contains(&pitch) || r.is_pointer_button_down_on();
            let fill = match (black, down) {
                (_, true) => Category::Inputs.color(),
                (true, false) => Color32::from_gray(28),
                (false, false) => Color32::from_gray(220),
            };
            ui.painter().rect_filled(rect, 2.0, fill);
            ui.painter().rect_stroke(
                rect,
                2.0,
                egui::Stroke::new(1.0, theme::BG),
                egui::StrokeKind::Inside,
            );
        };
        for o in 0..2u8 {
            for (i, semi) in WHITE.iter().enumerate() {
                let x = area.left() + (o as usize * 7 + i) as f32 * white_w;
                let rect = Rect::from_min_size(pos2(x, area.top()), vec2(white_w, area.height()));
                if let Ok(p) = u8::try_from(low + i16::from(o * 12 + semi)) {
                    key_widget(ui, rect, p.min(127), false);
                }
            }
        }
        for o in 0..2u8 {
            for (after, semi) in BLACK_AFTER {
                let x = area.left() + (o as usize * 7 + after + 1) as f32 * white_w - white_w * 0.3;
                let rect = Rect::from_min_size(
                    pos2(x, area.top()),
                    Vec2::new(white_w * 0.6, area.height() * 0.6),
                );
                if let Ok(p) = u8::try_from(low + i16::from(o * 12 + semi)) {
                    key_widget(ui, rect, p.min(127), true);
                }
            }
        }

        let keys = self.patch.keys.get_mut(&node.id).expect("inserted above");
        keys.octave = octave;
        let mut requests = Vec::new();
        let note = |pitch, velocity| Request::KeyboardNote {
            keyboard: node.id.clone(),
            pitch,
            velocity,
        };
        for &p in want.difference(&keys.held) {
            requests.push(note(p, VELOCITY));
        }
        for &p in keys.held.difference(&want) {
            requests.push(note(p, 0));
        }
        for p in taps {
            if !want.contains(&p) {
                requests.push(note(p, VELOCITY));
                requests.push(note(p, 0));
            }
        }
        keys.held = want;
        if !keys.held.is_empty() {
            ui.ctx().request_repaint();
        }
        for r in requests {
            self.link.send(r);
        }
    }
}
