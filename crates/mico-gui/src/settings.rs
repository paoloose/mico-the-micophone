//! The Settings tab: what is not part of the patch. The microphone's behaviour, plugins and
//! where Mico looks for them, Mico Picks, the session and diagnostics, and the window layout.

use egui::{RichText, Ui};
use mico_ipc::{Request, SettingsPatch};

use crate::app::MicoApp;
use crate::theme;

/// Below this width the two columns stack.
const NARROW: f32 = 900.0;

const MIC_OPEN: [(&str, &str, &str); 2] = [
    (
        "on-demand",
        "Only while needed",
        "Opens your microphone while an app records Mico Mic, while you hear yourself, or \
         during Test mic",
    ),
    (
        "always",
        "Always",
        "Keeps your microphone open while Mico runs, so the first words of a call are never \
         cut. Your desktop may show the mic as in use.",
    ),
];

const CHANNELS: [(&str, &str); 3] = [
    ("mono-mix", "Both channels mixed"),
    ("left", "Left channel only"),
    ("right", "Right channel only"),
];

/// Formats in the order shown.
const FORMATS: [(&str, &str); 4] = [
    ("clap", "CLAP"),
    ("lv2", "LV2"),
    ("vst3", "VST3"),
    ("ladspa", "LADSPA"),
];

impl MicoApp {
    pub(crate) fn settings_view(&mut self, ui: &mut Ui) {
        if !self.settings_asked {
            self.settings_asked = true;
            self.link.send(Request::GetSettings);
            if self.fx.plugins.is_none() {
                self.link.send(Request::ListPlugins);
            }
        }
        egui::ScrollArea::vertical().show(ui, |ui| {
            if ui.available_width() < NARROW {
                self.settings_left(ui);
                ui.add_space(10.0);
                self.settings_right(ui);
                return;
            }
            ui.columns(2, |cols| {
                self.settings_left(&mut cols[0]);
                self.settings_right(&mut cols[1]);
            });
        });
    }

    fn settings_left(&mut self, ui: &mut Ui) {
        theme::card(ui, "Microphone", |ui| self.mic_settings(ui));
        ui.add_space(10.0);
        theme::card(ui, "Tempo", |ui| self.tempo_settings(ui));
        ui.add_space(10.0);
        theme::card(ui, "Plugins", |ui| self.plugin_settings(ui));
        ui.add_space(10.0);
        theme::card(ui, "Mico Picks", |ui| self.pick_settings(ui));
    }

    fn settings_right(&mut self, ui: &mut Ui) {
        theme::card(ui, "", |ui| self.session_details(ui, false));
        ui.add_space(10.0);
        theme::card(ui, "Window", |ui| {
            ui.label(
                RichText::new("Puts every module on the Patch back where Mico places it.")
                    .color(theme::DIM),
            );
            if ui.button("Reset patch layout").clicked() {
                self.desktop.routing.clear();
                self.desktop.collapsed.clear();
                self.desktop.widths.clear();
                self.desktop.patch_view = None;
                self.patch.view = egui::Rect::ZERO;
                self.save_desktop();
                self.toast("Patch layout reset");
            }
        });
    }

    fn set_settings(&mut self, patch: SettingsPatch) {
        self.link.send(Request::SetSettings { patch });
    }

