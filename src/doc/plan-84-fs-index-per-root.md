# Plan 84 — Filesystem index: one database per root, compact references

## Goal

Make opening and scanning a folder connection cost what *that folder* costs,
not what every folder ever opened costs, and fix the correctness gaps of the
shared index along the way.

Today every folder connection shares one `config_dir()/filesystem_cache.db`.
Measured on a real install (39 roots, 96k instances, 1.8 GB + a 460 MB WAL):

| Symptom | Cause |
|---|---|
| 0.5 s → 26 s between "open folder" and the scan starting, growing with the DB | `migrate_db_schema` runs once per `FilesystemBackend` *instance*, i.e. on every connection open: ~22 `ALTER TABLE` attempts, a full-table path-separator `UPDATE`, and a full `ANALYZE` (2.7 s alone, warm). `ANALYZE`/`UPDATE` need the write lock and wait up to `busy_timeout` per statement on other folders' watchers/scans |
| Scan of 13k new files: ~40 files/s, bursty, one core busy, ~150 MB/s DB reads | The single DB-writer thread: one `conn.execute` (re-compiled SQL) per reference row; references inserted at random positions into two indexes over 4.3 M rows; default 2 MB page cache against a 1.8 GB file |
| DB size | `instance_references`: 4.39 M rows, ~400 B per edge with indexes, but only 105k distinct UIDs |

Correctness gaps of the shared DB:

- `instance_references` is keyed by SOP UID with no root. Deleting an instance in
  root A drops its outgoing edges although root B still holds the same SOP
  (`delete_sops_in_root_txn`, "Not root-scoped"). 19k SOPs are stored more than
  once in the measured DB.
- Nested roots share rows: evicting `X` (90 days) deletes the rows of `X\Proxy`.
- Anonymisers reuse UIDs (`sqlite_cache::archive_key` docs): two datasets with
  the same SOP UID overwrite each other's edges.
- Every root-scoped query filters with `file_path LIKE 'root\%'`; `LIKE` is
  case-insensitive, so it cannot use the path index and scans `instances`.

Decided (user): key by **root path**; nested roots indexed **twice** is accepted.

## 1. Phase 1: quick wins, no format change

Behaviour-preserving; ships independently.

1. **Migrate once per database, not per open.** `PRAGMA user_version` holds the
   schema version. `migrate_db_schema` runs each step only when
   `user_version` is below it, then raises it, inside one transaction. Not a
   setting in `config.toml`: the DB is what gets migrated, and it can be
   deleted, restored or opened by an older build independently of the config.
   A newer `user_version` than the build knows is left alone (an older build
   opening a newer DB must not "migrate" it back).
2. **`PRAGMA optimize` instead of `ANALYZE`.** Run at the end of
   `migrate_db_schema` (cheap: it re-analyses only tables whose stats are stale)
   and after a scan that changed rows.
3. **Page cache.** `PRAGMA cache_size = -65536` (64 MiB) in `open_db`.
4. **Prepared statements.** `insert_instance`, `store_references`,
   `clear_references_of_path` use `prepare_cached`.
5. **Walk.** `scan_and_sync` takes the mtime from `DirEntry::metadata()` (free on
   Windows: it comes from the directory listing), not `std::fs::metadata`.
6. **Locality.** `apply_sync` queues `to_process` in path order instead of
   `HashMap` order, so files of a series are read together.

## 2. Phase 2: one database per root

### 2.1 Location and identity

- `cache_dir()/fs_index/<hex(sha256(archive_key))[..16]>.db`, `archive_key` from
  `sqlite_cache` (canonical, lowercased on Windows, no trailing separator).
- A `meta` table: `root_path`, `archive_key`, `created_at`, `last_opened_at`.
  `stamp_root` becomes an update of `last_opened_at`.
- `FilesystemBackend::new` takes the index directory, not a DB path; the one
  production constructor is `backend::build_backend` (`backend/mod.rs`).
  Test constructors keep passing a temp directory.

### 2.2 Queries

*As implemented:* `file_path` stays absolute and the root-scope filters
(`root_scope_sql`/`root_scope_params`) stay. In a per-root DB they are nearly
free (the table holds one root), and they still guard the case where two
spellings of one folder (an 8.3 short name and its long form) canonicalise to
the same key and so share a file. Removing them, and relative paths (O1), is a
possible follow-up, not needed for the cost goals. Duplicate-SOP handling
(`NEWEST_COPY_FIRST`, plan-55 G4) stays: one root can still hold a SOP twice.

### 2.3 Lifetime

| Event | Action |
|---|---|
| Saved connection deleted / re-addressed | `forget_cached_archives` (`app/navigation.rs`) already computes the archive keys no saved connection uses any more: also delete their index file |
| Zip temp root (`dicom-browser-zip-*`) | delete its index when the temp dir is removed; the retention sweep catches a crash |
| Not opened for 90 days | startup sweep over `fs_index/` by `meta.last_opened_at` (falls back to file mtime) replaces `evict_stale_roots` |
| Settings → caches | new row "Folder indexes": count, size, *Clear all* (open connections rescan) |

