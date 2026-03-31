#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod backend;
pub mod config;
mod dicom_file;
mod private_attributes;
mod ui;

use egui::{FontData, FontDefinitions, FontFamily};
use ui::attribute_editor::AttributeEditorDialog;

fn configure_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();

    // Add system fallback fonts when available so emoji/symbol glyphs render.
    // This is best-effort: if a font file is missing, we keep defaults.
    let candidates = [
        ("emoji", "C:/Windows/Fonts/seguiemj.ttf"),
        ("symbol", "C:/Windows/Fonts/seguisym.ttf"),
        ("noto_emoji", "/usr/share/fonts/truetype/noto/NotoColorEmoji.ttf"),
        ("noto_symbols", "/usr/share/fonts/truetype/noto/NotoSansSymbols2-Regular.ttf"),
        ("apple_emoji", "/System/Library/Fonts/Apple Color Emoji.ttc"),
    ];

    for (name, path) in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert(name.to_owned(), FontData::from_owned(bytes).into());
            if let Some(family) = fonts.families.get_mut(&FontFamily::Proportional) {
                family.push(name.to_owned());
            }
            if let Some(family) = fonts.families.get_mut(&FontFamily::Monospace) {
                family.push(name.to_owned());
            }
        }
    }

    ctx.set_fonts(fonts);
}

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
                configure_fonts(&_cc.egui_ctx);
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
        Box::new(|cc| {
            configure_fonts(&cc.egui_ctx);
            Ok(Box::new(app::DicomBrowserApp::new(cc)))
        }),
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