    fn mic_settings(&mut self, ui: &mut Ui) {
        let Some(s) = self.settings.clone() else {
            ui.spinner();
            return;
        };
        ui.label("Open the microphone");
        for (value, label, tip) in MIC_OPEN {
            if ui
                .radio(s.mic_open == value, label)
                .on_hover_text(tip)
                .clicked()
                && s.mic_open != value
            {
                self.set_settings(SettingsPatch {
                    mic_open: Some(value.into()),
                    ..Default::default()
                });
            }
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let label = ui.label("A stereo microphone uses");
            let current = CHANNELS
                .iter()
                .find(|(v, _)| *v == s.mic_channel_mode)
                .map_or(s.mic_channel_mode.as_str(), |(_, l)| l);
            egui::ComboBox::from_id_salt("mic-channel")
                .selected_text(current)
                .show_ui(ui, |ui| {
                    for (value, text) in CHANNELS {
                        if ui
                            .selectable_label(s.mic_channel_mode == value, text)
                            .clicked()
                            && s.mic_channel_mode != value
                        {
                            self.set_settings(SettingsPatch {
                                mic_channel_mode: Some(value.into()),
                                ..Default::default()
                            });
                        }
                    }
                })
                .response
                .labelled_by(label.id);
        });
        ui.add_space(6.0);
        ui.label(theme::caption(&format!("Saved in {}", s.config_file)));
    }

    fn tempo_settings(&mut self, ui: &mut Ui) {
        let Some(s) = self.settings.as_mut() else {
            ui.spinner();
            return;
        };
        ui.label(
            RichText::new(
                "The clock that tempo-synced plugins (delays, arpeggiators, LFOs) follow.",
            )
            .color(theme::DIM),
        );
        let mut bpm = s.tempo_bpm as f32;
        let r = ui
            .allocate_ui(egui::vec2(260.0, 18.0), |ui| {
                crate::widgets::ValueBar::new("Tempo", &mut bpm, 20.0, 300.0)
                    .unit("BPM")
                    .default_value(120.0)
                    .show(ui)
            })
            .inner;
        if r.changed() {
            s.tempo_bpm = f64::from((bpm * 10.0).round() / 10.0);
        }
        let mut patch = None;
        if r.drag_stopped() || (r.changed() && !r.dragged()) {
            patch = Some(SettingsPatch {
                tempo_bpm: Some(s.tempo_bpm),
                ..Default::default()
            });
        }
        ui.horizontal(|ui| {
            let label = ui.label("Time signature");
            let current = format!("{}/{}", s.beats_per_bar, s.beat_unit);
            egui::ComboBox::from_id_salt("meter")
                .selected_text(&current)
                .show_ui(ui, |ui| {
                    for (n, d) in [(2, 4), (3, 4), (4, 4), (5, 4), (6, 8), (7, 8), (12, 8)] {
                        let text = format!("{n}/{d}");
                        if ui.selectable_label(current == text, &text).clicked() {
                            patch = Some(SettingsPatch {
                                beats_per_bar: Some(n),
                                beat_unit: Some(d),
                                ..Default::default()
                            });
                        }
                    }
                })
                .response
                .labelled_by(label.id);
        });
        if let Some(p) = patch {
            self.set_settings(p);
        }
    }

    fn plugin_settings(&mut self, ui: &mut Ui) {
        let Some(list) = self.fx.plugins.clone() else {
            ui.spinner();
            return;
        };
        ui.horizontal(|ui| {
            let n = list.plugins.len();
            ui.label(if n == 1 {
                "1 plugin installed".to_string()
            } else {
                format!("{n} plugins installed")
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if list.scanning {
                    ui.spinner();
                    ui.label(RichText::new("Scanning…").color(theme::DIM));
                } else if ui
                    .button("Rescan")
                    .on_hover_text("Look for plugins installed since Mico started")
                    .clicked()
                {
                    self.link.send(Request::RescanPlugins);
                    if let Some(l) = &mut self.fx.plugins {
                        l.scanning = true;
                    }
                }
            });
        });
        for (format, name) in FORMATS {
            let count = list
                .plugins
                .iter()
                .filter(|p| p.reference.starts_with(&format!("{format}:")))
                .count();
            ui.horizontal(|ui| {
                ui.label(RichText::new(name).strong());
                match list.unavailable.get(format) {
                    Some(why) => {
                        ui.label(RichText::new(format!("unavailable: {why}")).color(theme::WARN));
                    }
                    None => {
                        ui.label(RichText::new(count.to_string()).color(theme::DIM));
                    }
                }
            });
        }
        if let Some(why) = list.unavailable.get("all") {
            ui.label(RichText::new(why).color(theme::WARN));
        }
        if !list.folders.is_empty() {
            egui::CollapsingHeader::new("Folders searched")
                .id_salt("plugin-folders")
                .show(ui, |ui| {
                    for (format, name) in FORMATS {
                        let Some(dirs) = list.folders.get(format) else {
                            continue;
                        };
                        ui.label(RichText::new(name).strong());
                        for d in dirs {
                            ui.label(RichText::new(d).monospace().size(11.0).color(theme::DIM));
                        }
                    }
                    ui.label(theme::caption(
                        "Add folders with MICO_PLUGIN_PATH, or the format's own variable \
                         (CLAP_PATH, LV2_PATH, VST3_PATH, LADSPA_PATH), before starting Mico.",
                    ));
                });
        }
        if !list.problems.is_empty() {
            egui::CollapsingHeader::new(format!("{} files could not be read", list.problems.len()))
                .id_salt("plugin-problems")
                .show(ui, |ui| {
                    for p in &list.problems {
                        ui.label(RichText::new(&p.path).monospace().size(11.0));
                        ui.label(RichText::new(&p.error).color(theme::DIM));
                    }
                });
        }
    }

    fn pick_settings(&mut self, ui: &mut Ui) {
        let Some(list) = self.fx.plugins.clone() else {
            ui.spinner();
            return;
        };
        ui.horizontal(|ui| {
            ui.label(RichText::new("Plugins reviewed and tested with Mico.").color(theme::DIM));
            if ui
                .button("Open the plugin library")
                .on_hover_text("Every plugin in Mico's registry on GitHub")
                .clicked()
            {
                let ctx = ui.ctx().clone();
                self.open_library(&ctx);
            }
        });
        ui.add_space(4.0);
        for pick in &list.picks {
            let installed =
                pick.bundled || list.plugins.iter().any(|p| p.reference == pick.reference);
            let url = pick
                .sources
                .iter()
                .find_map(|s| s.https_url())
                .map(|u| u.to_string());
            ui.separator();
            ui.horizontal_top(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                    if installed {
                        ui.label(RichText::new("Installed").color(theme::OK));
                    } else if self
                        .installing
                        .as_ref()
                        .is_some_and(|(n, _)| n == &pick.name)
                    {
                        ui.spinner();
                    } else if pick.download().is_some() {
                        if ui
                            .button("Install")
                            .on_hover_text("Downloads the reviewed build and checks it")
                            .clicked()
                        {
                            let ctx = ui.ctx().clone();
                            self.install_pick(&pick.id, &pick.name, &ctx);
                        }
                    } else if let Some(url) = &url {
                        if ui.button("How to install").on_hover_text(url).clicked()
                            && let Err(e) = crate::open_external(url)
                        {
                            self.toast(format!("Could not open {url}: {e}"));
                        }
                    } else {
                        ui.label(RichText::new("Not installed").color(theme::DIM));
                    }
                    ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                        ui.label(RichText::new(&pick.name).strong());
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!("{} · {}", pick.publisher, pick.description))
                                    .size(11.0)
                                    .color(theme::DIM),
                            )
                            .wrap(),
                        );
                    });
                });
            });
        }
    }
}
