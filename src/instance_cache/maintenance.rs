//! Stats, eviction, retention, reconcile and the forgetting hooks of the
//! instance cache (plan-50 §4.5–§4.6).
//!
//! Every deletion removes the files first and the rows after, so a crash in
//! between leaves rows without blobs — which a read treats as a miss and
//! removes — never blobs that a row still promises.

use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, SystemTime};

use log::info;
use rusqlite::{Connection, ToSql};

use super::schema::{now_secs, open_db};
use super::{EVICT_TARGET_PERCENT, GRACE_SECS, INSTANCE_CACHE_GEN, InstanceCache, lock, soft_fail};

/// A blob or temp file younger than this is never treated as an orphan: the
/// writer may be between its rename and its insert.
const ORPHAN_MIN_AGE: Duration = Duration::from_secs(10 * 60);

/// What the Settings dialog reports about the cache.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InstanceCacheStats {
    pub instances: u64,
    pub series: u64,
    pub archives: u64,
    /// Sum of the stored files' sizes.
    pub bytes: u64,
}

/// Sum of `bytes` over every row.
pub(super) fn total_bytes(conn: &Connection) -> u64 {
    conn.query_row("SELECT COALESCE(SUM(bytes), 0) FROM instance", [], |r| {
        r.get::<_, i64>(0)
    })
    .unwrap_or(0)
    .max(0) as u64
}

impl InstanceCache {
    /// Open the index, unless it does not exist yet — none of the operations
    /// here has anything to do on a store that was never written.
    fn open_existing(&self) -> Option<Connection> {
        if !self.db_path().exists() {
            return None;
        }
        match open_db(&self.db_path()) {
            Ok(c) => Some(c),
            Err(e) => {
                soft_fail("open", e);
                None
            }
        }
    }

    /// Forget the running byte total; it is measured again on the next write.
    pub(super) fn invalidate_total(&self) {
        *lock(&self.inner.total_bytes) = None;
    }

    pub fn stats(&self) -> InstanceCacheStats {
        let Some(conn) = self.open_existing() else {
            return InstanceCacheStats::default();
        };
        conn.query_row(
            "SELECT COUNT(*),
                    COUNT(DISTINCT archive_key || char(0) || series_uid),
                    COUNT(DISTINCT archive_key),
                    COALESCE(SUM(bytes), 0)
             FROM instance",
            [],
            |r| {
                Ok(InstanceCacheStats {
                    instances: r.get::<_, i64>(0)?.max(0) as u64,
                    series: r.get::<_, i64>(1)?.max(0) as u64,
                    archives: r.get::<_, i64>(2)?.max(0) as u64,
                    bytes: r.get::<_, i64>(3)?.max(0) as u64,
                })
            },
        )
        .unwrap_or_else(|e| {
            soft_fail("stats", e);
            InstanceCacheStats::default()
        })
    }

    /// Delete the rows matching `filter` (an SQL condition over `instance`)
    /// and their blobs, files first. Returns how many rows went.
    fn delete_where(&self, conn: &mut Connection, filter: &str, params: &[&dyn ToSql]) -> usize {
        let doomed: Vec<(i64, String)> = {
            let sql = format!("SELECT rowid, blob FROM instance WHERE {filter}");
            let mut stmt = match conn.prepare(&sql) {
                Ok(s) => s,
                Err(e) => {
                    soft_fail("prepare delete", e);
                    return 0;
                }
            };
            match stmt.query_map(params, |r| Ok((r.get(0)?, r.get(1)?))) {
                Ok(rows) => rows.filter_map(Result::ok).collect(),
                Err(e) => {
                    soft_fail("select doomed rows", e);
                    return 0;
                }
            }
        };
        if doomed.is_empty() {
            return 0;
        }
        // A blob that cannot be removed (mapped by an open hex view on
        // Windows, plan-74) keeps its row, so the next sweep tries again.
        let blobs = self.blobs_dir();
        let doomed: Vec<(i64, String)> = doomed
            .into_iter()
            .filter(|(_, blob)| match std::fs::remove_file(blobs.join(blob)) {
                Ok(()) => true,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
                Err(e) => {
                    soft_fail("remove blob (kept for the next sweep)", e);
                    false
                }
            })
            .collect();
        if doomed.is_empty() {
            return 0;
        }
        let tx = match conn.transaction() {
            Ok(t) => t,
            Err(e) => {
                soft_fail("begin transaction", e);
                return 0;
            }
        };
        let mut deleted = 0;
        {
            let mut stmt = match tx.prepare("DELETE FROM instance WHERE rowid = ?1") {
                Ok(s) => s,
                Err(e) => {
                    soft_fail("prepare row delete", e);
                    return 0;
                }
            };
            for (rowid, _) in &doomed {
                match stmt.execute([rowid]) {
                    Ok(n) => deleted += n,
                    Err(e) => soft_fail("delete row", e),
                }
            }
        }
        if let Err(e) = tx.commit() {
            soft_fail("commit", e);
        }
        self.invalidate_total();
        deleted
    }

