//! Watching a backend's storage for outside changes (plan-35).
//!
//! Only the filesystem backend has a "storage" the OS can report changes for,
//! so this is a capability rather than part of [`DicomBackend`](super::DicomBackend)
//! — the same shape as `ReferenceQueryable` and `DeleteCapable`, handed out by
//! `build_backend` in [`BuiltBackend`](super::BuiltBackend).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::{BackendError, Patient};

/// One series whose instance set changed, named by coordinates only.
///
/// Deliberately carries **no display fields**. If a delta carried patient
/// names, study dates or instance attributes, the code applying it would become
/// a second implementation of `group_into_patients` and
/// `instance_attributes_from_record`, free to drift from the one every query
/// uses. Saying only *where* something changed keeps node construction in one
/// place (plan-35 4.3).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct TouchedSeries {
    pub patient_id: String,
    pub study_instance_uid: String,
    pub series_instance_uid: String,
}

/// What a reconciliation changed, as coordinates into the patient tree.
#[derive(Debug, Clone, Default)]
pub struct IndexDelta {
    /// Sorted and de-duplicated; a series appears once however many of its
    /// files changed.
    pub touched: Vec<TouchedSeries>,
}

impl IndexDelta {
    pub fn is_empty(&self) -> bool {
        self.touched.is_empty()
    }

    /// Collect coordinates, collapsing duplicates.
    pub fn from_touches(touches: impl IntoIterator<Item = TouchedSeries>) -> Self {
        let set: BTreeSet<TouchedSeries> = touches.into_iter().collect();
        Self {
            touched: set.into_iter().collect(),
        }
    }

    /// The distinct study UIDs mentioned, in stable order.
    pub fn study_uids(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .touched
            .iter()
            .map(|t| t.study_instance_uid.clone())
            .collect();
        out.dedup();
        out
    }
}

/// A backend whose contents live in a directory tree that can be watched.
pub trait WatchableRoot: Send + Sync {
    /// The directory to watch, recursively.
    fn watch_root(&self) -> PathBuf;

    /// Reconcile the index for exactly these paths — not the whole root.
    ///
    /// A full rescan enumerates and stats every file under the root, which is
    /// the expensive phase on a network share; reacting to one new file must
    /// not cost that. Paths outside the root are ignored, a path that no longer
    /// exists means "remove", and a directory means "reconcile that subtree".
    ///
    /// The returned [`IndexDelta`] is empty when the events turned out to be
    /// nothing (a touched non-DICOM file, a directory mtime bump), so the
    /// caller can skip the UI work entirely.
    fn sync_paths(&self, paths: &[PathBuf]) -> Result<IndexDelta, BackendError>;

    /// Paths to reconcile in order to bring one patient up to date, or `None`
    /// when the index cannot narrow it (plan-47 §4.6).
    ///
    /// `None` means "no narrowing was possible" — never "nothing changed". The
    /// caller then re-reads the index without rescanning, and has to say so:
    /// silently promoting a scoped action to a root-wide walk, and silently
    /// reporting stale rows as current, are both worse than one honest
    /// sentence.
    fn patient_paths(&self, patient_id: &str) -> Result<Option<Vec<PathBuf>>, BackendError>;

    /// Patients (with their studies, series stripped) for exactly these study
    /// UIDs, read from the index **without scanning**.
    ///
    /// This is how the tree update gets node content: the same
    /// `group_into_patients` a full query uses, narrowed to the studies a delta
    /// mentioned. A study absent from the result no longer has any instances.
    fn refresh_studies(&self, study_uids: &[String]) -> Result<Vec<Patient>, BackendError>;
}

// ---------------------------------------------------------------------------
// Change feed (plan-41)
// ---------------------------------------------------------------------------

/// One place the server says something changed.
///
/// The study and series UIDs are `None` when the server could only collapse to
/// patient granularity. A client marks the deepest coordinate it actually has a
/// row for, so a `None` is not a gap — it is the honest limit of what was asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedScope {
    pub patient_id: String,
    pub study_instance_uid: Option<String>,
    pub series_instance_uid: Option<String>,
}

impl ChangedScope {
    /// A patient-granularity scope, for a feed that cannot collapse finer.
    pub fn patient(patient_id: impl Into<String>) -> Self {
        Self {
            patient_id: patient_id.into(),
            study_instance_uid: None,
            series_instance_uid: None,
        }
    }
}

/// What one poll of a server-side change feed returned.
#[derive(Debug, Clone, Default)]
pub struct ChangeBatch {
    /// Cursor for the next poll.
    pub last: u64,
    /// Where changes landed since the previous cursor. Empty is the common case.
    pub scopes: Vec<ChangedScope>,
    /// More entries are already waiting: poll again at once instead of sleeping
    /// out the interval, or a backlog drains one page per interval.
    pub done: bool,
    /// Entries were lost — server-side retention overtook the cursor, or the
    /// server dropped events. No per-patient claim can be trusted.
    pub truncated: bool,
}

/// Outcome of a poll. `Err` is transient (timeout, transport); these two are
/// not.
#[derive(Debug, Clone)]
pub enum PollOutcome {
    /// The feed answered.
    Batch(ChangeBatch),
    /// This server has no usable feed, now or ever. Stop polling.
    ///
    /// Separate from an empty [`ChangeBatch`] on purpose: "nothing changed" and
    /// "there is nothing to ask" must not look alike, or the poller keeps
    /// issuing requests that can never succeed.
    Unsupported,
}

/// A backend that can report which patients changed on the server since a
/// cursor.
///
/// Unlike [`WatchableRoot`], nothing local is reconciled — the server holds the
/// log and answers in terms of patient identity, so there is no index to sync
/// and no paths to walk.
pub trait ChangeFeed: Send + Sync {
    /// Changes after `since`.
    ///
    /// `None` establishes a cursor **without replaying history**: the first
    /// poll after connecting must report nothing, or every patient in the tree
    /// lights up at once.
    fn poll_changes(&self, since: Option<u64>) -> Result<PollOutcome, BackendError>;
}

/// Whether `path` lies inside `root` (or is `root` itself).
///
/// Watch events name absolute paths, but nothing guarantees they belong to the
/// root we asked about — a shared parent directory, a symlinked tree, or a
/// stale event after a reconnect can all deliver something else. Writing index
/// rows for those would attribute another archive's files to this one.
pub fn is_within_root(path: &Path, root: &Path) -> bool {
    path.starts_with(root)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn containment_accepts_root_and_descendants() {
        let root = PathBuf::from("/data/archive");
        assert!(is_within_root(&PathBuf::from("/data/archive"), &root));
        assert!(is_within_root(
            &PathBuf::from("/data/archive/p/s/i.dcm"),
            &root
        ));
    }

    #[test]
    fn containment_rejects_siblings_and_prefix_lookalikes() {
        let root = PathBuf::from("/data/archive");
        assert!(!is_within_root(&PathBuf::from("/data/other/i.dcm"), &root));
        // `starts_with` compares whole components, so this is not a descendant
        // even though the string starts with the root's characters.
        assert!(!is_within_root(
            &PathBuf::from("/data/archive2/i.dcm"),
            &root
        ));
    }
}
