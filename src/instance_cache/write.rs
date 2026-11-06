//! Writes to the instance cache, through one background writer thread.
//!
//! The retrieval path only *enqueues*: the first load of a series must never
//! wait on the cache. The queue is bounded, and a write that does not fit is
//! dropped with a `debug!` — the cache is best effort (plan-50 §4.2).
//!
//! Protocol per instance: write to `tmp/<uuid>.dcm`, fsync, rename into
//! `blobs/`, then insert the row. A crash leaves at worst an orphan file,
//! never a row pointing at a half-written one; the startup reconcile removes
//! orphans.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Weak};

use dicom_core::Tag;
use dicom_object::DefaultDicomObject;
use log::debug;
use rusqlite::Connection;

use super::schema::{now_secs, open_db};
use super::{INSTANCE_CACHE_GEN, Inner, InstanceCache, blob_rel_path, lock, soft_fail};

const TAG_SOP_CLASS_UID: Tag = Tag(0x0008, 0x0016);
const TAG_SOP_INSTANCE_UID: Tag = Tag(0x0008, 0x0018);
const TAG_STUDY_INSTANCE_UID: Tag = Tag(0x0020, 0x000D);
const TAG_SERIES_INSTANCE_UID: Tag = Tag(0x0020, 0x000E);
/// Just past Series Instance UID: enough to read every identifying UID.
const IDENTITY_STOP_TAG: Tag = Tag(0x0020, 0x000F);

/// How many instances may wait for the writer. A CT slice is ~0.5 MB, so this
/// bounds the queue's memory to tens of MB for image series.
const QUEUE_DEPTH: usize = 64;

/// The index coordinates of one instance.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct EntryMeta {
    pub study_uid: String,
    pub series_uid: String,
    pub sop_uid: String,
    pub sop_class_uid: String,
}

impl EntryMeta {
    pub fn new(study_uid: &str, series_uid: &str, sop_uid: &str, sop_class_uid: &str) -> Self {
        Self {
            study_uid: study_uid.to_owned(),
            series_uid: series_uid.to_owned(),
            sop_uid: sop_uid.to_owned(),
            sop_class_uid: sop_class_uid.to_owned(),
        }
    }

    fn is_complete(&self) -> bool {
        !self.study_uid.is_empty()
            && !self.series_uid.is_empty()
            && !self.sop_uid.is_empty()
            && !self.sop_class_uid.is_empty()
    }

    /// Fill empty fields from the object, and refuse an object whose own SOP
    /// Instance UID contradicts the one it was requested under — storing it
    /// would answer the next request for that UID with another instance.
    fn reconcile_with(mut self, obj: &DefaultDicomObject) -> Option<Self> {
        let read = |tag| {
            obj.element_opt(tag)
                .ok()
                .flatten()
                .and_then(|e| e.to_str().ok())
                .map(|s| s.trim_end_matches(['\0', ' ']).trim().to_owned())
                .unwrap_or_default()
        };
        let own_sop = read(TAG_SOP_INSTANCE_UID);
        if !own_sop.is_empty() && !self.sop_uid.is_empty() && own_sop != self.sop_uid {
            debug!(
                "[instance_cache] not storing {}: object says it is {own_sop}",
                self.sop_uid
            );
            return None;
        }
        for (field, tag) in [
            (&mut self.sop_uid, TAG_SOP_INSTANCE_UID),
            (&mut self.sop_class_uid, TAG_SOP_CLASS_UID),
            (&mut self.study_uid, TAG_STUDY_INSTANCE_UID),
            (&mut self.series_uid, TAG_SERIES_INSTANCE_UID),
        ] {
            if field.is_empty() {
                *field = read(tag);
            }
        }
        self.is_complete().then_some(self)
    }
}

pub(super) enum WriteJob {
    /// A parsed, complete object to serialise into the cache.
    Object {
        archive_key: String,
        meta: EntryMeta,
        obj: Box<DefaultDicomObject>,
    },
    /// A complete Part-10 file already copied into `tmp/`.
    Staged {
        archive_key: String,
        meta: EntryMeta,
        tmp: PathBuf,
    },
    /// The bytes an archive delivered, stored exactly as they are.
    Bytes {
        archive_key: String,
        meta: EntryMeta,
        bytes: bytes::Bytes,
    },
    /// Answer once every job queued before it is done (tests).
    #[cfg(test)]
    Flush(mpsc::Sender<()>),
}

