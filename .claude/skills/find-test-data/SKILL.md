---
name: find-test-data
description: Locate local DICOM test datasets for a given scenario (KOS, SEG, RTSTRUCT, dose, registration) by querying the app's filesystem cache DB. Use when a change needs a manual GUI test and you must tell the user which patient/instance to open.
---

# Finding DICOM test data

## Querying the index (generic, works on both machines)

The app maintains a SQLite index of all filesystem-backend data:
`<config_dir>/filesystem_cache.db` (config_dir: `%APPDATA%\dicom_browser` on Windows,
`~/.config/dicom_browser` on Linux). The configured data roots are in
`<config_dir>/connections.toml` (`type = "file_system"` entries).

Query with the `sqlite3` CLI if available, else via `python` (`import sqlite3`).
Relevant tables (schema in `src/backend/filesystem/db.rs`):

- `instances` — one row per file: `file_path`, `patient_name`, `study_instance_uid`,
  `series_instance_uid`, `modality`, `series_description`, `sop_instance_uid`,
  `sop_class_uid`, `structure_set_label`, …
- `instance_references` — `from_sop_instance_uid` → `to_sop_instance_uid`,
  `to_sop_class_uid`, `to_study_instance_uid`, `to_series_instance_uid`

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

## Per-machine dataset catalogue

Machine-specific — verify with the queries above before relying on an entry;
add a section for each machine as datasets are discovered.

### Windows work machine (as of 2026-07)

Main data root: **ProxyStorage** connection → `C:/PatientData/DICOM/DICOMProxyStorage/Default`

| Scenario | Patient | Notes |
|---|---|---|
| Multi-source KOS (SEG + RTSTRUCT) | `TPPC22A01VA^Varian Aria` | several `KO ClinicalBaselines` instances, each → 1 RTSTRUCT + 1 SEG series ("Objects") |
| Multi-source KOS (SEG + RTSTRUCT) | `MMRO22A10BR_1^Brainlab AG` | same shape |
| Full RT study (CT/RTSTRUCT/RTPLAN/RTDOSE/RTIMAGE + KO) | `kwirIInOpdkjAREB` | |
| CT + RTSTRUCT + KO | `DEMO_BL_DIBH` | also has a SEG+KO study |
| MR + SEG + REG + KO | `Multiple Brain Mets SRS_ThreeMetastases` | CT study with RTPLAN/RTDOSE/RTSTRUCT too — **its indexed files are gone** (indexed from a `dicom-browser-zip-*` temp extraction); re-import the zip to use it. Second study: a baseline with a standard `ThreeMetsPlan` trio *and* a dose PM + 14 SEGs |
| Dose baseline (plan-73): `KO ClinicalBaselines` → dose Parametric Map (`RT`, `RTDoseVolume`, Content Label `RTPLAN_DOSE`) + DVH cutouts + SEGs in another FoR + REG | `DEMO^Multiple Brainmets SRS` | connection `MBMDualLayerWithJaws`; one baseline, 1 `RTPLAN_DOSE` + 21 `DVH_DOSEVOLUME`, 20 SEGs on the MR, dose on the planning CT |
| Dose baselines, retreatment (`LABEL` doses of earlier treatments, many FoRs) | `Duesseldorf` | `C:\tmp\Duesseldorf_Retreatment`: 34 baselines, 93 dose PMs |
| Dose baselines | `MMRO22A10BR^Brainlab AG` | OneDrive `HDSSTestData`: 42 dose PMs |
| Opt-in test file for `PM_DOSE_TEST_FILE` | any `RTPLAN_DOSE` Parametric Map of the patients above | |

### Linux home machine

(not yet catalogued — note: `/mnt/data/dcm/` holds the fixtures the
`ko_ref_tests::ko_real_file_refs` test expects)
