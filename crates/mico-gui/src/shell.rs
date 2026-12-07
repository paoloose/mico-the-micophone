//! The window around the sections: toolbar (view switch, Add section), footer
//! (status, Turn off), Session details, the Routing view slot, and native secondary windows.

use egui::{Color32, RichText, Ui, Vec2};

use crate::app::MicoApp;
use crate::desktop::SectionId;
use crate::link::LinkState;
use crate::{icons::Icon, theme};

/// The two views of the main window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum View {
    #[default]
    Workspace,
    Routing,
}

pub const APP_ID: &str = "site.paoloose.apps.mico";
pub const STATUS_TIP: &str = "Select Mico Mic in your call app";

/// The decorated, resizable workspace window used by the app and preview.
pub fn main_viewport(title: &str) -> egui::ViewportBuilder {
    egui::ViewportBuilder::default()
        .with_title(title)
        .with_app_id(APP_ID)
        .with_inner_size([1200.0, 800.0])
        .with_decorations(true)
        .with_clamp_size_to_monitor_size(true)
        .with_min_inner_size([480.0, 420.0])
        .with_drag_and_drop(true)
}

/// Shows `body` in its own native window (an immediate viewport). Window managers float it
/// as a dialog on X11; Wayland compositors place it. Returns `true` when the user closed it
/// (window manager close button or Escape). Where native windows are not available (tests),
/// it is drawn as a window inside the main one.
pub fn native_window(
    ctx: &egui::Context,
    key: &str,
    title: &str,
    size: [f32; 2],
    body: impl FnOnce(&mut Ui),
) -> bool {
    let mut body = Some(body);
    ctx.show_viewport_immediate(
        egui::ViewportId::from_hash_of(("mico-window", key)),
        egui::ViewportBuilder::default()
            .with_title(title)
            .with_app_id(APP_ID)
            .with_inner_size(size)
            .with_min_inner_size([260.0, 160.0])
            .with_window_type(egui::X11WindowType::Dialog),
        |ui, class| {
            let Some(body) = body.take() else {
                return false;
            };
            if class == egui::ViewportClass::EmbeddedWindow {
                ui.set_max_width(size[0]);
                body(ui);
                return false;
            }
            egui::CentralPanel::default()
                .frame(
                    egui::Frame::new()
                        .fill(theme::CARD)
                        .inner_margin(egui::Margin::same(10)),
                )
                .show(ui, |ui| body(ui));
            ui.input(|i| i.viewport().close_requested() || i.key_pressed(egui::Key::Escape))
        },
    )
}

