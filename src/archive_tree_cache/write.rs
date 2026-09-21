//! Writes to the archive tree cache.
//!
//! One entry point, [`ArchiveTreeCache::store`], and it replaces an archive's
//! snapshot **whole** inside a single transaction. There is deliberately no
//! incremental write: a half-updated snapshot is the one state that would let
//! the cache assert something no query ever said (plan-46 §4.2). A scoped
//! refresh therefore re-stores the reconciled tree rather than patching rows.

use rusqlite::{Transaction, params};

use crate::backend::delta::ProbeState;
use crate::backend::{DicomAttribute, Patient};

use super::schema::{now_secs, open_db, soft_fail};
use super::{ArchiveTreeCache, SNAPSHOT_GEN, SnapshotOrigin};

/// The `attributes` column — a JSON array of `[tag, name, value]` triples.
///
/// Built here rather than by deriving `Serialize` on
/// [`DicomAttribute`](crate::backend::DicomAttribute), so the model types in
/// `backend::model` stay serde-free.
fn encode_attributes(attrs: &[DicomAttribute]) -> String {
    if attrs.is_empty() {
        return String::new();
    }
    let rows: Vec<[&str; 3]> = attrs
        .iter()
        .map(|a| [a.tag.as_str(), a.name.as_str(), a.value.as_str()])
        .collect();
    serde_json::to_string(&rows).unwrap_or_default()
}

impl ArchiveTreeCache {
    /// Replace this archive's snapshot with `patients`.
    ///
    /// `complete` is false when the query that produced the tree was stopped or
    /// failed partway. Such a snapshot is still worth painting next time, but
    /// it can never take a probe's `UpToDate` shortcut: a list that was never
    /// complete cannot say what did *not* change (plan-46 §4.6).
    ///
    /// `probe` is `None` when the caller has nothing to say about the probe
    /// state — a full sweep finishing on the UI thread, which never held it.
    /// The stored state is then kept: a sweep is not evidence that a feed
    /// cursor became invalid, and resetting it would make the next session
    /// replay or skip.
    ///
    /// Never called for a search-filtered query — the snapshot is the
    /// *unfiltered* top-level query and nothing else. The caller decides that;
    /// see `BrowserTab::snapshot_key`.
    pub fn store(
        &self,
        archive_key: &str,
        patients: &[Patient],
        complete: bool,
        probe: Option<&ProbeState>,
        origin: SnapshotOrigin,
    ) {
        let mut conn = match open_db(&self.db_path) {
            Ok(c) => c,
            Err(e) => return soft_fail("open", e),
        };
        let tx = match conn.transaction() {
            Ok(t) => t,
            Err(e) => return soft_fail("begin", e),
        };
        if let Err(e) = write_snapshot(&tx, archive_key, patients, complete, probe, origin) {
            soft_fail("store", e);
            return;
        }
        if let Err(e) = tx.commit() {
            soft_fail("commit", e);
        }
    }

    /// Update only the opaque probe state, leaving the stored tree alone.
    ///
    /// Used by the change-feed poller as its cursor advances (so a long session
    /// does not lose its place on a crash) and by
    /// `ArchiveCacheMode::ProbeStateOnly`, where there is no tree at all — the
    /// row is created with zero patients if it does not exist.
    pub fn set_probe_state(&self, archive_key: &str, probe: &ProbeState) {
        let conn = match open_db(&self.db_path) {
            Ok(c) => c,
            Err(e) => return soft_fail("open", e),
        };
        let now = now_secs();
        let changed = conn.execute(
            "UPDATE archive_snapshot SET probe_state = ?1, last_used_at = ?2
               WHERE archive_key = ?3",
            params![probe.to_json(), now, archive_key],
        );
        match changed {
            // No snapshot yet: remember the state on its own. `complete = 0`
            // and no rows, so nothing can mistake this for a tree to paint.
            Ok(0) => {
                if let Err(e) = conn.execute(
                    "INSERT INTO archive_snapshot (
                        archive_key, snapshot_gen, fetched_at, complete, probe_state,
                        last_used_at, patient_count, study_count
                     ) VALUES (?1, ?2, ?3, 0, ?4, ?5, 0, 0)",
                    params![archive_key, SNAPSHOT_GEN, now, probe.to_json(), now],
                ) {
                    soft_fail("set_probe_state insert", e);
                }
            }
            Ok(_) => {}
            Err(e) => soft_fail("set_probe_state", e),
        }
    }
}

fn write_snapshot(
    tx: &Transaction<'_>,
    archive_key: &str,
    patients: &[Patient],
    complete: bool,
    probe: Option<&ProbeState>,
    origin: SnapshotOrigin,
) -> Result<(), rusqlite::Error> {
    let now = now_secs();
    // A delta keeps the last sweep's clock; only a sweep moves it. Without a
    // stored row there is nothing to keep, so now it is.
    let fetched_at = match origin {
        SnapshotOrigin::Sweep => now,
        SnapshotOrigin::Delta => tx
            .query_row(
                "SELECT fetched_at FROM archive_snapshot WHERE archive_key = ?1",
                [archive_key],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(now),
    };
    let probe_json = match probe {
        Some(p) => p.to_json(),
        None => tx
            .query_row(
                "SELECT probe_state FROM archive_snapshot WHERE archive_key = ?1",
                [archive_key],
                |r| r.get::<_, String>(0),
            )
            .unwrap_or_else(|_| ProbeState::default().to_json()),
    };
    tx.execute(
        "DELETE FROM archive_patient WHERE archive_key = ?1",
        [archive_key],
    )?;
    tx.execute(
        "DELETE FROM archive_study WHERE archive_key = ?1",
        [archive_key],
    )?;

    let mut study_count = 0usize;
    {
        let mut patient_stmt = tx.prepare(
            "INSERT OR REPLACE INTO archive_patient (
                archive_key, patient_id, patient_name, birth_date, sex,
                study_count, attributes, sort_idx
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )?;
        let mut study_stmt = tx.prepare(
            "INSERT OR REPLACE INTO archive_study (
                archive_key, patient_id, study_uid, study_date, study_description,
                accession_number, attributes, sort_idx
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )?;
        // Patients are keyed by `patient_id` alone, matching the grouping every
        // query performs, so two tree rows sharing an ID collapse here exactly
        // as `merge_patients` folds them (plan-46 §4.1).
        for (pi, patient) in patients.iter().enumerate() {
            patient_stmt.execute(params![
                archive_key,
                patient.patient_id,
                patient.patient_name,
                patient.birth_date,
                patient.sex,
                patient.studies.len() as i64,
                encode_attributes(&patient.attributes),
                pi as i64,
            ])?;
            for (si, study) in patient.studies.iter().enumerate() {
                study_stmt.execute(params![
                    archive_key,
                    patient.patient_id,
                    study.study_instance_uid,
                    study.study_date,
                    study.study_description,
                    study.accession_number,
                    encode_attributes(&study.attributes),
                    si as i64,
                ])?;
                study_count += 1;
            }
        }
    }

    tx.execute(
        "INSERT OR REPLACE INTO archive_snapshot (
            archive_key, snapshot_gen, fetched_at, complete, probe_state,
            last_used_at, patient_count, study_count
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            archive_key,
            SNAPSHOT_GEN,
            fetched_at,
            i64::from(complete),
            probe_json,
            now,
            patients.len() as i64,
            study_count as i64,
        ],
    )?;
    Ok(())
}
