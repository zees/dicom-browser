//! Size reporting, pruning and clearing of the RT bundle cache.

use log::info;

use super::schema::{
    CAPS_TABLE, DETAIL_TABLE, PREVIEW_TABLE, TABLES, now_secs, open_db, soft_fail,
};
use super::{
    DEFAULT_MAX_DETAILS, DEFAULT_MAX_PREVIEWS, RT_DETAIL_GEN, RT_PREVIEW_GEN, RT_SCAN_GEN,
    RtBundleCache,
};

/// What the Settings dialog reports about the cache.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RtCacheStats {
    /// Rows across the three metadata tables.
    pub rows: u64,
    /// Stored preview images.
    pub previews: u64,
    /// Size of the database file (plus its WAL) on disk.
    pub bytes: u64,
}

impl RtBundleCache {
    pub fn stats(&self) -> RtCacheStats {
        let rows = match open_db(&self.db_path) {
            Ok(conn) => TABLES
                .iter()
                .map(|t| {
                    conn.query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| {
                        r.get::<_, i64>(0)
                    })
                    .unwrap_or(0)
                    .max(0) as u64
                })
                .sum(),
            Err(e) => {
                soft_fail("open", e);
                0
            }
        };
        let previews = match open_db(&self.db_path) {
            Ok(conn) => conn
                .query_row(&format!("SELECT COUNT(*) FROM {PREVIEW_TABLE}"), [], |r| {
                    r.get::<_, i64>(0)
                })
                .unwrap_or(0)
                .max(0) as u64,
            Err(e) => {
                soft_fail("open", e);
                0
            }
        };
        RtCacheStats {
            rows,
            previews,
            bytes: crate::sqlite_cache::db_disk_bytes(&self.db_path),
        }
    }

    /// Sweep rows of an older scan generation, then rows no live query has
    /// confirmed for `max_unseen_days`, then — beyond `max_rows` — the least
    /// recently used.
    ///
    /// The unseen sweep is the *only* mechanism that removes an object that has
    /// genuinely disappeared from an archive. It is deliberately slow: a row
    /// missing from one query may simply be invisible to that session's
    /// credential, and deleting it there would make every open of the wider
    /// session a cold scan again.
    ///
    /// Run once at startup, off the UI thread. Best-effort throughout.
    pub fn prune(&self, max_rows: u64, max_unseen_days: u64) {
        self.prune_side_table(
            PREVIEW_TABLE,
            "preview_gen",
            RT_PREVIEW_GEN,
            DEFAULT_MAX_PREVIEWS,
        );
        self.prune_side_table(
            DETAIL_TABLE,
            "detail_gen",
            RT_DETAIL_GEN,
            DEFAULT_MAX_DETAILS,
        );
        let conn = match open_db(&self.db_path) {
            Ok(c) => c,
            Err(e) => return soft_fail("open", e),
        };

        let mut stale = 0usize;
        for table in TABLES {
            match conn.execute(
                &format!("DELETE FROM {table} WHERE scan_gen <> ?1"),
                [RT_SCAN_GEN],
            ) {
                Ok(n) => stale += n,
                Err(e) => soft_fail("sweep stale generations", e),
            }
        }
        // A verdict was reached by comparing infos of one generation; a new
        // extraction is checked again.
        if let Err(e) = conn.execute(
            &format!("DELETE FROM {CAPS_TABLE} WHERE scan_gen <> ?1"),
            [RT_SCAN_GEN],
        ) {
            soft_fail("sweep stale verdicts", e);
        }
        if stale > 0 {
            info!("[rt_bundle_cache] dropped {stale} row(s) from an older scan generation");
        }

        let cutoff = now_secs() - (max_unseen_days as i64).saturating_mul(86_400);
        let mut unseen = 0usize;
        for table in TABLES {
            match conn.execute(
                &format!("DELETE FROM {table} WHERE last_seen_at < ?1"),
                [cutoff],
            ) {
                Ok(n) => unseen += n,
                Err(e) => soft_fail("sweep unseen rows", e),
            }
        }
        if unseen > 0 {
            info!("[rt_bundle_cache] dropped {unseen} row(s) unseen for {max_unseen_days} day(s)");
        }

        // Row cap, oldest-used first. Applied per table so one runaway table
        // cannot starve the others.
        let per_table = (max_rows / TABLES.len() as u64).max(1);
        for table in TABLES {
            let count = conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| {
                    r.get::<_, i64>(0)
                })
                .unwrap_or(0)
                .max(0) as u64;
            if count > per_table {
                let over = count - per_table;
                if let Err(e) = conn.execute(
                    &format!(
                        "DELETE FROM {table} WHERE rowid IN (
                             SELECT rowid FROM {table} ORDER BY last_used_at ASC LIMIT ?1)"
                    ),
                    [over as i64],
                ) {
                    soft_fail("evict lru", e);
                } else {
                    info!(
                        "[rt_bundle_cache] evicted {over} least-recently-used row(s) from {table}"
                    );
                }
            }
        }
    }

    /// Sweep a side table — the previews or the details: first any row of
    /// another generation (`gen_col` ≠ `generation`), then — beyond `max_rows`
    /// — the least recently used.
    ///
    /// Kept apart from the metadata sweeps because neither has a staleness of
    /// its own (each lives and dies with the object it was built from) and
    /// each has its own generation and its own cap.
    fn prune_side_table(&self, table: &str, gen_col: &str, generation: i64, max_rows: u64) {
        let conn = match open_db(&self.db_path) {
            Ok(c) => c,
            Err(e) => return soft_fail("open", e),
        };
        match conn.execute(
            &format!("DELETE FROM {table} WHERE {gen_col} <> ?1"),
            [generation],
        ) {
            Ok(n) if n > 0 => {
                info!("[rt_bundle_cache] dropped {n} row(s) of {table} from an older generation");
            }
            Ok(_) => {}
            Err(e) => soft_fail(&format!("sweep stale {table}"), e),
        }
        let count = conn
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap_or(0)
            .max(0) as u64;
        if count > max_rows {
            let over = count - max_rows;
            match conn.execute(
                &format!(
                    "DELETE FROM {table} WHERE rowid IN (
                         SELECT rowid FROM {table} ORDER BY last_used_at ASC LIMIT ?1)"
                ),
                [over as i64],
            ) {
                Ok(_) => {
                    info!("[rt_bundle_cache] evicted {over} least-recently-used row(s) of {table}")
                }
                Err(e) => soft_fail(&format!("evict lru {table}"), e),
            }
        }
    }

    /// Drop every row belonging to one archive.
    ///
    /// Called when a saved connection is deleted, or when editing one changes
    /// its address (and so its `archive_key`). The 30-day unseen sweep would
    /// eventually catch these rows, but deleting a connection is an explicit
    /// "I am done with this archive" and its plan labels, structure set names
    /// and UIDs should go with it rather than linger for a month.
    pub fn forget_archive(&self, archive_key: &str) {
        let conn = match open_db(&self.db_path) {
            Ok(c) => c,
            Err(e) => return soft_fail("open", e),
        };
        let mut dropped = 0usize;
        for table in TABLES
            .iter()
            .copied()
            .chain([PREVIEW_TABLE, DETAIL_TABLE, CAPS_TABLE])
        {
            match conn.execute(
                &format!("DELETE FROM {table} WHERE archive_key = ?1"),
                [archive_key],
            ) {
                Ok(n) => dropped += n,
                Err(e) => soft_fail("forget_archive", e),
            }
        }
        if dropped > 0 {
            info!("[rt_bundle_cache] dropped {dropped} row(s) for {archive_key}");
        }
    }

    /// Drop everything. Wired to the Settings button.
    pub fn clear(&self) {
        let conn = match open_db(&self.db_path) {
            Ok(c) => c,
            Err(e) => return soft_fail("open", e),
        };
        for table in TABLES
            .iter()
            .copied()
            .chain([PREVIEW_TABLE, DETAIL_TABLE, CAPS_TABLE])
        {
            if let Err(e) = conn.execute(&format!("DELETE FROM {table}"), []) {
                soft_fail("clear", e);
            }
        }
        if let Err(e) = conn.execute_batch("VACUUM") {
            soft_fail("vacuum", e);
        }
    }
}
