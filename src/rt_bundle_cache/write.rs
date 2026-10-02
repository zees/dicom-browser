//! Writes to the RT bundle cache.

use rusqlite::params;

use crate::backend::RetrieveRef;
use crate::model::{RtDoseInfo, RtImageRef, RtPlanImageRef, RtPlanInfo, RtStructInfo};

use super::schema::{PREVIEW_TABLE, TABLES, now_secs, open_db, placeholders, soft_fail};
use super::{PreviewBlob, RT_PREVIEW_GEN, RT_SCAN_GEN, RtBundleCache, RtKind};

/// Bookkeeping values shared by every insert: `scan_gen`, `built_at`,
/// `last_used_at`, `last_seen_at`. A row is written at the moment a live query
/// listed it, so all three timestamps start equal.
fn stamps(now: i64) -> [i64; 4] {
    [RT_SCAN_GEN, now, now, now]
}

/// The `ref_images` column — see `read::decode_image_refs`. An empty list is
/// stored as the column default, `''`.
pub(super) fn encode_image_refs(refs: &[RtImageRef]) -> String {
    if refs.is_empty() {
        return String::new();
    }
    let rows: Vec<[&str; 4]> = refs
        .iter()
        .map(|r| {
            [
                &*r.study_uid,
                &*r.series_uid,
                &*r.sop_uid,
                &*r.sop_class_uid,
            ]
        })
        .collect();
    serde_json::to_string(&rows).unwrap_or_default()
}

/// The `rt_plan.ref_images` column — see `read::decode_plan_image_refs`. An
/// empty list is stored as the column default, `''`.
pub(super) fn encode_plan_image_refs(refs: &[RtPlanImageRef]) -> String {
    if refs.is_empty() {
        return String::new();
    }
    let rows: Vec<(i32, &str, &str)> = refs
        .iter()
        .map(|r| (r.beam_number, &*r.sop_uid, &*r.sop_class_uid))
        .collect();
    serde_json::to_string(&rows).unwrap_or_default()
}

