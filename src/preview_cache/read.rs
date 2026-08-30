//! Reads from the preview cache.

use std::collections::HashMap;

use rusqlite::Row;

use super::schema::{open_db, soft_fail};
use super::{CachedPreview, CachedThumb, PreviewCache, THUMB_GEN};

fn row_to_preview(row: &Row) -> rusqlite::Result<CachedPreview> {
    let state: String = row.get("thumb_state")?;
    let thumb = match state.as_str() {
        "ok" => {
            let png: Option<Vec<u8>> = row.get("thumb_png")?;
            match png {
                Some(png) if !png.is_empty() => CachedThumb::Ok {
                    png,
                    w: row.get::<_, i64>("thumb_w")? as u32,
                    h: row.get::<_, i64>("thumb_h")? as u32,
                },
                // "ok" with no blob is a corrupt row; treat as a miss.
                _ => CachedThumb::Error("cached thumbnail is empty".to_owned()),
            }
        }
        "none" => CachedThumb::None,
        _ => CachedThumb::Error(row.get("thumb_error")?),
    };
    let count: i64 = row.get("instance_count")?;
    Ok(CachedPreview {
        series_instance_uid: row.get("series_instance_uid")?,
        study_instance_uid: row.get("study_instance_uid")?,
        patient_id: row.get("patient_id")?,
        modality: row.get("modality")?,
        series_number: row.get("series_number")?,
        series_description: row.get("series_description")?,
        series_date: row.get("series_date")?,
        series_time: row.get("series_time")?,
        study_date: row.get("study_date")?,
        study_description: row.get("study_description")?,
        instance_count: (count >= 0).then_some(count as usize),
        thumb_sop_uid: row.get("thumb_sop_uid")?,
        thumb_frame: row.get::<_, i64>("thumb_frame")? as u32,
        thumb,
    })
}

const SELECT_COLS: &str = "series_instance_uid, study_instance_uid, patient_id, modality, \
     series_number, series_description, series_date, series_time, study_date, \
     study_description, instance_count, thumb_sop_uid, thumb_frame, thumb_w, thumb_h, \
     thumb_png, thumb_state, thumb_error";

impl PreviewCache {
    /// Every cached row for one patient in one archive, keyed by series UID.
    ///
    /// Rows from an older thumbnail generation are filtered out here rather
    /// than deleted — pruning is [`PreviewCache::prune`]'s job, and a read must
    /// never block on a write.
    pub fn patient_rows(
        &self,
        archive_key: &str,
        patient_id: &str,
    ) -> HashMap<String, CachedPreview> {
        let conn = match open_db(&self.db_path) {
            Ok(c) => c,
            Err(e) => {
                soft_fail("open", e);
                return HashMap::new();
            }
        };
        let sql = format!(
            "SELECT {SELECT_COLS} FROM series_preview
             WHERE archive_key = ?1 AND patient_id = ?2 AND thumb_gen = ?3"
        );
        let mut stmt = match conn.prepare(&sql) {
            Ok(s) => s,
            Err(e) => {
                soft_fail("prepare patient_rows", e);
                return HashMap::new();
            }
        };
        let rows = stmt.query_map((archive_key, patient_id, THUMB_GEN), row_to_preview);
        match rows {
            Ok(rows) => rows
                .filter_map(|r| match r {
                    Ok(p) => Some((p.series_instance_uid.clone(), p)),
                    Err(e) => {
                        soft_fail("decode row", e);
                        None
                    }
                })
                .collect(),
            Err(e) => {
                soft_fail("query patient_rows", e);
                HashMap::new()
            }
        }
    }

