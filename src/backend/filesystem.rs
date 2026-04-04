use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use dicom_core::dictionary::DataDictionary;
use dicom_core::header::Header;
use dicom_core::value::Value as DicomValue;
use dicom_core::Tag;
use dicom_dictionary_std::StandardDataDictionary;
use dicom_object::open_file;
use rusqlite::{params, Connection};
use uuid::Uuid;
use walkdir::WalkDir;

use super::{
    BackendError, DicomAttribute, DicomBackend, Instance, LoadState, Patient, Series, Study,
    StudyQuery,
};

// ---------------------------------------------------------------------------
// DICOM tag constants
// ---------------------------------------------------------------------------

const TAG_PATIENT_NAME: Tag = Tag(0x0010, 0x0010);
const TAG_PATIENT_ID: Tag = Tag(0x0010, 0x0020);
const TAG_PATIENT_BIRTH_DATE: Tag = Tag(0x0010, 0x0030);
const TAG_PATIENT_SEX: Tag = Tag(0x0010, 0x0040);
const TAG_STUDY_INSTANCE_UID: Tag = Tag(0x0020, 0x000D);
const TAG_STUDY_DATE: Tag = Tag(0x0008, 0x0020);
const TAG_STUDY_DESCRIPTION: Tag = Tag(0x0008, 0x1030);
const TAG_ACCESSION_NUMBER: Tag = Tag(0x0008, 0x0050);
const TAG_SERIES_INSTANCE_UID: Tag = Tag(0x0020, 0x000E);
const TAG_SERIES_NUMBER: Tag = Tag(0x0020, 0x0011);
const TAG_MODALITY: Tag = Tag(0x0008, 0x0060);
const TAG_SERIES_DESCRIPTION: Tag = Tag(0x0008, 0x103E);
const TAG_SOP_INSTANCE_UID: Tag = Tag(0x0008, 0x0018);
const TAG_SOP_CLASS_UID: Tag = Tag(0x0008, 0x0016);
const TAG_INSTANCE_NUMBER: Tag = Tag(0x0020, 0x0013);
const TAG_PIXEL_DATA: Tag = Tag(0x7FE0, 0x0010);

// ---------------------------------------------------------------------------
// Internal record (maps 1:1 to a DB row)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct InstanceRecord {
    file_path: String,
    patient_id: String,
    patient_name: String,
    patient_birth_date: String,
    patient_sex: String,
    study_instance_uid: String,
    study_date: String,
    study_description: String,
    accession_number: String,
    series_instance_uid: String,
    series_number: String,
    modality: String,
    series_description: String,
    sop_instance_uid: String,
    sop_class_uid: String,
    instance_number: String,
    attributes_json: String,
}

// ---------------------------------------------------------------------------
// Backend struct
// ---------------------------------------------------------------------------

pub struct FilesystemBackend {
    root_path: PathBuf,
    db_path: PathBuf,
}

impl FilesystemBackend {
    pub fn new(root_path: impl Into<PathBuf>, db_path: impl Into<PathBuf>) -> Self {
        Self {
            root_path: root_path.into(),
            db_path: db_path.into(),
        }
    }

