//! The section registry: what can sit on the Workspace grid.
//!
//! Each section declares a title, a minimum and a preferred size in grid cells, and a draw
//! function. The shell (`workspace.rs`) owns the frame, the header and its actions, arranging
//! and persistence; a section only draws its body. Later work replaces or adds sections
//! without touching the shell:
//!
//! ```ignore
//! app.sections.register(SectionId::Soundboard, SectionSpec::new("Soundboard", (4, 4), (7, 12), my_draw));
//! app.sections.register_plugin(SectionSpec::new("Plugin", (3, 3), (5, 3), my_plugin_draw));
//! ```
//!
//! Plugin sections are not registered one by one: there is one per effect instance
//! ([`SectionId::Plugin`] keyed by the effect id), all drawn by the plugin template.

use std::collections::BTreeMap;

use egui::{RichText, Ui};
use mico_ipc::Request;

use crate::app::MicoApp;
use crate::desktop::SectionId;
use crate::theme;

/// Draws a section's body. The id tells plugin sections which effect they show.
pub type DrawSection = fn(&mut MicoApp, &mut Ui, &SectionId);

/// One kind of Workspace section.
#[derive(Debug, Clone)]
pub struct SectionSpec {
    /// Shown in the header (plugin sections show the effect's name instead).
    pub title: String,
    /// Smallest size, in cells (columns, rows), for resizing and placement.
    pub min: (u16, u16),
    /// Size given to a newly placed section, in cells (columns, rows).
    pub size: (u16, u16),
    pub draw: DrawSection,
}

impl SectionSpec {
    pub fn new(title: &str, min: (u16, u16), size: (u16, u16), draw: DrawSection) -> Self {
        Self {
            title: title.into(),
            min,
            size,
            draw,
        }
    }
}

/// Every section the Workspace can show.
#[derive(Debug, Clone)]
pub struct SectionRegistry {
    fixed: BTreeMap<SectionId, SectionSpec>,
    plugin: SectionSpec,
}

impl Default for SectionRegistry {
    /// Microphone, Output, Soundboard, Now Playing and the plugin template.
    fn default() -> Self {
        let mut r = SectionRegistry {
            fixed: BTreeMap::new(),
            plugin: SectionSpec::new("Plugin", (3, 3), (5, 3), draw_plugin),
        };
        r.register(
            SectionId::Microphone,
            SectionSpec::new("Microphone", (4, 5), (5, 7), draw_microphone),
        );
        r.register(
            SectionId::Output,
            SectionSpec::new("Output", (4, 8), (5, 11), draw_output),
        );
        r.register(
            SectionId::Soundboard,
            SectionSpec::new("Soundboard", (4, 4), (7, 12), draw_soundboard),
        );
        r.register(
            SectionId::NowPlaying,
            SectionSpec::new("Now Playing", (3, 3), (7, 6), draw_now_playing),
        );
        r
    }
}

impl SectionRegistry {
    /// Adds a section or replaces the one with this id. `SectionId::Plugin` ids go through
    /// [`SectionRegistry::register_plugin`] instead.
    pub fn register(&mut self, id: SectionId, spec: SectionSpec) {
        debug_assert!(!matches!(id, SectionId::Plugin(_)), "use register_plugin");
        self.fixed.insert(id, spec);
    }

    /// Replaces the template used for every plugin section.
    pub fn register_plugin(&mut self, spec: SectionSpec) {
        self.plugin = spec;
    }

    pub fn spec(&self, id: &SectionId) -> Option<&SectionSpec> {
        match id {
            SectionId::Plugin(_) => Some(&self.plugin),
            other => self.fixed.get(other),
        }
    }

    /// The registered fixed sections (not plugins).
    pub fn fixed(&self) -> impl Iterator<Item = (&SectionId, &SectionSpec)> {
        self.fixed.iter()
    }
}

fn draw_microphone(app: &mut MicoApp, ui: &mut Ui, _: &SectionId) {
    app.mic_section(ui);
}

fn draw_output(app: &mut MicoApp, ui: &mut Ui, _: &SectionId) {
    app.output_section(ui);
}

fn draw_soundboard(app: &mut MicoApp, ui: &mut Ui, _: &SectionId) {
    app.pads(ui);
}

/// Placeholder until the Now Playing transport: the clips the daemon reports as playing.
fn draw_now_playing(app: &mut MicoApp, ui: &mut Ui, _: &SectionId) {
    let playing: Vec<(String, String)> = app
        .clips
        .iter()
        .filter(|c| {
            c.playing
                || app
                    .status
                    .as_ref()
                    .is_some_and(|s| s.playing.contains(&c.id))
        })
        .map(|c| (c.id.clone(), c.name.clone()))
        .collect();
    if playing.is_empty() {
        ui.label(RichText::new("Nothing playing. Clips you play show up here.").color(theme::DIM));
        return;
    }
    for (id, name) in playing {
        ui.horizontal(|ui| {
            let (dot, _) = ui.allocate_exact_size(egui::Vec2::splat(10.0), egui::Sense::hover());
            ui.painter().circle_filled(dot.center(), 4.0, theme::ACCENT);
            ui.label(RichText::new(&name).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .button("Stop")
                    .on_hover_text(format!("Stop {name}"))
                    .clicked()
                {
                    app.link.send(Request::Stop { clip: id.clone() });
                }
            });
        });
    }
}

fn draw_plugin(app: &mut MicoApp, ui: &mut Ui, id: &SectionId) {
    if let SectionId::Plugin(effect) = id {
        app.plugin_section(ui, effect);
    }
}
