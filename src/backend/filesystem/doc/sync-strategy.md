# Filesystem Sync Strategy

## Problem

The original fast-path in `scan_and_sync` compared the total file count on disk against
the number of cached DB rows. This is unreliable because the DB only stores successfully
parsed DICOM files, while `WalkDir` counts every file (including non-DICOM files such as
JPEGs, PDFs, etc.). The counts can never match on a mixed folder, causing a full re-parse
on every launch.

## Solution: mtime-based Diff Sync

Mirror the approach used in the reference Python implementation: load `{ file_path → mtime }`
from the DB, compare against the current disk state, and only act on the diff.

### Algorithm

1. Walk filesystem → collect `disk_files: HashMap<String, i64>` (normalized path → mtime).
2. Load DB state → `db_files: HashMap<String, i64>` via `load_file_mtimes_for_root`.
3. Compute:
   - `to_process`: paths where mtime differs or path is absent from DB (new or changed files).
   - `to_remove`: paths present in DB but absent from disk (deleted files).
4. Fast-path: if both sets are empty → return cached records immediately (zero DB writes).
5. Delete `to_remove` rows (cascade `instance_references`, then `instances`).
6. For each path in `to_process`, call `parse_and_cache`. Non-DICOM files return `None`
   and are silently skipped.
7. Call `load_all_for_root` and return.

## Handling Non-DICOM Files

Non-DICOM files appear in `disk_files` but never in `db_files`. They will always appear in
`to_process` and be re-attempted on every launch.

### Option A — Accept it (chosen)

Non-DICOM files are attempted via `parse_dicom_file`, which fails fast at the DICOM preamble
check and returns `None`. No DB write occurs. For a small number of non-DICOM files
(e.g. 8 out of 2863), the overhead is negligible.

**Decision: Option A is implemented.** Simple, no extra schema complexity.

### Option B — Track non-DICOM files in DB (deferred)

Add a `non_dicom_files` table (`file_path TEXT PRIMARY KEY, file_mtime INTEGER`). Files that
fail to parse get inserted. Next launch they are included in the mtime comparison and only
re-attempted if modified. This is worthwhile if the folder could contain thousands of
non-DICOM files.

## Files Changed

- `src/backend/filesystem/db.rs`: added `load_file_mtimes_for_root`; removed
  `count_instances_for_root`.
- `src/backend/filesystem/mod.rs`: rewrote `scan_and_sync` to use mtime-diff logic; updated
  imports accordingly.
