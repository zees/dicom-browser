//! Writes to the preview cache.

use super::schema::{now_secs, open_db, soft_fail};
use super::{CachedPreview, CachedThumb, PreviewCache, THUMB_GEN};

impl PreviewCache {
    /// Store (or replace) one series' cached preview.
    pub fn put(&self, archive_key: &str, preview: &CachedPreview) {
        self.put_many(archive_key, std::slice::from_ref(preview));
    }

    /// Store several rows in one transaction. The thumbnail workers finish one
    /// at a time, but the initial metadata sweep writes in batches.
    pub fn put_many(&self, archive_key: &str, previews: &[CachedPreview]) {
        if previews.is_empty() {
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
                "INSERT OR REPLACE INTO series_preview (
                    archive_key, series_instance_uid, study_instance_uid, patient_id,
                    modality, series_number, series_description, series_date, series_time,
                    study_date, study_description, instance_count, thumb_sop_uid,
                    thumb_frame, thumb_w, thumb_h, thumb_png, thumb_state, thumb_error,
                    thumb_gen, built_at, last_used_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                           ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22)",
            ) {
                Ok(s) => s,
                Err(e) => return soft_fail("prepare put", e),
            };
            for p in previews {
                let (png, w, h, err) = match &p.thumb {
                    CachedThumb::Ok { png, w, h } => {
                        (Some(png.as_slice()), *w as i64, *h as i64, String::new())
                    }
                    CachedThumb::None => (None, 0, 0, String::new()),
                    CachedThumb::Error(msg) => (None, 0, 0, msg.clone()),
                };
                let res = stmt.execute(rusqlite::params![
                    archive_key,
                    p.series_instance_uid,
                    p.study_instance_uid,
                    p.patient_id,
                    p.modality,
                    p.series_number,
                    p.series_description,
                    p.series_date,
                    p.series_time,
                    p.study_date,
                    p.study_description,
                    p.instance_count.map(|c| c as i64).unwrap_or(-1),
                    p.thumb_sop_uid,
                    p.thumb_frame as i64,
                    w,
                    h,
                    png,
                    p.thumb.state_str(),
                    err,
                    THUMB_GEN,
                    now,
                    now,
                ]);
                if let Err(e) = res {
                    soft_fail("insert preview", e);
                }
            }
        }
        if let Err(e) = tx.commit() {
            soft_fail("commit", e);
        }
    }

    /// Mark rows as used now, so LRU pruning keeps what the user actually
    /// looks at. Called once per overview open with the whole visible set.
    pub fn touch(&self, archive_key: &str, series_uids: &[String]) {
        if series_uids.is_empty() {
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
                "UPDATE series_preview SET last_used_at = ?1
                 WHERE archive_key = ?2 AND series_instance_uid = ?3",
            ) {
                Ok(s) => s,
                Err(e) => return soft_fail("prepare touch", e),
            };
            for uid in series_uids {
                if let Err(e) = stmt.execute((now, archive_key, uid)) {
                    soft_fail("touch", e);
                }
            }
        }
        if let Err(e) = tx.commit() {
            soft_fail("commit", e);
        }
    }
}
