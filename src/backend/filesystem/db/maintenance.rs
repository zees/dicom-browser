use log::warn;
use rusqlite::{Connection, params};

use crate::backend::BackendError;

use super::common::root_scope_params;
use super::write::sweep_orphan_uids;

// ---------------------------------------------------------------------------
// Root recency tracking
// ---------------------------------------------------------------------------

/// Record that the root this index describes was opened at `now` (unix secs).
/// Retention is per index file (`index_files::sweep`), which reads this row.
/// Reachable from `scan.rs` (`scan_and_sync`), outside the `db` module.
pub(in crate::backend::filesystem) fn stamp_root(conn: &Connection, root_path_str: &str, now: i64) {
    if let Err(e) = conn.execute(
        "INSERT INTO meta (id, root_path, created_at, last_opened_at) VALUES (1, ?1, ?2, ?2) \
         ON CONFLICT(id) DO UPDATE SET root_path = excluded.root_path, \
                                       last_opened_at = excluded.last_opened_at",
        params![root_path_str, now],
    ) {
        warn!("[FS] root stamp failed for {root_path_str}: {e}");
    }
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

            // Outgoing reference edges keyed by these SOPs. The index holds
            // one root, so these are this root's edges only (plan-84 §2).
            let chunk_params: Vec<&dyn rusqlite::ToSql> =
                chunk.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
            conn.execute(
                &format!(
                    "DELETE FROM ref_edge \
                     WHERE from_id IN (SELECT id FROM ref_uid WHERE uid IN ({placeholders}))"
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
            sweep_orphan_uids(conn);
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
    use crate::backend::filesystem::db::schema::{create_reference_schema, create_schema};
    use crate::backend::filesystem::db::write::insert_reference;

    /// The columns delete touches, plus the real reference tables.
    fn mem_db_for_delete() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE instances (file_path TEXT PRIMARY KEY, sop_instance_uid TEXT NOT NULL);",
        )
        .unwrap();
        create_reference_schema(&conn).unwrap();
        conn
    }

    fn edge(conn: &Connection, from: &str, to: &str) {
        insert_reference(conn, from, to, "", "", "", "t", "seq").unwrap();
    }

    #[test]
    fn stamp_root_keeps_the_creation_time_and_moves_last_opened() {
        let conn = Connection::open_in_memory().unwrap();
        create_schema(&conn).unwrap();
        stamp_root(&conn, "/data/R", 100);
        stamp_root(&conn, "/data/R", 250);
        let (root, created, opened): (String, i64, i64) = conn
            .query_row(
                "SELECT root_path, created_at, last_opened_at FROM meta",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!((root.as_str(), created, opened), ("/data/R", 100, 250));
    }

    #[test]
    fn delete_sops_in_root_txn_is_root_scoped_and_keeps_incoming_refs() {
        let sep = std::path::MAIN_SEPARATOR;
        let conn = mem_db_for_delete();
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
        edge(&conn, "plan", "struct");
        edge(&conn, "dose", "struct");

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
        // 'plan' made the only edge it was part of; its UID row goes with it.
        // 'struct' and 'dose' still have an edge between them.
        let mut uids: Vec<String> = conn
            .prepare("SELECT uid FROM ref_uid ORDER BY uid")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        uids.sort();
        assert_eq!(uids, ["dose", "struct"]);
    }
}
