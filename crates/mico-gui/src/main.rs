//! `mico-gui`: the Mico the Micophone window.
// a window, not a console program (debug builds keep the console for their log)
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: mico_gui::shell::main_viewport("Mico the Micophone"),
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