impl InstanceCache {
    /// Queue a **complete** object for storage. Never call this with an object
    /// read up to a stop tag (plan-50 §4.1).
    pub(crate) fn store_object(
        &self,
        archive_key: &str,
        meta: EntryMeta,
        obj: &DefaultDicomObject,
    ) {
        if !self.accepts(archive_key) {
            return;
        }
        let Some(meta) = meta.reconcile_with(obj) else {
            return;
        };
        self.enqueue(WriteJob::Object {
            archive_key: archive_key.to_owned(),
            meta,
            obj: Box::new(obj.clone()),
        });
    }

    /// Queue the bytes a **complete** object arrived as (plan-74), stored as
    /// they are instead of re-encoding `obj` — byte-exact, and no encode on
    /// the writer thread. `obj` only checks the identity, as for
    /// [`store_object`](Self::store_object).
    pub(crate) fn store_bytes(
        &self,
        archive_key: &str,
        meta: EntryMeta,
        obj: &DefaultDicomObject,
        bytes: bytes::Bytes,
    ) {
        if !self.accepts(archive_key) {
            return;
        }
        let Some(meta) = meta.reconcile_with(obj) else {
            return;
        };
        self.enqueue(WriteJob::Bytes {
            archive_key: archive_key.to_owned(),
            meta,
            bytes,
        });
    }

    /// Queue a complete Part-10 file for storage. The file is copied (or
    /// hard-linked) into `tmp/` before this returns, so the caller may delete
    /// or move its own copy right away.
    pub(crate) fn store_file(&self, archive_key: &str, meta: EntryMeta, src: &Path) {
        if !self.accepts(archive_key) {
            return;
        }
        let tmp = match self.stage_copy(src) {
            Ok(p) => p,
            Err(e) => return soft_fail("stage file", e),
        };
        self.enqueue(WriteJob::Staged {
            archive_key: archive_key.to_owned(),
            meta,
            tmp,
        });
    }

    fn stage_copy(&self, src: &Path) -> std::io::Result<PathBuf> {
        std::fs::create_dir_all(self.tmp_dir())?;
        let tmp = self.tmp_dir().join(format!("{}.dcm", uuid::Uuid::new_v4()));
        if std::fs::hard_link(src, &tmp).is_err() {
            std::fs::copy(src, &tmp)?;
        }
        Ok(tmp)
    }

    fn enqueue(&self, job: WriteJob) {
        match self.writer().try_send(job) {
            Ok(()) => {}
            Err(TrySendError::Full(job)) | Err(TrySendError::Disconnected(job)) => {
                debug!("[instance_cache] writer queue full; not caching this instance");
                if let WriteJob::Staged { tmp, .. } = job {
                    let _ = std::fs::remove_file(tmp);
                }
            }
        }
    }

    fn writer(&self) -> &SyncSender<WriteJob> {
        self.inner.writer.get_or_init(|| {
            let (tx, rx) = mpsc::sync_channel(QUEUE_DEPTH);
            let weak = Arc::downgrade(&self.inner);
            let spawned = std::thread::Builder::new()
                .name("instance-cache-writer".to_owned())
                .spawn(move || writer_loop(weak, rx));
            if let Err(e) = spawned {
                soft_fail("spawn writer", e);
            }
            tx
        })
    }

    /// Block until every write queued so far has landed (tests).
    #[cfg(test)]
    pub(crate) fn flush(&self) {
        let (tx, rx) = mpsc::channel();
        if self.writer().send(WriteJob::Flush(tx)).is_ok() {
            let _ = rx.recv();
        }
    }