Deleting a file while a backend has it open: per-call connections
(`with_db_connection`) mean no long-lived handle; on Windows a delete that
fails because a scan holds it is retried by the sweep.

### 2.4 Old database

Not migrated (it is a cache; a rescan rebuilds it). On first start of this
version, delete `config_dir()/filesystem_cache.db{,-wal,-shm}` once, logged.

### 2.5 Concurrency

One writer per root instead of one for all folders: scans and watchers of
different folders no longer wait on each other. Two connections on the same
root share the file (WAL, `busy_timeout` as today).

## 3. Phase 2 (same schema change): compact references

Ships with §2 so the format changes once.

```sql
uid  (id INTEGER PRIMARY KEY, uid TEXT NOT NULL UNIQUE,
      class_uid TEXT NOT NULL DEFAULT '', study_uid TEXT NOT NULL DEFAULT '',
      series_uid TEXT NOT NULL DEFAULT '');      -- facts about the target
seq  (id INTEGER PRIMARY KEY, tag TEXT NOT NULL, name TEXT NOT NULL, UNIQUE(tag, name));
edge (from_id INTEGER NOT NULL, to_id INTEGER NOT NULL, seq_id INTEGER NOT NULL,
      PRIMARY KEY (from_id, to_id, seq_id)) WITHOUT ROWID;
CREATE INDEX edge_to ON edge(to_id, from_id);
```

Prototype on the measured data: 4.39 M edges, 105k UIDs → **127 MB** instead of
~1.7 GB (≈13×), built in 78 s from the old table. Fewer pages also cuts the
random-index I/O of the scan writer.

- Writes: `store_references` interns UIDs (`INSERT OR IGNORE` + lookup, cached
  in a per-scan `HashMap<String, i64>`), fills target class/study/series on the
  `uid` row when non-empty (first non-empty wins), then inserts edges.
- Reads: `REFERENCES_FROM_SQL`, `referrers_in_root`, `query_references`,
  closure edges join `edge` → `uid` → `instances` by `sop_instance_uid`. The
  `InstanceReference` shape and `ReferenceQueryable` are unchanged.
- Orphaned `uid` rows (no edge, no instance) are swept after deletes.

**Why not plan-80's reference cache.** That cache is non-authoritative by
design (partial lists, shared across archives, keyed by SOP UID), and plan-80
§3 keeps the filesystem backend out of it. Folder references drive delete-tree's
"still needed elsewhere" check and the anonymizer's incoming-reference check:
they must be complete and per root. Image→image references (derived MR →
source MR, 2 M of the 4.4 M edges) cannot be dropped for the same reason. What
plan-80 and this plan share: the extractor (`dicomhelper::refs`, plan-80 §2),
and plan-80's `ref_edge` can reuse this compact layout.

## 4. Tests

Machine-independent, temp dirs only:

- Phase 1: `user_version` set after first open; a second backend on the same DB
  runs no migration step (count statements via a test hook or assert on a
  sentinel step); a DB at a higher version is left untouched; existing scan,
  delete, reference tests unchanged.
- Phase 2: two roots get two files; nested roots each index their own files;
  deleting in root A leaves root B's edges of the same SOP intact (the bug of
  today, as a regression test); `forget` deletes the file; retention sweep
  deletes only stale files; the old shared DB is removed once.
- Compact refs: round-trip of `references_from`/`references_to` equal to the
  old table's answers for a hand-built set (incl. duplicate sequence names,
  empty target study/series, a target that is also a source).

### Manual checklist (user)

1. Open a large folder twice in a row: the second open starts listing within
   about a second (no multi-second pause before "enumerating").
2. Open a folder of derived images/SEGs: parse progress is steady.
3. Phase 2: `fs_index/` has one file per opened folder; delete the saved
   connection → its file is gone; references, Delete tree, anonymizer ref check
   work as before.

## 5. Open questions

- **O1** Relative `file_path` (§2.2). Deferred: kept absolute paths.
- **O2** `find-test-data` / `verify` skills. Done: they point at `fs_index/`.

## 6. Status

- Phase 1 implemented (`db/schema.rs`, `db/write.rs`, `scan.rs`,
  `parser/mod.rs`).
- Phase 2 implemented:
  - `backend/filesystem/index_files.rs`: paths, `forget`, `sweep` (90 days,
    vanished zip temp roots, legacy shared DB), `stats`/`clear_all`.
  - `db/schema.rs`: one schema at `SCHEMA_VERSION = 1`, `meta`, compact
    `ref_uid`/`ref_seq`/`ref_edge` plus the `instance_references` view. The
    pre-plan migrations are gone: no file of the old layout is ever opened.
  - `db/write.rs` / `db/maintenance.rs` / `scan.rs`: compact writes, orphan
    UID sweep after removals/rewrites, `meta` stamp replaces `roots` eviction.
  - Wiring: `backend::build_backend` (path), `navigation::forget_cached_archives`
    (connection deleted), `TempDirGuard` (zip temp dir removed), startup
    `cache-prune` thread (sweep), Settings → caches row.
