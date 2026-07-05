use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Local, TimeZone, Utc};
use dicom_object::DefaultDicomObject;
use rusqlite::{Connection, params};

use crate::config;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RecentItemKind {
    LocalFile,
    LocalFolder,
    ServerAddress,
    DicomwebUrl,
}

impl RecentItemKind {
    fn as_str(self) -> &'static str {
        match self {
            RecentItemKind::LocalFile => "local_file",
            RecentItemKind::LocalFolder => "local_folder",
            RecentItemKind::ServerAddress => "server_address",
            RecentItemKind::DicomwebUrl => "dicomweb_url",
        }
    }

    fn from_str(value: &str) -> Option<Self> {
        match value {
            "local_file" => Some(RecentItemKind::LocalFile),
            "local_folder" => Some(RecentItemKind::LocalFolder),
            "server_address" => Some(RecentItemKind::ServerAddress),
            "dicomweb_url" => Some(RecentItemKind::DicomwebUrl),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct RecentItemMetadata {
    pub display_name: String,
    pub modality: Option<String>,
    pub patient_name: Option<String>,
    pub patient_id: Option<String>,
    pub study_instance_uid: Option<String>,
    pub series_instance_uid: Option<String>,
    pub frame_of_reference_uid: Option<String>,
    pub sop_instance_uid: Option<String>,
    pub sop_class_uid: Option<String>,
}

impl RecentItemMetadata {
    pub fn for_local_path(path: &Path) -> Self {
        Self {
            display_name: path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            ..Self::default()
        }
    }

    pub fn from_dicom_object(path: &Path, obj: &DefaultDicomObject) -> Self {
        Self {
            display_name: path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            modality: dicom_string(obj, "Modality"),
            patient_name: dicom_string(obj, "PatientName"),
            patient_id: dicom_string(obj, "PatientID"),
            study_instance_uid: dicom_string(obj, "StudyInstanceUID"),
            series_instance_uid: dicom_string(obj, "SeriesInstanceUID"),
            frame_of_reference_uid: dicom_string(obj, "FrameOfReferenceUID"),
            sop_instance_uid: dicom_string(obj, "SOPInstanceUID"),
            sop_class_uid: dicom_string(obj, "SOPClassUID"),
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct RecentItem {
    pub locator: String,
    pub kind: RecentItemKind,
    pub display_name: String,
    pub opened_at: i64,
    pub modality: Option<String>,
    pub patient_name: Option<String>,
    pub patient_id: Option<String>,
    pub study_instance_uid: Option<String>,
    pub series_instance_uid: Option<String>,
    pub frame_of_reference_uid: Option<String>,
    pub sop_instance_uid: Option<String>,
    pub sop_class_uid: Option<String>,
}

impl RecentItem {
    pub fn local_path(&self) -> Option<PathBuf> {
        matches!(
            self.kind,
            RecentItemKind::LocalFile | RecentItemKind::LocalFolder
        )
        .then(|| PathBuf::from(&self.locator))
    }

    pub fn exists(&self) -> bool {
        match self.kind {
            RecentItemKind::LocalFile => Path::new(&self.locator).is_file(),
            RecentItemKind::LocalFolder => Path::new(&self.locator).is_dir(),
            RecentItemKind::ServerAddress | RecentItemKind::DicomwebUrl => true,
        }
    }

    pub fn subtitle(&self) -> String {
        let mut parts = Vec::new();
        if let Some(patient_name) = non_empty(&self.patient_name) {
            parts.push(patient_name.to_owned());
        }
        if let Some(patient_id) = non_empty(&self.patient_id) {
            parts.push(format!("ID {patient_id}"));
        }
        if let Some(modality) = non_empty(&self.modality) {
            parts.push(modality.to_owned());
        }
        parts.join(" | ")
    }

    pub fn opened_at_label(&self) -> String {
        format_opened_at(self.opened_at)
    }

    pub fn details(&self) -> String {
        let mut lines = vec![format!("Locator: {}", self.locator)];
        lines.push(format!("Opened at: {}", format_opened_at(self.opened_at)));
        if let Some(value) = non_empty(&self.study_instance_uid) {
            lines.push(format!("Study Instance UID: {value}"));
        }
        if let Some(value) = non_empty(&self.series_instance_uid) {
            lines.push(format!("Series Instance UID: {value}"));
        }
        if let Some(value) = non_empty(&self.frame_of_reference_uid) {
            lines.push(format!("Frame of Reference UID: {value}"));
        }
        if let Some(value) = non_empty(&self.sop_instance_uid) {
            lines.push(format!("SOP Instance UID: {value}"));
        }
        if let Some(value) = non_empty(&self.sop_class_uid) {
            lines.push(format!("SOP Class UID: {value}"));
        }
        lines.join("\n")
    }
}

pub(super) struct RecentItemsStore {
    conn: Connection,
}

impl RecentItemsStore {
    pub fn open_default() -> Result<Self, String> {
        let db_path = config::config_dir().join("recent_items.db");
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Cannot create recent-items DB directory: {e}"))?;
        }
        let conn =
            Connection::open(&db_path).map_err(|e| format!("Cannot open recent-items DB: {e}"))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;
             CREATE TABLE IF NOT EXISTS recent_items (
                 locator                  TEXT PRIMARY KEY,
                 locator_kind             TEXT NOT NULL,
                 display_name             TEXT NOT NULL,
                 opened_at                INTEGER NOT NULL,
                 modality                 TEXT NOT NULL DEFAULT '',
                 patient_name             TEXT NOT NULL DEFAULT '',
                 patient_id               TEXT NOT NULL DEFAULT '',
                 study_instance_uid       TEXT NOT NULL DEFAULT '',
                 series_instance_uid      TEXT NOT NULL DEFAULT '',
                 frame_of_reference_uid   TEXT NOT NULL DEFAULT '',
                 sop_instance_uid         TEXT NOT NULL DEFAULT '',
                 sop_class_uid            TEXT NOT NULL DEFAULT ''
             );
             CREATE INDEX IF NOT EXISTS idx_recent_items_opened_at
                 ON recent_items(opened_at DESC);
             CREATE INDEX IF NOT EXISTS idx_recent_items_display_name
                 ON recent_items(display_name);
             CREATE INDEX IF NOT EXISTS idx_recent_items_patient_name
                 ON recent_items(patient_name);
             CREATE INDEX IF NOT EXISTS idx_recent_items_patient_id
                 ON recent_items(patient_id);
             CREATE INDEX IF NOT EXISTS idx_recent_items_modality
                 ON recent_items(modality);",
        )
        .map_err(|e| format!("Cannot initialize recent-items DB: {e}"))?;
        Ok(Self { conn })
    }

    pub fn record_local_file(
        &mut self,
        path: &Path,
        metadata: Option<&RecentItemMetadata>,
    ) -> Result<(), String> {
        let fallback = RecentItemMetadata::for_local_path(path);
        let metadata = metadata.unwrap_or(&fallback);
        let locator = path.to_string_lossy().into_owned();
        self.upsert_item(&locator, RecentItemKind::LocalFile, metadata)
    }

    pub fn record_local_folder(&mut self, path: &Path) -> Result<(), String> {
        let display_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned());
        let metadata = RecentItemMetadata {
            display_name,
            ..RecentItemMetadata::default()
        };
        let locator = path.to_string_lossy().into_owned();
        self.upsert_item(&locator, RecentItemKind::LocalFolder, &metadata)
    }

    pub fn record_server_address(&mut self, address: &str) -> Result<(), String> {
        let metadata = RecentItemMetadata {
            display_name: address.to_owned(),
            ..RecentItemMetadata::default()
        };
        self.upsert_item(address, RecentItemKind::ServerAddress, &metadata)
    }

    pub fn query(&self, search: &str, limit: usize) -> Result<Vec<RecentItem>, String> {
        let needle = format!("%{}%", search.trim().to_lowercase());
        let limit = limit.max(1) as i64;
        let mut stmt = self
            .conn
            .prepare(
                "SELECT locator, locator_kind, display_name, opened_at, modality, patient_name, patient_id,
                        study_instance_uid, series_instance_uid, frame_of_reference_uid, sop_instance_uid, sop_class_uid
                 FROM recent_items
                 WHERE (?1 = '%%'
                        OR LOWER(locator) LIKE ?1
                        OR LOWER(display_name) LIKE ?1
                        OR LOWER(patient_name) LIKE ?1
                        OR LOWER(patient_id) LIKE ?1
                        OR LOWER(modality) LIKE ?1
                        OR LOWER(study_instance_uid) LIKE ?1
                        OR LOWER(series_instance_uid) LIKE ?1
                        OR LOWER(frame_of_reference_uid) LIKE ?1
                        OR LOWER(sop_instance_uid) LIKE ?1
                        OR LOWER(sop_class_uid) LIKE ?1)
                 ORDER BY opened_at DESC
                 LIMIT ?2",
            )
            .map_err(|e| format!("Cannot prepare recent-items query: {e}"))?;

        let rows = stmt
            .query_map(params![needle, limit], |row| {
                let kind_str: String = row.get(1)?;
                Ok(RecentItem {
                    locator: row.get(0)?,
                    kind: RecentItemKind::from_str(&kind_str).unwrap_or(RecentItemKind::LocalFile),
                    display_name: row.get(2)?,
                    opened_at: row.get(3)?,
                    modality: empty_to_none(row.get::<_, String>(4)?),
                    patient_name: empty_to_none(row.get::<_, String>(5)?),
                    patient_id: empty_to_none(row.get::<_, String>(6)?),
                    study_instance_uid: empty_to_none(row.get::<_, String>(7)?),
                    series_instance_uid: empty_to_none(row.get::<_, String>(8)?),
                    frame_of_reference_uid: empty_to_none(row.get::<_, String>(9)?),
                    sop_instance_uid: empty_to_none(row.get::<_, String>(10)?),
                    sop_class_uid: empty_to_none(row.get::<_, String>(11)?),
                })
            })
            .map_err(|e| format!("Cannot query recent items: {e}"))?;

        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("Cannot read recent-item rows: {e}"))
    }

    fn upsert_item(
        &mut self,
        locator: &str,
        kind: RecentItemKind,
        metadata: &RecentItemMetadata,
    ) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT INTO recent_items (
                     locator, locator_kind, display_name, opened_at, modality, patient_name, patient_id,
                     study_instance_uid, series_instance_uid, frame_of_reference_uid, sop_instance_uid, sop_class_uid
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                 ON CONFLICT(locator) DO UPDATE SET
                     locator_kind = excluded.locator_kind,
                     display_name = excluded.display_name,
                     opened_at = excluded.opened_at,
                     modality = excluded.modality,
                     patient_name = excluded.patient_name,
                     patient_id = excluded.patient_id,
                     study_instance_uid = excluded.study_instance_uid,
                     series_instance_uid = excluded.series_instance_uid,
                     frame_of_reference_uid = excluded.frame_of_reference_uid,
                     sop_instance_uid = excluded.sop_instance_uid,
                     sop_class_uid = excluded.sop_class_uid",
                params![
                    locator,
                    kind.as_str(),
                    metadata.display_name,
                    now_unix_timestamp(),
                    metadata.modality.as_deref().unwrap_or(""),
                    metadata.patient_name.as_deref().unwrap_or(""),
                    metadata.patient_id.as_deref().unwrap_or(""),
                    metadata.study_instance_uid.as_deref().unwrap_or(""),
                    metadata.series_instance_uid.as_deref().unwrap_or(""),
                    metadata.frame_of_reference_uid.as_deref().unwrap_or(""),
                    metadata.sop_instance_uid.as_deref().unwrap_or(""),
                    metadata.sop_class_uid.as_deref().unwrap_or(""),
                ],
            )
            .map_err(|e| format!("Cannot update recent item history: {e}"))?;
        Ok(())
    }
}

fn now_unix_timestamp() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

fn format_opened_at(timestamp: i64) -> String {
    let date_time = Local
        .timestamp_opt(timestamp, 0)
        .earliest()
        .or_else(|| {
            DateTime::<Utc>::from_timestamp(timestamp, 0)
                .map(|date_time| date_time.with_timezone(&Local))
        })
        .or_else(|| {
            DateTime::<Utc>::from_timestamp(0, 0).map(|date_time| date_time.with_timezone(&Local))
        });

    match date_time {
        Some(date_time) => date_time.format("%Y-%m-%d %H:%M:%S").to_string(),
        None => timestamp.to_string(),
    }
}

fn dicom_string(obj: &DefaultDicomObject, name: &str) -> Option<String> {
    obj.element_by_name(name)
        .ok()
        .and_then(|element| element.to_str().ok())
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn empty_to_none(value: String) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn non_empty(value: &Option<String>) -> Option<&str> {
    value.as_deref().filter(|v| !v.is_empty())
}
