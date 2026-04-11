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

use crate::config::FileSystemConfig;
use super::{
    BackendError, DicomAttribute, DicomBackend, Instance, LoadState, Patient, Series, Study,
    StudyQuery, is_rtstruct, is_rtplan, is_rtdose, is_rtimage, is_image_modality,
};
use super::references::{InstanceReference, ReferenceQueryable};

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
// RT Structure Set
const TAG_STRUCTURE_SET_LABEL: Tag = Tag(0x3006, 0x0002);
const TAG_STRUCTURE_SET_NAME: Tag = Tag(0x3006, 0x0004);
const TAG_STRUCTURE_SET_DATE: Tag = Tag(0x3006, 0x0008);
const TAG_STRUCTURE_SET_TIME: Tag = Tag(0x3006, 0x0009);
// RT Plan
const TAG_RT_PLAN_LABEL: Tag = Tag(0x300A, 0x0002);
const TAG_RT_PLAN_NAME: Tag = Tag(0x300A, 0x0003);
const TAG_RT_PLAN_DESCRIPTION: Tag = Tag(0x300A, 0x0004);
const TAG_RT_PLAN_DATE: Tag = Tag(0x300A, 0x0006);
const TAG_RT_PLAN_TIME: Tag = Tag(0x300A, 0x0007);
const TAG_PLAN_INTENT: Tag = Tag(0x300A, 0x000A);
const TAG_TREATMENT_SITE: Tag = Tag(0x3010, 0x0077);
// RT Dose
const TAG_CONTENT_DATE: Tag = Tag(0x0008, 0x0023);
const TAG_CONTENT_TIME: Tag = Tag(0x0008, 0x0033);
const TAG_DOSE_TYPE: Tag = Tag(0x3004, 0x0004);
const TAG_DOSE_COMMENT: Tag = Tag(0x3004, 0x0006);
const TAG_DOSE_SUMMATION_TYPE: Tag = Tag(0x3004, 0x000A);
// Images
const TAG_IMAGE_POSITION_PATIENT: Tag = Tag(0x0020, 0x0032);
const TAG_ROWS: Tag = Tag(0x0028, 0x0010);
const TAG_COLUMNS: Tag = Tag(0x0028, 0x0011);
// Reference sequences (RT chain)
const TAG_REF_STRUCTURE_SET_SEQ: Tag = Tag(0x300C, 0x0060); // RTPLAN → RTSTRUCT
const TAG_REF_RT_PLAN_SEQ: Tag = Tag(0x300C, 0x0002);       // RTDOSE → RTPLAN
const TAG_REF_SOP_CLASS_UID: Tag = Tag(0x0008, 0x1150);
const TAG_REF_SOP_INSTANCE_UID: Tag = Tag(0x0008, 0x1155);
// RTSTRUCT → image references (nested 4 levels deep)
const TAG_REF_FRAME_OF_REF_SEQ: Tag = Tag(0x3006, 0x0010);  // ReferencedFrameOfReferenceSequence
const TAG_RT_REF_STUDY_SEQ: Tag = Tag(0x3006, 0x0012);       // RTReferencedStudySequence
const TAG_RT_REF_SERIES_SEQ: Tag = Tag(0x3006, 0x0014);      // RTReferencedSeriesSequence
const TAG_CONTOUR_IMAGE_SEQ: Tag = Tag(0x3006, 0x0016);      // ContourImageSequence
// Generic image reference sequence
const TAG_REF_IMAGE_SEQ: Tag = Tag(0x0008, 0x1140);          // ReferencedImageSequence
// Common Instance Reference Module
const TAG_STUDIES_OTHER_REF_SEQ: Tag = Tag(0x0008, 0x1200);  // StudiesContainingOtherReferencedInstancesSequence
const TAG_REF_SERIES_SEQ: Tag = Tag(0x0008, 0x1115);         // ReferencedSeriesSequence
const TAG_REF_INSTANCE_SEQ: Tag = Tag(0x0008, 0x114A);       // ReferencedInstanceSequence
const TAG_STUDY_INSTANCE_UID_TAG: Tag = Tag(0x0020, 0x000D); // StudyInstanceUID (within sequence items)
const TAG_SERIES_INSTANCE_UID_TAG: Tag = Tag(0x0020, 0x000E); // SeriesInstanceUID (within sequence items)
// RTPLAN → RTIMAGE references (nested inside BeamSequence)
const TAG_BEAM_SEQ: Tag = Tag(0x300A, 0x00B0);               // BeamSequence
const TAG_PLANNED_VERIF_IMAGE_SEQ: Tag = Tag(0x300A, 0x00CA); // PlannedVerificationImageSequence
const TAG_REF_REF_IMAGE_SEQ: Tag = Tag(0x300C, 0x0042);      // ReferencedReferenceImageSequence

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
    // RT Structure Set
    structure_set_label: String,
    structure_set_name: String,
    structure_set_date: String,
    structure_set_time: String,
    // RT Plan
    rt_plan_label: String,
    rt_plan_name: String,
    rt_plan_description: String,
    rt_plan_date: String,
    rt_plan_time: String,
    plan_intent: String,
    treatment_site: String,
    // RT Dose
    content_date: String,
    content_time: String,
    dose_type: String,
    dose_comment: String,
    dose_summation_type: String,
    // Images
    image_position_patient: String,
    rows: String,
    columns: String,
}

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

