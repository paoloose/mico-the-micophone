//! Diagnostics in the window: the daemon's checklist, log level, log file, copyable report.

use std::time::{Duration, Instant};

use egui::{RichText, Ui};
use mico_ipc::Request;

use crate::app::MicoApp;
use crate::theme;

#[derive(Debug, Default)]
pub struct DiagnosticsState {
    pub report: Option<serde_json::Value>,
    requested: Option<Instant>,
    pub level: String,
    pub copied: Option<Instant>,
}

const LEVELS: [&str; 4] = ["warn", "info", "debug", "trace"];

impl MicoApp {
    pub(crate) fn diagnostics(&mut self, ui: &mut Ui) {
        egui::CollapsingHeader::new(RichText::new("Diagnostics").color(theme::DIM))
            .id_salt("diagnostics")
            .show(ui, |ui| {
                // refresh every few seconds while open
                if self
                    .diag
                    .requested
                    .is_none_or(|t| t.elapsed() > Duration::from_secs(3))
                {
                    self.diag.requested = Some(Instant::now());
                    self.link.send(Request::Doctor);
                }
                let Some(r) = self.diag.report.clone() else {
                    ui.spinner();
                    return;
                };
                egui::Grid::new("checks")
                    .num_columns(3)
                    .spacing([8.0, 4.0])
                    .show(ui, |ui| {
                        for c in r["checks"].as_array().into_iter().flatten() {
                            let (word, color) = match c["level"].as_str() {
                                Some("ok") => ("OK", theme::OK),
                                Some("warn") => ("CHECK", theme::WARN),
                                _ => ("FAIL", theme::LIVE),
                            };
                            ui.label(RichText::new(word).size(10.0).strong().color(color));
                            ui.label(
                                RichText::new(c["what"].as_str().unwrap_or("")).color(theme::DIM),
                            );
                            ui.add(egui::Label::new(c["detail"].as_str().unwrap_or("")).wrap());
                            ui.end_row();
                        }
                    });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Log level").color(theme::DIM));
                    let cur = if self.diag.level.is_empty() {
                        "info".to_string()
                    } else {
                        self.diag.level.clone()
                    };
                    egui::ComboBox::from_id_salt("log-level")
                        .selected_text(&cur)
                        .width(90.0)
                        .show_ui(ui, |ui| {
                            for l in LEVELS {
                                if ui.selectable_label(cur == l, l).clicked() {
                                    self.diag.level = l.into();
                                    self.link.send(Request::SetLogLevel { filter: l.into() });
                                }
                            }
                        });
                    let log = r["log_file"].as_str().map(str::to_string);
                    if let Some(log) = &log
                        && ui.button("Open log").on_hover_text(log).clicked()
                    {
                        let _ = std::process::Command::new("xdg-open")
                            .arg(log)
                            .stdout(std::process::Stdio::null())
                            .stderr(std::process::Stdio::null())
                            .spawn();
                    }
                    if ui
                        .button("Copy report")
                        .on_hover_text("Copies the full diagnostic report, for a bug report")
                        .clicked()
                    {
                        let mut text = serde_json::to_string_pretty(&r).unwrap_or_default();
                        if let Some(log) = &log {
                            let body = std::fs::read_to_string(log).unwrap_or_default();
                            let lines: Vec<&str> = body.lines().collect();
                            text.push_str("\n\n--- log (last 200 lines) ---\n");
                            text.push_str(&lines[lines.len().saturating_sub(200)..].join("\n"));
                        }
                        ui.ctx().copy_text(text);
                        self.diag.copied = Some(Instant::now());
                    }
                    if self
                        .diag
                        .copied
                        .is_some_and(|t| t.elapsed() < Duration::from_secs(2))
                    {
                        ui.label(RichText::new("copied").color(theme::OK));
                    }
                });
            });
    }
}
