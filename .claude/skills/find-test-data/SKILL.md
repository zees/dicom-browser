---
name: find-test-data
description: Locate local DICOM test datasets for a given scenario (KOS, SEG, RTSTRUCT, dose, registration) by querying the app's filesystem cache DB. Use when a change needs a manual GUI test and you must tell the user which patient/instance to open.
---

# Finding DICOM test data

## Querying the index (generic, works on both machines)

The app keeps one SQLite index per opened folder (plan-84):
`<cache_dir>/fs_index/<hash>.db` (cache_dir: `%LOCALAPPDATA%\dicom_browser\cache` on
Windows, `~/.cache/dicom_browser` on Linux). The `meta` table of each file names
its folder (`SELECT root_path FROM meta`), so loop over the files and run the
query on each. The configured data roots are in `<config_dir>/connections.toml`
(`type = "file_system"` entries; config_dir: `%APPDATA%\dicom_browser` /
`~/.config/dicom_browser`).

Query with the `sqlite3` CLI if available, else via `python` (`import sqlite3`).
Relevant tables (schema in `src/backend/filesystem/db/schema.rs`):

- `instances` — one row per file: `file_path`, `patient_name`, `study_instance_uid`,
  `series_instance_uid`, `modality`, `series_description`, `sop_instance_uid`,
  `sop_class_uid`, `structure_set_label`, …
- `instance_references` — a view: `from_sop_instance_uid` → `to_sop_instance_uid`,
  `to_sop_class_uid`, `to_study_instance_uid`, `to_series_instance_uid`
  (stored compactly in `ref_uid` / `ref_seq` / `ref_edge`)

Example — studies containing a given mix of modalities:

```sql
SELECT study_instance_uid, GROUP_CONCAT(DISTINCT modality) AS mods, MIN(patient_name), COUNT(*)
FROM instances GROUP BY study_instance_uid HAVING mods LIKE '%KO%';
```

Example — KOS instances referencing both an RTSTRUCT and a SEG:

```sql
SELECT i.file_path, i.sop_instance_uid, i.patient_name
FROM instances i
WHERE i.modality = 'KO'
  AND EXISTS (SELECT 1 FROM instance_references r WHERE r.from_sop_instance_uid = i.sop_instance_uid
              AND r.to_sop_class_uid = '1.2.840.10008.5.1.4.1.1.481.3')   -- RTSTRUCT
  AND EXISTS (SELECT 1 FROM instance_references r WHERE r.from_sop_instance_uid = i.sop_instance_uid
              AND r.to_sop_class_uid = '1.2.840.10008.5.1.4.1.1.66.4');   -- SEG
```

Useful SOP Class UIDs: RTSTRUCT `…481.3`, RTPLAN `…481.5`, RTDOSE `…481.2`,
RTIMAGE `…481.1`, SEG `…66.4`, spatial REG `…66.1`, deformable REG `…66.3`,
KOS `…88.59` (all prefixed `1.2.840.10008.5.1.4.1.1.`).

## Per-machine dataset catalogue (local only)

Known datasets per machine — patient names, data roots, connection names —
live in `datasets.local.md` next to this file. It is **gitignored**
(`.claude/**/*.local.md`) and must stay that way: this repository is pushed to
a shared remote, and patient names or local paths of clinical data never go into tracked files
(skills, plans, docs, code comments). Read it if present; verify entries with
the queries above before relying on them; add new datasets there.

Plans and other tracked docs refer to datasets only by the alias column of
that file (e.g. "dataset A"), never by patient name or path.