impl MicoApp {
    pub(crate) fn toolbar(&mut self, ui: &mut Ui) {
        let logo = self.logo(ui.ctx());
        ui.allocate_ui_with_layout(
            Vec2::new(ui.available_width(), 32.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                let size = logo.size * (27.0 / logo.size.y);
                ui.add(egui::Image::from_texture(logo).fit_to_exact_size(size));
                ui.label(RichText::new("Mico").size(16.0).strong());
                ui.add_space(12.0);
                egui::Frame::new()
                    .fill(theme::CARD)
                    .stroke(egui::Stroke::new(1.0, theme::LINE))
                    .corner_radius(7)
                    .inner_margin(egui::Margin::symmetric(3, 1))
                    .show(ui, |ui| {
                        for (view, icon, label) in [
                            (View::Workspace, Icon::Workspace, "Workspace"),
                            (View::Routing, Icon::Routing, "Routing"),
                        ] {
                            let tint = if self.view == view {
                                theme::ACCENT
                            } else {
                                theme::DIM
                            };
                            if icon.toggle(ui, label, self.view == view, tint).clicked() {
                                self.view = view;
                            }
                        }
                    });
                ui.label(
                    RichText::new(match self.view {
                        View::Workspace => "Studio",
                        View::Routing => "Signal flow",
                    })
                    .color(theme::DIM),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if self.view != View::Workspace || !self.running() {
                        return;
                    }
                    let add = Icon::Plus.button(ui, "Add section");
                    egui::Popup::menu(&add).show(|ui| {
                        ui.set_min_width(200.0);
                        if ui
                            .button("Plugin…")
                            .on_hover_text("Add a plugin to your microphone")
                            .clicked()
                        {
                            self.open_picker();
                            ui.close();
                        }
                        let hidden: Vec<SectionId> = self
                            .layout()
                            .sections
                            .iter()
                            .filter(|p| p.hidden)
                            .map(|p| p.section.clone())
                            .collect();
                        ui.separator();
                        for id in hidden {
                            let title = self.section_title(&id);
                            if ui.button(format!("Show {title}")).clicked() {
                                self.show_section(&id);
                                ui.close();
                            }
                        }
                        ui.separator();
                        if ui.button("Reset layout").clicked() {
                            self.reset_layout();
                            ui.close();
                        }
                    });
                });
            },
        );
    }

    /// The footer: a quiet, clickable status (opens Session details), messages, Turn off.
    pub(crate) fn footer(&mut self, ui: &mut Ui) {
        let (word, lamp) = match self.link.state() {
            LinkState::Connected { .. } => match self.consumers() {
                0 => ("Ready".to_string(), theme::OK),
                _ => ("On air".to_string(), theme::LIVE),
            },
            LinkState::Connecting => ("Connecting…".to_string(), theme::DIM),
            LinkState::Off => ("Off".to_string(), theme::DIM),
            LinkState::Disconnected(_) => ("Not connected".to_string(), theme::LIVE),
        };
        ui.horizontal(|ui| {
            ui.set_min_height(24.0);
            let r = ui.add(
                egui::Button::new(RichText::new(format!("  {word}")).color(theme::TEXT))
                    .frame_when_inactive(false)
                    .min_size(Vec2::new(0.0, 28.0)),
            );
            ui.painter().circle_filled(
                egui::pos2(r.rect.left() + 6.0, r.rect.center().y),
                3.0,
                lamp,
            );
            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &word));
            let tip = match self.link.state() {
                LinkState::Disconnected(why) => format!("{STATUS_TIP}\n{why}"),
                _ => STATUS_TIP.to_string(),
            };
            if r.on_hover_text(tip).clicked() {
                self.session_open = !self.session_open;
            }
            let power_width = if self.running() { 34.0 } else { 0.0 };
            let warning = self
                .status
                .as_ref()
                .and_then(|status| status.warnings.first())
                .map(|text| format!("Warning: {text}"));
            if let Some(message) = self
                .toasts
                .last()
                .map(|(text, _)| text)
                .or(warning.as_ref())
            {
                let width = (ui.available_width() - power_width - 8.0).max(0.0);
                let warning = ui.add_sized(
                    [width, 24.0],
                    egui::Button::new(RichText::new(message).size(12.0).color(theme::WARN))
                        .frame(false)
                        .truncate(),
                );
                if warning.on_hover_text("Open Session details").clicked() {
                    self.session_open = true;
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if self.running() && Icon::Power.button(ui, "Turn off").clicked() {
                    self.power_off();
                }
            });
        });
    }

    /// The Routing view in the main window, or a note when it is detached.
    pub(crate) fn routing_slot(&mut self, ui: &mut Ui) {
        egui::Frame::new()
            .fill(theme::CARD)
            .stroke(egui::Stroke::new(1.0, theme::LINE))
            .corner_radius(8)
            .inner_margin(egui::Margin::same(10))
            .show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                if self.routing_detached {
                    ui.vertical_centered(|ui| {
                        ui.add_space(ui.available_height() * 0.4);
                        ui.label(
                            RichText::new("Routing is open in its own window.").color(theme::DIM),
                        );
                        if Icon::Dock.button(ui, "Bring back").clicked() {
                            self.routing_detached = false;
                        }
                    });
                } else {
                    self.routing_view(ui);
                }
            });
    }

    /// Native secondary windows owned by the shell.
    pub(crate) fn secondary_windows(&mut self, ctx: &egui::Context) {
        if self.routing_detached {
            let closed = native_window(ctx, "routing", "Routing — Mico", [900.0, 600.0], |ui| {
                self.routing_view(ui)
            });
            if closed {
                self.routing_detached = false;
            }
        }
        if self.session_open {
            let closed = native_window(
                ctx,
                "session",
                "Session details — Mico",
                [520.0, 620.0],
                |ui| self.session_details(ui),
            );
            if closed {
                self.session_open = false;
            }
        }
        self.inspector_windows(ctx);
        self.plugin_picker(ctx);
        self.editor_window(ctx);
    }

    fn session_details(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Session details").size(17.0).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if Icon::Close.button(ui, "Close").clicked() {
                    self.session_open = false;
                }
            });
        });
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let row = |ui: &mut Ui, k: &str, v: String, color: Color32| {
                    ui.label(RichText::new(k).color(theme::DIM));
                    ui.add(egui::Label::new(RichText::new(v).color(color)).wrap());
                    ui.end_row();
                };
                let connection = match self.link.state() {
                    LinkState::Connected { backend } => format!("Connected ({backend})"),
                    LinkState::Connecting => "Connecting…".into(),
                    LinkState::Off => "Off".into(),
                    LinkState::Disconnected(why) => format!("Not connected: {why}"),
                };
                egui::Grid::new("session-grid")
                    .num_columns(2)
                    .spacing([16.0, 6.0])
                    .show(ui, |ui| {
                        row(ui, "Connection", connection, theme::TEXT);
                        let Some(s) = self.status.clone() else {
                            return;
                        };
                        let input = s
                            .mic
                            .as_ref()
                            .map_or("No microphone".to_string(), |d| d.description.clone());
                        let input = if s.mic_muted {
                            format!("{input} (muted)")
                        } else {
                            input
                        };
                        row(ui, "Input", input, theme::TEXT);
                        row(
                            ui,
                            "Call output",
                            format!("{} ({})", s.virtual_mic, s.virtual_mic_node),
                            theme::TEXT,
                        );
                        let phones = s
                            .monitor
                            .as_ref()
                            .map_or("None".to_string(), |d| d.description.clone());
                        row(ui, "Headphones", phones, theme::TEXT);
                        let apps = match s.consumers {
                            0 => "None".to_string(),
                            1 => "1 app is using Mico Mic".to_string(),
                            n => format!("{n} apps are using Mico Mic"),
                        };
                        row(ui, "Apps", apps, theme::TEXT);
                        row(
                            ui,
                            "Latency",
                            format!("{:.1} ms engine latency", s.latency_ms),
                            theme::TEXT,
                        );
                        row(
                            ui,
                            "Audio server",
                            format!("{} · {}", s.backend, s.server),
                            theme::TEXT,
                        );
                        row(ui, "Mico", s.daemon_version.clone(), theme::TEXT);
                        if s.warnings.is_empty() {
                            row(ui, "Warnings", "None".into(), theme::DIM);
                        }
                        for w in &s.warnings {
                            row(ui, "Warning", w.clone(), theme::WARN);
                        }
                    });
                ui.add_space(10.0);
                ui.separator();
                ui.label(theme::caption("Diagnostics"));
                if self.running() {
                    self.diagnostics(ui);
                } else {
                    ui.label(RichText::new("Mico is not running.").color(theme::DIM));
                }
            });
    }
}
