//! Writing a generated set of DICOM objects (plan-79 §7.1, split out of
//! `phantom_export`): the element helpers, the deterministic UID scheme, and
//! delivery of an [`ObjectSet`] to a folder, a zip or a connection.
//!
//! The phantom export and the MetaImage conversion both build their objects
//! one at a time through [`ObjectSet::item`], so a 500-slice series never sits
//! in memory as 500 objects.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use dicom_core::value::{DataSetSequence, Value as DicomValue};
use dicom_core::{DataElement, PrimitiveValue, Tag, VR};
use dicom_dictionary_std::tags;
use dicom_object::{DefaultDicomObject, FileMetaTableBuilder, InMemDicomObject};
use sha2::{Digest, Sha256};

use crate::backend::zip_writer::{ZipEntry, ZipResult, run_zip};
use crate::backend::{BackendError, DicomBackend};
use crate::backend::{StoreItem, StoreOutcome, StoreShardError};
use crate::ui::export_job::ExportDestination;

pub(crate) const EXPLICIT_VR_LE: &str = "1.2.840.10008.1.2.1";

/// `2.25.` + the first 128 bits of `sha256(key ‖ role ‖ index)`, the scheme
/// `dicomhelper::deident::uids` uses (plan-58 §7.4).
pub(crate) fn derive_uid(key: &[u8; 32], role: &str, index: u64) -> String {
    let h = Sha256::new()
        .chain_update(key)
        .chain_update(role)
        .chain_update(index.to_be_bytes())
        .finalize();
    let mut n = [0u8; 16];
    n.copy_from_slice(&h[..16]);
    format!("2.25.{}", u128::from_be_bytes(n))
}

/// A DS value: the shortest decimal that round-trips, cut to the 16
/// characters the VR allows.
pub(crate) fn ds(v: f64) -> String {
    let v = if v == 0.0 { 0.0 } else { v }; // no "-0"
    let s = format!("{v}");
    if s.len() <= 16 {
        return s;
    }
    (0..=10)
        .rev()
        .map(|d| format!("{v:.d$}"))
        .find(|s| s.len() <= 16)
        .unwrap_or_else(|| format!("{v:.0}"))
}

pub(crate) fn text(v: &str) -> PrimitiveValue {
    PrimitiveValue::from(v.to_owned())
}

pub(crate) fn strs(values: impl IntoIterator<Item = String>) -> PrimitiveValue {
    PrimitiveValue::Strs(values.into_iter().collect())
}

pub(crate) fn put(obj: &mut InMemDicomObject, tag: Tag, vr: VR, value: PrimitiveValue) {
    obj.put(DataElement::new(tag, vr, value));
}

pub(crate) fn put_seq(obj: &mut InMemDicomObject, tag: Tag, items: Vec<InMemDicomObject>) {
    obj.put(DataElement::new(
        tag,
        VR::SQ,
        DicomValue::Sequence(DataSetSequence::from(items)),
    ));
}

/// A code sequence item: value, scheme, meaning.
pub(crate) fn code(value: &str, scheme: &str, meaning: &str) -> InMemDicomObject {
    let mut item = InMemDicomObject::new_empty();
    put(&mut item, tags::CODE_VALUE, VR::SH, text(value));
    put(
        &mut item,
        tags::CODING_SCHEME_DESIGNATOR,
        VR::SH,
        text(scheme),
    );
    put(&mut item, tags::CODE_MEANING, VR::LO, text(meaning));
    item
}

/// A Referenced SOP Class / Instance UID pair.
pub(crate) fn sop_ref(class: &str, instance: &str) -> InMemDicomObject {
    let mut item = InMemDicomObject::new_empty();
    put(
        &mut item,
        tags::REFERENCED_SOP_CLASS_UID,
        VR::UI,
        text(class),
    );
    put(
        &mut item,
        tags::REFERENCED_SOP_INSTANCE_UID,
        VR::UI,
        text(instance),
    );
    item
}

