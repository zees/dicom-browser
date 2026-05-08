use std::fs;

use simplelog::{
    CombinedLogger, ConfigBuilder, LevelFilter, SharedLogger,
    TermLogger, TerminalMode, ColorChoice, WriteLogger,
};

use crate::config::{log_dir, LogLevel};

/// Initialise the global logger. Call once before `eframe::run_native`.
///
/// Creates `{config_dir}/logs/` and opens a timestamped log file for this
/// session. Returns the path on success so the Settings dialog can display it.
/// Falls back to stderr-only logging on any I/O error.
pub fn init(level: LogLevel) -> Option<std::path::PathBuf> {
    let dir = log_dir();
    let _ = fs::create_dir_all(&dir);

    let timestamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S").to_string();
    let log_path = dir.join(format!("{timestamp}.log"));

    let file = match fs::File::create(&log_path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("[LOG] cannot create log file {}: {e}", log_path.display());
            init_stderr_fallback(level);
            return None;
        }
    };

    let file_cfg = ConfigBuilder::new()
        .set_time_format_rfc3339()
        .add_filter_allow_str("dicom_browser")
        .build();
    let mut loggers: Vec<Box<dyn SharedLogger>> =
        vec![WriteLogger::new(level.to_level_filter(), file_cfg, file)];

    // In debug builds also echo Warn+ to stderr so issues are visible in the
    // terminal without having to tail the log file.
    if cfg!(debug_assertions) {
        let term_cfg = ConfigBuilder::new()
            .set_time_level(LevelFilter::Off)
            .build();
        loggers.push(TermLogger::new(
            LevelFilter::Warn,
            term_cfg,
            TerminalMode::Stderr,
            ColorChoice::Auto,
        ));
    }

    if CombinedLogger::init(loggers).is_err() {
        return None;
    }

    log::info!(
        "DICOM Browser {} started — log: {}",
        env!("CARGO_PKG_VERSION"),
        log_path.display()
    );

    Some(log_path)
}

fn init_stderr_fallback(level: LogLevel) {
    let cfg = ConfigBuilder::new().set_time_format_rfc3339().build();
    let _ = CombinedLogger::init(vec![
        TermLogger::new(level.to_level_filter(), cfg, TerminalMode::Stderr, ColorChoice::Auto),
    ]);
}
