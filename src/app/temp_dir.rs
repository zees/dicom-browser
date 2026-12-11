use std::path::PathBuf;

/// Owns a temporary directory and removes it on drop.
///
/// Wrap in `Arc` to share between a creating call-site and background threads
/// that still hold handles into the directory. The directory is deleted only
/// once the last `Arc` holder is dropped.
pub struct TempDirGuard {
    pub path: PathBuf,
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if !self.path.exists() {
            return;
        }
        // The key canonicalises the path, which only works while the folder
        // exists: compute it before the delete.
        let key = crate::sqlite_cache::fs_archive_key(&self.path.to_string_lossy());
        if let Err(e) = std::fs::remove_dir_all(&self.path) {
            log::warn!(
                "TempDirGuard: cleanup failed ({}): {e}",
                self.path.display()
            );
        }
        // A temp folder browsed as a connection (an extracted zip) leaves an
        // index behind; nothing can open it again (plan-84 §2.3). If it is
        // still held open, the startup sweep removes it.
        crate::backend::filesystem::index_files::forget(&key);
    }
}
