//! Watching a backend's storage for outside changes (plan-35).
//!
//! Only the filesystem backend has a "storage" the OS can report changes for,
//! so this is a capability rather than part of [`DicomBackend`](super::DicomBackend)
//! — the same shape as `ReferenceQueryable` and `DeleteCapable`, handed out by
//! `build_backend` in [`BuiltBackend`](super::BuiltBackend).

use std::path::{Path, PathBuf};

use super::BackendError;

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
    /// Returns `true` when the index actually changed, so the caller can skip
    /// a UI refresh for events that turned out to be nothing (a touched
    /// non-DICOM file, a directory mtime bump).
    fn sync_paths(&self, paths: &[PathBuf]) -> Result<bool, BackendError>;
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
        assert!(is_within_root(&PathBuf::from("/data/archive/p/s/i.dcm"), &root));
    }

    #[test]
    fn containment_rejects_siblings_and_prefix_lookalikes() {
        let root = PathBuf::from("/data/archive");
        assert!(!is_within_root(&PathBuf::from("/data/other/i.dcm"), &root));
        // `starts_with` compares whole components, so this is not a descendant
        // even though the string starts with the root's characters.
        assert!(!is_within_root(&PathBuf::from("/data/archive2/i.dcm"), &root));
    }
}
