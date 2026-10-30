//! Reads from the RT bundle cache.

use std::sync::Arc;

use rusqlite::Row;

use crate::model::{
    DoseEncoding, DoseGrid, KosInfo, RtDoseInfo, RtImageRef, RtObjectDetail, RtPlanInfo,
    RtStructInfo,
};

use super::schema::{
    COMMON_SELECT, DETAIL_TABLE, PREVIEW_TABLE, TABLES, open_db, placeholders, soft_fail,
};
use super::{
    CachedRtScope, FailedScan, PreviewBlob, RT_DETAIL_GEN, RT_PREVIEW_GEN, RT_SCAN_GEN,
    RtBundleCache,
};

/// The identity fields shared by all three row types, plus the failure state.
struct Common {
    sop_uid: String,
    study_uid: String,
    series_uid: String,
    sop_class_uid: String,
    failed: Option<FailedScan>,
}

fn common(row: &Row) -> rusqlite::Result<Common> {
    let state: String = row.get("state")?;
    Ok(Common {
        sop_uid: row.get("sop_uid")?,
        study_uid: row.get("study_uid")?,
        series_uid: row.get("series_uid")?,
        sop_class_uid: row.get("sop_class_uid")?,
        failed: (state != "ok").then(|| FailedScan {
            series_uid: row.get("series_uid").unwrap_or_default(),
            message: row.get("fetch_error").unwrap_or_default(),
        }),
    })
}

/// `''` in the database means "the reference was absent", not "empty UID".
fn opt(s: String) -> Option<String> {
    (!s.is_empty()).then_some(s)
}

fn row_to_plan(row: &Row) -> rusqlite::Result<(Common, RtPlanInfo)> {
    let c = common(row)?;
    let info = RtPlanInfo {
        sop_uid: c.sop_uid.clone(),
        study_uid: c.study_uid.clone(),
        series_uid: c.series_uid.clone(),
        sop_class_uid: c.sop_class_uid.clone(),
        plan_label: row.get("plan_label")?,
        plan_name: row.get("plan_name")?,
        plan_date: row.get("plan_date")?,
        plan_time: row.get("plan_time")?,
        num_tx_beams: row
            .get::<_, Option<i64>>("num_tx_beams")?
            .map(|n| n.max(0) as usize),
        referenced_rtstruct_uid: opt(row.get("ref_rtstruct_uid")?),
    };
    Ok((c, info))
}

fn row_to_struct(row: &Row) -> rusqlite::Result<(Common, RtStructInfo)> {
    let c = common(row)?;
    let info = RtStructInfo {
        sop_uid: c.sop_uid.clone(),
        study_uid: c.study_uid.clone(),
        series_uid: c.series_uid.clone(),
        sop_class_uid: c.sop_class_uid.clone(),
        ss_label: row.get("ss_label")?,
        ss_date: row.get("ss_date")?,
        ss_time: row.get("ss_time")?,
        num_rois: row.get::<_, i64>("num_rois")?.max(0) as usize,
        referenced_images: decode_image_refs(&row.get::<_, String>("ref_images")?),
    };
    Ok((c, info))
}

/// The `ref_images` column: a JSON array of `[study, series, sop, class]`.
/// Empty or unreadable means "unknown", which only costs the viewer its head
/// start on the images.
pub(super) fn decode_image_refs(json: &str) -> Arc<[RtImageRef]> {
    if json.is_empty() {
        return Arc::default();
    }
    match serde_json::from_str::<Vec<[String; 4]>>(json) {
        Ok(refs) => refs
            .into_iter()
            .map(
                |[study_uid, series_uid, sop_uid, sop_class_uid]| RtImageRef {
                    study_uid,
                    series_uid,
                    sop_uid,
                    sop_class_uid,
                },
            )
            .collect(),
        Err(e) => {
            soft_fail("decode ref_images", e);
            Arc::default()
        }
    }
}

