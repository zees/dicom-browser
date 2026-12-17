//! Zip-archive writer for the "Create Zip file…" feature.
//!
//! Pure IO: given a list of [`ZipEntry`] (archive path + source file), stream
//! them into a `.zip` on disk, reporting progress over a channel. The tab UI in
//! `ui::create_zip_tab` builds the entry list and renders progress; this worker
//! does the filesystem work on a background thread.
//!
//! `notify` is called after each message so the caller can request a UI repaint
//! without this layer depending on egui.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;

/// How much to transform each file before it is written into the archive.
///
/// This is the seam for future de-identification: today the only mode returns
/// the file verbatim, but a future `Basic` arm could parse the object, remove
/// patient-identifying attributes, and re-encode it before zipping.
enum DeidMode {
    None,
}

/// Read the bytes that should go into the archive for one source file.
fn load_for_zip(source: &Path, mode: &DeidMode) -> std::io::Result<Vec<u8>> {
    match mode {
        DeidMode::None => std::fs::read(source),
    }
}

/// One file to place in the archive.
pub struct ZipEntry {
    pub archive_path: String,
    pub source: PathBuf,
}

/// Progress/outcome messages emitted while writing the archive.
pub enum ZipResult {
    Progress { done: usize, total: usize },
    Done(PathBuf),
    Error(String),
}

/// Write `entries` into a new zip archive at `dest`, sending progress on `tx`
/// and calling `notify` after every message. Intended to run on its own thread.
///
/// Every instance written is recorded as exported to `dest` (plan-70 §5).
pub fn run_zip(entries: Vec<ZipEntry>, dest: PathBuf, tx: Sender<ZipResult>, notify: impl Fn()) {
    run_zip_with(entries, dest, true, tx, notify);
}

/// [`run_zip`], recording the export only with `audit`: a caller whose
/// entries are de-identified copies records their originals itself.
pub fn run_zip_with(
    entries: Vec<ZipEntry>,
    dest: PathBuf,
    audit: bool,
    tx: Sender<ZipResult>,
    notify: impl Fn(),
) {
    // The sources of the entries written; recorded once the archive's fate
    // is known, since a failed archive exported nothing usable.
    let mut written: Vec<PathBuf> = Vec::new();
    let audit = audit && crate::audit::is_enabled();
    let report = |written: &[PathBuf], ok: bool| {
        for source in written {
            crate::backend::auditing_backend::audit_export(&dest, source, false, ok);
        }
    };
    let total = entries.len();
    let file = match std::fs::File::create(&dest) {
        Ok(f) => f,
        Err(e) => {
            let _ = tx.send(ZipResult::Error(format!("Create {}: {e}", dest.display())));
            notify();
            return;
        }
    };
    let mut zip = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);

    for (idx, entry) in entries.into_iter().enumerate() {
        let ZipEntry {
            archive_path,
            source,
        } = entry;
        let bytes = match load_for_zip(&source, &DeidMode::None) {
            Ok(b) => b,
            Err(e) => {
                log::warn!("create_zip: skipping {}: {e}", source.display());
                continue;
            }
        };
        if let Err(e) = zip.start_file(archive_path.as_str(), opts) {
            let _ = tx.send(ZipResult::Error(format!("Zip entry {archive_path}: {e}")));
            notify();
            report(&written, false);
            return;
        }
        if let Err(e) = zip.write_all(&bytes) {
            let _ = tx.send(ZipResult::Error(format!("Write {archive_path}: {e}")));
            notify();
            report(&written, false);
            return;
        }
        if audit {
            written.push(source);
        }
        let _ = tx.send(ZipResult::Progress {
            done: idx + 1,
            total,
        });
        notify();
    }

    match zip.finish() {
        Ok(_) => {
            report(&written, true);
            let _ = tx.send(ZipResult::Done(dest.clone()));
        }
        Err(e) => {
            report(&written, false);
            let _ = tx.send(ZipResult::Error(format!("Finalize archive: {e}")));
        }
    }
    notify();
}
