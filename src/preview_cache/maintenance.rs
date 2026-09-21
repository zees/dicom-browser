//! Size reporting, LRU pruning and clearing of the preview cache.

use log::{debug, info};

use super::registrations::REG_GEN;
use super::schema::{open_db, soft_fail};
use super::{PreviewCache, THUMB_GEN};

/// The registration view's tables, which go wherever an archive's thumbnails go.
const REGISTRATION_TABLES: [&str; 2] = ["registration_links", "series_frame"];

/// What the Settings dialog reports about the cache.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub rows: u64,
    /// Size of the database file (plus its WAL) on disk.
    pub bytes: u64,
}

impl PreviewCache {
    pub fn stats(&self) -> CacheStats {
        let rows = match open_db(&self.db_path) {
            Ok(conn) => conn
                .query_row("SELECT COUNT(*) FROM series_preview", [], |r| {
                    r.get::<_, i64>(0)
                })
                .unwrap_or(0)
                .max(0) as u64,
            Err(e) => {
                soft_fail("open", e);
                0
            }
        };
        CacheStats {
            rows,
            bytes: self.disk_bytes(),
        }
    }

    /// Bytes the cache occupies: the main file plus the WAL, which can hold a
    /// meaningful share of recent writes.
    fn disk_bytes(&self) -> u64 {
        crate::sqlite_cache::db_disk_bytes(&self.db_path)
    }

    /// Sweep rows from an older thumbnail generation, then evict least-recently
    /// used rows until the cache fits `cap_bytes`.
    ///
    /// Run once at startup, off the UI thread. Best-effort throughout.
    pub fn prune(&self, cap_bytes: u64) {
        let conn = match open_db(&self.db_path) {
            Ok(c) => c,
            Err(e) => return soft_fail("open", e),
        };

        let mut deleted = match conn.execute(
            "DELETE FROM series_preview WHERE thumb_gen <> ?1",
            [THUMB_GEN],
        ) {
            Ok(n) => n,
            Err(e) => {
                soft_fail("sweep stale generations", e);
                0
            }
        };
        if deleted > 0 {
            info!("[preview_cache] dropped {deleted} row(s) from an older thumbnail generation");
        }
        if let Err(e) = conn.execute(
            "DELETE FROM registration_links WHERE parse_gen <> ?1",
            [REG_GEN],
        ) {
            soft_fail("sweep stale registrations", e);
        }

        // Evict oldest-used rows in batches until the file fits the cap. The
        // file only shrinks after VACUUM, so estimate from the average row size
        // instead of re-measuring between batches.
        if self.disk_bytes() > cap_bytes {
            let (rows, payload) = conn
                .query_row(
                    "SELECT COUNT(*), COALESCE(SUM(LENGTH(thumb_png)), 0) FROM series_preview",
                    [],
                    |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
                )
                .unwrap_or((0, 0));
            if rows > 0 && payload > 0 {
                let avg = (payload / rows).max(1) as u64;
                let over = self.disk_bytes().saturating_sub(cap_bytes);
                // Drop a further 10% below the cap so pruning is not re-triggered
                // on every start.
                let target = over + cap_bytes / 10;
                let to_drop = (target / avg).min(rows as u64) as i64;
                if to_drop > 0 {
                    match conn.execute(
                        "DELETE FROM series_preview WHERE rowid IN (
                             SELECT rowid FROM series_preview ORDER BY last_used_at ASC LIMIT ?1
                         )",
                        [to_drop],
                    ) {
                        Ok(n) => {
                            deleted += n;
                            info!("[preview_cache] evicted {n} least-recently-used row(s)");
                        }
                        Err(e) => soft_fail("evict LRU rows", e),
                    }
                }
            }
        }