    /// Store one job's file and index it. Runs on the writer thread.
    fn commit(&self, conn: &mut Option<Connection>, job: WriteJob) {
        let mut as_received = false;
        let (archive_key, meta, tmp) = match job {
            WriteJob::Object {
                archive_key,
                meta,
                obj,
            } => {
                if !self.accepts(&archive_key) {
                    return;
                }
                let tmp = self.tmp_dir().join(format!("{}.dcm", uuid::Uuid::new_v4()));
                if let Err(e) = std::fs::create_dir_all(self.tmp_dir()) {
                    return soft_fail("create tmp dir", e);
                }
                if let Err(e) = obj.write_to_file(&tmp) {
                    let _ = std::fs::remove_file(&tmp);
                    return soft_fail("write object", e);
                }
                (archive_key, meta, tmp)
            }
            WriteJob::Staged {
                archive_key,
                meta,
                tmp,
            } => (archive_key, meta, tmp),
            WriteJob::Bytes {
                archive_key,
                meta,
                bytes,
            } => {
                if !self.accepts(&archive_key) {
                    return;
                }
                let tmp = self.tmp_dir().join(format!("{}.dcm", uuid::Uuid::new_v4()));
                if let Err(e) = std::fs::create_dir_all(self.tmp_dir()) {
                    return soft_fail("create tmp dir", e);
                }
                if let Err(e) = std::fs::write(&tmp, &bytes) {
                    let _ = std::fs::remove_file(&tmp);
                    return soft_fail("write bytes", e);
                }
                as_received = true;
                (archive_key, meta, tmp)
            }
            #[cfg(test)]
            WriteJob::Flush(done) => {
                let _ = done.send(());
                return;
            }
        };
        let kept = self.accepts(&archive_key)
            && self.commit_file(conn, &archive_key, meta, &tmp, as_received);
        if !kept {
            let _ = std::fs::remove_file(&tmp);
        }
    }

    /// fsync, rename into `blobs/`, insert the row. `false` when nothing was
    /// stored and `tmp` is still the caller's to remove.
    fn commit_file(
        &self,
        conn: &mut Option<Connection>,
        archive_key: &str,
        meta: EntryMeta,
        tmp: &Path,
        as_received: bool,
    ) -> bool {
        let meta = if meta.is_complete() {
            meta
        } else {
            // A path-only retrieval may not have known every UID; the file does.
            match crate::dicomhelper::open::open_lenient_until(tmp, IDENTITY_STOP_TAG)
                .ok()
                .and_then(|obj| meta.reconcile_with(&obj))
            {
                Some(m) => m,
                None => return false,
            }
        };
        // Opened for writing: Windows refuses to flush a read-only handle.
        let bytes = match std::fs::OpenOptions::new()
            .write(true)
            .open(tmp)
            .and_then(|f| {
                f.sync_all()?;
                f.metadata()
            }) {
            Ok(m) => m.len(),
            Err(e) => {
                soft_fail("fsync", e);
                return false;
            }
        };

        let db = match conn {
            Some(c) => c,
            None => match open_db(&self.db_path()) {
                Ok(c) => conn.insert(c),
                Err(e) => {
                    soft_fail("open", e);
                    return false;
                }
            },
        };

        let rel = blob_rel_path(archive_key, &meta.sop_uid);
        let dest = self.blobs_dir().join(&rel);
        if let Some(parent) = dest.parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            soft_fail("create blob dir", e);
            return false;
        }
        if let Err(e) = std::fs::rename(tmp, &dest) {
            soft_fail("rename blob", e);
            return false;
        }
        let now = now_secs();
        let res = db.execute(
            "INSERT OR REPLACE INTO instance (
                archive_key, sop_uid, study_uid, series_uid, sop_class_uid,
                blob, bytes, stored_at, last_access, gen, as_received
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8, ?9, ?10)",
            rusqlite::params![
                archive_key,
                meta.sop_uid,
                meta.study_uid,
                meta.series_uid,
                meta.sop_class_uid,
                rel,
                bytes as i64,
                now,
                INSTANCE_CACHE_GEN,
                i64::from(as_received),
            ],
        );
        if let Err(e) = res {
            soft_fail("insert row", e);
            // A blob without a row is an orphan: remove it now rather than
            // leave it to the reconcile, and drop the connection so a broken
            // one is reopened. `tmp` is gone either way (it was renamed).
            *conn = None;
            let _ = std::fs::remove_file(&dest);
            return true;
        }

        let over = {
            let mut total = lock(&self.inner.total_bytes);
            match total.as_mut() {
                Some(t) => {
                    *t += bytes;
                    *t > self.limits().max_bytes
                }
                None => {
                    let measured = super::maintenance::total_bytes(db);
                    *total = Some(measured);
                    measured > self.limits().max_bytes
                }
            }
        };
        if over {
            self.evict_to_size(db);
        }
        true
    }
}

fn writer_loop(inner: Weak<Inner>, rx: Receiver<WriteJob>) {
    let mut conn: Option<Connection> = None;
    // Ends once every handle (and so the sender) is gone.
    while let Ok(job) = rx.recv() {
        let Some(inner) = inner.upgrade() else {
            return;
        };
        InstanceCache { inner }.commit(&mut conn, job);
    }
}