    fn open_db(&self) -> Result<Connection, BackendError> {
        if let Some(parent) = self.db_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| BackendError(format!("Cannot create DB directory: {e}")))?;
        }
        let conn = Connection::open(&self.db_path)
            .map_err(|e| BackendError(format!("Cannot open SQLite DB: {e}")))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS instances (
                file_path           TEXT PRIMARY KEY,
                file_mtime          INTEGER NOT NULL,
                patient_id          TEXT NOT NULL,
                patient_name        TEXT NOT NULL,
                patient_birth_date  TEXT NOT NULL,
                patient_sex         TEXT NOT NULL,
                study_instance_uid  TEXT NOT NULL,
                study_date          TEXT NOT NULL,
                study_description   TEXT NOT NULL,
                accession_number    TEXT NOT NULL,
                series_instance_uid TEXT NOT NULL,
                series_number       TEXT NOT NULL,
                modality            TEXT NOT NULL,
                series_description  TEXT NOT NULL,
                sop_instance_uid    TEXT NOT NULL,
                sop_class_uid       TEXT NOT NULL,
                instance_number     TEXT NOT NULL,
                attributes_json     TEXT NOT NULL
            );",
        )
        .map_err(|e| BackendError(format!("Cannot init DB schema: {e}")))?;
        Ok(conn)
    }

    /// Scan the root path, update the cache, and return all cached records.
    fn scan_and_sync(&self, conn: &Connection) -> Result<Vec<InstanceRecord>, BackendError> {
        let mut found_paths: Vec<String> = Vec::new();
        let mut records: Vec<InstanceRecord> = Vec::new();

        for entry in WalkDir::new(&self.root_path)
            .follow_links(true)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_file())
        {
            let path = entry.path();
            let path_str = path.to_string_lossy().into_owned();
            let mtime = file_mtime(path).unwrap_or(0);

            found_paths.push(path_str.clone());

            match load_cached(conn, &path_str, mtime) {
                Some(rec) => records.push(rec),
                None => {
                    if let Some(rec) = parse_and_cache(conn, path, &path_str, mtime) {
                        records.push(rec);
                    }
                }
            }
        }

        // Remove DB rows for files that no longer exist on disk.
        if !found_paths.is_empty() {
            let placeholders = found_paths
                .iter()
                .map(|_| "?")
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!(
                "DELETE FROM instances WHERE file_path NOT IN ({placeholders})"
            );
            let params: Vec<&dyn rusqlite::ToSql> = found_paths
                .iter()
                .map(|s| s as &dyn rusqlite::ToSql)
                .collect();
            conn.execute(&sql, params.as_slice())
                .map_err(|e| BackendError(format!("DB cleanup failed: {e}")))?;
        } else {
            conn.execute("DELETE FROM instances", [])
                .map_err(|e| BackendError(format!("DB cleanup failed: {e}")))?;
        }

        Ok(records)
    }
}

// ---------------------------------------------------------------------------
// DICOM helpers
// ---------------------------------------------------------------------------

fn file_mtime(path: &Path) -> Option<i64> {
    std::fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs() as i64)
}

/// Extract a string value from a DICOM element by tag.
fn get_str(obj: &dicom_object::DefaultDicomObject, tag: Tag) -> String {
    obj.element(tag)
        .ok()
        .and_then(|e| match e.value() {
            DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
            _ => None,
        })
        .unwrap_or_default()
}

/// Collect all top-level attributes (excluding pixel data) as JSON.
fn collect_attributes_json(obj: &dicom_object::DefaultDicomObject) -> String {
    let mut attrs: Vec<serde_json::Value> = Vec::new();
    for elem in obj.iter() {
        let tag = elem.tag();
        if tag == TAG_PIXEL_DATA {
            continue;
        }
        let tag_str = format!("({:04X},{:04X})", tag.0, tag.1);
        let name = StandardDataDictionary
            .by_tag(tag)
            .map(|e| e.alias.to_owned())
            .unwrap_or_default();
        let value = match elem.value() {
            DicomValue::Primitive(pv) => pv.to_str().trim().to_owned(),
            DicomValue::Sequence(seq) => format!("[{} item(s)]", seq.items().len()),
            DicomValue::PixelSequence(_) => "[Pixel Data]".to_owned(),
        };
        attrs.push(serde_json::json!({
            "tag": tag_str,
            "name": name,
            "value": value,
        }));
    }
    serde_json::to_string(&attrs).unwrap_or_else(|_| "[]".to_owned())
}