impl FilesystemBackend {
    pub fn new(config: FileSystemConfig, db_path: impl Into<PathBuf>) -> Self {
        Self {
            root_path: PathBuf::from(&config.address),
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
        eprintln!("[FS] open_db: {:?}", self.db_path);
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS instances (
                file_path             TEXT PRIMARY KEY,
                file_mtime            INTEGER NOT NULL,
                patient_id            TEXT NOT NULL,
                patient_name          TEXT NOT NULL,
                patient_birth_date    TEXT NOT NULL,
                patient_sex           TEXT NOT NULL,
                study_instance_uid    TEXT NOT NULL,
                study_date            TEXT NOT NULL,
                study_description     TEXT NOT NULL,
                accession_number      TEXT NOT NULL,
                series_instance_uid   TEXT NOT NULL,
                series_number         TEXT NOT NULL,
                modality              TEXT NOT NULL,
                series_description    TEXT NOT NULL,
                sop_instance_uid      TEXT NOT NULL,
                sop_class_uid         TEXT NOT NULL,
                instance_number       TEXT NOT NULL,
                attributes_json       TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS instance_references (
                from_sop_instance_uid  TEXT NOT NULL,
                to_sop_instance_uid    TEXT NOT NULL,
                to_sop_class_uid       TEXT NOT NULL,
                to_study_instance_uid  TEXT NOT NULL DEFAULT '',
                to_series_instance_uid TEXT NOT NULL DEFAULT '',
                sequence_tag           TEXT NOT NULL,
                sequence_name          TEXT NOT NULL,
                PRIMARY KEY (from_sop_instance_uid, to_sop_instance_uid, sequence_tag)
            );",
        )
        .map_err(|e| BackendError(format!("Cannot init DB schema: {e}")))?;
        // Migrate: add RT/image columns if they don't exist yet.
        // Migrate instance_references: add study/series columns if absent.
        for col in &["to_study_instance_uid", "to_series_instance_uid"] {
            match conn.execute(
                &format!("ALTER TABLE instance_references ADD COLUMN {col} TEXT NOT NULL DEFAULT ''"),
                [],
            ) {
                Ok(_) => eprintln!("[FS] migration: added instance_references.{col}"),
                Err(e) => eprintln!("[FS] migration: instance_references.{col} skipped ({e})"),
            }
        }
        eprintln!("[FS] open_db: CREATE TABLE OK, running migrations");
        for col in &[
            "structure_set_label", "structure_set_name",
            "structure_set_date",  "structure_set_time",
            "rt_plan_label",       "rt_plan_name",
            "rt_plan_description", "rt_plan_date", "rt_plan_time",
            "plan_intent",         "treatment_site",
            "content_date",        "content_time",
            "dose_type",           "dose_comment",  "dose_summation_type",
            "image_position_patient", "rows",        "columns",
        ] {
            match conn.execute(
                &format!("ALTER TABLE instances ADD COLUMN {col} TEXT NOT NULL DEFAULT ''"),
                [],
            ) {
                Ok(_) => eprintln!("[FS] migration: added column {col}"),
                Err(e) => eprintln!("[FS] migration: column {col} skipped ({e})"),
            }
        }
        eprintln!("[FS] open_db: done");
        Ok(conn)
    }

    /// Scan the root path, update the cache, and return all cached records.
    fn scan_and_sync(&self, conn: &Connection) -> Result<Vec<InstanceRecord>, BackendError> {
        eprintln!("[FS] scan_and_sync: root={:?}", self.root_path);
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
                        }
                        None => eprintln!("[FS] skipped (not DICOM or missing UIDs): {path_str}"),
                    }
                }
            }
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
            // Delete stale reference rows whose originating instance is gone.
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

