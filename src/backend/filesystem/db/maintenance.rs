use log::{info, warn};
use rusqlite::{Connection, params};

use crate::backend::BackendError;

use super::common::{root_scope_params, root_scope_sql};

// ---------------------------------------------------------------------------
// Root recency tracking / eviction
// ---------------------------------------------------------------------------

/// Roots not reopened within this many seconds are evicted from the cache.
/// Reachable from `scan.rs` (`scan_and_sync`), outside the `db` module.
pub(in crate::backend::filesystem) const ROOT_MAX_AGE_SECS: i64 = 90 * 24 * 60 * 60;

/// Record that `root_path_str` was just accessed at `now` (unix secs).
/// Reachable from `scan.rs` (`scan_and_sync`), outside the `db` module.
pub(in crate::backend::filesystem) fn stamp_root(conn: &Connection, root_path_str: &str, now: i64) {
    if let Err(e) = conn.execute(
        "INSERT OR REPLACE INTO roots (root_path, access_time) VALUES (?1, ?2)",
        params![root_path_str, now],
    ) {
        warn!("[FS] root stamp failed for {root_path_str}: {e}");
    }
}

/// Evict every cached root whose last access is older than `max_age_secs`.
///
/// For each stale root the instances beneath it (and their references) are
/// deleted via the same prefix scope used for reads, then the `roots` row is
/// removed. This is recency-based and never inspects the disk, so it is safe
/// even when the underlying volume is offline. All deletes run in one
/// transaction.
/// Reachable from `scan.rs` (`scan_and_sync`), outside the `db` module.
pub(in crate::backend::filesystem) fn evict_stale_roots(
    conn: &Connection,
    now: i64,
    max_age_secs: i64,
) {
    let cutoff = now - max_age_secs;
    let stale: Vec<String> = {
        let mut stmt = match conn.prepare("SELECT root_path FROM roots WHERE access_time < ?1") {
            Ok(s) => s,
            Err(e) => {
                warn!("[FS] eviction prepare failed (non-fatal): {e}");
                return;
            }
        };
        match stmt.query_map(params![cutoff], |row| row.get::<_, String>(0)) {
            Ok(rows) => rows.filter_map(|r| r.ok()).collect(),
            Err(e) => {
                warn!("[FS] eviction query failed (non-fatal): {e}");
                return;
            }
        }
    };

    if stale.is_empty() {
        return;
    }

    if let Err(e) = conn.execute_batch("BEGIN") {
        warn!("[FS] eviction: BEGIN failed (non-fatal): {e}");
        return;
    }

    let mut removed_instances = 0usize;
    let scoped = format!(
        "SELECT sop_instance_uid FROM instances WHERE {}",
        root_scope_sql()
    );
    for root in &stale {
        let (root_exact, root_prefix) = root_scope_params(root);
        if let Err(e) = conn.execute(
            &format!(
                "DELETE FROM instance_references \
                 WHERE from_sop_instance_uid IN ({scoped})"
            ),
            params![root_exact, root_prefix],
        ) {
            warn!("[FS] eviction: reference delete failed for {root}: {e}");
        }
        match conn.execute(
            &format!("DELETE FROM instances WHERE {}", root_scope_sql()),
            params![root_exact, root_prefix],
        ) {
            Ok(n) => removed_instances += n,
            Err(e) => warn!("[FS] eviction: instance delete failed for {root}: {e}"),
        }
        if let Err(e) = conn.execute("DELETE FROM roots WHERE root_path = ?1", params![root]) {
            warn!("[FS] eviction: roots delete failed for {root}: {e}");
        }
    }

    if let Err(e) = conn.execute_batch("COMMIT") {
        warn!("[FS] eviction: COMMIT failed (non-fatal): {e}");
        let _ = conn.execute_batch("ROLLBACK");
        return;
    }

    info!(
        "[FS] eviction: removed {} stale root(s), {removed_instances} instance row(s)",
        stale.len()
    );
}

// ---------------------------------------------------------------------------
// Delete
// ---------------------------------------------------------------------------

/// Chunk size for `IN (...)` deletes. Kept well below SQLite's default variable
/// limit so the two extra root-scope parameters always fit alongside a chunk.
/// Only used within this file, so no visibility modifier is needed.
const DELETE_CHUNK: usize = 400;

