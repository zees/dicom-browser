#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod backend;
pub mod config;
mod dicom_file;
mod private_attributes;
mod ui;

use egui::{FontData, FontDefinitions, FontFamily};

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
    let startup_input = args.get(1).cloned();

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
        Box::new(move |cc| {
            configure_fonts(&cc.egui_ctx);
            if startup_input.is_some() {
                Ok(Box::new(app::DicomBrowserApp::new_with_options(
                    cc,
                    true,
                    true,
                    None,
                    startup_input.as_deref(),
                )))
            } else {
                Ok(Box::new(app::DicomBrowserApp::new(cc)))
            }
        }),
    )
}