    /// Drop every instance of one archive — a connection deleted or
    /// re-addressed, or its switch turned off.
    pub fn forget_archive(&self, archive_key: &str) {
        let Some(mut conn) = self.open_existing() else {
            return;
        };
        let n = self.delete_where(&mut conn, "archive_key = ?1", &[&archive_key]);
        if n > 0 {
            info!("[instance_cache] dropped {n} instance(s) of {archive_key}");
        }
    }

    /// Drop every instance of these studies in one archive — a change-feed
    /// mark, or a reload that found them changed.
    pub fn forget_studies(&self, archive_key: &str, study_uids: &[String]) {
        if study_uids.is_empty() {
            return;
        }
        let Some(mut conn) = self.open_existing() else {
            return;
        };
        let mut n = 0;
        for study in study_uids {
            n += self.delete_where(
                &mut conn,
                "archive_key = ?1 AND study_uid = ?2",
                &[&archive_key, study],
            );
        }
        if n > 0 {
            info!(
                "[instance_cache] dropped {n} instance(s) over {} changed study(ies)",
                study_uids.len()
            );
        }
    }

    /// Drop these instances of one archive — deleted on the archive, or a
    /// cached file that no longer parses.
    pub fn forget_instances(&self, archive_key: &str, sop_uids: &[String]) {
        if sop_uids.is_empty() {
            return;
        }
        let Some(mut conn) = self.open_existing() else {
            return;
        };
        let mut n = 0;
        for sop in sop_uids {
            n += self.delete_where(
                &mut conn,
                "archive_key = ?1 AND sop_uid = ?2",
                &[&archive_key, sop],
            );
        }
        if n > 0 {
            info!("[instance_cache] dropped {n} deleted instance(s)");
        }
    }

