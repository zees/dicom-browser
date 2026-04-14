mod db;
mod parser;

use std::path::PathBuf;

use rusqlite::{params, OptionalExtension};
use uuid::Uuid;
use walkdir::WalkDir;

use crate::config::FileSystemConfig;
use super::{
    BackendError, DicomAttribute, DicomBackend, Instance, LoadState, Patient, Series, StudyQuery,
};
use super::references::{InstanceReference, ReferenceQueryable};
use db::{
    count_instances_for_root, insert_instance, load_all_for_root, load_cached, open_db,
    query_references, store_references,
};
use parser::{
    file_mtime, group_into_patients, instance_attributes_from_record, parse_dicom_file,
    record_matches_query, InstanceRecord,
};

// ---------------------------------------------------------------------------
// Backend struct
// ---------------------------------------------------------------------------

/// Check that the path configured in `config` exists and is a directory.
pub fn echo(config: &FileSystemConfig) -> Result<String, String> {
    let path = std::path::Path::new(&config.address);
    if path.is_dir() {
        Ok("Directory exists".to_owned())
    } else if path.exists() {
        Err("Path exists but is not a directory".to_owned())
    } else {
        Err("Path does not exist".to_owned())
    }
}

pub struct FilesystemBackend {
    root_path: PathBuf,
    db_path: PathBuf,
}

#[derive(Debug, Clone, Copy)]
struct FsScanProgress {
    processed: usize,
    total: usize,
    parsed: usize,
}

impl FilesystemBackend {
    pub fn new(config: FileSystemConfig, db_path: impl Into<PathBuf>) -> Self {
        Self {
            root_path: PathBuf::from(&config.address),
            db_path: db_path.into(),
        }
    }

    /// Scan the root path, update the cache, and return all cached records.
    fn scan_and_sync(
        &self,
        conn: &rusqlite::Connection,
        on_progress: &mut dyn FnMut(FsScanProgress),
    ) -> Result<Vec<InstanceRecord>, BackendError> {
        eprintln!("[FS] scan_and_sync: root={:?}", self.root_path);
        let root_path_str = self.root_path.to_string_lossy().into_owned();
        let file_entries: Vec<_> = WalkDir::new(&self.root_path)
            .follow_links(true)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_file())
            .collect();
        let total_files = file_entries.len();

        // Fast path: if the file count matches cached rows for this root, trust cache and skip re-parse.
        // This intentionally prefers speed over strict change detection.
        if total_files > 0 {
            let cached_count = count_instances_for_root(conn, &root_path_str)?;
            if cached_count == total_files {
                let cached_records = load_all_for_root(conn, &root_path_str)?;
                if cached_records.len() == total_files {
                    on_progress(FsScanProgress { processed: total_files, total: total_files, parsed: 0 });
                    eprintln!("[FS] scan_and_sync: fast path hit (count={total_files})");
                    return Ok(cached_records);
                }
            }
        }

        let mut found_paths: Vec<String> = Vec::with_capacity(total_files);
        let mut records: Vec<InstanceRecord> = Vec::new();
        let mut parsed = 0usize;

        for (idx, entry) in file_entries.into_iter().enumerate() {
            let path = entry.path();
            let path_str = path.to_string_lossy().into_owned();
            let mtime = file_mtime(path).unwrap_or(0);

            found_paths.push(path_str.clone());

            match load_cached(conn, &path_str, mtime) {
                Some(rec) => {
                    eprintln!("[FS] cached: {path_str}");
                    records.push(rec);
                }
                None => {
                    eprintln!("[FS] parsing: {path_str}");
                    match parse_and_cache(conn, path, &path_str, mtime) {
                        Some(rec) => {
                            eprintln!("[FS] parsed OK: sop={}", rec.sop_instance_uid);
                            records.push(rec);
                            parsed += 1;
                        }
                        None => eprintln!("[FS] skipped (not DICOM or missing UIDs): {path_str}"),
                    }
                }
            }

            on_progress(FsScanProgress {
                processed: idx + 1,
                total: total_files,
                parsed,
            });
        }

