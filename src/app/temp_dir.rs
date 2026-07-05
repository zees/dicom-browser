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
        if self.path.exists()
            && let Err(e) = std::fs::remove_dir_all(&self.path)
        {
            log::warn!(
                "TempDirGuard: cleanup failed ({}): {e}",
                self.path.display()
            );
        }
    }
}
