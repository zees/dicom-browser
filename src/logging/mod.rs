//! Diagnostics logging (plan-86): `tracing` is the bus, and the `log` records
//! of the app and its dependencies reach it through `LogTracer`, which
//! `try_init` installs. Each sink has its own filter ([`filter`]).

mod context;
mod filter;
pub mod otlp;

pub use context::TraceContext;

use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use tracing::level_filters::LevelFilter;
use tracing::{Subscriber, error, info, warn};
#[cfg(feature = "otlp")]
use tracing_subscriber::Registry;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer, fmt};

use crate::config::{LogLevel, TelemetrySettings, log_dir};

/// Log files whose mtime is older than this are eligible for deletion.
const LOG_MAX_AGE_SECS: u64 = 28 * 24 * 60 * 60;
/// Safety net: always keep at least this many of the newest log files,
/// regardless of age, so a burst of launches never wipes the history.
const LOG_MIN_KEEP: usize = 20;

type BoxedLayer<S> = Box<dyn Layer<S> + Send + Sync + 'static>;

/// Local wall-clock time with its UTC offset, RFC 3339 with microseconds
/// (`2026-12-17T14:03:07.123456+01:00`): readable next to the user's clock,
/// and still unambiguous across a DST change or when a log is shared.
struct LocalTime;

impl fmt::time::FormatTime for LocalTime {
    fn format_time(&self, w: &mut fmt::format::Writer<'_>) -> std::fmt::Result {
        write!(
            w,
            "{}",
            chrono::Local::now().format("%Y-%m-%dT%H:%M:%S%.6f%:z")
        )
    }
}

/// The session-file layer: plain text (RFC 3339 local time, level, span
/// context, target, message), written line by line without buffering so the
/// last lines before a crash are on disk (plan-86 decision 2).
///
/// `rust_log`, when it parses, replaces the default filter (decision 3): a
/// developer or a support session can start the app with
/// `RUST_LOG=dicom_ul=debug`. Returns whether it was rejected.
fn file_layer<S, W>(writer: W, level: LevelFilter, rust_log: Option<&str>) -> (BoxedLayer<S>, bool)
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    W: for<'w> MakeWriter<'w> + Send + Sync + 'static,
{
    let layer = fmt::layer()
        .with_writer(writer)
        .with_ansi(false)
        .with_timer(LocalTime);
    match rust_log.map(EnvFilter::try_new) {
        Some(Ok(env)) => (layer.with_filter(env).boxed(), false),
        rejected => (
            layer.with_filter(filter::file(level)).boxed(),
            rejected.is_some(),
        ),
    }
}

/// What [`init`] set up. Keep it for the process lifetime and call
/// [`shutdown`](Self::shutdown) at exit.
pub struct LoggingHandle {
    /// This session's log file; `None` when logging fell back to stderr.
    #[allow(dead_code)]
    pub log_path: Option<PathBuf>,
    #[cfg(feature = "otlp")]
    otel: Option<otlp::OtelProviders>,
}

impl LoggingHandle {
    fn without_export(log_path: Option<PathBuf>) -> Self {
        Self {
            log_path,
            #[cfg(feature = "otlp")]
            otel: None,
        }
    }

    /// Flush and stop the OTLP export within `timeout` (plan-86 decision 10).
    /// The file needs nothing: it is unbuffered.
    pub fn shutdown(&self, timeout: Duration) {
        #[cfg(feature = "otlp")]
        if let Some(otel) = &self.otel {
            otel.shutdown(timeout);
        }
        #[cfg(not(feature = "otlp"))]
        let _ = timeout;
    }
}

/// The OTLP layers for `telemetry`, or why there are none. `Ok(None)` when no
/// export is configured.
#[cfg(feature = "otlp")]
type OtelSetup = Result<Option<(otlp::OtelProviders, Vec<BoxedLayer<Registry>>)>, String>;

#[cfg(feature = "otlp")]
fn otel_setup(telemetry: &TelemetrySettings) -> OtelSetup {
    if !telemetry.is_active() {
        return Ok(None);
    }
    otlp::layers::<Registry>(telemetry).map(Some)
}

