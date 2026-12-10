//! The window around the views: the toolbar (tabs, Add, undo and redo), the footer
//! (status, Turn off), Session details and native secondary windows.

use egui::{Color32, RichText, Ui, Vec2};

use crate::app::MicoApp;
use crate::link::LinkState;
use crate::{icons::Icon, theme};

/// What the main window shows (one tab each).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum View {
    /// The whole signal flow.
    #[default]
    Patch,
    /// A Soundboard node's pads and what it is playing.
    Board(String),
    /// Devices, plugins, diagnostics.
    Settings,
}

pub const APP_ID: &str = "site.paoloose.apps.mico";
pub const STATUS_TIP: &str = "Select Mico Mic in your call app";

/// The decorated, resizable main window used by the app and preview.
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
                ui.add_space(14.0);
                self.tabs(ui);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let library =
                        ui.add(egui::Button::new("Plugin library").min_size(Vec2::new(0.0, 26.0)));
                    if library
                        .on_hover_text("Browse and install plugins from Mico's registry")
                        .clicked()
                    {
                        let ctx = ui.ctx().clone();
                        self.open_library(&ctx);
                    }
                    if self.view != View::Patch || !self.running() {
                        return;
                    }
                    let redo = ui
                        .add_enabled_ui(self.patch.can_redo(), |ui| Icon::Redo.button(ui, "Redo"))
                        .inner;
                    if redo.clicked() {
                        for r in self.patch.step(false) {
                            self.link.send(r);
                        }
                    }
                    let undo = ui
                        .add_enabled_ui(self.patch.can_undo(), |ui| Icon::Undo.button(ui, "Undo"))
                        .inner;
                    if undo.clicked() {
                        for r in self.patch.step(true) {
                            self.link.send(r);
                        }
                    }
                    if Icon::Fit.button(ui, "Show everything").clicked() {
                        self.fit_patch();
                    }
                    let add = ui.add(
                        egui::Button::new(RichText::new("+  Add").color(theme::ON_ACCENT).strong())
                            .fill(theme::ACCENT),
                    );
                    add.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Add"));
                    let r = add.rect;
                    if add
                        .on_hover_text("Add a module (or right-click / type on the canvas)")
                        .clicked()
                    {
                        let at = self.patch.view.center();
                        self.open_spawn(crate::patch::Spawn::new(
                            at,
                            r.left_bottom() + Vec2::new(-220.0, 6.0),
                        ));
                    }
                });
            },
        );
    }

    /// The footer: a quiet, clickable status (opens Session details), messages, Turn off.
    pub(crate) fn footer(&mut self, ui: &mut Ui) {
        let (word, lamp) = match self.link.state() {
            LinkState::Connected { .. } if self.virtual_mic_unavailable() => {
                ("Mico Mic unavailable".to_string(), theme::WARN)
            }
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

    /// One tab per view: Patch, each Soundboard, Settings.
    fn tabs(&mut self, ui: &mut Ui) {
        let mut tabs = vec![(View::Patch, "Patch".to_string(), theme::ACCENT)];
        if let Some(g) = self.patch.graph() {
            for b in g.boards() {
                tabs.push((
                    View::Board(b.id.clone()),
                    b.title().to_string(),
                    theme::Category::Sources.color(),
                ));
            }
        }
        tabs.push((View::Settings, "Settings".to_string(), theme::DIM));
        if let View::Board(id) = &self.view
            && !tabs
                .iter()
                .any(|(v, _, _)| matches!(v, View::Board(b) if b == id))
        {
            self.view = View::Patch;
        }
        for (view, label, color) in tabs {
            let on = self.view == view;
            let r = ui.add(
                egui::Button::new(RichText::new(&label).color(if on {
                    theme::TEXT
                } else {
                    theme::DIM
                }))
                .fill(if on {
                    theme::CARD
                } else {
                    egui::Color32::TRANSPARENT
                })
                .stroke(egui::Stroke::new(
                    1.0,
                    if on {
                        theme::LINE
                    } else {
                        egui::Color32::TRANSPARENT
                    },
                ))
                .min_size(Vec2::new(0.0, 26.0)),
            );
            if on {
                let b = r.rect;
                ui.painter().line_segment(
                    [
                        b.left_bottom() + Vec2::new(4.0, -1.0),
                        b.right_bottom() + Vec2::new(-4.0, -1.0),
                    ],
                    egui::Stroke::new(2.0, color),
                );
            }
            r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Tab, true, on, &label));
            if r.clicked() {
                self.view = view;
            }
        }
    }

    /// Native secondary windows owned by the shell.
    pub(crate) fn secondary_windows(&mut self, ctx: &egui::Context) {
        if self.session_open {
            let closed = native_window(
                ctx,
                "session",
                "Session details — Mico",
                [520.0, 620.0],
                |ui| self.session_details(ui, true),
            );
            if closed {
                self.session_open = false;
            }
        }
        self.poll_library(ctx);
        self.library_window(ctx);
        self.inspector_windows(ctx);
        self.spawn_menu(ctx);
        self.editor_window(ctx);
    }

    /// Connection, devices, apps and diagnostics (`closable`: in its own window).
    pub(crate) fn session_details(&mut self, ui: &mut Ui, closable: bool) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Session details").size(17.0).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if closable && Icon::Close.button(ui, "Close").clicked() {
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