impl RtBundleCache {
    /// Store extracted RTPLAN metadata.
    pub fn put_plans(&self, archive_key: &str, infos: &[RtPlanInfo]) {
        self.write_batch("put_plans", infos, |tx, now| {
            let mut stmt = tx.prepare(
                "INSERT OR REPLACE INTO rt_plan (
                    archive_key, sop_uid, study_uid, series_uid, sop_class_uid,
                    state, fetch_error, scan_gen, built_at, last_used_at, last_seen_at,
                    plan_label, plan_name, plan_date, plan_time, num_beams, ref_rtstruct_uid,
                    ref_images
                 ) VALUES (?1, ?2, ?3, ?4, ?5, 'ok', '', ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                           ?15, ?16)",
            )?;
            let s = stamps(now);
            for p in infos {
                stmt.execute(params![
                    archive_key,
                    p.sop_uid,
                    p.study_uid,
                    p.series_uid,
                    p.sop_class_uid,
                    s[0],
                    s[1],
                    s[2],
                    s[3],
                    p.plan_label,
                    p.plan_name,
                    p.plan_date,
                    p.plan_time,
                    p.num_beams as i64,
                    p.referenced_rtstruct_uid.clone().unwrap_or_default(),
                    encode_plan_image_refs(&p.referenced_images),
                ])?;
            }
            Ok(())
        });
    }

    /// Store extracted RTSTRUCT metadata.
    pub fn put_structs(&self, archive_key: &str, infos: &[RtStructInfo]) {
        self.write_batch("put_structs", infos, |tx, now| {
            let mut stmt = tx.prepare(
                "INSERT OR REPLACE INTO rt_struct (
                    archive_key, sop_uid, study_uid, series_uid, sop_class_uid,
                    state, fetch_error, scan_gen, built_at, last_used_at, last_seen_at,
                    ss_label, ss_date, ss_time, num_rois, ref_images
                 ) VALUES (?1, ?2, ?3, ?4, ?5, 'ok', '', ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            )?;
            let s = stamps(now);
            for i in infos {
                let ref_images = encode_image_refs(&i.referenced_images);
                stmt.execute(params![
                    archive_key,
                    i.sop_uid,
                    i.study_uid,
                    i.series_uid,
                    i.sop_class_uid,
                    s[0],
                    s[1],
                    s[2],
                    s[3],
                    i.ss_label,
                    i.ss_date,
                    i.ss_time,
                    i.num_rois as i64,
                    ref_images,
                ])?;
            }
            Ok(())
        });
    }

    /// Store extracted RTDOSE metadata. The six extent bounds are written as a
    /// group: unknown geometry stores six NULLs.
    pub fn put_doses(&self, archive_key: &str, infos: &[RtDoseInfo]) {
        self.write_batch("put_doses", infos, |tx, now| {
            let mut stmt = tx.prepare(
                "INSERT OR REPLACE INTO rt_dose (
                    archive_key, sop_uid, study_uid, series_uid, sop_class_uid,
                    state, fetch_error, scan_gen, built_at, last_used_at, last_seen_at,
                    dose_comment, dose_type, dose_summation_type, ref_plan_uid,
                    ref_rtstruct_uid, ref_beam_number, frame_of_reference_uid,
                    ext_min_x, ext_min_y, ext_min_z, ext_max_x, ext_max_y, ext_max_z
                 ) VALUES (?1, ?2, ?3, ?4, ?5, 'ok', '', ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                           ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22)",
            )?;
            let s = stamps(now);
            for d in infos {
                let (min, max) = match d.extent_mm {
                    Some((min, max)) => (
                        [
                            Some(min[0] as f64),
                            Some(min[1] as f64),
                            Some(min[2] as f64),
                        ],
                        [
                            Some(max[0] as f64),
                            Some(max[1] as f64),
                            Some(max[2] as f64),
                        ],
                    ),
                    None => ([None; 3], [None; 3]),
                };
                stmt.execute(params![
                    archive_key,
                    d.sop_uid,
                    d.study_uid,
                    d.series_uid,
                    d.sop_class_uid,
                    s[0],
                    s[1],
                    s[2],
                    s[3],
                    d.dose_comment,
                    d.dose_type,
                    d.dose_summation_type,
                    d.referenced_plan_uid.clone().unwrap_or_default(),
                    d.referenced_rtstruct_uid.clone().unwrap_or_default(),
                    d.referenced_beam_number.map(i64::from),
                    d.frame_of_reference_uid,
                    min[0],
                    min[1],
                    min[2],
                    max[0],
                    max[1],
                    max[2],
                ])?;
            }
            Ok(())
        });
    }

    /// Record that retrieving this instance failed.
    ///
    /// Cached so a broken or unreachable object does not re-cost a full
    /// transfer on every open. The row counts as a hit in the diff; the user
    /// forces a retry with Rescan.
    pub fn put_failure(&self, archive_key: &str, kind: RtKind, item: &RetrieveRef, message: &str) {
        let table = kind.table();
        let sql = format!(
            "INSERT OR REPLACE INTO {table} (
                archive_key, sop_uid, study_uid, series_uid, sop_class_uid,
                state, fetch_error, scan_gen, built_at, last_used_at, last_seen_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, 'error', ?6, ?7, ?8, ?9, ?10)"
        );
        let conn = match open_db(&self.db_path) {
            Ok(c) => c,
            Err(e) => return soft_fail("open", e),
        };
        let now = now_secs();
        if let Err(e) = conn.execute(
            &sql,
            params![
                archive_key,
                item.sop_uid,
                item.study_uid,
                item.series_uid,
                item.sop_class_uid,
                message,
                RT_SCAN_GEN,
                now,
                now,
                now,
            ],
        ) {
            soft_fail("put_failure", e);
        }
    }

    /// Refresh `last_seen_at` for the SOP UIDs a live query confirmed, and
    /// `last_used_at` for the same rows.
    ///
    /// Rows **not** listed are deliberately left untouched: absence from one
    /// query is not proof an object is gone — a narrower credential or a failed
    /// series query looks the same — so they age out through
    /// [`RtBundleCache::prune`] instead of being deleted here.
    pub fn mark_seen(&self, archive_key: &str, sop_uids: &[String]) {
        if sop_uids.is_empty() {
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
        // Chunked so a very large scope stays under SQLite's variable limit.
        for chunk in sop_uids.chunks(400) {
            let list = placeholders(chunk.len(), 2);
            let mut params: Vec<&dyn rusqlite::ToSql> = vec![&now, &archive_key];
            for uid in chunk {
                params.push(uid);
            }
            for table in TABLES {
                let sql = format!(
                    "UPDATE {table} SET last_seen_at = ?1, last_used_at = ?1
                     WHERE archive_key = ?2 AND sop_uid IN ({list})"
                );
                if let Err(e) = tx.execute(&sql, params.as_slice()) {
                    soft_fail("mark_seen", e);
                }
            }
            // Previews have no staleness of their own — they live and die with
            // the object they were rendered from — but their LRU has to move
            // with it, or an actively used preview would be evicted first.
            let sql = format!(
                "UPDATE {PREVIEW_TABLE} SET last_used_at = ?1
                 WHERE archive_key = ?2 AND sop_uid IN ({list})"
            );
            if let Err(e) = tx.execute(&sql, params.as_slice()) {
                soft_fail("mark_seen previews", e);
            }
        }
        if let Err(e) = tx.commit() {
            soft_fail("commit", e);
        }
    }

    /// Store rendered bundle previews.
    ///
    /// Written in the same sweep that rendered them, from objects that had
    /// already crossed the wire — see `app::rt_bundle_worker::preview`.
    pub fn put_previews(&self, archive_key: &str, previews: &[PreviewBlob]) {
        self.write_batch("put_previews", previews, |tx, now| {
            let mut stmt = tx.prepare(
                "INSERT OR REPLACE INTO rt_preview (
                    archive_key, sop_uid, study_uid, png, w, h,
                    preview_gen, built_at, last_used_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
            )?;
            for p in previews {
                stmt.execute(params![
                    archive_key,
                    p.sop_uid,
                    p.study_uid,
                    p.png,
                    p.w as i64,
                    p.h as i64,
                    RT_PREVIEW_GEN,
                    now,
                ])?;
            }
            Ok(())
        });
    }

    /// Drop every row for these studies in this archive — the Rescan path, and
    /// the only place a user action deletes rows outright.
    pub fn forget_studies(&self, archive_key: &str, study_uids: &[String]) {
        if study_uids.is_empty() {
            return;
        }
        let conn = match open_db(&self.db_path) {
            Ok(c) => c,
            Err(e) => return soft_fail("open", e),
        };
        for chunk in study_uids.chunks(400) {
            let list = placeholders(chunk.len(), 1);
            let mut params: Vec<&dyn rusqlite::ToSql> = vec![&archive_key];
            for uid in chunk {
                params.push(uid);
            }
            // The previews go with them: a rescan re-renders from the objects
            // it re-reads, and a preview outliving its metadata row would be
            // shown for a bundle that no longer exists.
            for table in TABLES.iter().copied().chain([PREVIEW_TABLE]) {
                let sql =
                    format!("DELETE FROM {table} WHERE archive_key = ?1 AND study_uid IN ({list})");
                if let Err(e) = conn.execute(&sql, params.as_slice()) {
                    soft_fail("forget_studies", e);
                }
            }
        }
    }

    /// Run one insert batch inside a transaction. Empty input is a no-op, and
    /// any failure is logged rather than propagated.
    fn write_batch<T>(
        &self,
        op: &str,
        infos: &[T],
        body: impl FnOnce(&rusqlite::Transaction, i64) -> rusqlite::Result<()>,
    ) {
        if infos.is_empty() {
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
        if let Err(e) = body(&tx, now_secs()) {
            return soft_fail(op, e);
        }
        if let Err(e) = tx.commit() {
            soft_fail("commit", e);
        }
    }
}