/// Initialise the global subscriber. Call once before `eframe::run_native`.
///
/// Creates `{config_dir}/logs/` and opens a timestamped log file for this
/// session; its path is in the handle. Falls back to stderr-only logging on
/// any I/O error. With a collector configured in `telemetry`, logs and spans
/// are also exported over OTLP (plan-86 step 3).
pub fn init(level: LogLevel, telemetry: &TelemetrySettings) -> LoggingHandle {
    let dir = log_dir();
    let _ = fs::create_dir_all(&dir);

    let timestamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S").to_string();
    let log_path = dir.join(format!("{timestamp}.log"));

    let file = match fs::File::create(&log_path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("[LOG] cannot create log file {}: {e}", log_path.display());
            init_stderr_fallback(level);
            return LoggingHandle::without_export(None);
        }
    };

    let rust_log = std::env::var("RUST_LOG")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let (file, rust_log_rejected) = file_layer(
        Mutex::new(file),
        level.to_level_filter(),
        rust_log.as_deref(),
    );
    let mut layers = vec![file];
    // In debug builds also echo Warn+ to stderr so issues are visible in the
    // terminal without having to tail the log file.
    if cfg!(debug_assertions) {
        layers.push(
            fmt::layer()
                .with_writer(std::io::stderr)
                .without_time()
                .with_filter(LevelFilter::WARN)
                .boxed(),
        );
    }
    #[cfg(feature = "otlp")]
    let (otel, otel_problem) = match otel_setup(telemetry) {
        Ok(Some((providers, otel_layers))) => {
            layers.extend(otel_layers);
            (Some(providers), None)
        }
        Ok(None) => (None, None),
        Err(e) => (None, Some(e)),
    };
    if let Err(e) = tracing_subscriber::registry().with(layers).try_init() {
        eprintln!("[LOG] cannot install the logger: {e}");
        return LoggingHandle::without_export(None);
    }
    install_panic_hook();

    info!(
        "DICOM Browser {} started — log: {}",
        env!("CARGO_PKG_VERSION"),
        log_path.display()
    );
    if rust_log_rejected {
        warn!(
            "[LOG] RUST_LOG={:?} is not a valid filter; using the configured level",
            rust_log.unwrap_or_default()
        );
    }
    log_export_state(telemetry, {
        #[cfg(feature = "otlp")]
        {
            otel_problem
        }
        #[cfg(not(feature = "otlp"))]
        {
            None
        }
    });

    LoggingHandle {
        log_path: Some(log_path),
        #[cfg(feature = "otlp")]
        otel,
    }
}

/// One line on what the OTLP export does this session. The endpoint is a
/// site URL, not personal data.
fn log_export_state(telemetry: &TelemetrySettings, problem: Option<String>) {
    let Some(endpoint) = telemetry.endpoint().filter(|_| telemetry.is_active()) else {
        return;
    };
    if !cfg!(feature = "otlp") {
        warn!("[OTLP] this build has no OTLP export; the [telemetry] settings are ignored");
    } else if let Some(problem) = problem {
        warn!("[OTLP] export to {endpoint} not started: {problem}");
    } else {
        let signals = match (telemetry.export_logs, telemetry.export_traces) {
            (true, true) => "logs and spans",
            (true, false) => "logs",
            _ => "spans",
        };
        info!(
            "[OTLP] exporting {signals} at level {} to {endpoint}",
            telemetry.level.label()
        );
    }
}

/// Route panics into the log file. Release builds use the Windows GUI
/// subsystem, so the default hook's stderr output goes nowhere and a crash
/// would otherwise leave no trace. The previous hook still runs afterwards.
/// The file layer is unbuffered, so nothing needs flushing.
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
        error!("[PANIC] thread '{thread}' panicked at {location}: {message}\n{backtrace}");
        previous(info);
    }));
}

/// Logger for the command-line modes: stderr only, this workspace's targets at
/// Debug with `verbose` and Warn without, dicom-rs at Warn, everything else
/// dropped.
pub fn init_cli(verbose: bool) {
    let level = if verbose {
        LevelFilter::DEBUG
    } else {
        LevelFilter::WARN
    };
    let _ = tracing_subscriber::registry()
        .with(
            fmt::layer()
                .with_writer(std::io::stderr)
                .with_ansi(false)
                .with_timer(LocalTime)
                .with_filter(filter::cli(level)),
        )
        .try_init();
}

fn init_stderr_fallback(level: LogLevel) {
    let _ = tracing_subscriber::registry()
        .with(
            fmt::layer()
                .with_writer(std::io::stderr)
                .with_timer(LocalTime)
                .with_filter(filter::file(level.to_level_filter())),
        )
        .try_init();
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
            warn!("[LOG] cannot read log dir {}: {e}", dir.display());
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
            Err(e) => warn!("[LOG] cannot stat {}: {e}", path.display()),
        }
    }

    for path in select_logs_to_delete(
        &mut files,
        SystemTime::now(),
        LOG_MIN_KEEP,
        LOG_MAX_AGE_SECS,
    ) {
        match fs::remove_file(&path) {
            Ok(()) => info!("[LOG] removed stale log {}", path.display()),
            Err(e) => warn!("[LOG] cannot remove {}: {e}", path.display()),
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
mod tests;
