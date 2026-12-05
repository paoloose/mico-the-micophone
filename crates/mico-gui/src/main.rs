//! `mico-gui`: the Mico the Micophone window.

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Mico the Micophone")
            .with_app_id("site.paoloose.apps.mico")
            .with_inner_size([600.0, 720.0])
            .with_min_inner_size([420.0, 420.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "Mico the Micophone",
        options,
        Box::new(|cc| {
            mico_gui::theme::apply(&cc.egui_ctx);
            Ok(Box::new(mico_gui::MicoApp::new(Box::new(
                mico_gui::SocketLink::default(),
            ))))
        }),
    )
}