fn row_to_dose(row: &Row) -> rusqlite::Result<(Common, RtDoseInfo)> {
    let c = common(row)?;
    // The six extent bounds are written and read as a group: any NULL among
    // them means the grid geometry was unknown at scan time.
    let bounds: [Option<f64>; 6] = [
        row.get("ext_min_x")?,
        row.get("ext_min_y")?,
        row.get("ext_min_z")?,
        row.get("ext_max_x")?,
        row.get("ext_max_y")?,
        row.get("ext_max_z")?,
    ];
    let extent_mm = if bounds.iter().all(Option::is_some) {
        let v: Vec<f32> = bounds.iter().map(|b| b.unwrap() as f32).collect();
        Some(([v[0], v[1], v[2]], [v[3], v[4], v[5]]))
    } else {
        None
    };
    let info = RtDoseInfo {
        sop_uid: c.sop_uid.clone(),
        study_uid: c.study_uid.clone(),
        series_uid: c.series_uid.clone(),
        sop_class_uid: c.sop_class_uid.clone(),
        dose_comment: row.get("dose_comment")?,
        dose_type: row.get("dose_type")?,
        dose_summation_type: row.get("dose_summation_type")?,
        referenced_plan_uid: opt(row.get("ref_plan_uid")?),
        referenced_rtstruct_uid: opt(row.get("ref_rtstruct_uid")?),
        referenced_beam_number: row
            .get::<_, Option<i64>>("ref_beam_number")?
            .map(|n| n as i32),
        frame_of_reference_uid: row.get("frame_of_reference_uid")?,
        extent_mm,
        grid: decode_grid(&row.get::<_, String>("grid")?),
        dose_units: row.get("dose_units")?,
        encoding: DoseEncoding::parse(&row.get::<_, String>("encoding")?),
        content_label: row.get("content_label")?,
    };
    Ok((c, info))
}

fn row_to_kos(row: &Row) -> rusqlite::Result<(Common, KosInfo)> {
    let c = common(row)?;
    let refs_json: String = row.get("refs_json")?;
    let refs = if refs_json.is_empty() {
        Vec::new()
    } else {
        serde_json::from_str(&refs_json)
            .map_err(|e| soft_fail("decode refs_json", e))
            .unwrap_or_default()
    };
    let info = KosInfo {
        sop_uid: c.sop_uid.clone(),
        study_uid: c.study_uid.clone(),
        series_uid: c.series_uid.clone(),
        sop_class_uid: c.sop_class_uid.clone(),
        title: row.get("title")?,
        series_description: row.get("series_description")?,
        content_date: row.get("content_date")?,
        content_time: row.get("content_time")?,
        instance_number: row
            .get::<_, Option<i64>>("instance_number")?
            .map(|n| n as i32),
        refs,
    };
    Ok((c, info))
}

/// The `grid` column: a JSON [`DoseGrid`]. Empty means the grid size was
/// unknown at scan time; unreadable degrades the same way.
fn decode_grid(json: &str) -> Option<DoseGrid> {
    if json.is_empty() {
        return None;
    }
    serde_json::from_str(json)
        .map_err(|e| soft_fail("decode grid", e))
        .ok()
}

const PLAN_COLS: &str =
    "plan_label, plan_name, plan_date, plan_time, num_tx_beams, ref_rtstruct_uid";
const STRUCT_COLS: &str = "ss_label, ss_date, ss_time, num_rois, ref_images";
const DOSE_COLS: &str = "dose_comment, dose_type, dose_summation_type, ref_plan_uid, \
     ref_rtstruct_uid, ref_beam_number, frame_of_reference_uid, \
     ext_min_x, ext_min_y, ext_min_z, ext_max_x, ext_max_y, ext_max_z, grid, dose_units, \
     encoding, content_label";
const KOS_COLS: &str =
    "title, series_description, content_date, content_time, instance_number, refs_json";

