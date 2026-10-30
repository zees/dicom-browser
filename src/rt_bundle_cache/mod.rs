//! Cross-backend cache of RT discovery metadata (plan-37).
//!
//! The RT sweep has to read a handful of header attributes out of every
//! RTPLAN, RTSTRUCT and RTDOSE in scope. The stop tags the worker passes bound
//! *parsing*, not *transfer*: `DicomBackend::get_instance_object_until`'s
//! default implementation reads the whole object because DIMSE always sends
//! the whole object. So a scope with a few plans and per-beam doses moves
//! hundreds of megabytes of contour and dose-grid payload across the wire on
//! every open, to produce a few kilobytes of metadata. That is what this
//! caches.
//!
//! **The ingredients are cached, never the grouping.** Rows here are the
//! per-instance [`RtPlanInfo`] / [`RtStructInfo`] / [`RtDoseInfo`] values the
//! worker extracts; the bundle list is re-derived from scratch on every open by
//! [`model::assemble_bundles`](crate::model::assemble_bundles), over
//! `cached ∪ newly-fetched`. That is what makes a plan appearing for a known
//! structure set, a dose acquiring a plan, or a plan being deleted all come out
//! right without any incremental patching.
//!
//! **Rows are bound to the archive**, keyed `(archive_key, sop_uid)` — see
//! [`crate::sqlite_cache::archive_key`]. A row is also a retrieval address, and
//! those coordinates only mean anything inside the archive they were read from.
//!
//! **Query verdicts** (plan-57) live here too: per archive and RT kind, whether
//! the archive's instance-level query answers matched a real header read. They
//! decide whether the sweep resolves new objects by query or retrieves them;
//! see `app::rt_bundle_worker::query`. Rescan and the connection dialog's
//! Re-check forget them.
//!
//! This store sits above the `DicomBackend` trait and has nothing to do with
//! the filesystem backend's own `filesystem_cache.db` index. Every operation is
//! best-effort: a broken cache degrades to today's behaviour — fetch
//! everything, keep nothing — and is logged, never surfaced as an error.

mod maintenance;
mod query_caps;
mod read;
mod schema;
#[cfg(test)]
mod tests;
mod write;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use crate::config::config_dir;
use crate::model::{KosInfo, RtDoseInfo, RtObjectDetail, RtPlanInfo, RtStructInfo};

pub use maintenance::RtCacheStats;
pub use query_caps::QueryVerdict;

/// Generation of the extraction logic. Bump this whenever the worker changes
/// *which* attributes it reads out of an RT object or how it derives a field
/// (a new `RtDoseInfo` column, a changed `dose_extent_mm`, …) — every stored
/// row of a different generation is ignored on read and swept by
/// [`RtBundleCache::prune`].
///
/// 2: RTSTRUCT rows carry their referenced images (`ref_images`).
/// 3: RT Ion Plans count their Ion Beam Sequence in `num_beams`.
/// 4: RTPLAN rows carry their beams' referenced images (`ref_images`).
/// 5: RTPLAN rows count treatment beams from the fraction groups
///    (`num_tx_beams`) and carry no image references (plan-57).
/// 6: RTDOSE rows read the Referenced Beam Number through Referenced Fraction
///    Group Sequence (300C,0020), not (300C,0022) — the Group *Number* — which
///    left every beam dose without its beam.
/// 7: RTDOSE rows carry their grid size (`grid`) and Dose Units (plan-72).
///
/// Plan-73 added dose Parametric Maps (`rt_dose.encoding`, `content_label`)
/// and Key Object Selections (`rt_kos`) without a bump: neither was scanned
/// before, so every older row is still exactly right.
pub const RT_SCAN_GEN: i64 = 7;

/// Generation of the preview renderer. Bump whenever
/// `app::rt_bundle_worker::preview` changes what it draws — stored previews of
/// another generation are ignored on read and swept by
/// [`RtBundleCache::prune`]. Separate from [`RT_SCAN_GEN`] so re-rendering the
/// previews does not force a re-scan of the metadata, or the other way round.
pub const RT_PREVIEW_GEN: i64 = 1;

/// Generation of the plan / structure set details (plan-72). Bump whenever
/// `model::rt_bundle_detail` or its builders change — stored details of
/// another generation are ignored on read and swept by
/// [`RtBundleCache::prune`], and the bundle sweep's background pass collects
/// them again without re-scanning metadata or re-rendering previews.
pub const RT_DETAIL_GEN: i64 = 1;

/// Upper bound on stored details, evicted least-recently-used first. A few KB
/// of JSON each.
pub const DEFAULT_MAX_DETAILS: u64 = 20_000;

/// Upper bound on stored previews, evicted least-recently-used first. Unlike
/// the metadata rows these are blobs (~5-15 KB each), so the cap is a size
/// target: 4000 previews is on the order of 40 MB.
pub const DEFAULT_MAX_PREVIEWS: u64 = 4_000;

/// Rows unseen by any live query for this long are deleted by `prune`.
///
/// Absence from a live query is *not* proof an object is gone — a narrower
/// credential, or a scope that simply was not opened, looks identical. So
/// staleness is a slow, time-based sweep rather than an immediate delete.
pub const DEFAULT_MAX_UNSEEN_DAYS: u64 = 30;

/// Upper bound on rows kept, enforced least-recently-used first. Rows are tiny
/// (no blobs), so this is generous — it exists to stop unbounded growth, not to
/// hit a size target the way the thumbnail cache does.
pub const DEFAULT_MAX_ROWS: u64 = 200_000;