/// Delete the given SOP instances from the index in a single transaction: their
/// outgoing reference edges, then their `instances` rows (restricted to the
/// active root). Incoming reference edges are intentionally left in place so a
/// surviving referrer renders the target as unavailable rather than losing the
/// edge. Returns the number of `instances` rows removed.
/// Reachable from `delete_impl.rs` (`delete_instances`), outside the `db` module.
pub(in crate::backend::filesystem) fn delete_sops_in_root_txn(
    conn: &Connection,
    sops: &[String],
    root_path_str: &str,
) -> Result<usize, BackendError> {
    if sops.is_empty() {
        return Ok(0);
    }
    let (root_exact, root_prefix) = root_scope_params(root_path_str);

    conn.execute_batch("BEGIN")
        .map_err(|e| BackendError(format!("delete: BEGIN failed: {e}")))?;

    let mut removed = 0usize;
    let result: Result<(), BackendError> = (|| {
        for chunk in sops.chunks(DELETE_CHUNK) {
            let placeholders = (1..=chunk.len())
                .map(|i| format!("?{i}"))
                .collect::<Vec<_>>()
                .join(",");

            // Outgoing reference edges keyed by these SOPs. Not root-scoped:
            // `instance_references` rows carry no file_path.
            let chunk_params: Vec<&dyn rusqlite::ToSql> =
                chunk.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
            conn.execute(
                &format!(
                    "DELETE FROM instance_references \
                     WHERE from_sop_instance_uid IN ({placeholders})"
                ),
                chunk_params.as_slice(),
            )
            .map_err(|e| BackendError(format!("delete: reference delete failed: {e}")))?;

            // Instance rows, restricted to the active root.
            let inst_sql = format!(
                "DELETE FROM instances WHERE sop_instance_uid IN ({placeholders}) \
                 AND (file_path = ?{a} OR file_path LIKE ?{b})",
                a = chunk.len() + 1,
                b = chunk.len() + 2
            );
            let mut inst_params = chunk_params;
            inst_params.push(&root_exact);
            inst_params.push(&root_prefix);
            removed += conn
                .execute(&inst_sql, inst_params.as_slice())
                .map_err(|e| BackendError(format!("delete: instance delete failed: {e}")))?;
        }
        Ok(())
    })();

    match result {
        Ok(()) => {
            conn.execute_batch("COMMIT")
                .map_err(|e| BackendError(format!("delete: COMMIT failed: {e}")))?;
            Ok(removed)
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build an in-memory DB with the columns eviction/delete touch.
    fn mem_db_for_eviction() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE instances (file_path TEXT PRIMARY KEY, sop_instance_uid TEXT NOT NULL);
             CREATE TABLE instance_references (
                from_sop_instance_uid TEXT NOT NULL,
                to_sop_instance_uid   TEXT NOT NULL,
                sequence_tag          TEXT NOT NULL,
                PRIMARY KEY (from_sop_instance_uid, to_sop_instance_uid, sequence_tag));
             CREATE TABLE roots (root_path TEXT PRIMARY KEY, access_time INTEGER NOT NULL);",
        )
        .unwrap();
        conn
    }

    #[test]
    fn evict_stale_roots_removes_only_expired_roots() {
        let sep = std::path::MAIN_SEPARATOR;
        let conn = mem_db_for_eviction();

        let root_old = format!("{sep}data{sep}old");
        let root_new = format!("{sep}data{sep}new");
        let old_file = format!("{root_old}{sep}img.dcm");
        let new_file = format!("{root_new}{sep}img.dcm");

        conn.execute(
            "INSERT INTO instances (file_path, sop_instance_uid) VALUES (?1, 'sop-old'), (?2, 'sop-new')",
            params![old_file, new_file],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO instance_references (from_sop_instance_uid, to_sop_instance_uid, sequence_tag) \
             VALUES ('sop-old', 'x', 't'), ('sop-new', 'y', 't')",
            [],
        )
        .unwrap();

        let now = 1_000_000_000i64;
        let max_age = ROOT_MAX_AGE_SECS;
        // old root last seen just past the retention window; new root seen now.
        stamp_root(&conn, &root_old, now - max_age - 1);
        stamp_root(&conn, &root_new, now);

        evict_stale_roots(&conn, now, max_age);

        let remaining_files: Vec<String> = {
            let mut stmt = conn
                .prepare("SELECT file_path FROM instances ORDER BY file_path")
                .unwrap();
            stmt.query_map([], |r| r.get::<_, String>(0))
                .unwrap()
                .filter_map(|r| r.ok())
                .collect()
        };
        assert_eq!(
            remaining_files,
            vec![new_file],
            "only the fresh root's instances survive"
        );

        let remaining_refs: i64 = conn
            .query_row("SELECT COUNT(*) FROM instance_references", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            remaining_refs, 1,
            "orphaned references of the evicted root are gone"
        );

        let remaining_roots: Vec<String> = {
            let mut stmt = conn.prepare("SELECT root_path FROM roots").unwrap();
            stmt.query_map([], |r| r.get::<_, String>(0))
                .unwrap()
                .filter_map(|r| r.ok())
                .collect()
        };
        assert_eq!(
            remaining_roots,
            vec![root_new],
            "the evicted root row is removed"
        );
    }

    #[test]
    fn delete_sops_in_root_txn_is_root_scoped_and_keeps_incoming_refs() {
        let sep = std::path::MAIN_SEPARATOR;
        let conn = mem_db_for_eviction();
        let root_a = format!("{sep}data{sep}A");
        let root_b = format!("{sep}data{sep}B");
        // 'plan' exists under both roots (dataset copied); 'struct' only under A.
        conn.execute(
            "INSERT INTO instances (file_path, sop_instance_uid) VALUES \
             (?1,'plan'),(?2,'plan'),(?3,'struct')",
            params![
                format!("{root_a}{sep}plan.dcm"),
                format!("{root_b}{sep}plan.dcm"),
                format!("{root_a}{sep}struct.dcm")
            ],
        )
        .unwrap();
        // Outgoing edge from 'plan', plus an incoming edge to 'struct' from an
        // external 'dose' that is NOT being deleted.
        conn.execute(
            "INSERT INTO instance_references (from_sop_instance_uid, to_sop_instance_uid, sequence_tag) \
             VALUES ('plan','struct','t'),('dose','struct','t')",
            [],
        )
        .unwrap();

        let removed = delete_sops_in_root_txn(&conn, &["plan".to_owned()], &root_a).unwrap();
        assert_eq!(removed, 1, "only the root-A 'plan' instance row is deleted");

        let plan_rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM instances WHERE sop_instance_uid='plan'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(plan_rows, 1, "the root-B duplicate of 'plan' survives");

        let plan_out: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM instance_references WHERE from_sop_instance_uid='plan'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(plan_out, 0, "outgoing edges of the deleted SOP are removed");

        let dose_ref: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM instance_references WHERE from_sop_instance_uid='dose'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            dose_ref, 1,
            "incoming edge from an undeleted referrer survives"
        );
    }
}