/// Tuple returned by all reference extractors:
/// `(to_sop_instance_uid, to_sop_class_uid, to_study_instance_uid, to_series_instance_uid)`.
/// Study/series fields are empty when the source sequence does not carry that context.
type RefTuple = (String, String, String, String);

/// Extract all reference tuples from a flat top-level DICOM sequence.
/// Study and series UIDs are left empty (not available in these sequences).
fn extract_sequence_refs(
    obj: &dicom_object::DefaultDicomObject,
    seq_tag: Tag,
) -> Vec<RefTuple> {
    let Ok(elem) = obj.element(seq_tag) else { return Vec::new() };
    let DicomValue::Sequence(seq) = elem.value() else { return Vec::new() };
    seq.items()
        .iter()
        .filter_map(|item| {
            let sop_uid = item
                .element(TAG_REF_SOP_INSTANCE_UID)
                .ok()
                .and_then(|e| match e.value() {
                    DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
                    _ => None,
                })
                .unwrap_or_default();
            let class_uid = item
                .element(TAG_REF_SOP_CLASS_UID)
                .ok()
                .and_then(|e| match e.value() {
                    DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
                    _ => None,
                })
                .unwrap_or_default();
            if sop_uid.is_empty() { None } else { Some((sop_uid, class_uid, String::new(), String::new())) }
        })
        .collect()
}

