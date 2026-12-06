//! `mico-gui`: the Mico the Micophone window.

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Mico the Micophone")
            .with_app_id(mico_gui::shell::APP_ID)
            // a workspace: as big as the display allows (maximized), 1280×800 when restored
            .with_inner_size([1280.0, 800.0])
            .with_maximized(true)
            .with_decorations(true)
            .with_clamp_size_to_monitor_size(true)
            .with_min_inner_size([480.0, 420.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "Mico the Micophone",
        options,
        Box::new(|cc| {
            mico_gui::theme::apply(&cc.egui_ctx);
            let desktop = mico_config::Paths::from_env().desktop_file;
            Ok(Box::new(
                mico_gui::MicoApp::new(Box::new(mico_gui::SocketLink::default()))
                    .with_desktop_file(desktop),
            ))
        }),
    )
}
