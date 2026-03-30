mod app;
mod backend;
pub mod config;
mod dicom_file;
mod ui;

use ui::attribute_editor::AttributeEditorDialog;

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();

    // If a path argument is given, open only the attribute editor.
    if let Some(path) = args.get(1) {
        let path = path.clone();
        let native_options = eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_title("DICOM Attribute Editor")
                .with_inner_size([960.0, 700.0])
                .with_min_inner_size([600.0, 400.0]),
            ..Default::default()
        };
        return eframe::run_native(
            "DICOM Attribute Editor",
            native_options,
            Box::new(move |_cc| {
                let mut dialog = AttributeEditorDialog::default();
                dialog.open_file(&path);
                Ok(Box::new(EditorApp { dialog }))
            }),
        );
    }

    // Default: full browser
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

// ---------------------------------------------------------------------------
// Minimal eframe::App wrapper for standalone editor mode
// ---------------------------------------------------------------------------

struct EditorApp {
    dialog: AttributeEditorDialog,
}

impl eframe::App for EditorApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.dialog.show(ui.ctx());
        // Close the window when the dialog is dismissed
        if !self.dialog.open {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}
