//! The plugin library: its own window listing every plugin in Mico's registry on GitHub, with
//! Install, Update and Remove. It talks to the registry through the `mico` CLI (`mico plugin
//! catalog --json`, `install`, `remove`), the same client the terminal uses, so the window
//! does no networking or file handling of its own and works offline from the built-in copy.

use std::sync::mpsc;

use egui::{Color32, RichText, Ui, Vec2};
use mico_ipc::PluginPick;
use serde::Deserialize;

use crate::app::MicoApp;
use crate::theme;

/// What `mico --json plugin catalog` prints.
#[derive(Debug, Clone, Deserialize)]
pub struct Catalog {
    /// `github` (just fetched), `cache` (fetched in the last hour, or GitHub was unreachable)
    /// or `bundled` (the copy built into Mico).
    pub source: String,
    #[serde(default)]
    pub generated_at: String,
    pub plugins: Vec<Entry>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Entry {
    #[serde(flatten)]
    pub pick: PluginPick,
    /// bundled, installed, update, available, external or unavailable
    pub state: String,
    #[serde(default)]
    pub installed_version: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Install,
    Remove,
}

/// How a CLI run ended, once it has.
type Pending = mpsc::Receiver<Result<(), String>>;

/// The library window's state.
#[derive(Default)]
pub struct Library {
    /// The window is open.
    pub open: bool,
    pub catalog: Option<Catalog>,
    query: String,
    category: Option<String>,
    loading: Option<mpsc::Receiver<Result<Catalog, String>>>,
    busy: Option<(String, Action, Pending)>,
    error: Option<String>,
}

impl std::fmt::Debug for Library {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Library")
            .field("open", &self.open)
            .field("plugins", &self.catalog.as_ref().map(|c| c.plugins.len()))
            .finish_non_exhaustive()
    }
}

/// Runs `mico` with `args` off the UI thread; stdout on success, the error line otherwise.
fn run_cli(args: Vec<String>, ctx: &egui::Context) -> mpsc::Receiver<Result<String, String>> {
    let (tx, rx) = mpsc::channel();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let result = match std::process::Command::new(crate::app::mico_cli())
            .args(&args)
            .stdin(std::process::Stdio::null())
            .output()
        {
            Ok(out) if out.status.success() => {
                Ok(String::from_utf8_lossy(&out.stdout).into_owned())
            }
            Ok(out) => Err(String::from_utf8_lossy(&out.stderr)
                .lines()
                .rfind(|l| !l.trim().is_empty())
                .unwrap_or("mico failed")
                .trim_start_matches("mico: ")
                .to_string()),
            Err(e) => Err(format!("cannot run mico ({e})")),
        };
        let _ = tx.send(result);
        ctx.request_repaint();
    });
    rx
}

/// Plugin categories in the app's cable colours (as on the website).
fn category(cat: &str) -> (&'static str, Color32) {
    use theme::Category as C;
    match cat {
        "noise" => ("Noise suppression", C::Effects.color()),
        "gate" => ("Gate", C::Inputs.color()),
        "dynamics" => ("Dynamics", C::Utilities.color()),
        "eq" => ("EQ", C::Outputs.color()),
        "time" => ("Delay and time", C::Sources.color()),
        "modulation" => ("Modulation", C::Utilities.color()),
        "pitch" => ("Pitch", C::Inputs.color()),
        "instrument" => ("Instrument", theme::LIVE),
        _ => ("Utility", C::Outputs.color()),
    }
}

/// 9 × 9 LED glyphs, one per category: the same icons as the website's plugin pages.
fn glyph(cat: &str) -> [&'static str; 9] {
    match cat {
        "noise" => [
            "....#....",
            "..#.#....",
            "..#.#.#..",
            "#.#.#.#.#",
            "#.#.#.#.#",
            "#.#.#.#.#",
            "..#.#.#..",
            "..#.#....",
            "....#....",
        ],
        "gate" => [
            ".........",
            "..#####..",
            "..#...#..",
            "..#...#..",
            "..#...#..",
            "..#...#..",
            "..#...#..",
            "###...###",
            ".........",
        ],
        "dynamics" => [
            ".........",
            ".........",
            ".....####",
            "....#....",
            "...#.....",
            "..#......",
            ".#.......",
            "#........",
            ".........",
        ],
        "time" => [
            "..#####..",
            ".#.....#.",
            "#...#...#",
            "#...#...#",
            "#...###.#",
            "#.......#",
            ".#.....#.",
            "..#####..",
            ".........",
        ],
        "instrument" => [
            "#########",
            "#.#.#.#.#",
            "#.#.#.#.#",
            "#.#.#.#.#",
            "#.#.#.#.#",
            "#########",
            "#########",
            ".........",
            ".........",
        ],
        _ => [
            ".........",
            "....#....",
            "....#....",
            "....#....",
            "#########",
            "....#....",
            "....#....",
            "....#....",
            ".........",
        ],
    }
}

