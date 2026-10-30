//! Schema creation and connection setup for the RT bundle cache.
//!
//! Four tables, one per info type (`rt_kos` holds the Key Object Selections a
//! dose baseline is built from, plan-73), so every column is typed rather than a
//! union table of mostly-NULL columns. They share an identity/bookkeeping
//! prefix:
//!
//! - `archive_key`, `sop_uid` — the primary key, see the module docs;
//! - `study_uid`, `series_uid`, `sop_class_uid` — the retrieval address;
//! - `state` (`ok` / `error`) and `fetch_error`;
//! - `scan_gen`, `built_at`;
//! - `last_used_at` — this scope was opened (LRU);
//! - `last_seen_at` — a live query still listed this SOP UID (staleness).
//!
//! `Option<String>` maps to `''`, `Option<i32>` to NULL, and `extent_mm` to six
//! REALs that are NULL as a group.
//!
//! A fourth table, `rt_preview`, holds the rendered bundle preview PNGs. It is
//! the only table carrying a blob, so it keeps its own generation
//! (`RT_PREVIEW_GEN`) and its own row cap rather than sharing the metadata
//! tables' sweeps.
//!
//! `rt_detail` holds what the RT bundle tree shows inside a plan or structure
//! set (plan-72) as one JSON payload per object. Like the previews it keeps
//! its own generation (`RT_DETAIL_GEN`) and row cap.
//!
//! A sixth, `rt_query_caps`, holds one verdict per archive and RT kind: whether
//! that archive's instance-level query answers were checked against a real
//! header read (plan-57 §4). A missing row means "not checked yet".
//!
//! Every table is created with `IF NOT EXISTS` on each open, so a cache written
//! by an older build gains the table without a migration.

use std::path::Path;

use rusqlite::Connection;

use crate::sqlite_cache::open_cache_db;

pub(super) use crate::sqlite_cache::now_secs;

/// The identity and bookkeeping columns every RT table carries.
const COMMON_COLS: &str = "
    archive_key   TEXT NOT NULL,
    sop_uid       TEXT NOT NULL,
    study_uid     TEXT NOT NULL DEFAULT '',
    series_uid    TEXT NOT NULL DEFAULT '',
    sop_class_uid TEXT NOT NULL DEFAULT '',
    state         TEXT NOT NULL DEFAULT 'ok',
    fetch_error   TEXT NOT NULL DEFAULT '',
    scan_gen      INTEGER NOT NULL,
    built_at      INTEGER NOT NULL,
    last_used_at  INTEGER NOT NULL,
    last_seen_at  INTEGER NOT NULL";

/// Column list shared by every read, in the order [`super::read`] expects.
pub(super) const COMMON_SELECT: &str =
    "sop_uid, study_uid, series_uid, sop_class_uid, state, fetch_error";

