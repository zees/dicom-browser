mod app;
mod backend;
mod ui;

fn main() -> eframe::Result<()> {
    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("DICOM Query Browser")
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([900.0, 600.0]),
        ..Default::default()
    };

    eframe::run_native(
        "DICOM Query Browser",
        native_options,
        Box::new(|cc| Ok(Box::new(app::DicomBrowserApp::new(cc)))),
    )
}
