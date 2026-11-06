//! Reads from the instance cache: which instances are stored, and their
//! parsed objects.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use dicom_core::Tag;
use dicom_object::DefaultDicomObject;
use log::{debug, warn};

use super::schema::{now_secs, open_db};
use super::{INSTANCE_CACHE_GEN, InstanceCache, lock, soft_fail};

/// `last_access` is written at most this often per series (plan-50 §4.2).
const TOUCH_INTERVAL: Duration = Duration::from_secs(60);

/// One stored instance.
#[derive(Debug, Clone)]
pub struct CachedEntry {
    pub path: PathBuf,
    pub series_uid: String,
    /// The blob holds the archive's bytes as received (plan-74), not a
    /// re-encoding of the parsed object.
    pub as_received: bool,
}

impl InstanceCache {
    /// The stored file for one instance, if there is a usable one.
    pub fn lookup(&self, archive_key: &str, sop_uid: &str) -> Option<CachedEntry> {
        self.lookup_many(archive_key, &[sop_uid]).remove(sop_uid)
    }

    /// The stored files for those of `sop_uids` that are cached, keyed by SOP
    /// Instance UID. One index connection for the whole set.
    ///
    /// A row from another [`INSTANCE_CACHE_GEN`], or whose blob is gone, is
    /// not a hit and is removed on the way.
    pub fn lookup_many(
        &self,
        archive_key: &str,
        sop_uids: &[&str],
    ) -> HashMap<String, CachedEntry> {
        let mut hits = HashMap::new();
        if sop_uids.is_empty() || !self.db_path().exists() {
            // Never create the index just to find it empty.
            return hits;
        }
        let conn = match open_db(&self.db_path()) {
            Ok(c) => c,
            Err(e) => {
                soft_fail("open", e);
                return hits;
            }
        };
        let mut stale: Vec<(String, String)> = Vec::new();
        {
            let mut stmt = match conn.prepare_cached(
                "SELECT blob, gen, series_uid, as_received FROM instance
                 WHERE archive_key = ?1 AND sop_uid = ?2",
            ) {
                Ok(s) => s,
                Err(e) => {
                    soft_fail("prepare lookup", e);
                    return hits;
                }
            };
            for sop in sop_uids {
                let row = stmt.query_row((archive_key, sop), |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)? != 0,
                    ))
                });
                let (blob, generation, series_uid, as_received) = match row {
                    Ok(v) => v,
                    Err(rusqlite::Error::QueryReturnedNoRows) => continue,
                    Err(e) => {
                        soft_fail("lookup", e);
                        continue;
                    }
                };
                let path = self.blobs_dir().join(&blob);
                if generation != INSTANCE_CACHE_GEN || !path.is_file() {
                    stale.push(((*sop).to_owned(), blob));
                    continue;
                }
                hits.insert(
                    (*sop).to_owned(),
                    CachedEntry {
                        path,
                        series_uid,
                        as_received,
                    },
                );
            }
        }
        if !stale.is_empty() {
            debug!(
                "[instance_cache] dropping {} stale row(s) for {archive_key}",
                stale.len()
            );
            for (sop, blob) in &stale {
                let _ = std::fs::remove_file(self.blobs_dir().join(blob));
                if let Err(e) = conn.execute(
                    "DELETE FROM instance WHERE archive_key = ?1 AND sop_uid = ?2",
                    (archive_key, sop),
                ) {
                    soft_fail("drop stale row", e);
                }
            }
            self.invalidate_total();
        }
        hits
    }

    /// Parse a stored instance, up to `stop_tag` when given. A file that does
    /// not parse is removed from the cache and `None` is returned, so the
    /// request falls through to the archive (plan-50 §4.5).
    pub fn open_object(
        &self,
        archive_key: &str,
        sop_uid: &str,
        entry: &CachedEntry,
        stop_tag: Option<Tag>,
    ) -> Option<DefaultDicomObject> {
        let parsed = match stop_tag {
            Some(tag) => crate::dicomhelper::open::open_lenient_until(&entry.path, tag),
            None => crate::dicomhelper::open::open_lenient(&entry.path),
        };
        match parsed {
            Ok(obj) => Some(obj),
            Err(e) => {
                warn!(
                    "[instance_cache] cached {sop_uid} does not parse ({e}); dropping it and \
                     retrieving from the archive"
                );
                self.forget_instances(archive_key, &[sop_uid.to_owned()]);
                None
            }
        }
    }

    /// Record that these series were just read from the cache. Throttled to one
    /// index write per series per [`TOUCH_INTERVAL`], so a 500-slice hit is one
    /// write, not 500.
    pub fn note_access<'a>(
        &self,
        archive_key: &str,
        series_uids: impl IntoIterator<Item = &'a str>,
    ) {
        let due: Vec<String> = {
            let mut touched = lock(&self.inner.touched);
            let now = Instant::now();
            let mut due = Vec::new();
            for series in series_uids {
                let key = (archive_key.to_owned(), series.to_owned());
                let fresh = touched
                    .get(&key)
                    .is_some_and(|t| now.duration_since(*t) < TOUCH_INTERVAL);
                if !fresh && !due.contains(&key.1) {
                    touched.insert(key.clone(), now);
                    due.push(key.1);
                }
            }
            due
        };
        if due.is_empty() {
            return;
        }
        let conn = match open_db(&self.db_path()) {
            Ok(c) => c,
            Err(e) => return soft_fail("open", e),
        };
        let now = now_secs();
        for series in due {
            if let Err(e) = conn.execute(
                "UPDATE instance SET last_access = ?1 WHERE archive_key = ?2 AND series_uid = ?3",
                (now, archive_key, &series),
            ) {
                soft_fail("touch", e);
            }
        }
    }
}