/// Extract references from the Common Instance Reference Module.
///
/// Tries `StudiesContainingOtherReferencedInstancesSequence (0008,1200)` first
/// (provides study + series + instance context), then falls back to
/// `ReferencedSeriesSequence (0008,1115)` (provides series + instance, no study),
/// then to `ReferencedImageSequence (0008,1140)` (instance only).
///
/// Returns deduplicated tuples with as much context as the object provides.
fn extract_common_instance_refs(obj: &dicom_object::DefaultDicomObject) -> Vec<RefTuple> {
    use std::collections::HashSet;
    let mut seen: HashSet<String> = HashSet::new();
    let mut result: Vec<RefTuple> = Vec::new();

    // Helper to pull a primitive string from a sequence item by tag.
    fn prim_str(item: &dicom_object::mem::InMemDicomObject, tag: Tag) -> String {
        item.element(tag)
            .ok()
            .and_then(|e| match e.value() {
                DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
                _ => None,
            })
            .unwrap_or_default()
    }

    // 1. StudiesContainingOtherReferencedInstancesSequence (0008,1200)
    if let Ok(studies_elem) = obj.element(TAG_STUDIES_OTHER_REF_SEQ) {
        if let DicomValue::Sequence(studies_seq) = studies_elem.value() {
            for study_item in studies_seq.items() {
                let study_uid = prim_str(study_item, TAG_STUDY_INSTANCE_UID_TAG);
                if let Ok(series_elem) = study_item.element(TAG_REF_SERIES_SEQ) {
                    if let DicomValue::Sequence(series_seq) = series_elem.value() {
                        for series_item in series_seq.items() {
                            let series_uid = prim_str(series_item, TAG_SERIES_INSTANCE_UID_TAG);
                            if let Ok(inst_elem) = series_item.element(TAG_REF_INSTANCE_SEQ) {
                                if let DicomValue::Sequence(inst_seq) = inst_elem.value() {
                                    for inst_item in inst_seq.items() {
                                        let sop_uid = prim_str(inst_item, TAG_REF_SOP_INSTANCE_UID);
                                        if sop_uid.is_empty() || !seen.insert(sop_uid.clone()) {
                                            continue;
                                        }
                                        let class_uid = prim_str(inst_item, TAG_REF_SOP_CLASS_UID);
                                        result.push((sop_uid, class_uid, study_uid.clone(), series_uid.clone()));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    if !result.is_empty() {
        return result;
    }

    // 2. ReferencedSeriesSequence (0008,1115) at top level — no study UID available
    if let Ok(series_elem) = obj.element(TAG_REF_SERIES_SEQ) {
        if let DicomValue::Sequence(series_seq) = series_elem.value() {
            for series_item in series_seq.items() {
                let series_uid = prim_str(series_item, TAG_SERIES_INSTANCE_UID_TAG);
                if let Ok(inst_elem) = series_item.element(TAG_REF_INSTANCE_SEQ) {
                    if let DicomValue::Sequence(inst_seq) = inst_elem.value() {
                        for inst_item in inst_seq.items() {
                            let sop_uid = prim_str(inst_item, TAG_REF_SOP_INSTANCE_UID);
                            if sop_uid.is_empty() || !seen.insert(sop_uid.clone()) {
                                continue;
                            }
                            let class_uid = prim_str(inst_item, TAG_REF_SOP_CLASS_UID);
                            result.push((sop_uid, class_uid, String::new(), series_uid.clone()));
                        }
                    }
                }
            }
        }
    }
    if !result.is_empty() {
        return result;
    }

    // 3. ReferencedImageSequence (0008,1140) — instance only, no study/series
    extract_sequence_refs(obj, TAG_REF_IMAGE_SEQ)
}

/// Extract image references from an RTSTRUCT via the 4-level nested path:
/// ReferencedFrameOfReferenceSequence (3006,0010)
///   → RTReferencedStudySequence (3006,0012)         — ReferencedSOPInstanceUID = Study UID
///   → RTReferencedSeriesSequence (3006,0014)         — SeriesInstanceUID (0020,000E)
///   → ContourImageSequence (3006,0016)
///   → ReferencedSOPInstanceUID / ReferencedSOPClassUID
/// Study and series UIDs are extracted from the hierarchy and included in the result.
/// Deduplicates the result (same image UID can appear in multiple contours).
fn extract_rtstruct_image_refs(obj: &dicom_object::DefaultDicomObject) -> Vec<RefTuple> {
    use std::collections::HashSet;
    let mut seen: HashSet<String> = HashSet::new();
    let mut result: Vec<RefTuple> = Vec::new();

    let Ok(fof_elem) = obj.element(TAG_REF_FRAME_OF_REF_SEQ) else { return result };
    let DicomValue::Sequence(fof_seq) = fof_elem.value() else { return result };

    for fof_item in fof_seq.items() {
        let Ok(study_elem) = fof_item.element(TAG_RT_REF_STUDY_SEQ) else { continue };
        let DicomValue::Sequence(study_seq) = study_elem.value() else { continue };

        for study_item in study_seq.items() {
            // In RTReferencedStudySequence, ReferencedSOPInstanceUID holds the Study Instance UID.
            let study_uid = study_item
                .element(TAG_REF_SOP_INSTANCE_UID)
                .ok()
                .and_then(|e| match e.value() {
                    DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
                    _ => None,
                })
                .unwrap_or_default();

            let Ok(series_elem) = study_item.element(TAG_RT_REF_SERIES_SEQ) else { continue };
            let DicomValue::Sequence(series_seq) = series_elem.value() else { continue };

            for series_item in series_seq.items() {
                let series_uid = series_item
                    .element(TAG_SERIES_INSTANCE_UID_TAG)
                    .ok()
                    .and_then(|e| match e.value() {
                        DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
                        _ => None,
                    })
                    .unwrap_or_default();

                let Ok(img_elem) = series_item.element(TAG_CONTOUR_IMAGE_SEQ) else { continue };
                let DicomValue::Sequence(img_seq) = img_elem.value() else { continue };

                for img_item in img_seq.items() {
                    let sop_uid = img_item
                        .element(TAG_REF_SOP_INSTANCE_UID)
                        .ok()
                        .and_then(|e| match e.value() {
                            DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
                            _ => None,
                        })
                        .unwrap_or_default();
                    if sop_uid.is_empty() || !seen.insert(sop_uid.clone()) {
                        continue;
                    }
                    let class_uid = img_item
                        .element(TAG_REF_SOP_CLASS_UID)
                        .ok()
                        .and_then(|e| match e.value() {
                            DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
                            _ => None,
                        })
                        .unwrap_or_default();
                    result.push((sop_uid, class_uid, study_uid.clone(), series_uid.clone()));
                }
            }
        }
    }
    result
}

/// Extract RTIMAGE references from an RTPLAN via BeamSequence (300A,00B0):
///   BeamSequence → PlannedVerificationImageSequence (300A,00CA)
///   BeamSequence → ReferencedReferenceImageSequence (300C,0042)
/// Both are deduplicated across all beams.
/// Study/series UIDs are not available in these sequences and are left empty.
fn extract_rtplan_image_refs(
    obj: &dicom_object::DefaultDicomObject,
    inner_seq_tag: Tag,
) -> Vec<RefTuple> {
    use std::collections::HashSet;
    let mut seen: HashSet<String> = HashSet::new();
    let mut result: Vec<RefTuple> = Vec::new();

    let Ok(beam_elem) = obj.element(TAG_BEAM_SEQ) else { return result };
    let DicomValue::Sequence(beam_seq) = beam_elem.value() else { return result };

    for beam_item in beam_seq.items() {
        let Ok(inner_elem) = beam_item.element(inner_seq_tag) else { continue };
        let DicomValue::Sequence(inner_seq) = inner_elem.value() else { continue };

        for ref_item in inner_seq.items() {
            let sop_uid = ref_item
                .element(TAG_REF_SOP_INSTANCE_UID)
                .ok()
                .and_then(|e| match e.value() {
                    DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
                    _ => None,
                })
                .unwrap_or_default();
            if sop_uid.is_empty() || !seen.insert(sop_uid.clone()) {
                continue;
            }
            let class_uid = ref_item
                .element(TAG_REF_SOP_CLASS_UID)
                .ok()
                .and_then(|e| match e.value() {
                    DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
                    _ => None,
                })
                .unwrap_or_default();
            result.push((sop_uid, class_uid, String::new(), String::new()));
        }
    }
    result
}

/// Persist reference rows for one instance, replacing any previously stored rows
/// for that `from_sop_instance_uid` + `sequence_tag` combination.
fn store_references(
    conn: &Connection,
    from_uid: &str,
    refs: &[RefTuple],
    seq_tag: &str,
    seq_name: &str,
) {
    // Remove stale rows for this (from, sequence) pair first.
    if let Err(e) = conn.execute(
        "DELETE FROM instance_references \
         WHERE from_sop_instance_uid = ?1 AND sequence_tag = ?2",
        params![from_uid, seq_tag],
    ) {
        eprintln!("[FS] reference DELETE failed: {e}");
    }
    for (to_uid, to_class, to_study, to_series) in refs {
        if let Err(e) = conn.execute(
            "INSERT OR REPLACE INTO instance_references \
             (from_sop_instance_uid, to_sop_instance_uid, to_sop_class_uid, \
              to_study_instance_uid, to_series_instance_uid, \
              sequence_tag, sequence_name) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![from_uid, to_uid, to_class, to_study, to_series, seq_tag, seq_name],
        ) {
            eprintln!("[FS] reference INSERT failed: {e}");
        }
    }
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
        structure_set_label: get_str(&obj, TAG_STRUCTURE_SET_LABEL),
        structure_set_name: get_str(&obj, TAG_STRUCTURE_SET_NAME),
        structure_set_date: get_str(&obj, TAG_STRUCTURE_SET_DATE),
        structure_set_time: get_str(&obj, TAG_STRUCTURE_SET_TIME),
        rt_plan_label: get_str(&obj, TAG_RT_PLAN_LABEL),
        rt_plan_name: get_str(&obj, TAG_RT_PLAN_NAME),
        rt_plan_description: get_str(&obj, TAG_RT_PLAN_DESCRIPTION),
        rt_plan_date: get_str(&obj, TAG_RT_PLAN_DATE),
        rt_plan_time: get_str(&obj, TAG_RT_PLAN_TIME),
        plan_intent: get_str(&obj, TAG_PLAN_INTENT),
        treatment_site: get_str(&obj, TAG_TREATMENT_SITE),
        content_date: get_str(&obj, TAG_CONTENT_DATE),
        content_time: get_str(&obj, TAG_CONTENT_TIME),
        dose_type: get_str(&obj, TAG_DOSE_TYPE),
        dose_comment: get_str(&obj, TAG_DOSE_COMMENT),
        dose_summation_type: get_str(&obj, TAG_DOSE_SUMMATION_TYPE),
        image_position_patient: get_str(&obj, TAG_IMAGE_POSITION_PATIENT),
        rows: get_str(&obj, TAG_ROWS),
        columns: get_str(&obj, TAG_COLUMNS),
    };

    // Skip files that don't have the mandatory UIDs.
    if rec.study_instance_uid.is_empty()
        || rec.series_instance_uid.is_empty()
        || rec.sop_instance_uid.is_empty()
    {
        return None;
    }

    // Extract and persist RT chain references.
    if is_rtstruct(&rec.modality) {
        let refs = extract_rtstruct_image_refs(&obj);
        store_references(conn, &rec.sop_instance_uid, &refs,
            "(3006,0016)", "ContourImageSequence");
    }
    if is_rtplan(&rec.modality) {
        let refs = extract_sequence_refs(&obj, TAG_REF_STRUCTURE_SET_SEQ);
        store_references(conn, &rec.sop_instance_uid, &refs,
            "(300C,0060)", "ReferencedStructureSetSequence");
        let refs = extract_rtplan_image_refs(&obj, TAG_PLANNED_VERIF_IMAGE_SEQ);
        store_references(conn, &rec.sop_instance_uid, &refs,
            "(300A,00CA)", "PlannedVerificationImageSequence");
        let refs = extract_rtplan_image_refs(&obj, TAG_REF_REF_IMAGE_SEQ);
        store_references(conn, &rec.sop_instance_uid, &refs,
            "(300C,0042)", "ReferencedReferenceImageSequence");
    }
    if is_rtdose(&rec.modality) {
        let refs = extract_sequence_refs(&obj, TAG_REF_RT_PLAN_SEQ);
        store_references(conn, &rec.sop_instance_uid, &refs,
            "(300C,0002)", "ReferencedRTPlanSequence");
        let refs = extract_sequence_refs(&obj, TAG_REF_STRUCTURE_SET_SEQ);
        store_references(conn, &rec.sop_instance_uid, &refs,
            "(300C,0060)", "ReferencedStructureSetSequence");
        let refs = extract_common_instance_refs(&obj);
        store_references(conn, &rec.sop_instance_uid, &refs,
            "(0008,1140)", "ReferencedImageSequence");
    }
    if is_rtimage(&rec.modality) {
        let refs = extract_sequence_refs(&obj, TAG_REF_RT_PLAN_SEQ);
        store_references(conn, &rec.sop_instance_uid, &refs,
            "(300C,0002)", "ReferencedRTPlanSequence");
    }

    let insert_result = conn.execute(
        "INSERT OR REPLACE INTO instances VALUES \
         (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,\
          ?19,?20,?21,?22,?23,?24,?25,?26,?27,?28,?29,?30,?31,?32,?33,?34,?35,?36,?37)",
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
            &rec.structure_set_label,
            &rec.structure_set_name,
            &rec.structure_set_date,
            &rec.structure_set_time,
            &rec.rt_plan_label,
            &rec.rt_plan_name,
            &rec.rt_plan_description,
            &rec.rt_plan_date,
            &rec.rt_plan_time,
            &rec.plan_intent,
            &rec.treatment_site,
            &rec.content_date,
            &rec.content_time,
            &rec.dose_type,
            &rec.dose_comment,
            &rec.dose_summation_type,
            &rec.image_position_patient,
            &rec.rows,
            &rec.columns,
        ],
    );
    if let Err(e) = insert_result {
        eprintln!("[FS] INSERT failed for {path_str}: {e}");
    }

    Some(rec)
}

fn load_cached(conn: &Connection, path_str: &str, mtime: i64) -> Option<InstanceRecord> {
    conn.query_row(
        "SELECT file_path, patient_id, patient_name, patient_birth_date, patient_sex,
                study_instance_uid, study_date, study_description, accession_number,
                series_instance_uid, series_number, modality, series_description,
                sop_instance_uid, sop_class_uid, instance_number, attributes_json,
                structure_set_label, structure_set_name, structure_set_date, structure_set_time,
                rt_plan_label, rt_plan_name, rt_plan_description, rt_plan_date, rt_plan_time,
                plan_intent, treatment_site,
                content_date, content_time, dose_type, dose_comment, dose_summation_type,
                image_position_patient, rows, columns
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
                structure_set_label: row.get(17)?,
                structure_set_name: row.get(18)?,
                structure_set_date: row.get(19)?,
                structure_set_time: row.get(20)?,
                rt_plan_label: row.get(21)?,
                rt_plan_name: row.get(22)?,
                rt_plan_description: row.get(23)?,
                rt_plan_date: row.get(24)?,
                rt_plan_time: row.get(25)?,
                plan_intent: row.get(26)?,
                treatment_site: row.get(27)?,
                content_date: row.get(28)?,
                content_time: row.get(29)?,
                dose_type: row.get(30)?,
                dose_comment: row.get(31)?,
                dose_summation_type: row.get(32)?,
                image_position_patient: row.get(33)?,
                rows: row.get(34)?,
                columns: row.get(35)?,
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

/// Build the C-FIND equivalent attribute list for an instance from its named DB columns.
fn instance_attributes_from_record(rec: &InstanceRecord, modality: &str) -> Vec<DicomAttribute> {
    let mut attrs = vec![
        DicomAttribute::new("(0008,0018)", "SOPInstanceUID", &rec.sop_instance_uid),
        DicomAttribute::new("(0008,0016)", "SOPClassUID",    &rec.sop_class_uid),
        DicomAttribute::new("(0020,0013)", "InstanceNumber", &rec.instance_number),
    ];
    if is_rtstruct(modality) {
        attrs.extend([
            DicomAttribute::new("(3006,0002)", "StructureSetLabel", &rec.structure_set_label),
            DicomAttribute::new("(3006,0004)", "StructureSetName",  &rec.structure_set_name),
            DicomAttribute::new("(3006,0008)", "StructureSetDate",  &rec.structure_set_date),
            DicomAttribute::new("(3006,0009)", "StructureSetTime",  &rec.structure_set_time),
        ]);
    }
    if is_rtplan(modality) {
        attrs.extend([
            DicomAttribute::new("(300A,0002)", "RTPlanLabel",       &rec.rt_plan_label),
            DicomAttribute::new("(300A,0003)", "RTPlanName",        &rec.rt_plan_name),
            DicomAttribute::new("(300A,0004)", "RTPlanDescription", &rec.rt_plan_description),
            DicomAttribute::new("(300A,0006)", "RTPlanDate",        &rec.rt_plan_date),
            DicomAttribute::new("(300A,0007)", "RTPlanTime",        &rec.rt_plan_time),
            DicomAttribute::new("(300A,000A)", "PlanIntent",        &rec.plan_intent),
            DicomAttribute::new("(3010,0077)", "TreatmentSite",     &rec.treatment_site),
        ]);
    }
    if is_rtdose(modality) {
        attrs.extend([
            DicomAttribute::new("(0008,0023)", "ContentDate",       &rec.content_date),
            DicomAttribute::new("(0008,0033)", "ContentTime",       &rec.content_time),
            DicomAttribute::new("(3004,0004)", "DoseType",          &rec.dose_type),
            DicomAttribute::new("(3004,0006)", "DoseComment",       &rec.dose_comment),
            DicomAttribute::new("(3004,000A)", "DoseSummationType", &rec.dose_summation_type),
        ]);
    }
    if is_image_modality(modality) {
        attrs.extend([
            DicomAttribute::new("(0020,0032)", "ImagePositionPatient", &rec.image_position_patient),
            DicomAttribute::new("(0028,0010)", "Rows",    &rec.rows),
            DicomAttribute::new("(0028,0011)", "Columns", &rec.columns),
        ]);
    }
    attrs.retain(|a| !a.value.is_empty());
    attrs
}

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
            attributes: instance_attributes_from_record(&rec, &rec.modality),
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
        eprintln!("[FS] query_studies: start");
        let conn = self.open_db()?;
        let records = self.scan_and_sync(&conn)?;
        eprintln!("[FS] query_studies: {} records after scan", records.len());

        let filtered: Vec<InstanceRecord> = records
            .into_iter()
            .filter(|r| record_matches_query(r, query))
            .collect();
        eprintln!("[FS] query_studies: {} records after filter", filtered.len());

        let mut patients = group_into_patients(filtered);
        eprintln!("[FS] query_studies: {} patients grouped", patients.len());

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
        modality: &str,
    ) -> Result<Vec<Instance>, BackendError> {
        let conn = self.open_db()?;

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

// ---------------------------------------------------------------------------
// ReferenceQueryable implementation for FilesystemBackend
// ---------------------------------------------------------------------------

impl ReferenceQueryable for FilesystemBackend {
    fn references_from(&self, sop_uid: &str) -> Result<Vec<InstanceReference>, BackendError> {
        let conn = self.open_db()?;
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
        let conn = self.open_db()?;
        query_references(
            &conn,
            "SELECT r.from_sop_instance_uid, r.to_sop_instance_uid, \
                    r.to_sop_class_uid, r.to_study_instance_uid, r.to_series_instance_uid, \
                    r.sequence_tag, r.sequence_name, \
                    EXISTS(SELECT 1 FROM instances i \
                           WHERE i.sop_instance_uid = r.from_sop_instance_uid) \
             FROM instance_references r \
             WHERE r.to_sop_instance_uid = ?1",
            sop_uid,
        )
    }
}

fn query_references(
    conn: &Connection,
    sql: &str,
    uid: &str,
) -> Result<Vec<InstanceReference>, BackendError> {
    let mut stmt = conn.prepare(sql).map_err(|e| BackendError(e.to_string()))?;
    let refs = stmt
        .query_map(params![uid], |row| {
            Ok(InstanceReference {
                from_sop_instance_uid:  row.get(0)?,
                to_sop_instance_uid:    row.get(1)?,
                to_sop_class_uid:       row.get(2)?,
                to_study_instance_uid:  row.get(3)?,
                to_series_instance_uid: row.get(4)?,
                sequence_tag:           row.get(5)?,
                sequence_name:          row.get(6)?,
                available:              row.get::<_, bool>(7)?,
            })
        })
        .map_err(|e| BackendError(e.to_string()))?
        .filter_map(|r| r.ok())
        .collect();
    Ok(refs)
}
