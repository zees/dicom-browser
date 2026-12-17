#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod archive_tree_cache;
mod audit;
mod backend;
mod cli;
pub mod config;
pub mod dicom_attribute_lookup;
pub mod dicomhelper;
mod instance_cache;
mod instance_ref_from;
mod logging;
mod markdown_pdf;
pub mod model;
mod os_identity;
mod preview_cache;
mod reveal;
mod rt_bundle_cache;
mod single_instance;
mod sqlite_cache;
mod ui;
mod workspace;

use egui::{FontData, FontDefinitions, FontFamily};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Set before closing the window to start the browser again once it has
/// shut down (e.g. so freshly granted capture rights take effect).
pub(crate) static RESTART_ON_EXIT: AtomicBool = AtomicBool::new(false);

fn configure_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();

    // Add system fallback fonts when available so emoji/symbol/CJK glyphs render.
    // This is best-effort: if a font file is missing, we keep defaults. Entries for
    // all platforms are listed together; only the files present on this OS load.
    // `.ttc` collections load face index 0 (the Regular face), like `apple_emoji`.
    //
    // CJK fonts back the SpecificCharacterSet ISO_IR 192 (UTF-8) case, e.g. an
    // RT Plan Name like "多等中心计划". Simplified Chinese is listed first so its
    // glyph variants win for Han codepoints shared across CJK; the pan-CJK fonts
    // (Noto Sans CJK, PingFang) also cover Japanese/Korean.
    let candidates = [
        ("emoji", "C:/Windows/Fonts/seguiemj.ttf"),
        ("symbol", "C:/Windows/Fonts/seguisym.ttf"),
        (
            "noto_emoji",
            "/usr/share/fonts/truetype/noto/NotoColorEmoji.ttf",
        ),
        (
            "noto_symbols",
            "/usr/share/fonts/truetype/noto/NotoSansSymbols2-Regular.ttf",
        ),
        ("apple_emoji", "/System/Library/Fonts/Apple Color Emoji.ttc"),
        // --- CJK (Windows) ---
        ("cjk_win_sc", "C:/Windows/Fonts/msyh.ttc"), // Microsoft YaHei (Simp. Chinese)
        ("cjk_win_tc", "C:/Windows/Fonts/msjh.ttc"), // Microsoft JhengHei (Trad. Chinese)
        ("cjk_win_jp", "C:/Windows/Fonts/YuGothR.ttc"), // Yu Gothic (Japanese kana)
        ("cjk_win_kr", "C:/Windows/Fonts/malgun.ttf"), // Malgun Gothic (Korean hangul)
        // --- CJK (Linux, pan-CJK; distro paths vary) ---
        (
            "cjk_noto_sc",
            "/usr/share/fonts/opentype/noto/NotoSansCJKsc-Regular.otf",
        ),
        (
            "cjk_noto",
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        ),
        (
            "cjk_noto_alt",
            "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
        ),
        ("cjk_wqy", "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc"),
        // --- CJK (macOS) ---
        ("cjk_mac_sc", "/System/Library/Fonts/PingFang.ttc"), // PingFang (Simp./Trad. Chinese)
        ("cjk_mac_jp", "/System/Library/Fonts/Hiragino Sans GB.ttc"),
        ("cjk_mac_kr", "/System/Library/Fonts/AppleSDGothicNeo.ttc"),
        // --- Mathematical Operators / misc symbols (U+2200..U+22FF and friends) ---
        // egui's bundled Ubuntu/Hack only cover scattered codepoints in this block —
        // notably not U+22EE VERTICAL ELLIPSIS "⋮", which we use for overflow menus.
        // Noto Sans Symbols 2 does *not* cover it either (math lives in Noto Sans
        // Math). Listed last so these broad-coverage faces only fill real gaps and
        // never preempt the emoji/CJK fonts above.
        (
            "math_noto",
            "/usr/share/fonts/truetype/noto/NotoSansMath-Regular.ttf",
        ),
        (
            "math_noto_alt",
            "/usr/share/fonts/noto/NotoSansMath-Regular.ttf",
        ),
        (
            "sym_dejavu",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        ),
        ("sym_dejavu_alt", "/usr/share/fonts/TTF/DejaVuSans.ttf"), // Arch/Fedora
        (
            "sym_freefont",
            "/usr/share/fonts/truetype/freefont/FreeSerif.ttf",
        ),
        ("sym_mac", "/System/Library/Fonts/Apple Symbols.ttf"),
        (
            "sym_mac_alt",
            "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
        ),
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

/// Upper bound for the raised `max_buffer_size`. Some drivers (Intel's Vulkan
/// ICD among them) advertise limits they cannot actually honour, and requesting
/// them crashes inside the driver; 2 GiB is far above any mesh we upload.
const MAX_BUFFER_SIZE_CAP: u64 = 2 << 30;

/// egui-wgpu's device setup, with three changes:
/// - `max_buffer_size` is raised from the 256 MiB WebGPU default (capped at
///   [`MAX_BUFFER_SIZE_CAP`]): a 3D iso-surface of a full-resolution series can
///   need a bigger vertex buffer than that.
/// - `max_texture_dimension_2d` is raised from egui-wgpu's fixed 8192 to what
///   the adapter supports (16384 on DX12). The window surface is a texture of
///   that limit: dragging the window onto a monitor with a higher scale factor
///   makes Windows resize it (`WM_DPICHANGED`) to its old logical size at the
///   new scale, which can briefly exceed 8192 px (8618×5047 was seen). egui-wgpu
///   configures the surface unclamped, and wgpu's validation error panics.
/// - On Windows, Vulkan is left out unless `WGPU_BACKEND` asks for it. Merely
///   enumerating Vulkan adapters loads every installed Vulkan driver, and buggy
///   ones (notably Intel's `iqvk64.dll`) crash the process even when DX12 would
///   have been picked.
fn wgpu_options() -> eframe::egui_wgpu::WgpuConfiguration {
    use eframe::egui_wgpu::{WgpuConfiguration, WgpuSetupCreateNew};
    use eframe::wgpu::Backends;

    let mut setup = WgpuSetupCreateNew::without_display_handle();
    if cfg!(windows) && Backends::from_env().is_none() {
        setup.instance_descriptor.backends = Backends::DX12 | Backends::GL;
    }
    let base_descriptor = setup.device_descriptor.clone();
    setup.device_descriptor = std::sync::Arc::new(move |adapter| {
        let mut descriptor = base_descriptor(adapter);
        let adapter_limits = adapter.limits();
        let limits = &mut descriptor.required_limits;
        let supported = adapter_limits.max_buffer_size.min(MAX_BUFFER_SIZE_CAP);
        limits.max_buffer_size = limits.max_buffer_size.max(supported);
        limits.max_texture_dimension_2d = limits
            .max_texture_dimension_2d
            .max(adapter_limits.max_texture_dimension_2d);
        log::info!(
            "[GPU] adapter {:?}: max_texture_dimension_2d={}",
            adapter.get_info(),
            limits.max_texture_dimension_2d
        );
        descriptor
    });
    WgpuConfiguration {
        wgpu_setup: setup.into(),
        ..Default::default()
    }
}

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();

    // Headless modes first (plan-75 §4.1): before the single-instance
    // hand-off, which would pass the arguments to a running GUI as paths,
    // before file logging under the config dir, and before any window or
    // GPU setup. A file named `rt2seg` still opens as `./rt2seg`.
    if args.first().map(String::as_str) == Some(cli::RT2SEG) {
        std::process::exit(cli::main(&args[1..]));
    }

    let startup_single_file = (args.len() == 1)
        .then_some(args.first().cloned().unwrap_or_default())
        .filter(|p| Path::new(p).is_file());
    let startup_diff_files =
        if args.len() == 2 && Path::new(&args[0]).is_file() && Path::new(&args[1]).is_file() {
            Some((args[0].clone(), args[1].clone()))
        } else {
            None
        };
    let startup_input = if startup_single_file.is_none() && startup_diff_files.is_none() {
        args.first().cloned()
    } else {
        None
    };
    let startup_paths = startup_single_file
        .as_ref()
        .map(|path| vec![PathBuf::from(path)])
        .or_else(|| {
            startup_diff_files
                .as_ref()
                .map(|(left, right)| vec![PathBuf::from(left), PathBuf::from(right)])
        });

    #[allow(unused_mut)]
    let mut ipc_rx: Option<std::sync::mpsc::Receiver<Vec<std::path::PathBuf>>> = None;
    #[allow(unused_mut)]
    let mut single_instance_guard: Option<single_instance::SingleInstanceGuard> = None;
    match single_instance::initialize(startup_paths.as_deref()) {
        #[cfg(windows)]
        Ok(single_instance::StartupMode::Primary(primary)) => {
            let (guard, receiver) = primary.into_parts();
            single_instance_guard = Some(guard);
            ipc_rx = Some(receiver);
        }
        #[cfg(windows)]
        Ok(single_instance::StartupMode::SecondaryHandled) => {
            return Ok(());
        }
        Ok(single_instance::StartupMode::SecondaryCanContinue) => {}
        Err(message) => {
            if startup_paths.is_some() {
                single_instance::show_handoff_error(&message);
                return Ok(());
            }
            log::warn!("[APP] single-instance setup unavailable: {message}");
        }
    }
    let settings = config::AppSettings::load_or_default();
    let logging = logging::init(settings.log_level, &settings.telemetry);
    // Prune stale log files off the hot path so startup is never delayed.
    std::thread::spawn(logging::clean_old_logs);
    // Before anything can emit; records Application Start in ATNA mode.
    audit::init(&settings.atna);

    let _single_instance_guard = single_instance_guard;

    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../icon/dicom_browser_logo.png"))
        .expect("Failed to load application icon");

    // Default: full browser
    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("DICOM Browser - NOT for Clinical Use")
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([900.0, 600.0])
            .with_icon(icon)
            .with_app_id("dicom-browser"),
        // The 3D info pane uses wgpu directly via egui_wgpu paint callbacks
        // (depth-tested mesh rendering); the rest of the app is renderer-agnostic.
        renderer: eframe::Renderer::Wgpu,
        wgpu_options: wgpu_options(),
        ..Default::default()
    };

    let result = eframe::run_native(
        "DICOM Browser",
        native_options,
        Box::new(move |cc| {
            let repaint = cc.egui_ctx.clone();
            audit::set_repaint(move || repaint.request_repaint());
            configure_fonts(&cc.egui_ctx);
            cc.egui_ctx.set_theme(egui::ThemePreference::Dark);
            cc.egui_ctx
                .set_visuals_of(egui::Theme::Dark, egui::Visuals::dark());
            // egui's default Ctrl+Q quit ignores an extra Alt, so Ctrl+Alt+Q —
            // `@` on a German layout — closed the window. Quit via File → Exit.
            cc.egui_ctx.options_mut(|o| o.quit_shortcuts.clear());
            if let Some(path) = startup_single_file.as_deref() {
                Ok(Box::new(app::DicomBrowserApp::new_with_options(
                    cc,
                    false,
                    false,
                    ipc_rx,
                    Some(path),
                    None,
                    true,
                )))
            } else if let Some((left, right)) = startup_diff_files.as_ref() {
                let mut app = app::DicomBrowserApp::new_with_options(
                    cc, false, false, ipc_rx, None, None, true,
                );
                app.open_startup_local_diff_files(left.clone().into(), right.clone().into());
                Ok(Box::new(app))
            } else if startup_input.is_some() {
                Ok(Box::new(app::DicomBrowserApp::new_with_options(
                    cc,
                    true,
                    false,
                    ipc_rx,
                    None,
                    startup_input.as_deref(),
                    true,
                )))
            } else {
                Ok(Box::new(app::DicomBrowserApp::new(cc, ipc_rx)))
            }
        }),
    );
    // An orderly exit: the window closed. A crash records no stop, which is
    // what a repository expects to see for one. Transfers still being
    // aggregated go first, so Stop is the last message.
    audit::flush_transfers();
    audit::emit(audit::AuditEvent::ApplicationActivity {
        start: false,
        note: None,
    });
    audit::shutdown(std::time::Duration::from_secs(3));
    // Flush the OTLP export last, so it carries the exit itself (plan-86
    // decision 10); bounded, so an unreachable collector cannot hold exit.
    logging.shutdown(std::time::Duration::from_secs(2));
    if RESTART_ON_EXIT.load(Ordering::Relaxed) {
        restart();
    }
    result
}

/// Starts this binary again with the same arguments.
fn restart() {
    let spawned = std::env::current_exe().and_then(|exe| {
        std::process::Command::new(exe)
            .args(std::env::args_os().skip(1))
            .spawn()
    });
    if let Err(e) = spawned {
        log::error!("[APP] could not restart: {e}");
    }
}