fn init_sql() -> String {
    format!(
        "CREATE TABLE IF NOT EXISTS rt_plan (
            {COMMON_COLS},
            plan_label       TEXT NOT NULL DEFAULT '',
            plan_name        TEXT NOT NULL DEFAULT '',
            plan_date        TEXT NOT NULL DEFAULT '',
            plan_time        TEXT NOT NULL DEFAULT '',
            num_beams        INTEGER NOT NULL DEFAULT 0,
            num_tx_beams     INTEGER,
            ref_rtstruct_uid TEXT NOT NULL DEFAULT '',
            ref_images       TEXT NOT NULL DEFAULT '',
            PRIMARY KEY (archive_key, sop_uid)
        );
        CREATE TABLE IF NOT EXISTS rt_struct (
            {COMMON_COLS},
            ss_label TEXT NOT NULL DEFAULT '',
            ss_date  TEXT NOT NULL DEFAULT '',
            ss_time  TEXT NOT NULL DEFAULT '',
            num_rois INTEGER NOT NULL DEFAULT 0,
            ref_images TEXT NOT NULL DEFAULT '',
            PRIMARY KEY (archive_key, sop_uid)
        );
        CREATE TABLE IF NOT EXISTS rt_dose (
            {COMMON_COLS},
            dose_comment           TEXT NOT NULL DEFAULT '',
            dose_type              TEXT NOT NULL DEFAULT '',
            dose_summation_type    TEXT NOT NULL DEFAULT '',
            ref_plan_uid           TEXT NOT NULL DEFAULT '',
            ref_rtstruct_uid       TEXT NOT NULL DEFAULT '',
            ref_beam_number        INTEGER,
            frame_of_reference_uid TEXT NOT NULL DEFAULT '',
            ext_min_x REAL, ext_min_y REAL, ext_min_z REAL,
            ext_max_x REAL, ext_max_y REAL, ext_max_z REAL,
            grid       TEXT NOT NULL DEFAULT '',
            dose_units TEXT NOT NULL DEFAULT '',
            encoding      TEXT NOT NULL DEFAULT '',
            content_label TEXT NOT NULL DEFAULT '',
            PRIMARY KEY (archive_key, sop_uid)
        );
        CREATE TABLE IF NOT EXISTS rt_kos (
            {COMMON_COLS},
            title              TEXT NOT NULL DEFAULT '',
            series_description TEXT NOT NULL DEFAULT '',
            content_date       TEXT NOT NULL DEFAULT '',
            content_time       TEXT NOT NULL DEFAULT '',
            instance_number    INTEGER,
            refs_json          TEXT NOT NULL DEFAULT '',
            PRIMARY KEY (archive_key, sop_uid)
        );
        CREATE TABLE IF NOT EXISTS rt_preview (
            archive_key  TEXT NOT NULL,
            sop_uid      TEXT NOT NULL,
            study_uid    TEXT NOT NULL DEFAULT '',
            png          BLOB NOT NULL,
            w            INTEGER NOT NULL,
            h            INTEGER NOT NULL,
            preview_gen  INTEGER NOT NULL,
            built_at     INTEGER NOT NULL,
            last_used_at INTEGER NOT NULL,
            PRIMARY KEY (archive_key, sop_uid)
        );
        CREATE TABLE IF NOT EXISTS rt_detail (
            archive_key  TEXT NOT NULL,
            sop_uid      TEXT NOT NULL,
            study_uid    TEXT NOT NULL DEFAULT '',
            kind         TEXT NOT NULL,
            payload      TEXT NOT NULL,
            detail_gen   INTEGER NOT NULL,
            built_at     INTEGER NOT NULL,
            last_used_at INTEGER NOT NULL,
            PRIMARY KEY (archive_key, sop_uid)
        );
        CREATE TABLE IF NOT EXISTS rt_query_caps (
            archive_key TEXT NOT NULL,
            kind        TEXT NOT NULL,
            verdict     TEXT NOT NULL,
            scan_gen    INTEGER NOT NULL,
            checked_at  INTEGER NOT NULL,
            PRIMARY KEY (archive_key, kind)
        );
        CREATE INDEX IF NOT EXISTS idx_rt_plan_study   ON rt_plan(archive_key, study_uid);
        CREATE INDEX IF NOT EXISTS idx_rt_struct_study ON rt_struct(archive_key, study_uid);
        CREATE INDEX IF NOT EXISTS idx_rt_dose_study   ON rt_dose(archive_key, study_uid);
        CREATE INDEX IF NOT EXISTS idx_rt_kos_study    ON rt_kos(archive_key, study_uid);
        CREATE INDEX IF NOT EXISTS idx_rt_kos_lru      ON rt_kos(last_used_at);
        CREATE INDEX IF NOT EXISTS idx_rt_plan_lru     ON rt_plan(last_used_at);
        CREATE INDEX IF NOT EXISTS idx_rt_struct_lru   ON rt_struct(last_used_at);
        CREATE INDEX IF NOT EXISTS idx_rt_dose_lru     ON rt_dose(last_used_at);
        CREATE INDEX IF NOT EXISTS idx_rt_preview_study ON rt_preview(archive_key, study_uid);
        CREATE INDEX IF NOT EXISTS idx_rt_preview_lru   ON rt_preview(last_used_at);
        CREATE INDEX IF NOT EXISTS idx_rt_detail_study  ON rt_detail(archive_key, study_uid);
        CREATE INDEX IF NOT EXISTS idx_rt_detail_lru    ON rt_detail(last_used_at);"
    )
}

