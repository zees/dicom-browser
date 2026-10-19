//! Handing Encapsulated PDFs to the system PDF viewer (plan-63 §5.1).
//!
//! The viewer needs a file. Each app session gets one directory,
//! `temp_dir()/dicom-browser-pdf-<uuid>/`, created on first use and removed
//! when the app exits — not when a preview tab closes, since the system viewer
//! may still have the file open. The files carry patient data, so the
//! directory is private to the user on Unix (`/tmp` is shared), and
//! [`sweep_stale`] removes what a crashed session left behind.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use super::TempDirGuard;
use crate::dicomhelper::encapsulated_doc::{EncapsulatedPdf, pdf_file_name};

const DIR_PREFIX: &str = "dicom-browser-pdf-";

/// Session directories older than this are a crashed session's leftovers.
pub(crate) const STALE_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// The session's PDF directory and the files written into it so far. Shared
/// (`Arc`) between the UI and the tree's *Open in PDF viewer* workers; the
/// directory goes when the last holder drops.
pub(crate) struct PdfSessionDir {
    root: PathBuf,
    state: Mutex<SessionState>,
}

#[derive(Default)]
struct SessionState {
    dir: Option<TempDirGuard>,
    /// SOP Instance UID → the file written for it.
    by_sop: HashMap<String, PathBuf>,
    /// Lower-cased file name → the SOP it was written for. Lower-cased
    /// because Windows and macOS file names are case-insensitive.
    by_name: HashMap<String, String>,
}

impl PdfSessionDir {
    /// A session directory under the OS temp directory.
    pub fn new() -> Self {
        Self::new_in(std::env::temp_dir())
    }

    pub fn new_in(root: PathBuf) -> Self {
        Self {
            root,
            state: Mutex::new(SessionState::default()),
        }
    }

    /// Write `pdf` as `<DocumentTitle>.pdf` and return its path. Writing the
    /// same instance again returns the file it already wrote; a title already
    /// taken by another instance gets the SOP UID's last 8 characters.
    pub fn write(&self, pdf: &EncapsulatedPdf, sop_uid: &str) -> Result<PathBuf, String> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(path) = state.by_sop.get(sop_uid)
            && path.exists()
        {
            return Ok(path.clone());
        }
        let dir = match &state.dir {
            Some(guard) => guard.path.clone(),
            None => {
                let path = self
                    .root
                    .join(format!("{DIR_PREFIX}{}", uuid::Uuid::new_v4()));
                create_private_dir(&path)
                    .map_err(|e| format!("Could not create {}: {e}", path.display()))?;
                state.dir = Some(TempDirGuard { path: path.clone() });
                path
            }
        };

        let name = pdf_file_name(pdf, sop_uid);
        let taken = |n: &str, state: &SessionState| {
            state
                .by_name
                .get(&n.to_lowercase())
                .is_some_and(|owner| owner != sop_uid)
        };
        let name = if taken(&name, &state) {
            let stem = name.strip_suffix(".pdf").unwrap_or(&name);
            let tail: String = sop_uid
                .chars()
                .rev()
                .take(8)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            format!("{stem} {tail}.pdf")
        } else {
            name
        };
        let path = dir.join(&name);
        std::fs::write(&path, pdf.bytes.as_slice())
            .map_err(|e| format!("Could not write {}: {e}", path.display()))?;
        state
            .by_name
            .insert(name.to_lowercase(), sop_uid.to_owned());
        state.by_sop.insert(sop_uid.to_owned(), path.clone());
        Ok(path)
    }

    /// Write `pdf` and open it in the system viewer. The `Ok` text is for the
    /// status line.
    pub fn open(&self, pdf: &EncapsulatedPdf, sop_uid: &str) -> Result<String, String> {
        let path = self.write(pdf, sop_uid)?;
        crate::reveal::open_file(&path)?;
        Ok(format!(
            "Opened {} in the PDF viewer.",
            path.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        ))
    }
}

/// Remove `dicom-browser-pdf-*` directories under `root` last modified more
/// than `max_age` ago: a crash skips the session guard, and these files carry
/// patient data. Returns how many were removed.
pub(crate) fn sweep_stale(root: &Path, max_age: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(root) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        if !entry.file_name().to_string_lossy().starts_with(DIR_PREFIX) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        let old = meta
            .modified()
            .ok()
            .and_then(|m| m.elapsed().ok())
            .is_some_and(|age| age > max_age);
        if !meta.is_dir() || !old {
            continue;
        }
        match std::fs::remove_dir_all(entry.path()) {
            Ok(()) => removed += 1,
            Err(e) => log::warn!(
                "[PDF] could not remove stale {}: {e}",
                entry.path().display()
            ),
        }
    }
    removed
}

/// Create `path`, readable by its owner only on Unix. On Windows the temp
/// directory is already per-user.
pub(super) fn create_private_dir(path: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn pdf(title: &str, bytes: &[u8]) -> EncapsulatedPdf {
        EncapsulatedPdf {
            bytes: Arc::new(bytes.to_vec()),
            title: title.to_owned(),
            concept: None,
            burned_in_annotation: None,
            warnings: Vec::new(),
        }
    }

    fn scratch() -> PathBuf {
        let p = std::env::temp_dir().join(format!("pdf-external-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn writes_under_the_title_and_reuses_the_file() {
        let root = scratch();
        let dir = PdfSessionDir::new_in(root.clone());
        let a = dir
            .write(&pdf("Treatment Summary", b"%PDF-1"), "1.2.3")
            .unwrap();
        assert_eq!(a.file_name().unwrap(), "Treatment Summary.pdf");
        assert_eq!(std::fs::read(&a).unwrap(), b"%PDF-1");
        let again = dir
            .write(&pdf("Treatment Summary", b"%PDF-1"), "1.2.3")
            .unwrap();
        assert_eq!(a, again);
        drop(dir);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_title_clash_gets_the_sop_tail() {
        let root = scratch();
        let dir = PdfSessionDir::new_in(root.clone());
        let a = dir.write(&pdf("Report", b"a"), "1.2.3.11111111").unwrap();
        let b = dir.write(&pdf("report", b"b"), "1.2.3.22222222").unwrap();
        assert_eq!(a.file_name().unwrap(), "Report.pdf");
        assert_eq!(b.file_name().unwrap(), "report 22222222.pdf");
        assert_eq!(std::fs::read(&a).unwrap(), b"a");
        drop(dir);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_directory_goes_with_the_last_holder() {
        let root = scratch();
        let dir = PdfSessionDir::new_in(root.clone());
        let path = dir.write(&pdf("X", b"x"), "1").unwrap();
        let session = path.parent().unwrap().to_path_buf();
        assert!(session.exists());
        drop(dir);
        assert!(!session.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_directory_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let root = scratch();
        let dir = PdfSessionDir::new_in(root.clone());
        let path = dir.write(&pdf("X", b"x"), "1").unwrap();
        let mode = std::fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
        drop(dir);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn sweep_removes_only_old_session_directories() {
        let root = scratch();
        let session = root.join(format!("{DIR_PREFIX}old"));
        let other = root.join("something-else");
        std::fs::create_dir_all(&session).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        // Nothing is older than an hour yet.
        assert_eq!(sweep_stale(&root, Duration::from_secs(3600)), 0);
        assert!(session.exists());
        // Everything is older than nothing.
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(sweep_stale(&root, Duration::from_millis(1)), 1);
        assert!(!session.exists());
        assert!(other.exists());
        std::fs::remove_dir_all(root).unwrap();
    }
}
