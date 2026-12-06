//! Proof that Mico's secondary windows can be real OS windows (egui immediate viewports).
//!
//! Opens the main window plus an "Inspector" in its own native window. Every interaction is
//! logged on stdout so a script can drive it with xdotool (X11) or a compositor (Wayland):
//!
//! ```sh
//! cargo run -p mico-gui --example native_windows
//! ```
//!
//! Keys: `I` in the main window opens the inspector, `Escape` in the inspector closes it.
//! `MICO_PROOF_OPEN=1` opens the inspector at start.

use std::time::Instant;

struct Proof {
    started: Instant,
    inspector: bool,
    main_clicks: u32,
    inspector_clicks: u32,
    last_logged_sec: u64,
}

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Mico proof: main")
            .with_app_id("site.paoloose.apps.mico")
            .with_inner_size([480.0, 320.0]),
        ..Default::default()
    };
    let open = std::env::var_os("MICO_PROOF_OPEN").is_some();
    eframe::run_native(
        "Mico proof",
        options,
        Box::new(move |_| {
            Ok(Box::new(Proof {
                started: Instant::now(),
                inspector: open,
                main_clicks: 0,
                inspector_clicks: 0,
                last_logged_sec: 0,
            }))
        }),
    )
}

impl eframe::App for Proof {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        // Stands in for playback: keeps advancing whatever the secondary windows do.
        let secs = self.started.elapsed().as_secs();
        if secs != self.last_logged_sec {
            self.last_logged_sec = secs;
            println!("tick {secs} inspector={}", self.inspector);
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(100));

        egui::CentralPanel::default().show(ui, |ui| {
            ui.heading("Main window");
            ui.label(format!("playing for {secs} s"));
            if ui.button("Main button").clicked() {
                self.main_clicks += 1;
                println!("main clicked {}", self.main_clicks);
            }
            if ui.button("Open inspector").clicked() || ui.input(|i| i.key_pressed(egui::Key::I)) {
                self.inspector = true;
                println!("inspector open");
            }
        });

        if self.inspector {
            let mut close = false;
            let mut clicked = false;
            ctx.show_viewport_immediate(
                egui::ViewportId::from_hash_of("inspector"),
                egui::ViewportBuilder::default()
                    .with_title("Mico proof: inspector")
                    .with_app_id("site.paoloose.apps.mico")
                    .with_inner_size([360.0, 240.0])
                    // Window managers float dialogs (i3 tiles normal windows).
                    .with_window_type(egui::X11WindowType::Dialog),
                |ui, class| {
                    if class == egui::ViewportClass::EmbeddedWindow {
                        println!("inspector embedded (no native window support)");
                    }
                    egui::CentralPanel::default().show(ui, |ui| {
                        ui.heading("Inspector");
                        if ui.button("Inspector button").clicked() {
                            clicked = true;
                        }
                        if ui.button("Close").clicked() {
                            close = true;
                        }
                    });
                    if ui.input(|i| {
                        i.viewport().close_requested() || i.key_pressed(egui::Key::Escape)
                    }) {
                        close = true;
                    }
                },
            );
            if clicked {
                self.inspector_clicks += 1;
                println!("inspector clicked {}", self.inspector_clicks);
            }
            if close {
                self.inspector = false;
                println!("inspector closed");
            }
        }
    }
}
