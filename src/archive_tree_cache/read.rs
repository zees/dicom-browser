//! Reads from the archive tree cache.

use std::collections::HashMap;
use std::time::{Duration, UNIX_EPOCH};

use rusqlite::{Connection, params};

use crate::backend::delta::ProbeState;
use crate::backend::{DicomAttribute, LoadState, Patient, Study};

use super::schema::{now_secs, open_db, soft_fail};
use super::{ArchiveTreeCache, CachedTree, DEFAULT_MAX_AGE_DAYS, SNAPSHOT_GEN};

/// Decode the `attributes` column — a JSON array of `[tag, name, value]`
/// triples. Anything unreadable degrades to no attributes: a node without its
/// attribute list is still navigable, and the live query replaces it shortly.
pub(super) fn decode_attributes(text: &str) -> Vec<DicomAttribute> {
    if text.trim().is_empty() {
        return Vec::new();
    }
    serde_json::from_str::<Vec<[String; 3]>>(text)
        .map(|rows| {
            rows.into_iter()
                .map(|[tag, name, value]| DicomAttribute { tag, name, value })
                .collect()
        })
        .unwrap_or_default()
}

impl ArchiveTreeCache {
    /// The stored tree for `archive_key`, or `None` when there is none, it is
    /// of an older [`SNAPSHOT_GEN`], or it is past the hard age cut.
    ///
    /// Bumps `last_used_at`, which is the LRU axis eviction works on.
    pub fn load(&self, archive_key: &str) -> Option<CachedTree> {
        let conn = match open_db(&self.db_path) {
            Ok(c) => c,
            Err(e) => {
                soft_fail("open", e);
                return None;
            }
        };
        let row: Option<(i64, i64, i64, String)> = conn
            .query_row(
                "SELECT snapshot_gen, fetched_at, complete, probe_state
                   FROM archive_snapshot WHERE archive_key = ?1",
                [archive_key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .ok();
        let (snapshot_gen, fetched_at, complete, probe_json) = row?;
        if snapshot_gen != SNAPSHOT_GEN {
            log::debug!(
                "[archive_tree_cache] {archive_key}: snapshot generation {snapshot_gen}, ignoring"
            );
            return None;
        }
        if now_secs() - fetched_at > (DEFAULT_MAX_AGE_DAYS as i64).saturating_mul(86_400) {
            log::debug!("[archive_tree_cache] {archive_key}: snapshot past the age cut, ignoring");
            return None;
        }

        let patients = match read_patients(&conn, archive_key) {
            Ok(p) => p,
            Err(e) => {
                soft_fail("load", e);
                return None;
            }
        };
        if let Err(e) = conn.execute(
            "UPDATE archive_snapshot SET last_used_at = ?1 WHERE archive_key = ?2",
            params![now_secs(), archive_key],
        ) {
            soft_fail("touch last_used_at", e);
        }
        Some(CachedTree {
            patients,
            fetched_at: UNIX_EPOCH + Duration::from_secs(fetched_at.max(0) as u64),
            complete: complete != 0,
            probe: ProbeState::from_json(&probe_json),
        })
    }

    /// The stored probe state alone — a feed cursor, a capability flag — with
    /// no patient rows read.
    ///
    /// This is the whole of `ArchiveCacheMode::ProbeStateOnly`: nothing is on
    /// disk but an integer, and the poller resumes from where the last session
    /// left off instead of silently resetting (plan-46 §6.1). Unlike
    /// [`load`](Self::load) it is not age-cut: a cursor does not go stale the
    /// way a patient list does, and the server rejects one it can no longer
    /// serve.
    pub fn probe_state(&self, archive_key: &str) -> ProbeState {
        let conn = match open_db(&self.db_path) {
            Ok(c) => c,
            Err(e) => {
                soft_fail("open", e);
                return ProbeState::default();
            }
        };
        conn.query_row(
            "SELECT probe_state FROM archive_snapshot WHERE archive_key = ?1",
            [archive_key],
            |r| r.get::<_, String>(0),
        )
        .map(|text| ProbeState::from_json(&text))
        .unwrap_or_default()
    }
}

/// Patients with their studies, in the order they were stored.
///
/// Every study comes back `NotLoaded` with no series — the structural half of
/// the navigational-only invariant (see the module docs).
fn read_patients(conn: &Connection, archive_key: &str) -> Result<Vec<Patient>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT patient_id, patient_name, birth_date, sex, attributes
           FROM archive_patient WHERE archive_key = ?1 ORDER BY sort_idx",
    )?;
    let mut patients: Vec<Patient> = Vec::new();
    let mut by_id: HashMap<String, usize> = HashMap::new();
    let rows = stmt.query_map([archive_key], |r| {
        Ok(Patient {
            patient_id: r.get(0)?,
            patient_name: r.get(1)?,
            birth_date: r.get(2)?,
            sex: r.get(3)?,
            studies: Vec::new(),
            attributes: decode_attributes(&r.get::<_, String>(4)?),
        })
    })?;
    for patient in rows {
        let patient = patient?;
        by_id.insert(patient.patient_id.clone(), patients.len());
        patients.push(patient);
    }

    let mut stmt = conn.prepare(
        "SELECT patient_id, study_uid, study_date, study_description, accession_number, attributes
           FROM archive_study WHERE archive_key = ?1 ORDER BY sort_idx",
    )?;
    let rows = stmt.query_map([archive_key], |r| {
        Ok((
            r.get::<_, String>(0)?,
            Study {
                study_instance_uid: r.get(1)?,
                study_date: r.get(2)?,
                study_description: r.get(3)?,
                accession_number: r.get(4)?,
                series: Vec::new(),
                attributes: decode_attributes(&r.get::<_, String>(5)?),
                load_state: LoadState::NotLoaded,
            },
        ))
    })?;
    for row in rows {
        let (patient_id, study) = row?;
        // A study whose patient row is missing would be a tree node with no
        // parent; the snapshot is written in one transaction so this cannot
        // happen, and dropping it is the safe reading if it ever does.
        if let Some(&pi) = by_id.get(&patient_id) {
            patients[pi].studies.push(study);
        }
    }
    Ok(patients)
}