fn parse_and_cache(
    conn: &Connection,
    path: &Path,
    path_str: &str,
    mtime: i64,
) -> Option<InstanceRecord> {
    let obj = open_file(path).ok()?;

    let rec = InstanceRecord {
        file_path: path_str.to_owned(),
        patient_id: get_str(&obj, TAG_PATIENT_ID),
        patient_name: get_str(&obj, TAG_PATIENT_NAME),
        patient_birth_date: get_str(&obj, TAG_PATIENT_BIRTH_DATE),
        patient_sex: get_str(&obj, TAG_PATIENT_SEX),
        study_instance_uid: get_str(&obj, TAG_STUDY_INSTANCE_UID),
        study_date: get_str(&obj, TAG_STUDY_DATE),
        study_description: get_str(&obj, TAG_STUDY_DESCRIPTION),
        accession_number: get_str(&obj, TAG_ACCESSION_NUMBER),
        series_instance_uid: get_str(&obj, TAG_SERIES_INSTANCE_UID),
        series_number: get_str(&obj, TAG_SERIES_NUMBER),
        modality: get_str(&obj, TAG_MODALITY),
        series_description: get_str(&obj, TAG_SERIES_DESCRIPTION),
        sop_instance_uid: get_str(&obj, TAG_SOP_INSTANCE_UID),
        sop_class_uid: get_str(&obj, TAG_SOP_CLASS_UID),
        instance_number: get_str(&obj, TAG_INSTANCE_NUMBER),
        attributes_json: collect_attributes_json(&obj),
    };

    // Skip files that don't have the mandatory UIDs.
    if rec.study_instance_uid.is_empty()
        || rec.series_instance_uid.is_empty()
        || rec.sop_instance_uid.is_empty()
    {
        return None;
    }

    let _ = conn.execute(
        "INSERT OR REPLACE INTO instances VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)",
        params![
            &rec.file_path,
            mtime,
            &rec.patient_id,
            &rec.patient_name,
            &rec.patient_birth_date,
            &rec.patient_sex,
            &rec.study_instance_uid,
            &rec.study_date,
            &rec.study_description,
            &rec.accession_number,
            &rec.series_instance_uid,
            &rec.series_number,
            &rec.modality,
            &rec.series_description,
            &rec.sop_instance_uid,
            &rec.sop_class_uid,
            &rec.instance_number,
            &rec.attributes_json,
        ],
    );

    Some(rec)
}

fn load_cached(conn: &Connection, path_str: &str, mtime: i64) -> Option<InstanceRecord> {
    conn.query_row(
        "SELECT file_path, patient_id, patient_name, patient_birth_date, patient_sex,
                study_instance_uid, study_date, study_description, accession_number,
                series_instance_uid, series_number, modality, series_description,
                sop_instance_uid, sop_class_uid, instance_number, attributes_json
         FROM instances WHERE file_path = ?1 AND file_mtime = ?2",
        params![path_str, mtime],
        |row| {
            Ok(InstanceRecord {
                file_path: row.get(0)?,
                patient_id: row.get(1)?,
                patient_name: row.get(2)?,
                patient_birth_date: row.get(3)?,
                patient_sex: row.get(4)?,
                study_instance_uid: row.get(5)?,
                study_date: row.get(6)?,
                study_description: row.get(7)?,
                accession_number: row.get(8)?,
                series_instance_uid: row.get(9)?,
                series_number: row.get(10)?,
                modality: row.get(11)?,
                series_description: row.get(12)?,
                sop_instance_uid: row.get(13)?,
                sop_class_uid: row.get(14)?,
                instance_number: row.get(15)?,
                attributes_json: row.get(16)?,
            })
        },
    )
    .ok()
}

// ---------------------------------------------------------------------------
// StudyQuery filtering helpers
// ---------------------------------------------------------------------------

fn matches_wildcard(pattern: &str, value: &str) -> bool {
    // Convert DICOM wildcard (* = any chars, ? = one char) to a simple match.
    let value_upper = value.to_uppercase();
    let pattern_upper = pattern.to_uppercase();
    wildcard_match(&pattern_upper, &value_upper)
}

fn wildcard_match(pattern: &str, value: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let v: Vec<char> = value.chars().collect();
    wildcard_match_inner(&p, &v)
}

fn wildcard_match_inner(p: &[char], v: &[char]) -> bool {
    match (p.first(), v.first()) {
        (None, None) => true,
        (Some('*'), _) => {
            // '*' can match zero or more chars.
            wildcard_match_inner(&p[1..], v)
                || (!v.is_empty() && wildcard_match_inner(p, &v[1..]))
        }
        (Some('?'), Some(_)) => wildcard_match_inner(&p[1..], &v[1..]),
        (Some(pc), Some(vc)) if pc == vc => wildcard_match_inner(&p[1..], &v[1..]),
        _ => false,
    }
}

