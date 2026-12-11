use log::{debug, error};
use rusqlite::{Connection, OptionalExtension, params};

use crate::backend::filesystem::parser::{InstanceRecord, RefTuple};

// ---------------------------------------------------------------------------
// Write
// ---------------------------------------------------------------------------

// Every statement here is `prepare_cached`: a scan stores hundreds of
// references per derived image or SEG, and compiling each statement anew
// dominated the writer's CPU (plan-84 §1).

/// Replace the references `from_uid` makes through the sequence `seq_tag` with
/// `refs`. Best-effort: failures are logged, never propagated.
/// Reachable from `scan.rs` (`scan_and_sync`), outside the `db` module.
pub(in crate::backend::filesystem) fn store_references(
    conn: &Connection,
    from_uid: &str,
    refs: &[RefTuple],
    seq_tag: &str,
    seq_name: &str,
) {
    // Keyed by tag alone, as before: a sequence whose name changed between
    // dictionary versions still replaces its old edges.
    if let Err(e) = conn
        .prepare_cached(
            "DELETE FROM ref_edge \
             WHERE from_id = (SELECT id FROM ref_uid WHERE uid = ?1) \
               AND seq_id IN (SELECT id FROM ref_seq WHERE tag = ?2)",
        )
        .and_then(|mut stmt| stmt.execute(params![from_uid, seq_tag]))
    {
        error!("[FS] reference DELETE failed: {e}");
    }
    for (to_uid, to_class, to_study, to_series) in refs {
        if let Err(e) = insert_reference(
            conn, from_uid, to_uid, to_class, to_study, to_series, seq_tag, seq_name,
        ) {
            error!("[FS] reference INSERT failed: {e}");
        }
    }
}

/// Add one reference edge (no-op when it exists). The target's class, study
/// and series update its `ref_uid` row where given: they are facts about the
/// target, and the latest non-empty value wins.
#[allow(clippy::too_many_arguments)]
pub(in crate::backend::filesystem) fn insert_reference(
    conn: &Connection,
    from_uid: &str,
    to_uid: &str,
    to_class: &str,
    to_study: &str,
    to_series: &str,
    seq_tag: &str,
    seq_name: &str,
) -> rusqlite::Result<()> {
    let from_id = intern_uid(conn, from_uid, "", "", "")?;
    let to_id = intern_uid(conn, to_uid, to_class, to_study, to_series)?;
    let seq_id = intern_seq(conn, seq_tag, seq_name)?;
    conn.prepare_cached(
        "INSERT OR IGNORE INTO ref_edge (from_id, to_id, seq_id) VALUES (?1, ?2, ?3)",
    )?
    .execute(params![from_id, to_id, seq_id])?;
    Ok(())
}

