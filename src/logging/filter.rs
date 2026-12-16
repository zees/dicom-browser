//! Per-sink target filters (plan-86 decision 3).
//!
//! A `Targets` directive matches by target prefix and the longest matching
//! directive wins, so `dicom_browser` overrides `dicom_` for the app's own
//! records.

use tracing::level_filters::LevelFilter;
use tracing_subscriber::filter::Targets;

/// Log targets of this workspace: the app and its crates. Logged at the
/// configured level.
const OWN_TARGETS: [&str; 3] = ["dicom_browser", "dicom_trace", "phantom"];
/// Target prefix of the dicom-rs crates (`dicom_ul`, `dicom_object`, …). They
/// get Warn rather than the Error other dependencies get: their warnings
/// (association, TLS, parsing) explain failures the app itself only sees as an
/// error string.
const DICOM_RS_PREFIX: &str = "dicom_";
const DICOM_RS_LEVEL: LevelFilter = LevelFilter::WARN;

/// This workspace at `own`, dicom-rs at Warn, every other target at `others`.
fn routes(own: LevelFilter, others: LevelFilter) -> Targets {
    let t = Targets::new()
        .with_default(others)
        .with_target(DICOM_RS_PREFIX, DICOM_RS_LEVEL);
    OWN_TARGETS
        .into_iter()
        .fold(t, |t, name| t.with_target(name, own))
}

/// The session file: other dependencies at Error. Some of those errors are the
/// only trace a crash leaves (wgpu logs its validation error right before
/// panicking).
pub(super) fn file(level: LevelFilter) -> Targets {
    routes(level, LevelFilter::ERROR)
}

/// The command-line modes: other dependencies dropped.
pub(super) fn cli(level: LevelFilter) -> Targets {
    routes(level, LevelFilter::OFF)
}
