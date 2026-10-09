//! Editing instances in place (plan-55).
//!
//! Only a backend whose instances are files of ours can have them edited, so
//! this is a capability rather than part of [`DicomBackend`] — the same shape
//! as `DeleteCapable` and `WatchableRoot`, handed out by `build_backend` in
//! [`BuiltBackend`](super::BuiltBackend). The filesystem backend is the only
//! implementor; that is what keeps every other archive read-only.
//!
//! "Has a path" is deliberately *not* the test: on every other backend
//! `get_instance` writes a temp copy, and editing that would change nothing.
//!
//! [`DicomBackend`]: super::DicomBackend

use std::path::{Path, PathBuf};

use super::BackendError;
use super::watch::IndexDelta;

pub trait EditableStore: Send + Sync {
    /// The folder this store indexes. Decides which connection a *Save As*
    /// target belongs to.
    fn root(&self) -> PathBuf;

    /// The file that holds this instance under the root — never a temp copy.
    /// `study`/`series` pick the copy the caller is looking at when the root
    /// holds the instance more than once.
    fn instance_path(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
    ) -> Result<PathBuf, BackendError>;

    /// Re-read exactly these files into the index **whatever their mtime**,
    /// and report every series coordinate touched — where a rewritten file's
    /// instance was before as well as where it is now.
    fn reindex_files(&self, paths: &[PathBuf]) -> Result<IndexDelta, BackendError>;

    /// Whether `path` lies under this store's root.
    fn contains(&self, path: &Path) -> bool {
        super::watch::is_within_root(path, &self.root())
    }
}