    /// One cached row, or `None` when absent or from an older generation.
    ///
    /// The worker reads a whole patient at once via [`Self::patient_rows`], so
    /// this single-row lookup exists for the tests that pin the read/write
    /// round trip down.
    #[cfg(test)]
    pub fn get(&self, archive_key: &str, series_instance_uid: &str) -> Option<CachedPreview> {
        let conn = open_db(&self.db_path)
            .inspect_err(|e| soft_fail("open", e))
            .ok()?;
        let sql = format!(
            "SELECT {SELECT_COLS} FROM series_preview
             WHERE archive_key = ?1 AND series_instance_uid = ?2 AND thumb_gen = ?3"
        );
        conn.query_row(
            &sql,
            (archive_key, series_instance_uid, THUMB_GEN),
            row_to_preview,
        )
        .ok()
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;

    fn tmp_cache(tag: &str) -> (PreviewCache, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "dicom_browser_preview_test_{tag}_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("series_preview.db");
        (PreviewCache::at(path), dir)
    }

    fn sample(uid: &str, count: Option<usize>) -> CachedPreview {
        CachedPreview {
            series_instance_uid: uid.to_owned(),
            study_instance_uid: "1.2.3".to_owned(),
            patient_id: "PAT1".to_owned(),
            modality: "CT".to_owned(),
            series_number: "3".to_owned(),
            series_description: "Thorax".to_owned(),
            series_date: "20260312".to_owned(),
            series_time: "081400".to_owned(),
            study_date: "20260312".to_owned(),
            study_description: "CT Thorax".to_owned(),
            instance_count: count,
            thumb_sop_uid: "1.2.3.4".to_owned(),
            thumb_frame: 0,
            thumb: CachedThumb::Ok {
                png: vec![1, 2, 3, 4],
                w: 128,
                h: 128,
            },
        }
    }

    #[test]
    fn round_trip_preserves_row() {
        let (cache, dir) = tmp_cache("roundtrip");
        let row = sample("S1", Some(312));
        cache.put("fs:/data", &row);
        let got = cache.get("fs:/data", "S1").expect("row present");
        assert_eq!(got, row);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn patient_rows_scopes_by_archive_and_patient() {
        let (cache, dir) = tmp_cache("scope");
        cache.put("fs:/data", &sample("S1", Some(10)));
        cache.put("web:https://a", &sample("S1", Some(10)));
        let mut other = sample("S2", Some(10));
        other.patient_id = "PAT2".to_owned();
        cache.put("fs:/data", &other);

        let rows = cache.patient_rows("fs:/data", "PAT1");
        assert_eq!(rows.len(), 1);
        assert!(rows.contains_key("S1"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn thumb_states_round_trip() {
        let (cache, dir) = tmp_cache("states");
        let mut none_row = sample("S_NONE", None);
        none_row.thumb = CachedThumb::None;
        let mut err_row = sample("S_ERR", None);
        err_row.thumb = CachedThumb::Error("boom".to_owned());
        cache.put("k", &none_row);
        cache.put("k", &err_row);

        assert_eq!(cache.get("k", "S_NONE").unwrap().thumb, CachedThumb::None);
        assert_eq!(
            cache.get("k", "S_ERR").unwrap().thumb,
            CachedThumb::Error("boom".to_owned())
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn live_count_mismatch_invalidates() {
        let row = sample("S1", Some(312));
        assert!(row.matches_live_count(Some(312)));
        assert!(!row.matches_live_count(Some(313)));
        // Unknown on either side must never cause a permanent refetch loop.
        assert!(row.matches_live_count(None));
        assert!(sample("S1", None).matches_live_count(Some(5)));
    }

    #[test]
    fn put_replaces_existing_row() {
        let (cache, dir) = tmp_cache("replace");
        cache.put("k", &sample("S1", Some(10)));
        let mut grown = sample("S1", Some(11));
        grown.thumb = CachedThumb::Ok {
            png: vec![9, 9],
            w: 64,
            h: 64,
        };
        cache.put("k", &grown);
        let got = cache.get("k", "S1").unwrap();
        assert_eq!(got.instance_count, Some(11));
        assert_eq!(
            got.thumb,
            CachedThumb::Ok {
                png: vec![9, 9],
                w: 64,
                h: 64
            }
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