    /// Drop everything (Settings → Clear, or the global switch turned off).
    pub fn clear(&self) {
        if let Some(conn) = self.open_existing() {
            if let Err(e) = conn.execute("DELETE FROM instance", []) {
                soft_fail("clear", e);
            }
            if let Err(e) = conn.execute_batch("VACUUM") {
                soft_fail("vacuum", e);
            }
        }
        for dir in [self.blobs_dir(), self.tmp_dir()] {
            if let Err(e) = std::fs::remove_dir_all(&dir)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                soft_fail("remove cache files", e);
            }
        }
        self.invalidate_total();
        info!("[instance_cache] cleared {}", self.dir().display());
    }

    /// Delete entries not accessed within the retention period, then evict
    /// whole series down to the size limit. Run at startup and whenever the
    /// user lowers a bound.
    pub fn enforce_limits(&self) {
        let Some(mut conn) = self.open_existing() else {
            return;
        };
        let retention_secs = i64::from(self.limits().retention_days) * 86_400;
        let cutoff = now_secs() - retention_secs.max(GRACE_SECS);
        let n = self.delete_where(&mut conn, "last_access < ?1", &[&cutoff]);
        if n > 0 {
            info!(
                "[instance_cache] dropped {n} instance(s) unused for more than {} day(s)",
                self.limits().retention_days
            );
        }
        self.evict_to_size(&mut conn);
    }

    /// Evict least-recently-used **whole series** until the store is under
    /// [`EVICT_TARGET_PERCENT`] of its limit (plan-50 §4.6). A partial series
    /// is of little use: with C-MOVE series mode, one missing instance means
    /// moving the whole series again anyway. Series accessed within
    /// [`GRACE_SECS`] are never touched.
    pub(super) fn evict_to_size(&self, conn: &mut Connection) {
        let max = self.limits().max_bytes;
        let mut total = total_bytes(conn);
        if total > max {
            let target = max / 100 * EVICT_TARGET_PERCENT;
            let cutoff = now_secs() - GRACE_SECS;
            let candidates: Vec<(String, String, i64)> = {
                let mut stmt = match conn.prepare(
                    "SELECT archive_key, series_uid, MAX(last_access) AS la, SUM(bytes)
                     FROM instance
                     GROUP BY archive_key, series_uid
                     HAVING la < ?1
                     ORDER BY la ASC",
                ) {
                    Ok(s) => s,
                    Err(e) => return soft_fail("prepare eviction", e),
                };
                match stmt.query_map([cutoff], |r| Ok((r.get(0)?, r.get(1)?, r.get(3)?))) {
                    Ok(rows) => rows.filter_map(Result::ok).collect(),
                    Err(e) => return soft_fail("select eviction candidates", e),
                }
            };
            let mut evicted = 0usize;
            for (key, series, bytes) in candidates {
                if total <= target {
                    break;
                }
                self.delete_where(
                    conn,
                    "archive_key = ?1 AND series_uid = ?2",
                    &[&key, &series],
                );
                total = total.saturating_sub(bytes.max(0) as u64);
                evicted += 1;
            }
            if evicted > 0 {
                info!(
                    "[instance_cache] evicted {evicted} least-recently-used series to stay \
                     under {:.1} GB",
                    max as f64 / (1024.0 * 1024.0 * 1024.0)
                );
            }
        }
        *lock(&self.inner.total_bytes) = Some(total_bytes(conn));
    }

    /// Make the index and the files agree again: drop rows of another
    /// generation and rows whose blob is missing, and delete blobs no row
    /// names and abandoned temp files. Run at startup, on a background
    /// thread.
    pub fn reconcile(&self) {
        let Some(mut conn) = self.open_existing() else {
            return;
        };
        let stale = self.delete_where(&mut conn, "gen <> ?1", &[&INSTANCE_CACHE_GEN]);

        let rows: Vec<(i64, String)> = {
            let mut stmt = match conn.prepare("SELECT rowid, blob FROM instance") {
                Ok(s) => s,
                Err(e) => return soft_fail("prepare reconcile", e),
            };
            match stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))) {
                Ok(rows) => rows.filter_map(Result::ok).collect(),
                Err(e) => return soft_fail("reconcile rows", e),
            }
        };
        let blobs = self.blobs_dir();
        let missing: Vec<i64> = rows
            .iter()
            .filter(|(_, blob)| !blobs.join(blob).is_file())
            .map(|(rowid, _)| *rowid)
            .collect();
        for rowid in &missing {
            if let Err(e) = conn.execute("DELETE FROM instance WHERE rowid = ?1", [rowid]) {
                soft_fail("drop row without blob", e);
            }
        }

        let named: HashSet<&str> = rows.iter().map(|(_, b)| b.as_str()).collect();
        let mut orphans = 0usize;
        for entry in walkdir::WalkDir::new(&blobs)
            .into_iter()
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_file())
        {
            let Ok(rel) = entry.path().strip_prefix(&blobs) else {
                continue;
            };
            let rel = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            if !named.contains(rel.as_str())
                && is_old(entry.path())
                && std::fs::remove_file(entry.path()).is_ok()
            {
                orphans += 1;
            }
        }
        if let Ok(dir) = std::fs::read_dir(self.tmp_dir()) {
            for entry in dir.filter_map(Result::ok) {
                if is_old(&entry.path()) {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        self.invalidate_total();
        if stale + missing.len() + orphans > 0 {
            info!(
                "[instance_cache] reconcile: {stale} stale row(s), {} row(s) without a file, \
                 {orphans} orphan file(s)",
                missing.len()
            );
        }
    }
}

/// Whether a file was last written longer ago than [`ORPHAN_MIN_AGE`].
fn is_old(path: &Path) -> bool {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .is_some_and(|age| age >= ORPHAN_MIN_AGE)
}
