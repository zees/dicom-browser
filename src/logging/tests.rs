use std::sync::{Arc, Mutex};

use tracing_subscriber::layer::SubscriberExt;

use super::*;

/// A writer several events share and the test reads back.
#[derive(Clone, Default)]
struct Sink(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Sink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// What the file layer writes while `emit` runs, with the configured level
/// at Info and `rust_log` as the `RUST_LOG` value. Scoped to this thread, so
/// tests do not see each other's events or the global subscriber.
fn file_output(rust_log: Option<&str>, emit: impl FnOnce()) -> String {
    let sink = Sink::default();
    let writer = sink.clone();
    let (layer, _) = file_layer(move || writer.clone(), LevelFilter::INFO, rust_log);
    tracing::subscriber::with_default(tracing_subscriber::registry().with(layer), emit);
    String::from_utf8_lossy(&sink.0.lock().unwrap()).into_owned()
}

/// Whether one `log` record with `target`/`level` reaches the file, sent
/// through a `LogTracer` the way every `log::` call is after `init`.
fn log_record_written(target: &str, level: log::Level) -> bool {
    let tracer = tracing_log::LogTracer::new();
    file_output(None, || {
        log::Log::log(
            &tracer,
            &log::Record::builder()
                .target(target)
                .level(level)
                .args(format_args!("MARKER"))
                .build(),
        );
    })
    .contains("MARKER")
}

#[test]
fn the_file_takes_each_target_at_its_level() {
    use log::Level::*;
    // This workspace: the configured level (Info). These were dropped below
    // Error before plan-86 for the two crates.
    for t in ["dicom_browser::app", "dicom_trace::store", "phantom::ct"] {
        assert!(log_record_written(t, Info), "{t} info");
        assert!(!log_record_written(t, Debug), "{t} debug");
    }
    // dicom-rs: Warn, not only Error.
    assert!(log_record_written("dicom_ul::association::client", Warn));
    assert!(log_record_written("dicom_ul::association::client", Error));
    assert!(!log_record_written("dicom_pixeldata", Info));
    // Other dependencies: Error only.
    assert!(log_record_written("wgpu_core::device", Error));
    assert!(!log_record_written("wgpu_core::device", Warn));
}

#[test]
fn tracing_events_are_filtered_like_log_records() {
    let out = file_output(None, || {
        tracing::warn!(target: "dicom_ul::association", "UL-WARN");
        tracing::debug!(target: "dicom_ul::association", "UL-DEBUG");
        tracing::info!(target: "dicom_browser::app", "APP-INFO");
    });
    assert!(out.contains("UL-WARN"));
    assert!(!out.contains("UL-DEBUG"));
    assert!(out.contains("APP-INFO"));
}

#[test]
fn rust_log_replaces_the_file_filter() {
    let out = file_output(Some("dicom_ul=debug"), || {
        tracing::debug!(target: "dicom_ul::association", "UL-DEBUG");
        // Not named in RUST_LOG: off, as with any `EnvFilter`.
        tracing::info!(target: "dicom_browser::app", "APP-INFO");
    });
    assert!(out.contains("UL-DEBUG"));
    assert!(!out.contains("APP-INFO"));

    // A value that does not parse falls back to the configured level.
    let sink = Sink::default();
    let writer = sink.clone();
    let (_, rejected) = file_layer::<tracing_subscriber::Registry, _>(
        move || writer.clone(),
        LevelFilter::INFO,
        Some("dicom_ul=loud"),
    );
    assert!(rejected);
}

#[test]
fn lines_carry_level_target_and_span_context() {
    let out = file_output(None, || {
        let _task =
            tracing::info_span!(target: "dicom_browser::app", "task", kind = "series").entered();
        tracing::info!(target: "dicom_browser::app", "LOADED");
    });
    let line = out.lines().find(|l| l.contains("LOADED")).expect("written");
    assert!(line.contains("INFO"), "{line}");
    assert!(line.contains("task{kind=\"series\"}"), "{line}");
    assert!(line.contains("dicom_browser::app"), "{line}");
    assert!(
        !line.contains('\x1b'),
        "no colour codes in the file: {line}"
    );
}

#[test]
fn lines_start_with_local_time_and_its_offset() {
    let out = file_output(None, || {
        tracing::info!(target: "dicom_browser::app", "STAMPED");
    });
    let line = out
        .lines()
        .find(|l| l.contains("STAMPED"))
        .expect("written");
    let stamp = line.split_whitespace().next().expect("a timestamp");
    let parsed = chrono::DateTime::parse_from_rfc3339(stamp).expect(stamp);
    let local_offset = chrono::Local::now().offset().local_minus_utc();
    assert_eq!(parsed.offset().local_minus_utc(), local_offset, "{line}");
}

#[test]
fn the_cli_drops_other_dependencies() {
    let f = filter::cli(LevelFilter::DEBUG);
    let enabled = |target: &str, level| f.would_enable(target, &level);
    assert!(enabled("dicom_browser::cli", tracing::Level::DEBUG));
    assert!(enabled("dicom_ul::pdu", tracing::Level::WARN));
    assert!(!enabled("dicom_ul::pdu", tracing::Level::INFO));
    assert!(!enabled("wgpu_core", tracing::Level::ERROR));
}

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