fn record_matches_query(rec: &InstanceRecord, query: &StudyQuery) -> bool {
    if let Some(pn) = &query.patient_name {
        if !pn.is_empty() && !matches_wildcard(pn, &rec.patient_name) {
            return false;
        }
    }
    if let Some(pid) = &query.patient_id {
        if !pid.is_empty() && !matches_wildcard(pid, &rec.patient_id) {
            return false;
        }
    }
    if let Some(modality) = &query.modality {
        if !modality.is_empty() && !rec.modality.eq_ignore_ascii_case(modality) {
            return false;
        }
    }
    if let Some(acc) = &query.accession_number {
        if !acc.is_empty() && !matches_wildcard(acc, &rec.accession_number) {
            return false;
        }
    }
    if let Some(desc) = &query.study_description {
        if !desc.is_empty() && !matches_wildcard(desc, &rec.study_description) {
            return false;
        }
    }
    if let Some(from) = &query.date_from {
        if !from.is_empty() && !rec.study_date.is_empty() && rec.study_date.as_str() < from.as_str() {
            return false;
        }
    }
    if let Some(to) = &query.date_to {
        if !to.is_empty() && !rec.study_date.is_empty() && rec.study_date.as_str() > to.as_str() {
            return false;
        }
    }
    true
}

// ---------------------------------------------------------------------------
// Convert JSON attributes back into Vec<DicomAttribute>
// ---------------------------------------------------------------------------