        // Remove DB rows for files that no longer exist on disk, and cascade-delete
        // their outgoing reference rows from instance_references.
        if !found_paths.is_empty() {
            let placeholders = found_paths
                .iter()
                .map(|_| "?")
                .collect::<Vec<_>>()
                .join(", ");
            let params_refs: Vec<&dyn rusqlite::ToSql> = found_paths
                .iter()
                .map(|s| s as &dyn rusqlite::ToSql)
                .collect();
            let params_inst: Vec<&dyn rusqlite::ToSql> = found_paths
                .iter()
                .map(|s| s as &dyn rusqlite::ToSql)
                .collect();
            conn.execute(
                &format!(
                    "DELETE FROM instance_references \
                     WHERE from_sop_instance_uid IN \
                       (SELECT sop_instance_uid FROM instances \
                        WHERE file_path NOT IN ({placeholders}))"
                ),
                params_refs.as_slice(),
            )
            .map_err(|e| BackendError(format!("DB reference cleanup failed: {e}")))?;
            conn.execute(
                &format!("DELETE FROM instances WHERE file_path NOT IN ({placeholders})"),
                params_inst.as_slice(),
            )
            .map_err(|e| BackendError(format!("DB cleanup failed: {e}")))?;
        } else {
            conn.execute("DELETE FROM instance_references", [])
                .map_err(|e| BackendError(format!("DB reference cleanup failed: {e}")))?;
            conn.execute("DELETE FROM instances", [])
                .map_err(|e| BackendError(format!("DB cleanup failed: {e}")))?;
        }

        eprintln!("[FS] scan_and_sync: {} records total", records.len());
        Ok(records)
    }
}

/// Parse a DICOM file, persist its references and record, and return the record.
fn parse_and_cache(
    conn: &rusqlite::Connection,
    path: &std::path::Path,
    path_str: &str,
    mtime: i64,
) -> Option<InstanceRecord> {
    let parsed = parse_dicom_file(path, path_str)?;
    for (seq_tag, seq_name, refs) in &parsed.references {
        store_references(conn, &parsed.record.sop_instance_uid, refs, seq_tag, seq_name);
    }
    insert_instance(conn, &parsed.record, mtime);
    Some(parsed.record)
}

// ---------------------------------------------------------------------------
// DicomBackend implementation
// ---------------------------------------------------------------------------

impl DicomBackend for FilesystemBackend {
    fn name(&self) -> &str {
        "Filesystem"
    }

    fn query_studies(&self, query: &StudyQuery) -> Result<Vec<Patient>, BackendError> {
        eprintln!("[FS] query_studies: start");
        let conn = open_db(&self.db_path)?;
        let records = self.scan_and_sync(&conn, &mut |_| {})?;
        eprintln!("[FS] query_studies: {} records after scan", records.len());

        let filtered: Vec<InstanceRecord> = records
            .into_iter()
            .filter(|r| record_matches_query(r, query))
            .collect();
        eprintln!("[FS] query_studies: {} records after filter", filtered.len());

        let mut patients = group_into_patients(filtered);
        eprintln!("[FS] query_studies: {} patients grouped", patients.len());

        // Strip instances — only study-level data is requested here.
        for patient in &mut patients {
            for study in &mut patient.studies {
                study.series.clear();
                study.load_state = LoadState::NotLoaded;
            }
        }

        Ok(patients)
    }

    fn query_studies_with_progress(
        &self,
        query: &StudyQuery,
        on_progress: &mut dyn FnMut(usize, usize, usize),
    ) -> Result<Vec<Patient>, BackendError> {
        eprintln!("[FS] query_studies_with_progress: start");
        let conn = open_db(&self.db_path)?;
        let records = self.scan_and_sync(&conn, &mut |p| {
            on_progress(p.processed, p.total, p.parsed);
        })?;
        eprintln!("[FS] query_studies_with_progress: {} records after scan", records.len());

        let filtered: Vec<InstanceRecord> = records
            .into_iter()
            .filter(|r| record_matches_query(r, query))
            .collect();
        eprintln!("[FS] query_studies_with_progress: {} records after filter", filtered.len());

        let mut patients = group_into_patients(filtered);
        eprintln!("[FS] query_studies_with_progress: {} patients grouped", patients.len());

        for patient in &mut patients {
            for study in &mut patient.studies {
                study.series.clear();
                study.load_state = LoadState::NotLoaded;
            }
        }

        Ok(patients)
    }

