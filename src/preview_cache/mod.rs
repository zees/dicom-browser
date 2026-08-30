//! Cross-backend cache of series preview thumbnails.
//!
//! This store sits *above* the [`DicomBackend`](crate::backend::DicomBackend)
//! trait, not inside any implementation of it: the Series Overview worker asks
//! whichever backend a browser tab holds for a series list and one instance,
//! then files the resulting thumbnail here under an `archive_key` that says
//! which connection it came from. A filesystem connection is one more
//! `archive_key` among others — this has nothing to do with, and no dependency
//! on, the filesystem backend's own `filesystem_cache.db` index.
//!
//! **Only the thumbnail is authoritative here.** Series metadata is re-queried
//! from the archive on every open (one series-level query per study, which is
//! cheap); the metadata columns below exist so cached rows can be painted
//! *before* that query returns, and are overwritten by it the moment it lands.
//!
//! See `src/doc/plan-31-series-overview.md`.

mod maintenance;
mod read;
mod schema;
mod write;

use std::path::PathBuf;

use crate::config::{Connection, config_dir};

pub use maintenance::CacheStats;

/// Generation of the thumbnail renderer. Bump this whenever
/// `app::series_overview::thumb` changes how pixels are turned into a PNG —
/// every stored thumbnail with a different generation is ignored on read and
/// swept by [`PreviewCache::prune`].
pub const THUMB_GEN: i64 = 1;

/// What the cache holds for one series.
#[derive(Debug, Clone, PartialEq)]
pub enum CachedThumb {
    /// A rendered PNG.
    Ok { png: Vec<u8>, w: u32, h: u32 },
    /// This series has no renderable pixel data — a non-image modality, or an
    /// instance that decoded to nothing. Cached so it is never retried.
    None,
    /// Retrieval or decode failed. Cached (with the message, for the tooltip)
    /// so a broken series does not re-fetch on every open; the user can force a
    /// retry by clearing the cache.
    Error(String),
}

impl CachedThumb {
    fn state_str(&self) -> &'static str {
        match self {
            CachedThumb::Ok { .. } => "ok",
            CachedThumb::None => "none",
            CachedThumb::Error(_) => "error",
        }
    }
}

/// One cached row: the thumbnail plus enough denormalised metadata to paint a
/// card before the live series query returns.
#[derive(Debug, Clone, PartialEq)]
pub struct CachedPreview {
    pub series_instance_uid: String,
    pub study_instance_uid: String,
    pub patient_id: String,
    pub modality: String,
    pub series_number: String,
    pub series_description: String,
    pub series_date: String,
    pub series_time: String,
    pub study_date: String,
    pub study_description: String,
    /// Instance count the thumbnail was built from. A live count that differs
    /// invalidates the thumbnail: the series grew, so "the middle" moved.
    /// `None` when the count was not known at build time (never invalidates).
    pub instance_count: Option<usize>,
    /// Which instance and frame the thumbnail came from — shown in the card's
    /// tooltip and useful when diagnosing an odd-looking preview.
    pub thumb_sop_uid: String,
    pub thumb_frame: u32,
    pub thumb: CachedThumb,
}

impl CachedPreview {
    /// Whether this cached thumbnail may be used given the instance count the
    /// live series query reports.
    ///
    /// Unknown counts on either side never invalidate: a backend that cannot
    /// report a count must not cause a permanent refetch loop.
    pub fn matches_live_count(&self, live_count: Option<usize>) -> bool {
        match (self.instance_count, live_count) {
            (Some(cached), Some(live)) => cached == live,
            _ => true,
        }
    }
}

/// Stable identity of a connection, used to scope cached thumbnails.
///
/// Keyed per archive rather than by SeriesInstanceUID alone because
/// anonymisers do reuse UIDs across datasets — two archives may legitimately
/// hold different pixel data under the same series UID.
///
/// Normalisation matters: two spellings of the same server must not split the
/// cache, so the address is lowercased and stripped of a trailing slash.
pub fn archive_key(connection: &Connection) -> String {
    fn norm(address: &str) -> String {
        address.trim().trim_end_matches('/').to_lowercase()
    }
    match connection {
        Connection::Dimse(c) => format!("dimse:{}", norm(&c.address)),
        Connection::DicomWeb(c) => format!("web:{}", norm(&c.address)),
        Connection::Fhir(c) => format!("fhir:{}", norm(&c.address)),
        // Filesystem roots are compared as paths: canonicalise when the root
        // still exists so `/data/dicom` and `/data/./dicom` share a key, and
        // fall back to the raw string when it does not.
        Connection::FileSystem(c) => {
            let raw = c.address.trim();
            let canonical = std::fs::canonicalize(raw)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| raw.to_owned());
            #[cfg(windows)]
            let canonical = canonical.to_lowercase();
            format!("fs:{}", canonical.trim_end_matches(['/', '\\']))
        }
    }
}

/// Handle to the preview cache. Cheap to clone; every operation opens its own
/// SQLite connection, matching the filesystem backend's open-per-call model.
///
/// Every operation is best-effort: a broken or unwritable cache degrades to
/// "fetch everything, keep nothing" and is logged, never surfaced as an error
/// that blocks the view.
#[derive(Debug, Clone)]
pub struct PreviewCache {
    db_path: PathBuf,
}

impl PreviewCache {
    /// The cache in the app config directory.
    pub fn open_default() -> Self {
        Self {
            db_path: config_dir().join("series_preview.db"),
        }
    }

    /// A cache at an explicit path — used by tests.
    #[cfg(test)]
    pub fn at(db_path: PathBuf) -> Self {
        Self { db_path }
    }

    /// Where the cache lives on disk; shown in Settings.
    pub fn path(&self) -> &std::path::Path {
        &self.db_path
    }
}