impl RtBundleCache {
    /// The stored plan / structure set details for these SOP Instance UIDs,
    /// keyed by UID (plan-72). Details of another [`RT_DETAIL_GEN`] are
    /// filtered out, like stale previews; a payload that no longer decodes is
    /// a miss, which the background pass fills again.
    pub fn details(
        &self,
        archive_key: &str,
        sop_uids: &[String],
    ) -> std::collections::HashMap<String, Arc<RtObjectDetail>> {
        let mut out = std::collections::HashMap::new();
        if sop_uids.is_empty() {
            return out;
        }
        let conn = match open_db(&self.db_path) {
            Ok(c) => c,
            Err(e) => {
                soft_fail("open", e);
                return out;
            }
        };
        for chunk in sop_uids.chunks(400) {
            let list = placeholders(chunk.len(), 2);
            let mut params: Vec<&dyn rusqlite::ToSql> = vec![&archive_key, &RT_DETAIL_GEN];
            for uid in chunk {
                params.push(uid);
            }
            let sql = format!(
                "SELECT sop_uid, payload FROM {DETAIL_TABLE}
                 WHERE archive_key = ?1 AND detail_gen = ?2 AND sop_uid IN ({list})"
            );
            let mut stmt = match conn.prepare(&sql) {
                Ok(s) => s,
                Err(e) => {
                    soft_fail("prepare details", e);
                    continue;
                }
            };
            let rows = stmt.query_map(params.as_slice(), |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            });
            match rows {
                Ok(rows) => {
                    for r in rows {
                        match r {
                            Ok((sop, json)) => match serde_json::from_str(&json) {
                                Ok(d) => {
                                    out.insert(sop, Arc::new(d));
                                }
                                Err(e) => soft_fail("decode detail", e),
                            },
                            Err(e) => soft_fail("read detail", e),
                        }
                    }
                }
                Err(e) => soft_fail("query details", e),
            }
        }
        out
    }

    /// The stored previews for these SOP Instance UIDs, keyed by UID.
    ///
    /// Previews of an older [`RT_PREVIEW_GEN`] are filtered out here rather than
    /// deleted, exactly as [`scope_rows`](Self::scope_rows) filters stale
    /// metadata: a read must never block on a write, and `prune` is what
    /// removes them.
    ///
    /// Missing UIDs are simply absent from the result — a bundle whose preview
    /// was never rendered, or was evicted, falls back to the card's status box.
    pub fn previews(
        &self,
        archive_key: &str,
        sop_uids: &[String],
    ) -> std::collections::HashMap<String, PreviewBlob> {
        let mut out = std::collections::HashMap::new();
        if sop_uids.is_empty() {
            return out;
        }
        let conn = match open_db(&self.db_path) {
            Ok(c) => c,
            Err(e) => {
                soft_fail("open", e);
                return out;
            }
        };
        // Chunked so a scope with many doses stays under SQLite's variable
        // limit, matching `mark_seen`.
        for chunk in sop_uids.chunks(400) {
            let list = placeholders(chunk.len(), 2);
            let mut params: Vec<&dyn rusqlite::ToSql> = vec![&archive_key, &RT_PREVIEW_GEN];
            for uid in chunk {
                params.push(uid);
            }
            let sql = format!(
                "SELECT sop_uid, study_uid, png, w, h FROM {PREVIEW_TABLE}
                 WHERE archive_key = ?1 AND preview_gen = ?2 AND sop_uid IN ({list})"
            );
            let mut stmt = match conn.prepare(&sql) {
                Ok(s) => s,
                Err(e) => {
                    soft_fail("prepare previews", e);
                    continue;
                }
            };
            let rows = stmt.query_map(params.as_slice(), |row| {
                Ok(PreviewBlob {
                    sop_uid: row.get("sop_uid")?,
                    study_uid: row.get("study_uid")?,
                    png: row.get("png")?,
                    w: row.get::<_, i64>("w")?.max(0) as u32,
                    h: row.get::<_, i64>("h")?.max(0) as u32,
                })
            });
            match rows {
                Ok(rows) => {
                    for r in rows {
                        match r {
                            Ok(p) => {
                                out.insert(p.sop_uid.clone(), p);
                            }
                            Err(e) => soft_fail("decode preview", e),
                        }
                    }
                }
                Err(e) => soft_fail("query previews", e),
            }
        }
        out
    }

    /// Every cached row for these studies in this archive.
    ///
    /// Rows from an older [`RT_SCAN_GEN`] are filtered out here rather than
    /// deleted — pruning is [`RtBundleCache::prune`]'s job, and a read must
    /// never block on a write.
    ///
    /// An empty `study_uids` returns an empty scope rather than the whole
    /// archive: a caller with no scope wants nothing, not everything.
    pub fn scope_rows(&self, archive_key: &str, study_uids: &[String]) -> CachedRtScope {
        let mut scope = CachedRtScope::default();
        if study_uids.is_empty() {
            return scope;
        }
        let conn = match open_db(&self.db_path) {
            Ok(c) => c,
            Err(e) => {
                soft_fail("open", e);
                return scope;
            }
        };

        // Bound parameters: ?1 = archive_key, ?2 = scan_gen, then the studies.
        let mut params: Vec<&dyn rusqlite::ToSql> = vec![&archive_key, &RT_SCAN_GEN];
        for uid in study_uids {
            params.push(uid);
        }
        let list = placeholders(study_uids.len(), 2);

        for (table, extra) in TABLES
            .iter()
            .zip([PLAN_COLS, STRUCT_COLS, DOSE_COLS, KOS_COLS].iter())
        {
            let sql = format!(
                "SELECT {COMMON_SELECT}, {extra} FROM {table}
                 WHERE archive_key = ?1 AND scan_gen = ?2 AND study_uid IN ({list})"
            );
            let mut stmt = match conn.prepare(&sql) {
                Ok(s) => s,
                Err(e) => {
                    soft_fail("prepare scope_rows", e);
                    continue;
                }
            };
            // One arm per table so each decodes into its own typed struct.
            let outcome = match *table {
                "rt_plan" => stmt.query_map(params.as_slice(), row_to_plan).map(|rows| {
                    collect(rows, &mut scope, |s, info| {
                        s.plans.insert(info.sop_uid.clone(), info)
                    })
                }),
                "rt_struct" => stmt
                    .query_map(params.as_slice(), row_to_struct)
                    .map(|rows| {
                        collect(rows, &mut scope, |s, info| {
                            s.structs.insert(info.sop_uid.clone(), info)
                        })
                    }),
                "rt_dose" => stmt.query_map(params.as_slice(), row_to_dose).map(|rows| {
                    collect(rows, &mut scope, |s, info| {
                        s.doses.insert(info.sop_uid.clone(), info)
                    })
                }),
                _ => stmt.query_map(params.as_slice(), row_to_kos).map(|rows| {
                    collect(rows, &mut scope, |s, info| {
                        s.kos.insert(info.sop_uid.clone(), info)
                    })
                }),
            };
            if let Err(e) = outcome {
                soft_fail(&format!("query {table}"), e);
            }
        }
        scope
    }
}

/// Drain a typed row iterator into the scope: `ok` rows go through `store`,
/// failures into `failed`. A row that fails to decode is skipped and logged —
/// a corrupt row degrades to a cache miss, never to a lost scan.
fn collect<T, I, F>(rows: I, scope: &mut CachedRtScope, mut store: F)
where
    I: Iterator<Item = rusqlite::Result<(Common, T)>>,
    F: FnMut(&mut CachedRtScope, T) -> Option<T>,
{
    for row in rows {
        match row {
            Ok((c, info)) => match c.failed {
                Some(failure) => {
                    scope.failed.insert(c.sop_uid, failure);
                }
                None => {
                    store(scope, info);
                }
            },
            Err(e) => soft_fail("decode row", e),
        }
    }
}