    fn query_series(&self, study_instance_uid: &str) -> Result<Vec<Series>, BackendError> {
        let conn = open_db(&self.db_path)?;

        let mut stmt = conn.prepare(
            "SELECT series_instance_uid, series_number, modality, series_description
             FROM instances WHERE study_instance_uid = ?1
             GROUP BY series_instance_uid",
        ).map_err(|e| BackendError(e.to_string()))?;

        let series: Vec<Series> = stmt
            .query_map(params![study_instance_uid], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })
            .map_err(|e| BackendError(e.to_string()))?
            .filter_map(|r| r.ok())
            .map(|(uid, num, modality, desc)| Series {
                series_instance_uid: uid.clone(),
                series_number: num.clone(),
                modality: modality.clone(),
                series_description: desc.clone(),
                instances: Vec::new(),
                attributes: vec![
                    DicomAttribute::new("(0020,000E)", "SeriesInstanceUID", &uid),
                    DicomAttribute::new("(0020,0011)", "SeriesNumber", &num),
                    DicomAttribute::new("(0008,0060)", "Modality", &modality),
                    DicomAttribute::new("(0008,103E)", "SeriesDescription", &desc),
                ],
                load_state: LoadState::NotLoaded,
            })
            .collect();

        Ok(series)
    }

    fn query_instances(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        modality: &str,
    ) -> Result<Vec<Instance>, BackendError> {
        let conn = open_db(&self.db_path)?;

        let mut stmt = conn.prepare(
            "SELECT sop_instance_uid, sop_class_uid, instance_number,
                    structure_set_label, structure_set_name, structure_set_date, structure_set_time,
                    rt_plan_label, rt_plan_name, rt_plan_description, rt_plan_date, rt_plan_time,
                    plan_intent, treatment_site,
                    content_date, content_time, dose_type, dose_comment, dose_summation_type,
                    image_position_patient, rows, columns
             FROM instances
             WHERE study_instance_uid = ?1 AND series_instance_uid = ?2",
        ).map_err(|e| BackendError(e.to_string()))?;

        let instances: Vec<Instance> = stmt
            .query_map(params![study_instance_uid, series_instance_uid], |row| {
                Ok(InstanceRecord {
                    file_path: String::new(),
                    patient_id: String::new(),
                    patient_name: String::new(),
                    patient_birth_date: String::new(),
                    patient_sex: String::new(),
                    study_instance_uid: String::new(),
                    study_date: String::new(),
                    study_description: String::new(),
                    accession_number: String::new(),
                    series_instance_uid: String::new(),
                    series_number: String::new(),
                    modality: String::new(),
                    series_description: String::new(),
                    sop_instance_uid: row.get(0)?,
                    sop_class_uid: row.get(1)?,
                    instance_number: row.get(2)?,
                    attributes_json: String::new(),
                    structure_set_label: row.get(3)?,
                    structure_set_name: row.get(4)?,
                    structure_set_date: row.get(5)?,
                    structure_set_time: row.get(6)?,
                    rt_plan_label: row.get(7)?,
                    rt_plan_name: row.get(8)?,
                    rt_plan_description: row.get(9)?,
                    rt_plan_date: row.get(10)?,
                    rt_plan_time: row.get(11)?,
                    plan_intent: row.get(12)?,
                    treatment_site: row.get(13)?,
                    content_date: row.get(14)?,
                    content_time: row.get(15)?,
                    dose_type: row.get(16)?,
                    dose_comment: row.get(17)?,
                    dose_summation_type: row.get(18)?,
                    image_position_patient: row.get(19)?,
                    rows: row.get(20)?,
                    columns: row.get(21)?,
                })
            })
            .map_err(|e| BackendError(e.to_string()))?
            .filter_map(|r| r.ok())
            .map(|rec| Instance {
                sop_instance_uid: rec.sop_instance_uid.clone(),
                sop_class_uid: rec.sop_class_uid.clone(),
                instance_number: rec.instance_number.clone(),
                attributes: instance_attributes_from_record(&rec, modality),
            })
            .collect();

        Ok(instances)
    }

    fn get_instance(
        &self,
        _study_instance_uid: &str,
        _series_instance_uid: &str,
        sop_instance_uid: &str,
        _sop_class_uid: &str,
    ) -> Result<PathBuf, BackendError> {
        let conn = open_db(&self.db_path)?;

        let path_str: String = conn
            .query_row(
                "SELECT file_path FROM instances WHERE sop_instance_uid = ?1",
                params![sop_instance_uid],
                |row| row.get(0),
            )
            .map_err(|_| {
                BackendError(format!("Instance not found in cache: {sop_instance_uid}"))
            })?;

        let path = PathBuf::from(&path_str);
        if !path.exists() {
            return Err(BackendError(format!("File no longer exists: {path_str}")));
        }

        Ok(path)
    }

    fn store_instance(&self, file_path: &std::path::Path) -> Result<(), BackendError> {
        let dest_name = dicom_object::open_file(file_path)
            .ok()
            .map(|obj| {
                let uid = obj.meta().media_storage_sop_instance_uid().trim().to_owned();
                if uid.is_empty() { None } else { Some(format!("{uid}.dcm")) }
            })
            .flatten()
            .or_else(|| file_path.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| format!("{}.dcm", Uuid::new_v4()));

        let dest = self.root_path.join(&dest_name);
        std::fs::copy(file_path, &dest)
            .map_err(|e| BackendError(format!("FS store: copy to {}: {e}", dest.display())))?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// ReferenceQueryable implementation
// ---------------------------------------------------------------------------

impl ReferenceQueryable for FilesystemBackend {
    fn references_from(&self, sop_uid: &str) -> Result<Vec<InstanceReference>, BackendError> {
        let conn = open_db(&self.db_path)?;
        query_references(
            &conn,
            "SELECT r.from_sop_instance_uid, r.to_sop_instance_uid, \
                    r.to_sop_class_uid, r.to_study_instance_uid, r.to_series_instance_uid, \
                    r.sequence_tag, r.sequence_name, \
                    EXISTS(SELECT 1 FROM instances i \
                           WHERE i.sop_instance_uid = r.to_sop_instance_uid) \
             FROM instance_references r \
             WHERE r.from_sop_instance_uid = ?1",
            sop_uid,
        )
    }

    fn references_to(&self, sop_uid: &str) -> Result<Vec<InstanceReference>, BackendError> {
        let conn = open_db(&self.db_path)?;
        // JOIN instances on the *from* side so that to_study_instance_uid /
        // to_series_instance_uid carry the study/series of the referencing instance.
        // This lets NavigateToSop trigger lazy loading for that instance too.
        query_references(
            &conn,
            "SELECT r.from_sop_instance_uid, r.to_sop_instance_uid, \
                    r.to_sop_class_uid, \
                    COALESCE(i.study_instance_uid, ''), \
                    COALESCE(i.series_instance_uid, ''), \
                    r.sequence_tag, r.sequence_name, \
                    (i.sop_instance_uid IS NOT NULL) \
             FROM instance_references r \
             LEFT JOIN instances i ON i.sop_instance_uid = r.from_sop_instance_uid \
             WHERE r.to_sop_instance_uid = ?1",
            sop_uid,
        )
    }

    fn study_series_for_sop(&self, sop_uid: &str) -> Result<Option<(String, String)>, BackendError> {
        let conn = open_db(&self.db_path)?;
        let result = conn.query_row(
            "SELECT study_instance_uid, series_instance_uid \
             FROM instances WHERE sop_instance_uid = ?1",
            params![sop_uid],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        ).optional().map_err(|e| BackendError(e.to_string()))?;
        Ok(result)
    }
}