/// The id of `uid` in `ref_uid`, inserting it first if needed.
fn intern_uid(
    conn: &Connection,
    uid: &str,
    class: &str,
    study: &str,
    series: &str,
) -> rusqlite::Result<i64> {
    let existing: Option<(i64, String, String, String)> = conn
        .prepare_cached("SELECT id, class_uid, study_uid, series_uid FROM ref_uid WHERE uid = ?1")?
        .query_row(params![uid], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .optional()?;
    let Some((id, old_class, old_study, old_series)) = existing else {
        conn.prepare_cached(
            "INSERT INTO ref_uid (uid, class_uid, study_uid, series_uid) VALUES (?1, ?2, ?3, ?4)",
        )?
        .execute(params![uid, class, study, series])?;
        return Ok(conn.last_insert_rowid());
    };
    // Only write when something new is known: most targets are referenced by
    // many instances with the same attributes, and an unconditional UPDATE
    // would dirty a page per reference.
    let newer = |new: &str, old: &str| !new.is_empty() && new != old;
    if newer(class, &old_class) || newer(study, &old_study) || newer(series, &old_series) {
        conn.prepare_cached(
            "UPDATE ref_uid SET \
               class_uid  = CASE WHEN ?2 <> '' THEN ?2 ELSE class_uid END, \
               study_uid  = CASE WHEN ?3 <> '' THEN ?3 ELSE study_uid END, \
               series_uid = CASE WHEN ?4 <> '' THEN ?4 ELSE series_uid END \
             WHERE id = ?1",
        )?
        .execute(params![id, class, study, series])?;
    }
    Ok(id)
}

/// The id of a reference sequence `(tag, name)`, inserting it first if needed.
fn intern_seq(conn: &Connection, tag: &str, name: &str) -> rusqlite::Result<i64> {
    let existing: Option<i64> = conn
        .prepare_cached("SELECT id FROM ref_seq WHERE tag = ?1 AND name = ?2")?
        .query_row(params![tag, name], |r| r.get(0))
        .optional()?;
    if let Some(id) = existing {
        return Ok(id);
    }
    conn.prepare_cached("INSERT INTO ref_seq (tag, name) VALUES (?1, ?2)")?
        .execute(params![tag, name])?;
    Ok(conn.last_insert_rowid())
}

/// Drop every outgoing reference of the given SOP instances.
/// Reachable from `scan.rs` and `maintenance.rs`, outside this file.
pub(in crate::backend::filesystem) fn delete_outgoing_references(
    conn: &Connection,
    from_uid: &str,
) -> rusqlite::Result<usize> {
    conn.prepare_cached(
        "DELETE FROM ref_edge WHERE from_id = (SELECT id FROM ref_uid WHERE uid = ?1)",
    )?
    .execute(params![from_uid])
}

/// Remove `ref_uid` rows no edge uses any more (left behind by deletes and
/// rewrites). Cheap enough to run after any removal: one pass over `ref_uid`
/// with two index probes per row.
pub(in crate::backend::filesystem) fn sweep_orphan_uids(conn: &Connection) {
    match conn.execute(
        "DELETE FROM ref_uid WHERE \
           NOT EXISTS (SELECT 1 FROM ref_edge WHERE from_id = ref_uid.id) AND \
           NOT EXISTS (SELECT 1 FROM ref_edge WHERE to_id = ref_uid.id)",
        [],
    ) {
        Ok(0) => {}
        Ok(n) => debug!("[FS] removed {n} orphaned reference UID(s)"),
        Err(e) => error!("[FS] orphaned reference UID sweep failed: {e}"),
    }
}

/// Reachable from `scan.rs` (`scan_and_sync`), outside the `db` module.
pub(in crate::backend::filesystem) fn insert_instance(
    conn: &Connection,
    rec: &InstanceRecord,
    mtime: i64,
) {
    let result = conn
        .prepare_cached(
            "INSERT OR REPLACE INTO instances (\
            file_path, file_mtime, patient_id, patient_name, patient_birth_date, patient_sex, \
            study_instance_uid, study_date, study_description, accession_number, \
            series_instance_uid, series_number, modality, series_description, \
            sop_instance_uid, sop_class_uid, instance_number, \
            structure_set_label, structure_set_name, structure_set_date, structure_set_time, \
            rt_plan_label, rt_plan_name, rt_plan_description, rt_plan_date, rt_plan_time, \
            plan_intent, treatment_site, \
            content_date, content_time, dose_type, dose_comment, dose_summation_type, \
            image_position_patient, rows, columns\
         ) VALUES \
         (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,\
          ?19,?20,?21,?22,?23,?24,?25,?26,?27,?28,?29,?30,?31,?32,?33,?34,?35,?36)",
        )
        .and_then(|mut stmt| {
            stmt.execute(params![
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
            ])
        });
    if let Err(e) = result {
        error!("[FS] INSERT failed for {}: {e}", rec.file_path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::filesystem::db::schema::create_reference_schema;

    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        create_reference_schema(&conn).unwrap();
        conn
    }

    fn target(uid: &str, class: &str, study: &str, series: &str) -> RefTuple {
        (uid.into(), class.into(), study.into(), series.into())
    }

    /// `(from, to, class, study, series, tag, name)` rows of the view, sorted.
    fn view(conn: &Connection) -> Vec<[String; 7]> {
        let mut rows: Vec<[String; 7]> = conn
            .prepare(
                "SELECT from_sop_instance_uid, to_sop_instance_uid, to_sop_class_uid, \
                        to_study_instance_uid, to_series_instance_uid, sequence_tag, \
                        sequence_name FROM instance_references",
            )
            .unwrap()
            .query_map([], |r| {
                Ok([
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ])
            })
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        rows.sort();
        rows
    }

    fn row(v: [&str; 7]) -> [String; 7] {
        v.map(str::to_owned)
    }

    #[test]
    fn stored_references_read_back_through_the_view() {
        let conn = db();
        store_references(
            &conn,
            "seg",
            &[
                target("ct1", "CT", "st", "se"),
                target("ct2", "CT", "st", "se"),
            ],
            "(0008,1140)",
            "ReferencedImageSequence",
        );
        store_references(
            &conn,
            "seg",
            &[target("plan", "PLAN", "", "")],
            "(300C,0002)",
            "Plan",
        );
        assert_eq!(
            view(&conn),
            vec![
                row([
                    "seg",
                    "ct1",
                    "CT",
                    "st",
                    "se",
                    "(0008,1140)",
                    "ReferencedImageSequence"
                ]),
                row([
                    "seg",
                    "ct2",
                    "CT",
                    "st",
                    "se",
                    "(0008,1140)",
                    "ReferencedImageSequence"
                ]),
                row(["seg", "plan", "PLAN", "", "", "(300C,0002)", "Plan"]),
            ]
        );
        // Each UID and each sequence is stored once.
        let uids: i64 = conn
            .query_row("SELECT COUNT(*) FROM ref_uid", [], |r| r.get(0))
            .unwrap();
        assert_eq!(uids, 4);
    }

    #[test]
    fn storing_again_replaces_only_that_sequence() {
        let conn = db();
        store_references(
            &conn,
            "seg",
            &[target("ct1", "", "", "")],
            "(0008,1140)",
            "Img",
        );
        store_references(
            &conn,
            "seg",
            &[target("plan", "", "", "")],
            "(300C,0002)",
            "Plan",
        );
        // The file was rewritten: its image references now name ct9 only.
        store_references(
            &conn,
            "seg",
            &[target("ct9", "", "", "")],
            "(0008,1140)",
            "Img",
        );
        let to: Vec<String> = view(&conn).into_iter().map(|r| r[1].clone()).collect();
        assert_eq!(to, ["ct9", "plan"]);
        // An empty list clears the sequence.
        store_references(&conn, "seg", &[], "(0008,1140)", "Img");
        let to: Vec<String> = view(&conn).into_iter().map(|r| r[1].clone()).collect();
        assert_eq!(to, ["plan"]);
    }

    #[test]
    fn target_attributes_take_the_latest_non_empty_value() {
        let conn = db();
        store_references(&conn, "a", &[target("ct", "CT", "st1", "")], "t", "s");
        // A referrer that knows the series, but not the class.
        store_references(&conn, "b", &[target("ct", "", "", "se1")], "t", "s");
        let rows = view(&conn);
        assert!(
            rows.iter()
                .all(|r| r[2] == "CT" && r[3] == "st1" && r[4] == "se1"),
            "{rows:?}"
        );
    }

    #[test]
    fn orphan_sweep_keeps_every_uid_an_edge_still_uses() {
        let conn = db();
        store_references(&conn, "a", &[target("x", "", "", "")], "t", "s");
        store_references(&conn, "b", &[target("x", "", "", "")], "t", "s");
        delete_outgoing_references(&conn, "a").unwrap();
        sweep_orphan_uids(&conn);
        let mut uids: Vec<String> = conn
            .prepare("SELECT uid FROM ref_uid")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        uids.sort();
        assert_eq!(uids, ["b", "x"]);
    }
}