/// Wrap a data set in its file meta group.
pub(crate) fn finish(obj: InMemDicomObject, sop_class: &str, sop_uid: &str) -> DefaultDicomObject {
    let meta = FileMetaTableBuilder::new()
        .media_storage_sop_class_uid(sop_class)
        .media_storage_sop_instance_uid(sop_uid)
        .transfer_syntax(EXPLICIT_VR_LE)
        .build()
        .expect("complete file meta");
    obj.with_exact_meta(meta)
}

/// One object of a set: where it goes in the store layout, and what it is.
pub(crate) struct ExportItem {
    /// Folder names below the destination root.
    pub dirs: Vec<String>,
    pub file_name: String,
    pub object: DefaultDicomObject,
}

/// Objects built on demand, in delivery order.
pub(crate) trait ObjectSet {
    fn len(&self) -> usize;
    /// SOP class of item `n`, without building it (store shards group by it).
    fn sop_class(&self, n: usize) -> &str;
    /// Item `n`, built now.
    fn item(&self, n: usize) -> ExportItem;
}

/// Deliver `set` to `destination`, reporting the items done through
/// `on_write`. `connection` is the active connection and its address, for
/// [`ExportDestination::ActiveConnection`]. Returns `(written, failed,
/// location)`.
pub(crate) fn deliver(
    set: &dyn ObjectSet,
    destination: &ExportDestination,
    connection: Option<&(Arc<dyn DicomBackend>, String)>,
    stage_prefix: &str,
    cancel: &AtomicBool,
    on_write: impl Fn(usize),
) -> Result<(usize, usize, String), String> {
    match destination {
        ExportDestination::Folder(root) => write_files(set, root, cancel, on_write)
            .map(|files| (files.len(), 0, root.display().to_string())),
        ExportDestination::Zip(path) => write_zip(set, path, stage_prefix, cancel, on_write)
            .map(|n| (n, 0, path.display().to_string())),
        ExportDestination::ActiveConnection => match connection {
            Some((be, address)) => store_set(set, be.as_ref(), cancel, on_write)
                .map(|(ok, failed)| (ok, failed, address.clone())),
            None => Err("no browser tab is connected".to_owned()),
        },
    }
}

/// Write every object under `root` in its store-layout folders. Returns the
/// files written, in set order.
pub(crate) fn write_files(
    set: &dyn ObjectSet,
    root: &Path,
    cancel: &AtomicBool,
    on_write: impl Fn(usize),
) -> Result<Vec<PathBuf>, String> {
    let mut written = Vec::with_capacity(set.len());
    for n in 0..set.len() {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".to_owned());
        }
        let item = set.item(n);
        let dir = item.dirs.iter().fold(root.to_path_buf(), |p, d| p.join(d));
        std::fs::create_dir_all(&dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
        let path = dir.join(&item.file_name);
        crate::dicomhelper::write::write_atomic(&item.object, &path)?;
        written.push(path);
        on_write(n + 1);
    }
    Ok(written)
}

/// A fresh temp folder to stage a zip's files in. The caller removes it.
pub(crate) fn stage_dir(prefix: &str) -> PathBuf {
    std::env::temp_dir().join(format!("dicom-browser-{prefix}-{}", uuid::Uuid::new_v4()))
}

/// Zip `files` (all below `stage`) into `dest`, with their paths relative to
/// `stage`. Returns the entries written.
pub(crate) fn zip_staged(stage: &Path, files: &[PathBuf], dest: &Path) -> Result<usize, String> {
    let entries: Vec<ZipEntry> = files
        .iter()
        .map(|path| ZipEntry {
            archive_path: path
                .strip_prefix(stage)
                .unwrap_or(path)
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/"),
            source: path.clone(),
        })
        .collect();
    let n = entries.len();
    let (tx, rx) = std::sync::mpsc::channel();
    run_zip(entries, dest.to_owned(), tx, || {});
    // `run_zip` is synchronous: every message is waiting.
    while let Ok(msg) = rx.try_recv() {
        if let ZipResult::Error(e) = msg {
            return Err(format!("writing {}: {e}", dest.display()));
        }
    }
    Ok(n)
}

