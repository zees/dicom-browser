use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use simplelog::{
    ColorChoice, CombinedLogger, ConfigBuilder, LevelFilter, SharedLogger, TermLogger,
    TerminalMode, WriteLogger,
};

use crate::config::{LogLevel, log_dir};

/// Log files whose mtime is older than this are eligible for deletion.
const LOG_MAX_AGE_SECS: u64 = 28 * 24 * 60 * 60;
/// Safety net: always keep at least this many of the newest log files,
/// regardless of age, so a burst of launches never wipes the history.
const LOG_MIN_KEEP: usize = 20;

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
    // Errors from dependencies (wgpu, eframe, …) go to the same file. The
    // allow-filter above would drop them, and some are the only trace a
    // crash leaves: wgpu logs its validation error right before panicking.
    let deps_file = file.try_clone();
    let mut loggers: Vec<Box<dyn SharedLogger>> =
        vec![WriteLogger::new(level.to_level_filter(), file_cfg, file)];
    match deps_file {
        Ok(deps_file) => {
            let deps_cfg = ConfigBuilder::new()
                .set_time_format_rfc3339()
                .add_filter_ignore_str("dicom_browser")
                .build();
            loggers.push(WriteLogger::new(LevelFilter::Error, deps_cfg, deps_file));
        }
        Err(e) => eprintln!("[LOG] cannot share log file for dependency errors: {e}"),
    }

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
    install_panic_hook();

    log::info!(
        "DICOM Browser {} started — log: {}",
        env!("CARGO_PKG_VERSION"),
        log_path.display()
    );

    Some(log_path)
}

/// Route panics into the log file. Release builds use the Windows GUI
/// subsystem, so the default hook's stderr output goes nowhere and a crash
/// would otherwise leave no trace. The previous hook still runs afterwards.
fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let thread = thread.name().unwrap_or("<unnamed>");
        let message = info
            .payload()
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
            .unwrap_or("<non-string panic payload>");
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "<unknown location>".to_owned());
        let backtrace = std::backtrace::Backtrace::force_capture();
        log::error!("[PANIC] thread '{thread}' panicked at {location}: {message}\n{backtrace}");
        log::logger().flush();
        previous(info);
    }));
}

fn init_stderr_fallback(level: LogLevel) {
    let cfg = ConfigBuilder::new().set_time_format_rfc3339().build();
    let _ = CombinedLogger::init(vec![TermLogger::new(
        level.to_level_filter(),
        cfg,
        TerminalMode::Stderr,
        ColorChoice::Auto,
    )]);
}

/// Best-effort cleanup of stale log files. Deletes `.log` files older than
/// [`LOG_MAX_AGE_SECS`] while always retaining the newest [`LOG_MIN_KEEP`]
/// files as a safety net. Errors are logged and never propagated; intended to
/// be called from a detached background thread so it never delays startup.
pub fn clean_old_logs() {
    let dir = log_dir();
    let entries = match fs::read_dir(&dir) {
        Ok(e) => e,
        Err(e) => {
            log::warn!("[LOG] cannot read log dir {}: {e}", dir.display());
            return;
        }
    };

    let mut files: Vec<(PathBuf, SystemTime)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("log") {
            continue;
        }
        match entry.metadata().and_then(|m| m.modified()) {
            Ok(mtime) => files.push((path, mtime)),
            Err(e) => log::warn!("[LOG] cannot stat {}: {e}", path.display()),
        }
    }

    for path in select_logs_to_delete(
        &mut files,
        SystemTime::now(),
        LOG_MIN_KEEP,
        LOG_MAX_AGE_SECS,
    ) {
        match fs::remove_file(&path) {
            Ok(()) => log::info!("[LOG] removed stale log {}", path.display()),
            Err(e) => log::warn!("[LOG] cannot remove {}: {e}", path.display()),
        }
    }
}

/// Pure selection logic (no filesystem side effects) so it can be unit tested.
///
/// Given `files` as `(path, mtime)` pairs, returns the paths that should be
/// deleted: sorts newest-first, keeps the newest `min_keep`, and from the rest
/// deletes every file older than `max_age_secs`.
fn select_logs_to_delete(
    files: &mut [(PathBuf, SystemTime)],
    now: SystemTime,
    min_keep: usize,
    max_age_secs: u64,
) -> Vec<PathBuf> {
    // Newest first.
    files.sort_by_key(|(_, mtime)| std::cmp::Reverse(*mtime));
    let max_age = Duration::from_secs(max_age_secs);
    files
        .iter()
        .skip(min_keep)
        .filter(|(_, mtime)| {
            now.duration_since(*mtime)
                .map(|age| age > max_age)
                .unwrap_or(false)
        })
        .map(|(path, _)| path.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ago(now: SystemTime, secs: u64) -> SystemTime {
        now - Duration::from_secs(secs)
    }

    #[test]
    fn keeps_newest_min_keep_regardless_of_age() {
        let now = SystemTime::now();
        let very_old = LOG_MAX_AGE_SECS + 1000;
        // 3 files, all ancient, but min_keep = 5 -> nothing deleted.
        let mut files: Vec<(PathBuf, SystemTime)> = (0..3)
            .map(|i| (PathBuf::from(format!("{i}.log")), ago(now, very_old + i)))
            .collect();
        let del = select_logs_to_delete(&mut files, now, 5, LOG_MAX_AGE_SECS);
        assert!(del.is_empty());
    }

    #[test]
    fn deletes_old_beyond_min_keep_but_spares_recent() {
        let now = SystemTime::now();
        let old = LOG_MAX_AGE_SECS + 1000;
        let recent = 60; // 1 minute old
        // newest -> oldest: two recent, then three old. min_keep = 2.
        let mut files = vec![
            (PathBuf::from("recent_a.log"), ago(now, recent)),
            (PathBuf::from("recent_b.log"), ago(now, recent + 1)),
            (PathBuf::from("old_a.log"), ago(now, old)),
            (PathBuf::from("old_b.log"), ago(now, old + 1)),
            (PathBuf::from("old_c.log"), ago(now, old + 2)),
        ];
        let del = select_logs_to_delete(&mut files, now, 2, LOG_MAX_AGE_SECS);
        assert_eq!(del.len(), 3);
        assert!(del.iter().all(|p| p.to_str().unwrap().starts_with("old_")));
    }

    #[test]
    fn spares_recent_files_beyond_min_keep() {
        let now = SystemTime::now();
        // 10 recent files, min_keep = 2 -> none deleted because none are old.
        let mut files: Vec<(PathBuf, SystemTime)> = (0..10)
            .map(|i| (PathBuf::from(format!("{i}.log")), ago(now, 100 + i)))
            .collect();
        let del = select_logs_to_delete(&mut files, now, 2, LOG_MAX_AGE_SECS);
        assert!(del.is_empty());
    }
}