fn parse_attributes(json: &str) -> Vec<DicomAttribute> {
    serde_json::from_str::<Vec<serde_json::Value>>(json)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|v| {
            Some(DicomAttribute::new(
                v.get("tag")?.as_str()?,
                v.get("name")?.as_str()?,
                v.get("value")?.as_str()?,
            ))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Group flat records into Patient/Study/Series/Instance hierarchy
// ---------------------------------------------------------------------------

fn group_into_patients(records: Vec<InstanceRecord>) -> Vec<Patient> {
    // patient_id → (patient, study_uid → study_idx)
    let mut patient_map: HashMap<String, (Patient, HashMap<String, usize>)> = HashMap::new();

    for rec in records {
        let (patient, study_map) = patient_map
            .entry(rec.patient_id.clone())
            .or_insert_with(|| {
                let p = Patient {
                    patient_id: rec.patient_id.clone(),
                    patient_name: rec.patient_name.clone(),
                    birth_date: rec.patient_birth_date.clone(),
                    sex: rec.patient_sex.clone(),
                    studies: Vec::new(),
                    attributes: vec![
                        DicomAttribute::new("(0010,0010)", "PatientName", &rec.patient_name),
                        DicomAttribute::new("(0010,0020)", "PatientID", &rec.patient_id),
                        DicomAttribute::new("(0010,0030)", "PatientBirthDate", &rec.patient_birth_date),
                        DicomAttribute::new("(0010,0040)", "PatientSex", &rec.patient_sex),
                    ],
                };
                (p, HashMap::new())
            });

        let study_idx = *study_map
            .entry(rec.study_instance_uid.clone())
            .or_insert_with(|| {
                let idx = patient.studies.len();
                patient.studies.push(Study {
                    study_instance_uid: rec.study_instance_uid.clone(),
                    study_date: rec.study_date.clone(),
                    study_description: rec.study_description.clone(),
                    accession_number: rec.accession_number.clone(),
                    series: Vec::new(),
                    attributes: vec![
                        DicomAttribute::new("(0020,000D)", "StudyInstanceUID", &rec.study_instance_uid),
                        DicomAttribute::new("(0008,0020)", "StudyDate", &rec.study_date),
                        DicomAttribute::new("(0008,1030)", "StudyDescription", &rec.study_description),
                        DicomAttribute::new("(0008,0050)", "AccessionNumber", &rec.accession_number),
                    ],
                    load_state: LoadState::NotLoaded,
                });
                idx
            });

        let study = &mut patient.studies[study_idx];

        // Find or create the series.
        let series_pos = study
            .series
            .iter()
            .position(|s| s.series_instance_uid == rec.series_instance_uid);
        let series_idx = series_pos.unwrap_or_else(|| {
            let idx = study.series.len();
            study.series.push(Series {
                series_instance_uid: rec.series_instance_uid.clone(),
                series_number: rec.series_number.clone(),
                modality: rec.modality.clone(),
                series_description: rec.series_description.clone(),
                instances: Vec::new(),
                attributes: vec![
                    DicomAttribute::new("(0020,000E)", "SeriesInstanceUID", &rec.series_instance_uid),
                    DicomAttribute::new("(0020,0011)", "SeriesNumber", &rec.series_number),
                    DicomAttribute::new("(0008,0060)", "Modality", &rec.modality),
                    DicomAttribute::new("(0008,103E)", "SeriesDescription", &rec.series_description),
                ],
                load_state: LoadState::NotLoaded,
            });
            idx
        });

        study.series[series_idx].instances.push(Instance {
            sop_instance_uid: rec.sop_instance_uid.clone(),
            sop_class_uid: rec.sop_class_uid.clone(),
            instance_number: rec.instance_number.clone(),
            attributes: parse_attributes(&rec.attributes_json),
        });
    }

    patient_map.into_values().map(|(p, _)| p).collect()
}

// ---------------------------------------------------------------------------
// DicomBackend implementation
// ---------------------------------------------------------------------------

impl DicomBackend for FilesystemBackend {
    fn name(&self) -> &str {
        "Filesystem"
    }

    fn query_studies(&self, query: &StudyQuery) -> Result<Vec<Patient>, BackendError> {
        let conn = self.open_db()?;
        let records = self.scan_and_sync(&conn)?;

        let filtered: Vec<InstanceRecord> = records
            .into_iter()
            .filter(|r| record_matches_query(r, query))
            .collect();

        let mut patients = group_into_patients(filtered);

        // Strip instances from series/studies — only study-level data is requested here.
        // Series are set to NotLoaded so the lazy-loader fetches them on demand.
        for patient in &mut patients {
            for study in &mut patient.studies {
                study.series.clear();
                study.load_state = LoadState::NotLoaded;
            }
        }

        Ok(patients)
    }

    fn query_series(&self, study_instance_uid: &str) -> Result<Vec<Series>, BackendError> {
        let conn = self.open_db()?;

        let mut stmt = conn.prepare(
            "SELECT series_instance_uid, series_number, modality, series_description,
                    attributes_json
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
    ) -> Result<Vec<Instance>, BackendError> {
        let conn = self.open_db()?;

        let mut stmt = conn.prepare(
            "SELECT sop_instance_uid, sop_class_uid, instance_number, attributes_json
             FROM instances
             WHERE study_instance_uid = ?1 AND series_instance_uid = ?2",
        ).map_err(|e| BackendError(e.to_string()))?;

        let instances: Vec<Instance> = stmt
            .query_map(params![study_instance_uid, series_instance_uid], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })
            .map_err(|e| BackendError(e.to_string()))?
            .filter_map(|r| r.ok())
            .map(|(sop_uid, sop_class, inst_num, attrs_json)| Instance {
                sop_instance_uid: sop_uid,
                sop_class_uid: sop_class,
                instance_number: inst_num,
                attributes: parse_attributes(&attrs_json),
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
        let conn = self.open_db()?;

        let path_str: String = conn
            .query_row(
                "SELECT file_path FROM instances WHERE sop_instance_uid = ?1",
                params![sop_instance_uid],
                |row| row.get(0),
            )
            .map_err(|_| {
                BackendError(format!(
                    "Instance not found in cache: {sop_instance_uid}"
                ))
            })?;

        let path = PathBuf::from(&path_str);
        if !path.exists() {
            return Err(BackendError(format!(
                "File no longer exists: {path_str}"
            )));
        }

        Ok(path)
    }

    fn store_instance(&self, file_path: &std::path::Path) -> Result<(), BackendError> {
        // Derive a stable filename from the SOP Instance UID in the file meta,
        // falling back to the source filename.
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