/// Open (creating if needed) the RT bundle cache database.
pub(super) fn open_db(db_path: &Path) -> Result<Connection, String> {
    let conn = open_cache_db(db_path, &init_sql())?;
    add_missing_columns(&conn);
    Ok(conn)
}

/// Columns added to a table after its first release, as `(table, column,
/// declaration)`. `CREATE TABLE IF NOT EXISTS` leaves a table from an older
/// build as it was, so each is added here when absent. The rows such a table
/// already holds are of an older [`super::RT_SCAN_GEN`] and never read.
const ADDED_COLUMNS: &[(&str, &str, &str)] = &[
    ("rt_struct", "ref_images", "TEXT NOT NULL DEFAULT ''"),
    ("rt_plan", "ref_images", "TEXT NOT NULL DEFAULT ''"),
    ("rt_plan", "num_tx_beams", "INTEGER"),
    ("rt_dose", "grid", "TEXT NOT NULL DEFAULT ''"),
    ("rt_dose", "dose_units", "TEXT NOT NULL DEFAULT ''"),
    // Plan-73: rows written before these read back as RT Doses, which every
    // one of them is — Parametric Maps were not scanned then.
    ("rt_dose", "encoding", "TEXT NOT NULL DEFAULT ''"),
    ("rt_dose", "content_label", "TEXT NOT NULL DEFAULT ''"),
];

fn add_missing_columns(conn: &Connection) {
    for (table, column, decl) in ADDED_COLUMNS {
        let present = conn.query_row(
            &format!("SELECT COUNT(*) FROM pragma_table_info('{table}') WHERE name = ?1"),
            [column],
            |r| r.get::<_, i64>(0),
        );
        match present {
            Ok(n) if n > 0 => {}
            Ok(_) => {
                // Two connections can race here; the loser's "duplicate column"
                // is harmless and only logged.
                if let Err(e) = conn.execute(
                    &format!("ALTER TABLE {table} ADD COLUMN {column} {decl}"),
                    [],
                ) {
                    soft_fail(&format!("add column {table}.{column}"), e);
                }
            }
            Err(e) => soft_fail(&format!("inspect {table}"), e),
        }
    }
}

/// The metadata tables, in the order [`super::read`] pairs them with its
/// column lists. `rt_preview` is deliberately **not** here: it holds blobs, has
/// its own generation and its own row cap, and the sweeps that iterate this
/// array would pair it with the wrong columns.
pub(super) const TABLES: [&str; 4] = ["rt_plan", "rt_struct", "rt_dose", "rt_kos"];

/// The preview table, handled explicitly wherever it needs to be.
pub(super) const PREVIEW_TABLE: &str = "rt_preview";

/// The plan / structure set details (plan-72). Handled explicitly, like the
/// preview table: its own generation and its own row cap.
pub(super) const DETAIL_TABLE: &str = "rt_detail";

/// The per-archive query verdicts (plan-57 §4). Tiny, keyed by archive and
/// kind; handled explicitly like the preview table.
pub(super) const CAPS_TABLE: &str = "rt_query_caps";

/// A `?1, ?2, …` placeholder list for `n` bound values starting at `offset+1`.
pub(super) fn placeholders(n: usize, offset: usize) -> String {
    (0..n)
        .map(|i| format!("?{}", i + offset + 1))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Log a cache failure without propagating it.
pub(super) fn soft_fail(op: &str, e: impl std::fmt::Display) {
    crate::sqlite_cache::soft_fail("rt_bundle_cache", op, e);
}
