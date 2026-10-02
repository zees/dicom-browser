//! Parsed registrations and series frames of reference, for the Series
//! Overview's registration view (plan-44).
//!
//! Both describe objects that do not change under their UIDs — a REG instance
//! is immutable, and so is a series' frame of reference — so neither needs the
//! instance-count invalidation thumbnails have; only a parser change
//! ([`REG_GEN`]) retires them. They are a few hundred bytes a patient, so they
//! are not LRU-evicted, only dropped with their archive or on Clear.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::model::ParsedRegistration;

use super::PreviewCache;
use super::schema::{now_secs, open_db, soft_fail};

/// Generation of the REG parser. Bump whenever
/// `app::series_overview::registrations` changes what it extracts, so REGs
/// parsed by the old code are read again.
pub const REG_GEN: i64 = 2;

/// What the cache remembers about one REG instance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum CachedRegistration {
    Linked(Box<ParsedRegistration>),
    /// Read, but names no linkable pair — cached with the reason so it is not
    /// retrieved again on every open.
    Unusable(String),
}

impl PreviewCache {
    /// Every cached REG of one patient in one archive, keyed by SOP UID.
    pub fn patient_registrations(
        &self,
        archive_key: &str,
        patient_id: &str,
    ) -> HashMap<String, CachedRegistration> {
        let conn = match open_db(&self.db_path) {
            Ok(c) => c,
            Err(e) => {
                soft_fail("open", e);
                return HashMap::new();
            }
        };
        let mut stmt = match conn.prepare(
            "SELECT sop_instance_uid, payload FROM registration_links
             WHERE archive_key = ?1 AND patient_id = ?2 AND parse_gen = ?3",
        ) {
            Ok(s) => s,
            Err(e) => {
                soft_fail("prepare patient_registrations", e);
                return HashMap::new();
            }
        };
        let rows = stmt.query_map((archive_key, patient_id, REG_GEN), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        });
        match rows {
            Ok(rows) => rows
                .filter_map(|r| {
                    let (sop, payload) = r.inspect_err(|e| soft_fail("decode row", e)).ok()?;
                    let entry = serde_json::from_str(&payload)
                        .inspect_err(|e| soft_fail("decode registration", e))
                        .ok()?;
                    Some((sop, entry))
                })
                .collect(),
            Err(e) => {
                soft_fail("query patient_registrations", e);
                HashMap::new()
            }
        }
    }

    /// Store (or replace) one REG instance's parse result.
    pub fn put_registration(
        &self,
        archive_key: &str,
        patient_id: &str,
        sop_uid: &str,
        entry: &CachedRegistration,
    ) {
        let payload = match serde_json::to_string(entry) {
            Ok(p) => p,
            Err(e) => return soft_fail("encode registration", e),
        };
        let conn = match open_db(&self.db_path) {
            Ok(c) => c,
            Err(e) => return soft_fail("open", e),
        };
        if let Err(e) = conn.execute(
            "INSERT OR REPLACE INTO registration_links
                 (archive_key, sop_instance_uid, patient_id, parse_gen, payload, built_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![
                archive_key,
                sop_uid,
                patient_id,
                REG_GEN,
                payload,
                now_secs()
            ],
        ) {
            soft_fail("insert registration", e);
        }
    }

    /// Series UID → frame of reference UID for one patient in one archive. An
    /// empty frame is a series known to carry none.
    pub fn patient_frames(&self, archive_key: &str, patient_id: &str) -> HashMap<String, String> {
        let conn = match open_db(&self.db_path) {
            Ok(c) => c,
            Err(e) => {
                soft_fail("open", e);
                return HashMap::new();
            }
        };
        let mut stmt = match conn.prepare(
            "SELECT series_instance_uid, frame_of_reference_uid FROM series_frame
             WHERE archive_key = ?1 AND patient_id = ?2",
        ) {
            Ok(s) => s,
            Err(e) => {
                soft_fail("prepare patient_frames", e);
                return HashMap::new();
            }
        };
        let rows = stmt.query_map((archive_key, patient_id), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        });
        match rows {
            Ok(rows) => rows
                .filter_map(|r| r.inspect_err(|e| soft_fail("decode row", e)).ok())
                .collect(),
            Err(e) => {
                soft_fail("query patient_frames", e);
                HashMap::new()
            }
        }
    }

    /// Store several series' frames of reference in one transaction.
    pub fn put_frames(&self, archive_key: &str, patient_id: &str, frames: &[(String, String)]) {
        if frames.is_empty() {
            return;
        }
        let mut conn = match open_db(&self.db_path) {
            Ok(c) => c,
            Err(e) => return soft_fail("open", e),
        };
        let tx = match conn.transaction() {
            Ok(t) => t,
            Err(e) => return soft_fail("begin transaction", e),
        };
        let now = now_secs();
        {
            let mut stmt = match tx.prepare(
                "INSERT OR REPLACE INTO series_frame
                     (archive_key, series_instance_uid, patient_id, frame_of_reference_uid, built_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            ) {
                Ok(s) => s,
                Err(e) => return soft_fail("prepare put_frames", e),
            };
            for (series_uid, frame) in frames {
                if let Err(e) = stmt.execute((archive_key, series_uid, patient_id, frame, now)) {
                    soft_fail("insert frame", e);
                }
            }
        }
        if let Err(e) = tx.commit() {
            soft_fail("commit", e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{RegKind, RegSide};

    fn tmp_cache(tag: &str) -> (PreviewCache, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "dicom_browser_preview_reg_{tag}_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        (PreviewCache::at(dir.join("series_preview.db")), dir)
    }

    fn parsed() -> ParsedRegistration {
        ParsedRegistration {
            study_uid: "1.2".to_owned(),
            series_uid: "1.2.3".to_owned(),
            sop_uid: "1.2.3.4".to_owned(),
            sop_class_uid: "1.2.840.10008.5.1.4.1.1.66.1".to_owned(),
            kind: RegKind::Rigid,
            label: "CT_MR".to_owned(),
            date: "20260312".to_owned(),
            time: "081400".to_owned(),
            fixed: RegSide {
                for_uid: "FOR-CT".to_owned(),
                series_uids: vec!["CT".to_owned()],
                matrix: Some(crate::model::matrix4::identity4()),
            },
            moving: RegSide {
                for_uid: "FOR-MR".to_owned(),
                series_uids: Vec::new(),
                matrix: None,
            },
        }
    }

    #[test]
    fn registrations_round_trip_and_scope_by_patient() {
        let (cache, dir) = tmp_cache("roundtrip");
        let linked = CachedRegistration::Linked(Box::new(parsed()));
        let unusable = CachedRegistration::Unusable("three items".to_owned());
        cache.put_registration("k", "PAT1", "1.2.3.4", &linked);
        cache.put_registration("k", "PAT1", "9.9", &unusable);
        cache.put_registration("k", "PAT2", "8.8", &unusable);

        let got = cache.patient_registrations("k", "PAT1");
        assert_eq!(got.len(), 2);
        assert_eq!(got["1.2.3.4"], linked);
        assert_eq!(got["9.9"], unusable);
        assert!(cache.patient_registrations("other", "PAT1").is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn frames_round_trip_including_a_series_without_one() {
        let (cache, dir) = tmp_cache("frames");
        cache.put_frames(
            "k",
            "PAT1",
            &[
                ("CT".to_owned(), "FOR-CT".to_owned()),
                ("US".to_owned(), String::new()),
            ],
        );
        let got = cache.patient_frames("k", "PAT1");
        assert_eq!(got["CT"], "FOR-CT");
        assert_eq!(got["US"], "");
        let _ = std::fs::remove_dir_all(dir);
    }
}