/// Stage the files in a temp folder in the store layout, then zip them.
fn write_zip(
    set: &dyn ObjectSet,
    dest: &Path,
    stage_prefix: &str,
    cancel: &AtomicBool,
    on_write: impl Fn(usize),
) -> Result<usize, String> {
    let stage = stage_dir(stage_prefix);
    let result = write_files(set, &stage, cancel, on_write)
        .and_then(|files| zip_staged(&stage, &files, dest));
    let _ = std::fs::remove_dir_all(&stage);
    result
}

/// `(first item, end, SOP class)` per store shard: runs of one SOP class,
/// cut to `chunk` items (one association per shard on DIMSE).
fn shards(set: &dyn ObjectSet, chunk: usize) -> Vec<(usize, usize, String)> {
    let chunk = chunk.max(1);
    let mut out: Vec<(usize, usize, String)> = Vec::new();
    for n in 0..set.len() {
        let class = set.sop_class(n);
        match out.last_mut() {
            Some((start, end, c)) if c == class && *end - *start < chunk => *end = n + 1,
            _ => out.push((n, n + 1, class.to_owned())),
        }
    }
    out
}

/// Store every object into `backend`, shard by shard. Returns `(stored,
/// failed)`.
pub(crate) fn store_set(
    set: &dyn ObjectSet,
    backend: &dyn DicomBackend,
    cancel: &AtomicBool,
    on_write: impl Fn(usize),
) -> Result<(usize, usize), String> {
    let (mut stored, mut failed) = (0usize, 0usize);
    let mut first_error: Option<String> = None;
    for (start, end, sop_class) in shards(set, backend.store_chunk_size()) {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".to_owned());
        }
        let mut items = (start..end).map(|n| StoreItem {
            number: (n + 1).to_string(),
            object: Ok(set.item(n).object),
        });
        let mut reported = 0usize;
        let result = backend.store_shard(
            &sop_class,
            &[EXPLICIT_VR_LE.to_owned()],
            &mut items,
            &mut |o: StoreOutcome| {
                reported += 1;
                match o.error {
                    None => stored += 1,
                    Some(e) => {
                        failed += 1;
                        first_error.get_or_insert(e);
                    }
                }
                on_write(start + reported);
            },
        );
        if let Err(e) = result {
            let e = match e {
                StoreShardError::Retryable(e) | StoreShardError::Fatal(BackendError(e)) => e,
            };
            failed += end - start - reported;
            first_error.get_or_insert(e);
        }
    }
    if stored == 0 && failed > 0 {
        return Err(first_error.unwrap_or_else(|| "store failed".to_owned()));
    }
    Ok((stored, failed))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Classes(Vec<&'static str>);
    impl ObjectSet for Classes {
        fn len(&self) -> usize {
            self.0.len()
        }
        fn sop_class(&self, n: usize) -> &str {
            self.0[n]
        }
        fn item(&self, _: usize) -> ExportItem {
            unreachable!("shards never build items")
        }
    }

    #[test]
    fn shards_are_runs_of_one_class_cut_to_the_chunk() {
        let set = Classes(vec!["ct", "ct", "ct", "ct", "ct", "seg", "rt", "rt"]);
        let got: Vec<(usize, usize, String)> = shards(&set, 2);
        let want = [
            (0, 2, "ct"),
            (2, 4, "ct"),
            (4, 5, "ct"),
            (5, 6, "seg"),
            (6, 8, "rt"),
        ];
        assert_eq!(got.len(), want.len());
        for (g, w) in got.iter().zip(want) {
            assert_eq!((g.0, g.1, g.2.as_str()), w);
        }
        assert_eq!(shards(&set, 0).len(), 8, "a chunk of 0 stores one by one");
    }

    #[test]
    fn ds_is_short_and_round_trips() {
        assert_eq!(ds(-0.0), "0");
        assert_eq!(ds(0.5), "0.5");
        assert!(ds(1.0 / 3.0).len() <= 16);
    }
}