        if deleted > 0
            && let Err(e) = conn.execute_batch("VACUUM")
        {
            soft_fail("vacuum", e);
        }
    }

    /// Drop every row belonging to one archive.
    ///
    /// Called when a saved connection is deleted, or when editing one changes
    /// its address (and so its `archive_key`). Deleting a connection is an
    /// explicit "I am done with this archive", and these rows hold patient ids
    /// and rendered patient pixels — they should not linger until LRU pressure
    /// happens to evict them. The cost of being wrong is one cold rebuild.
    pub fn forget_archive(&self, archive_key: &str) {
        let conn = match open_db(&self.db_path) {
            Ok(c) => c,
            Err(e) => return soft_fail("open", e),
        };
        for table in REGISTRATION_TABLES {
            if let Err(e) = conn.execute(
                &format!("DELETE FROM {table} WHERE archive_key = ?1"),
                [archive_key],
            ) {
                soft_fail("forget_archive", e);
            }
        }
        match conn.execute(
            "DELETE FROM series_preview WHERE archive_key = ?1",
            [archive_key],
        ) {
            Ok(0) => {}
            Ok(n) => {
                info!("[preview_cache] dropped {n} row(s) for {archive_key}");
                if let Err(e) = conn.execute_batch("VACUUM") {
                    soft_fail("vacuum", e);
                }
            }
            Err(e) => soft_fail("forget_archive", e),
        }
    }

    /// Drop everything cached for one patient's studies in one archive — the
    /// Series Overview's Rescan path, and the only other place a user action
    /// deletes rows outright (`forget_archive` follows a deleted connection).
    ///
    /// Rescan exists for the object that changed underneath an unchanged UID,
    /// so re-querying the metadata is not enough: the thumbnail keyed by
    /// series UID, and the parsed REG payload keyed by SOP UID, would both be
    /// served from here again and the panel would refresh into the same stale
    /// pixels. Dropping them turns the re-run into a genuine cold rebuild.
    ///
    /// Thumbnails go by study, which is exactly the rescanned scope. The
    /// registration tables have no study column, so they go by patient — the
    /// Series Overview's scope is always one whole patient anyway. An empty
    /// `patient_id` is not a wildcard: every row of an archive that never
    /// reported one shares it, so those tables are left alone rather than
    /// emptied for an unrelated patient.
    pub fn forget_studies(&self, archive_key: &str, patient_id: &str, study_uids: &[String]) {
        if study_uids.is_empty() {
            return;
        }
        let conn = match open_db(&self.db_path) {
            Ok(c) => c,
            Err(e) => return soft_fail("open", e),
        };
        let mut dropped = 0usize;
        for chunk in study_uids.chunks(400) {
            let list = (2..2 + chunk.len())
                .map(|i| format!("?{i}"))
                .collect::<Vec<_>>()
                .join(", ");
            let mut params: Vec<&dyn rusqlite::ToSql> = vec![&archive_key];
            for uid in chunk {
                params.push(uid);
            }
            let sql = format!(
                "DELETE FROM series_preview
                 WHERE archive_key = ?1 AND study_instance_uid IN ({list})"
            );
            match conn.execute(&sql, params.as_slice()) {
                Ok(n) => dropped += n,
                Err(e) => soft_fail("forget_studies", e),
            }
        }
        if patient_id.trim().is_empty() {
            debug!("[preview_cache] forget_studies: no patient id, keeping registration rows");
        } else {
            for table in REGISTRATION_TABLES {
                if let Err(e) = conn.execute(
                    &format!("DELETE FROM {table} WHERE archive_key = ?1 AND patient_id = ?2"),
                    [archive_key, patient_id],
                ) {
                    soft_fail("forget_studies", e);
                }
            }
        }
        info!(
            "[preview_cache] rescan dropped {dropped} preview row(s) over {} study(ies)",
            study_uids.len()
        );
    }

    /// Drop every cached thumbnail, parsed registration and series frame
    /// (Settings → Clear preview cache).
    pub fn clear(&self) {
        let conn = match open_db(&self.db_path) {
            Ok(c) => c,
            Err(e) => return soft_fail("open", e),
        };
        for table in REGISTRATION_TABLES {
            if let Err(e) = conn.execute(&format!("DELETE FROM {table}"), []) {
                soft_fail("clear", e);
            }
        }
        if let Err(e) = conn.execute("DELETE FROM series_preview", []) {
            return soft_fail("clear", e);
        }
        if let Err(e) = conn.execute_batch("VACUUM") {
            soft_fail("vacuum", e);
        }
        info!("[preview_cache] cleared");
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;

    fn tmp_cache(tag: &str) -> (PreviewCache, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "dicom_browser_preview_maint_{tag}_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        (PreviewCache::at(dir.join("series_preview.db")), dir)
    }

    fn row(uid: &str, png_len: usize) -> CachedPreview {
        CachedPreview {
            series_instance_uid: uid.to_owned(),
            study_instance_uid: "1.2".to_owned(),
            patient_id: "PAT".to_owned(),
            modality: "CT".to_owned(),
            series_number: "1".to_owned(),
            series_description: String::new(),
            series_date: String::new(),
            series_time: String::new(),
            study_date: String::new(),
            study_description: String::new(),
            instance_count: Some(1),
            thumb_sop_uid: String::new(),
            thumb_frame: 0,
            thumb: CachedThumb::Ok {
                png: vec![7u8; png_len],
                w: 8,
                h: 8,
            },
        }
    }

    #[test]
    fn clear_empties_the_cache() {
        let (cache, dir) = tmp_cache("clear");
        cache.put("k", &row("S1", 16));
        cache.put("k", &row("S2", 16));
        assert_eq!(cache.stats().rows, 2);
        cache.clear();
        assert_eq!(cache.stats().rows, 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Deleting a connection evicts that archive's thumbnails, and only that
    /// archive's — two connections may point at the same server, and another
    /// archive's rendered patient pixels are none of this one's business.
    #[test]
    fn forget_archive_is_scoped_to_one_archive() {
        let (cache, dir) = tmp_cache("forget");
        cache.put("dimse:pacs", &row("S1", 16));
        cache.put("dimse:pacs", &row("S2", 16));
        cache.put("fs:/export", &row("S1", 16));

        cache.forget_archive("dimse:pacs");

        assert!(cache.get("dimse:pacs", "S1").is_none());
        assert!(cache.get("dimse:pacs", "S2").is_none());
        assert!(cache.get("fs:/export", "S1").is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    fn row_of(uid: &str, study: &str, patient: &str) -> CachedPreview {
        CachedPreview {
            study_instance_uid: study.to_owned(),
            patient_id: patient.to_owned(),
            ..row(uid, 16)
        }
    }

    /// Rescan drops what the rescanned studies cached, and nothing else: the
    /// same patient's other study in the same archive keeps its thumbnails.
    #[test]
    fn forget_studies_is_scoped_to_the_rescanned_studies() {
        let (cache, dir) = tmp_cache("forget_studies");
        cache.put("k", &row_of("S1", "ST1", "PAT"));
        cache.put("k", &row_of("S2", "ST1", "PAT"));
        cache.put("k", &row_of("S3", "ST2", "PAT"));
        cache.put_frames("k", "PAT", &[("S1".to_owned(), "FOR1".to_owned())]);

        cache.forget_studies("k", "PAT", &["ST1".to_owned()]);

        assert!(cache.get("k", "S1").is_none());
        assert!(cache.get("k", "S2").is_none());
        assert!(cache.get("k", "S3").is_some(), "ST2 was not rescanned");
        assert!(
            cache.patient_frames("k", "PAT").is_empty(),
            "the registration view's cached frames must go with the rescan"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// An archive that reports no patient id would otherwise have every one of
    /// its registration rows deleted by any one patient's rescan, since they
    /// all share the empty id. The thumbnails still go — those are keyed by
    /// study, which stays exact.
    #[test]
    fn forget_studies_without_a_patient_id_keeps_the_registration_rows() {
        let (cache, dir) = tmp_cache("forget_studies_nopat");
        cache.put("k", &row_of("S1", "ST1", ""));
        cache.put_frames("k", "", &[("S9".to_owned(), "FOR9".to_owned())]);

        cache.forget_studies("k", "", &["ST1".to_owned()]);

        assert!(cache.get("k", "S1").is_none());
        assert_eq!(cache.patient_frames("k", "").len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn prune_evicts_least_recently_used_first() {
        let (cache, dir) = tmp_cache("lru");
        for i in 0..40 {
            cache.put("k", &row(&format!("S{i}"), 4096));
        }
        // Touch the second half so it is strictly newer than the first.
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let keep: Vec<String> = (20..40).map(|i| format!("S{i}")).collect();
        cache.touch("k", &keep);

        // A cap of zero forces eviction of everything the estimator can reach.
        cache.prune(0);
        let remaining = cache.stats().rows;
        assert!(remaining < 40, "prune should have evicted rows");
        // Whatever survived must come from the recently-touched half.
        for i in 0..20 {
            assert!(
                cache.get("k", &format!("S{i}")).is_none(),
                "S{i} was least-recently-used and should have been evicted first"
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn prune_sweeps_other_generations() {
        let (cache, dir) = tmp_cache("gen");
        cache.put("k", &row("S1", 16));
        // Rewrite the row as if an older renderer had produced it.
        {
            let conn = rusqlite::Connection::open(cache.path()).unwrap();
            conn.execute(
                "UPDATE series_preview SET thumb_gen = ?1",
                [THUMB_GEN - 1000],
            )
            .unwrap();
        }
        assert!(cache.get("k", "S1").is_none(), "stale gen must not be read");
        cache.prune(u64::MAX);
        assert_eq!(cache.stats().rows, 0, "stale gen must be swept");
        let _ = std::fs::remove_dir_all(dir);
    }
}