/// The contents of one plan or structure set, as stored for the bundle tree.
#[derive(Debug, Clone)]
pub struct DetailRow {
    pub sop_uid: String,
    pub study_uid: String,
    pub detail: Arc<RtObjectDetail>,
}

/// Which of the RT tables a row belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RtKind {
    Plan,
    Struct,
    /// RT Doses and dose Parametric Maps (plan-73) alike.
    Dose,
    /// Key Object Selections (plan-73).
    Kos,
}

impl RtKind {
    /// The kinds an archive's instance query may resolve (plan-57), each with
    /// a verdict. Key Object Selections and Parametric Maps are always
    /// retrieved.
    pub const ALL: [RtKind; 3] = [RtKind::Plan, RtKind::Struct, RtKind::Dose];

    fn table(self) -> &'static str {
        match self {
            RtKind::Plan => "rt_plan",
            RtKind::Struct => "rt_struct",
            RtKind::Dose => "rt_dose",
            RtKind::Kos => "rt_kos",
        }
    }

    /// Short name for log lines, the settings dialog and the verdict table.
    pub fn name(self) -> &'static str {
        match self {
            RtKind::Plan => "plan",
            RtKind::Struct => "struct",
            RtKind::Dose => "dose",
            RtKind::Kos => "kos",
        }
    }
}

/// A rendered bundle preview, keyed by the SOP Instance UID of the object it
/// was rendered from — the RTDOSE for a bundle that has one, otherwise the
/// RTSTRUCT.
///
/// The PNG is stored rather than the pixels it came from: the dose grid and
/// contours it was rendered from are megabytes, and the sweep that had them in
/// hand is the only place they are free.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewBlob {
    pub sop_uid: String,
    pub study_uid: String,
    pub png: Vec<u8>,
    pub w: u32,
    pub h: u32,
}

impl PreviewBlob {
    /// A row recording that this object arrived but cannot be drawn (e.g. a
    /// compressed dose grid), so it is not fetched again just to fail again.
    /// Dropped with the other previews on Rescan or a renderer generation bump.
    pub fn unrenderable(sop_uid: &str, study_uid: &str) -> Self {
        Self {
            sop_uid: sop_uid.to_owned(),
            study_uid: study_uid.to_owned(),
            png: Vec::new(),
            w: 0,
            h: 0,
        }
    }

    /// Whether this row is an [`unrenderable`](Self::unrenderable) marker
    /// rather than an image.
    pub fn is_unrenderable_marker(&self) -> bool {
        self.png.is_empty()
    }
}

/// A retrieval that failed, remembered so it is not paid for again.
///
/// The series UID is kept because the diff needs it: a cached row is only
/// treated as absent when the query over *its* series actually succeeded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedScan {
    pub series_uid: String,
    pub message: String,
}

/// Everything the cache holds for one scope.
///
/// `failed` carries the SOP UIDs whose retrieval failed last time. They count
/// as *hits* in the diff: a heavy retrieval that fails is as expensive as one
/// that succeeds, so it is not retried until the user rescans.
#[derive(Debug, Default, Clone)]
pub struct CachedRtScope {
    pub plans: HashMap<String, RtPlanInfo>,
    pub structs: HashMap<String, RtStructInfo>,
    pub doses: HashMap<String, RtDoseInfo>,
    pub kos: HashMap<String, KosInfo>,
    pub failed: HashMap<String, FailedScan>,
}

impl CachedRtScope {
    /// True when this SOP UID has been scanned before — successfully or not.
    pub fn knows(&self, sop_uid: &str) -> bool {
        self.plans.contains_key(sop_uid)
            || self.structs.contains_key(sop_uid)
            || self.doses.contains_key(sop_uid)
            || self.kos.contains_key(sop_uid)
            || self.failed.contains_key(sop_uid)
    }

    pub fn is_empty(&self) -> bool {
        self.plans.is_empty()
            && self.structs.is_empty()
            && self.doses.is_empty()
            && self.kos.is_empty()
            && self.failed.is_empty()
    }

    /// Which series a cached row belongs to, whatever its state.
    pub fn series_of(&self, sop_uid: &str) -> Option<&str> {
        self.plans
            .get(sop_uid)
            .map(|p| p.series_uid.as_str())
            .or_else(|| self.structs.get(sop_uid).map(|s| s.series_uid.as_str()))
            .or_else(|| self.doses.get(sop_uid).map(|d| d.series_uid.as_str()))
            .or_else(|| self.kos.get(sop_uid).map(|k| k.series_uid.as_str()))
            .or_else(|| self.failed.get(sop_uid).map(|f| f.series_uid.as_str()))
    }

    /// Every SOP UID with a row, whatever its state.
    pub fn all_uids(&self) -> Vec<String> {
        let mut uids: Vec<String> = self
            .plans
            .keys()
            .chain(self.structs.keys())
            .chain(self.doses.keys())
            .chain(self.kos.keys())
            .chain(self.failed.keys())
            .cloned()
            .collect();
        uids.sort();
        uids.dedup();
        uids
    }
}

/// Handle to the RT bundle cache. Cheap to clone; every operation opens its own
/// SQLite connection, matching the preview cache's open-per-call model.
#[derive(Debug, Clone)]
pub struct RtBundleCache {
    db_path: PathBuf,
}

impl RtBundleCache {
    /// The cache in the app config directory.
    pub fn open_default() -> Self {
        Self {
            db_path: config_dir().join("rt_bundle_cache.db"),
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
