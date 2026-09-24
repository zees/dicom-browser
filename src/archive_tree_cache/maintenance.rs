//! Size reporting, pruning, eviction and clearing of the archive tree cache.

use log::info;

use super::schema::{TABLES, now_secs, open_db, soft_fail};
use super::{ArchiveTreeCache, SNAPSHOT_GEN};

/// What the Settings dialog reports about the cache.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TreeCacheStats {
    /// Archives with a stored snapshot.
    pub archives: u64,
    pub patients: u64,
    pub studies: u64,
    /// Size of the database file (plus its WAL) on disk.
    pub bytes: u64,
}

impl ArchiveTreeCache {
    pub fn stats(&self) -> TreeCacheStats {
        let conn = match open_db(&self.db_path) {
            Ok(c) => c,
            Err(e) => {
                soft_fail("open", e);
                return TreeCacheStats::default();
            }
        };
        let count = |table: &str| {
            conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap_or(0)
            .max(0) as u64
        };
        TreeCacheStats {
            archives: count("archive_snapshot"),
            patients: count("archive_patient"),
            studies: count("archive_study"),
            bytes: crate::sqlite_cache::db_disk_bytes(&self.db_path),
        }
    }

    /// Sweep snapshots of an older format generation, then those past the hard
    /// age cut, then — beyond `max_bytes` — whole snapshots least recently used.
    ///
    /// Eviction is by **whole snapshot**, never by row: half an archive's
    /// patient list is a list that claims things no query said. Run once at
    /// startup, off the UI thread. Best-effort throughout.
    pub fn prune(&self, max_bytes: u64, max_age_days: u64) {
        let conn = match open_db(&self.db_path) {
            Ok(c) => c,
            Err(e) => return soft_fail("open", e),
        };

        // Old format, then too old to be painted. Both are answered by dropping
        // the archive outright — there is no partial state worth keeping.
        let stale: Vec<String> = {
            let cutoff = now_secs() - (max_age_days as i64).saturating_mul(86_400);
            let mut stmt = match conn.prepare(
                "SELECT archive_key FROM archive_snapshot
                   WHERE snapshot_gen <> ?1 OR fetched_at < ?2",
            ) {
                Ok(s) => s,
                Err(e) => return soft_fail("select stale", e),
            };
            let rows = stmt.query_map(rusqlite::params![SNAPSHOT_GEN, cutoff], |r| {
                r.get::<_, String>(0)
            });
            match rows {
                Ok(rows) => rows.filter_map(Result::ok).collect(),
                Err(e) => return soft_fail("select stale", e),
            }
        };
        for key in &stale {
            self.forget_archive(key);
        }
        if !stale.is_empty() {
            info!(
                "[archive_tree_cache] dropped {} stale or outdated snapshot(s)",
                stale.len()
            );
        }

        // Size cap. The file grows in pages, so evicting one snapshot and
        // re-measuring would not shrink it until a VACUUM; instead evict
        // least-recently-used snapshots while over the cap, then reclaim once.
        if crate::sqlite_cache::db_disk_bytes(&self.db_path) <= max_bytes {
            return;
        }
        let victims: Vec<String> = {
            let mut stmt = match conn
                .prepare("SELECT archive_key FROM archive_snapshot ORDER BY last_used_at ASC")
            {
                Ok(s) => s,
                Err(e) => return soft_fail("select lru", e),
            };
            let rows = stmt.query_map([], |r| r.get::<_, String>(0));
            match rows {
                Ok(rows) => rows.filter_map(Result::ok).collect(),
                Err(e) => return soft_fail("select lru", e),
            }
        };
        // Keep the most recently used one whatever its size: evicting every
        // snapshot would leave the cache permanently empty on an archive whose
        // single tree is larger than the cap, which is worse than being over it.
        let mut evicted = 0usize;
        for key in victims.iter().take(victims.len().saturating_sub(1)) {
            self.forget_archive(key);
            evicted += 1;
            if crate::sqlite_cache::db_disk_bytes(&self.db_path) <= max_bytes {
                break;
            }
        }
        if evicted > 0 {
            if let Err(e) = conn.execute_batch("VACUUM") {
                soft_fail("vacuum", e);
            }
            info!("[archive_tree_cache] evicted {evicted} least-recently-used snapshot(s)");
        }
    }

    /// Drop everything stored for one archive — its snapshot row, its patients,
    /// its studies and its probe state.
    ///
    /// Called when a saved connection is deleted or re-addressed, and when its
    /// [`ArchiveCacheMode`](crate::config::ArchiveCacheMode) is switched away
    /// from `RememberAndUpdate`. A cache that is switched off must discard what
    /// it holds, not merely stop adding to it — anything else leaves patient
    /// data on disk for a user who explicitly said no (plan-46 §6.1).
    pub fn forget_archive(&self, archive_key: &str) {
        let conn = match open_db(&self.db_path) {
            Ok(c) => c,
            Err(e) => return soft_fail("open", e),
        };
        let mut dropped = 0usize;
        for table in TABLES {
            match conn.execute(
                &format!("DELETE FROM {table} WHERE archive_key = ?1"),
                [archive_key],
            ) {
                Ok(n) => dropped += n,
                Err(e) => soft_fail("forget_archive", e),
            }
        }
        if dropped > 0 {
            info!("[archive_tree_cache] dropped {dropped} row(s) for {archive_key}");
        }
    }

    /// Drop the archive's patient and study rows but keep its probe state.
    ///
    /// This is what switching a connection to `ProbeStateOnly` means: no
    /// patient data on disk, but the feed cursor survives, so plan-41's
    /// per-patient change markers resume from where the last session left off
    /// instead of silently resetting (plan-46 §6.1).
    pub fn forget_patients(&self, archive_key: &str) {
        let conn = match open_db(&self.db_path) {
            Ok(c) => c,
            Err(e) => return soft_fail("open", e),
        };
        for table in ["archive_patient", "archive_study"] {
            if let Err(e) = conn.execute(
                &format!("DELETE FROM {table} WHERE archive_key = ?1"),
                [archive_key],
            ) {
                soft_fail("forget_patients", e);
            }
        }
        // The row stays for its `probe_state`, but must no longer describe a
        // tree: zero counts and `complete = 0`, so a probe against it can only
        // answer `Unknown`.
        if let Err(e) = conn.execute(
            "UPDATE archive_snapshot SET complete = 0, patient_count = 0, study_count = 0
               WHERE archive_key = ?1",
            [archive_key],
        ) {
            soft_fail("forget_patients", e);
        }
    }

    /// Drop everything. Wired to the Settings button and to the global master
    /// switch being turned off.
    pub fn clear(&self) {
        let conn = match open_db(&self.db_path) {
            Ok(c) => c,
            Err(e) => return soft_fail("open", e),
        };
        for table in TABLES {
            if let Err(e) = conn.execute(&format!("DELETE FROM {table}"), []) {
                soft_fail("clear", e);
            }
        }
        if let Err(e) = conn.execute_batch("VACUUM") {
            soft_fail("vacuum", e);
        }
    }
}