fn draw_glyph(ui: &mut Ui, cat: &str, color: Color32) {
    let size = 38.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 9.0, Color32::from_rgb(0x12, 0x12, 0x14));
    p.rect_stroke(
        rect,
        9.0,
        egui::Stroke::new(1.0, theme::mix(theme::LINE, color, 0.35)),
        egui::StrokeKind::Inside,
    );
    let cell = (size - 8.0) / 9.0;
    for (y, row) in glyph(cat).iter().enumerate() {
        for (x, c) in row.bytes().enumerate() {
            let at =
                rect.min + Vec2::new(4.0 + (x as f32 + 0.5) * cell, 4.0 + (y as f32 + 0.5) * cell);
            if c == b'#' {
                p.circle_filled(at, cell * 0.36, color);
            } else {
                p.circle_filled(at, cell * 0.2, Color32::from_white_alpha(14));
            }
        }
    }
}

impl MicoApp {
    /// Opens the plugin library window and reads the registry the first time.
    pub fn open_library(&mut self, ctx: &egui::Context) {
        self.library.open = true;
        if self.library.catalog.is_none() {
            self.load_library(false, ctx);
        }
    }

    /// Reads the registry through the CLI; `refresh` asks GitHub even if the copy is fresh.
    fn load_library(&mut self, refresh: bool, ctx: &egui::Context) {
        let mut args = vec!["--json".into(), "plugin".into(), "catalog".into()];
        if refresh {
            args.push("--refresh".into());
        }
        let raw = run_cli(args, ctx);
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let parsed = raw
                .recv()
                .unwrap_or_else(|_| Err("mico stopped".into()))
                .and_then(|out| {
                    serde_json::from_str::<Catalog>(&out)
                        .map_err(|e| format!("unexpected catalog ({e})"))
                });
            let _ = tx.send(parsed);
        });
        self.library.loading = Some(rx);
        self.library.error = None;
    }

    fn library_action(&mut self, entry: &Entry, action: Action, ctx: &egui::Context) {
        if self.library.busy.is_some() {
            return;
        }
        let verb = match action {
            Action::Install => "install",
            Action::Remove => "remove",
        };
        let raw = run_cli(
            vec!["plugin".into(), verb.into(), entry.pick.id.clone()],
            ctx,
        );
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(
                raw.recv()
                    .unwrap_or_else(|_| Err("mico stopped".into()))
                    .map(drop),
            );
        });
        self.library.busy = Some((entry.pick.id.clone(), action, rx));
    }

    /// Picks up what the CLI answered; called every frame.
    pub(crate) fn poll_library(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.library.loading
            && let Ok(result) = rx.try_recv()
        {
            self.library.loading = None;
            match result {
                Ok(catalog) => self.library.catalog = Some(catalog),
                Err(e) => self.library.error = Some(e),
            }
        }
        if let Some((id, action, rx)) = &self.library.busy
            && let Ok(result) = rx.try_recv()
        {
            let (id, action) = (id.clone(), *action);
            self.library.busy = None;
            let name = self
                .library
                .catalog
                .as_ref()
                .and_then(|c| c.plugins.iter().find(|e| e.pick.id == id))
                .map_or(id.clone(), |e| e.pick.name.clone());
            match (result, action) {
                (Ok(()), Action::Install) => self.toast(format!("Installed {name}")),
                (Ok(()), Action::Remove) => self.toast(format!("Removed {name}")),
                (Err(e), Action::Install) => self.toast(format!("Could not install {name}: {e}")),
                (Err(e), Action::Remove) => self.toast(format!("Could not remove {name}: {e}")),
            }
            // The daemon notices its plugin folder changed; asking keeps the picker current.
            self.link.send(mico_ipc::Request::RescanPlugins);
            self.load_library(false, ctx);
        }
    }

    /// The library in its own native window.
    pub(crate) fn library_window(&mut self, ctx: &egui::Context) {
        if !self.library.open {
            return;
        }
        let closed = crate::shell::native_window(
            ctx,
            "plugin-library",
            "Plugin library — Mico",
            [760.0, 680.0],
            |ui| self.library_ui(ui),
        );
        if closed {
            self.library.open = false;
        }
    }

    fn library_ui(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        ui.horizontal(|ui| {
            ui.label(RichText::new("Plugin library").size(18.0).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if crate::icons::Icon::Close.button(ui, "Close").clicked() {
                    self.library.open = false;
                }
                let refreshing = self.library.loading.is_some();
                let r = ui.add_enabled(!refreshing, egui::Button::new("Refresh"));
                if r.on_hover_text("Ask GitHub for the newest registry")
                    .clicked()
                {
                    self.load_library(true, &ctx);
                }
                if refreshing {
                    ui.spinner();
                }
            });
        });
        let origin = match &self.library.catalog {
            Some(c) => {
                let date = c.generated_at.get(..10).unwrap_or("");
                match c.source.as_str() {
                    "bundled" => {
                        "The registry built into Mico (GitHub could not be reached)".to_string()
                    }
                    _ if date.is_empty() => "Mico's plugin registry on GitHub".to_string(),
                    _ => format!("Mico's plugin registry on GitHub, published {date}"),
                }
            }
            None => "Reading Mico's plugin registry…".to_string(),
        };
        ui.label(RichText::new(origin).color(theme::DIM));
        if let Some(e) = &self.library.error {
            ui.label(RichText::new(format!("Could not read the registry: {e}")).color(theme::WARN));
        }
        ui.add_space(8.0);

        let search = ui.add(
            egui::TextEdit::singleline(&mut self.library.query)
                .hint_text("Search plugins")
                .desired_width(f32::INFINITY),
        );
        search.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::TextInput, true, "Search plugins")
        });

        let Some(catalog) = self.library.catalog.clone() else {
            ui.add_space(20.0);
            ui.vertical_centered(|ui| ui.spinner());
            return;
        };

        let mut cats: Vec<&str> = Vec::new();
        for e in &catalog.plugins {
            if !cats.contains(&e.pick.category.as_str()) {
                cats.push(&e.pick.category);
            }
        }
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            let chip = |ui: &mut Ui, label: &str, on: bool| {
                let text = RichText::new(label).size(12.5).color(if on {
                    theme::ON_ACCENT
                } else {
                    theme::TEXT
                });
                let r = ui.add(
                    egui::Button::new(text)
                        .fill(if on { theme::ACCENT } else { theme::CONTROL })
                        .corner_radius(12.0)
                        .min_size(Vec2::new(0.0, 24.0)),
                );
                r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, label));
                r.clicked()
            };
            if chip(ui, "All", self.library.category.is_none()) {
                self.library.category = None;
            }
            for c in &cats {
                let (label, _) = category(c);
                let on = self.library.category.as_deref() == Some(*c);
                if chip(ui, label, on) {
                    self.library.category = if on { None } else { Some(c.to_string()) };
                }
            }
        });
        ui.add_space(8.0);

        let q = self.library.query.trim().to_lowercase();
        let shown: Vec<&Entry> = catalog
            .plugins
            .iter()
            .filter(|e| {
                self.library
                    .category
                    .as_deref()
                    .is_none_or(|c| e.pick.category == c)
            })
            .filter(|e| {
                q.is_empty()
                    || [
                        &e.pick.id,
                        &e.pick.name,
                        &e.pick.publisher,
                        &e.pick.description,
                    ]
                    .into_iter()
                    .chain(&e.pick.tags)
                    .any(|f| f.to_lowercase().contains(&q))
            })
            .collect();

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if shown.is_empty() {
                    ui.add_space(16.0);
                    ui.label(
                        RichText::new(
                            "No plugin matches. Anyone can add one to the registry on GitHub.",
                        )
                        .color(theme::DIM),
                    );
                }
                for entry in shown {
                    self.library_row(ui, entry, &ctx);
                    ui.add_space(6.0);
                }
            });
    }

    fn library_row(&mut self, ui: &mut Ui, entry: &Entry, ctx: &egui::Context) {
        let p = &entry.pick;
        let (cat_label, color) = category(&p.category);
        egui::Frame::new()
            .fill(theme::BG)
            .stroke(egui::Stroke::new(1.0, theme::LINE))
            .corner_radius(6.0)
            .inner_margin(egui::Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_top(|ui| {
                    draw_glyph(ui, &p.category, color);
                    ui.add_space(4.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                        self.row_actions(ui, entry, ctx);
                        ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(&p.name).strong().size(14.5));
                                ui.label(RichText::new(&p.publisher).color(theme::DIM));
                            });
                            ui.add(egui::Label::new(&p.description).wrap());
                            let format = p.reference.split(':').next().unwrap_or("").to_uppercase();
                            let mut meta =
                                format!("{cat_label} · {format} · version {}", p.tested_version);
                            if !p.license.is_empty() {
                                meta.push_str(&format!(" · {}", p.license));
                            }
                            ui.label(RichText::new(meta).size(12.0).color(theme::DIM));
                            if entry.state == "external" {
                                for s in &p.sources {
                                    if let Some(cmd) = &s.command {
                                        ui.horizontal(|ui| {
                                            ui.label(RichText::new(cmd).monospace().size(12.0));
                                            if ui.small_button("Copy").clicked() {
                                                ui.ctx().copy_text(cmd.clone());
                                                self.toast("Copied");
                                            }
                                        });
                                    }
                                }
                            }
                        });
                    });
                });
            });
    }

    fn row_actions(&mut self, ui: &mut Ui, entry: &Entry, ctx: &egui::Context) {
        let p = &entry.pick;
        let busy = self
            .library
            .busy
            .as_ref()
            .filter(|(id, _, _)| *id == p.id)
            .map(|(_, a, _)| *a);
        if let Some(action) = busy {
            ui.label(
                RichText::new(if action == Action::Install {
                    "Installing…"
                } else {
                    "Removing…"
                })
                .color(theme::DIM),
            );
            ui.spinner();
            return;
        }
        let other_busy = self.library.busy.is_some();
        let primary = |ui: &mut Ui, label: &str, name: &str| {
            let r = ui.add_enabled(
                !other_busy,
                egui::Button::new(RichText::new(label).color(theme::ON_ACCENT).strong())
                    .fill(theme::ACCENT)
                    .min_size(Vec2::new(78.0, 26.0)),
            );
            let a11y = format!("{label} {name}");
            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &a11y));
            r.clicked()
        };
        let secondary = |ui: &mut Ui, label: &str, name: &str| {
            let r = ui.add_enabled(
                !other_busy,
                egui::Button::new(label).min_size(Vec2::new(70.0, 26.0)),
            );
            let a11y = format!("{label} {name}");
            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &a11y));
            r.clicked()
        };
        match entry.state.as_str() {
            "available" => {
                if primary(ui, "Install", &p.name) {
                    self.library_action(entry, Action::Install, ctx);
                }
            }
            "update" => {
                if secondary(ui, "Remove", &p.name) {
                    self.library_action(entry, Action::Remove, ctx);
                }
                if primary(ui, "Update", &p.name) {
                    self.library_action(entry, Action::Install, ctx);
                }
            }
            "installed" => {
                if secondary(ui, "Remove", &p.name) {
                    self.library_action(entry, Action::Remove, ctx);
                }
                ui.label(RichText::new("Installed").color(theme::OK));
            }
            "bundled" => {
                ui.label(RichText::new("Ships with Mico").color(theme::OK));
            }
            "external" => {
                if let Some(url) = p
                    .sources
                    .iter()
                    .find_map(|s| s.https_url())
                    .map(|u| u.to_string())
                    && secondary(ui, "How to install", &p.name)
                    && let Err(e) = crate::open_external(&url)
                {
                    self.toast(format!("Could not open {url}: {e}"));
                }
            }
            _ => {
                ui.label(RichText::new("Not for this computer").color(theme::DIM));
            }
        }
    }
}
