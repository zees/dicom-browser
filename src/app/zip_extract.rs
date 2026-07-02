use std::path::{Path, PathBuf};

use uuid::Uuid;

use super::temp_dir::TempDirGuard;

/// Extract all entries from the zip at `zip_path` into a fresh UUID-named
/// subdirectory under the OS temp directory.
///
/// Returns a `TempDirGuard` wrapping the extraction root. Wrap it in `Arc`
/// when shared ownership across threads is needed.
pub fn extract_zip_to_temp(zip_path: &Path) -> Result<TempDirGuard, String> {
    let temp_dir: PathBuf = std::env::temp_dir()
        .join(format!("dicom-browser-zip-{}", Uuid::new_v4()));

    std::fs::create_dir_all(&temp_dir)
        .map_err(|e| format!("Create temp dir: {e}"))?;

    let file = std::fs::File::open(zip_path)
        .map_err(|e| format!("Open zip: {e}"))?;

    let mut archive = zip::ZipArchive::new(file)
        .map_err(|e| format!("Read zip archive: {e}"))?;

    archive.extract(&temp_dir)
        .map_err(|e| format!("Extract zip: {e}"))?;

    Ok(TempDirGuard { path: temp_dir })
}
