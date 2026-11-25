use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use rusqlite::Connection;

use super::db::{REFERENCES_FROM_SQL, query_references, record_for_sop_in_root, records_for_scope};
use super::parser::InstanceRecord;
use super::scan::FilesystemBackend;
use crate::backend::BackendError;
use crate::backend::reference_closure::{
    ClosureEdge, ClosureOptions, IndexedInstance, ResolvedClosure, outgoing_closure,
    resolve_closure,
};
use crate::backend::references::{InstanceReference, ReferenceQueryable};

/// The walk's view of an indexed reference.
pub(super) fn closure_edge(r: InstanceReference) -> ClosureEdge {
    ClosureEdge {
        from: r.from_sop_instance_uid,
        to: r.to_sop_instance_uid,
        via: r.sequence_name,
        available: r.available,
    }
}

/// Outgoing references of `sop` under `root`, as closure edges.
pub(super) fn closure_edges_from(
    conn: &Connection,
    sop: &str,
    root: &str,
) -> Result<Vec<ClosureEdge>, BackendError> {
    Ok(
        query_references(conn, REFERENCES_FROM_SQL, sop, root, true)?
            .into_iter()
            .map(closure_edge)
            .collect(),
    )
}

fn indexed_from_record(rec: InstanceRecord) -> IndexedInstance {
    IndexedInstance {
        patient_id: rec.patient_id,
        patient_name: rec.patient_name,
        study_instance_uid: rec.study_instance_uid,
        study_date: rec.study_date,
        study_description: rec.study_description,
        series_instance_uid: rec.series_instance_uid,
        modality: rec.modality,
        series_description: rec.series_description,
        sop_instance_uid: rec.sop_instance_uid,
        sop_class_uid: rec.sop_class_uid,
        instance_number: rec.instance_number,
    }
}

/// Memoized index lookups for one closure walk, over one connection.
struct ClosureIndex<'a> {
    conn: &'a Connection,
    root: &'a str,
    instances: RefCell<HashMap<String, Option<IndexedInstance>>>,
    series: RefCell<HashMap<(String, String), Vec<String>>>,
}

impl ClosureIndex<'_> {
    fn instance(&self, sop: &str) -> Result<Option<IndexedInstance>, BackendError> {
        if let Some(hit) = self.instances.borrow().get(sop) {
            return Ok(hit.clone());
        }
        let found = record_for_sop_in_root(self.conn, sop, self.root)?.map(indexed_from_record);
        self.instances
            .borrow_mut()
            .insert(sop.to_owned(), found.clone());
        Ok(found)
    }

    /// SOP UIDs of every indexed instance of the series (one per SOP, however
    /// many copies the root holds).
    fn series_members(&self, study: &str, series: &str) -> Result<Vec<String>, BackendError> {
        let key = (study.to_owned(), series.to_owned());
        if let Some(hit) = self.series.borrow().get(&key) {
            return Ok(hit.clone());
        }
        let mut seen = HashSet::new();
        let mut sops = Vec::new();
        for rec in records_for_scope(self.conn, "series_instance_uid", series, self.root)? {
            if rec.study_instance_uid != study || !seen.insert(rec.sop_instance_uid.clone()) {
                continue;
            }
            sops.push(rec.sop_instance_uid.clone());
            self.instances
                .borrow_mut()
                .entry(rec.sop_instance_uid.clone())
                .or_insert_with(|| Some(indexed_from_record(rec)));
        }
        self.series.borrow_mut().insert(key, sops.clone());
        Ok(sops)
    }
}

// ---------------------------------------------------------------------------
// ReferenceQueryable implementation
// ---------------------------------------------------------------------------

impl ReferenceQueryable for FilesystemBackend {
    fn references_from(&self, sop_uid: &str) -> Result<Vec<InstanceReference>, BackendError> {
        let root = self.root_path_str();
        self.with_db_connection(|conn| {
            query_references(conn, REFERENCES_FROM_SQL, sop_uid, &root, true)
        })
    }

    fn references_to(&self, sop_uid: &str) -> Result<Vec<InstanceReference>, BackendError> {
        let root = self.root_path_str();
        self.with_db_connection(|conn| {
            // JOIN instances on the *from* side so that to_study_instance_uid /
            // to_series_instance_uid carry the study/series of the referencing instance.
            // This lets NavigateToSop trigger lazy loading for that instance too.
            // The JOIN is scoped to the active root so an incoming reference is
            // resolved (and marked available) only when its referencing instance
            // is present in the folder being browsed.
            query_references(
                conn,
                "SELECT r.from_sop_instance_uid, r.to_sop_instance_uid, \
                        r.to_sop_class_uid, \
                        COALESCE(i.study_instance_uid, ''), \
                        COALESCE(i.series_instance_uid, ''), \
                        r.sequence_tag, r.sequence_name, \
                        (i.sop_instance_uid IS NOT NULL), \
                        COALESCE(i.modality, '') \
                 FROM instance_references r \
                 LEFT JOIN instances i ON i.sop_instance_uid = r.from_sop_instance_uid \
                     AND (i.file_path = ?2 OR i.file_path LIKE ?3) \
                 WHERE r.to_sop_instance_uid = ?1",
                sop_uid,
                &root,
                false,
            )
        })
    }

    fn study_series_for_sop(
        &self,
        sop_uid: &str,
    ) -> Result<Option<(String, String)>, BackendError> {
        // Resolve via the active root only: a stale row under another location
        // must not steer NavigateToSop to a study/series that isn't loaded here.
        let root = self.root_path_str();
        self.with_db_connection(|conn| {
            Ok(record_for_sop_in_root(conn, sop_uid, &root)?
                .map(|rec| (rec.study_instance_uid, rec.series_instance_uid)))
        })
    }

    fn outgoing_closure(
        &self,
        seeds: &[String],
        opts: &ClosureOptions,
    ) -> Result<ResolvedClosure, BackendError> {
        let root = self.root_path_str();
        self.with_db_connection(|conn| {
            let index = ClosureIndex {
                conn,
                root: &root,
                instances: RefCell::default(),
                series: RefCell::default(),
            };
            let closure = outgoing_closure(
                seeds,
                opts,
                // An instance not under the active root is never traversed.
                |sop| match index.instance(sop)? {
                    Some(_) => closure_edges_from(conn, sop, &root),
                    None => Ok(Vec::new()),
                },
                |sop| {
                    let Some(inst) = index.instance(sop)? else {
                        return Ok(None);
                    };
                    if !crate::backend::is_image_storage(&inst.sop_class_uid) {
                        return Ok(None);
                    }
                    index
                        .series_members(&inst.study_instance_uid, &inst.series_instance_uid)
                        .map(Some)
                },
            )?;
            resolve_closure(
                closure,
                |sop| index.instance(sop),
                |inst| {
                    Ok(index
                        .series_members(&inst.study_instance_uid, &inst.series_instance_uid)?
                        .len())
                },
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::filesystem::db::{finalize_db_connection, open_db};
    use crate::backend::reference_closure::MemberReason;
    use crate::config::FileSystemConfig;
    use rusqlite::params;
    use std::path::{Path, PathBuf};
    use uuid::Uuid;

    const CT: &str = "1.2.840.10008.5.1.4.1.1.2";
    const DOSE: &str = "1.2.840.10008.5.1.4.1.1.481.2";
    const PLAN: &str = "1.2.840.10008.5.1.4.1.1.481.5";
    const STRUCT: &str = "1.2.840.10008.5.1.4.1.1.481.3";

    fn temp_env() -> (PathBuf, PathBuf, String) {
        let dir = std::env::temp_dir().join(format!("dcmb-refs-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("cache.db");
        let root = dir.to_string_lossy().into_owned();
        (dir, db, root)
    }

    /// `(sop, patient, series, modality, sop_class)` rows under `root`, and
    /// `(from, to)` reference edges.
    fn seed(db: &Path, root: &str, rows: &[(&str, &str, &str, &str, &str)], refs: &[(&str, &str)]) {
        let sep = std::path::MAIN_SEPARATOR;
        let conn = open_db(db).unwrap();
        for (n, (sop, patient, series, modality, class)) in rows.iter().enumerate() {
            conn.execute(
                "INSERT INTO instances (file_path, file_mtime, patient_id, patient_name, \
                 patient_birth_date, patient_sex, study_instance_uid, study_date, \
                 study_description, accession_number, series_instance_uid, series_number, \
                 modality, series_description, sop_instance_uid, sop_class_uid, instance_number) \
                 VALUES (?1,0,?2,'n','','','st','','','',?3,'',?4,'',?5,?6,?7)",
                params![
                    format!("{root}{sep}{sop}.dcm"),
                    patient,
                    series,
                    modality,
                    sop,
                    class,
                    (n + 1).to_string()
                ],
            )
            .unwrap();
        }
        for (from, to) in refs {
            conn.execute(
                "INSERT INTO instance_references (from_sop_instance_uid, to_sop_instance_uid, \
                 to_sop_class_uid, sequence_tag, sequence_name) VALUES (?1,?2,'','t','seq')",
                params![from, to],
            )
            .unwrap();
        }
        finalize_db_connection(conn).unwrap();
    }

    fn backend(root: &str, db: &Path) -> FilesystemBackend {
        FilesystemBackend::new(
            FileSystemConfig {
                name: None,
                address: root.to_owned(),
                query_on_connect: true,
                default_query: None,
                send_only: false,
                store_layout: crate::config::StoreLayout::default(),
                watch: crate::config::WatchMode::default(),
            },
            db.to_owned(),
        )
    }

    #[test]
    fn closure_is_hydrated_completed_and_limited_to_the_seed_patient() {
        let (dir, db, root) = temp_env();
        seed(
            &db,
            &root,
            &[
                ("dose", "P1", "se_dose", "RTDOSE", DOSE),
                ("dose2", "P1", "se_dose", "RTDOSE", DOSE),
                ("plan", "P1", "se_plan", "RTPLAN", PLAN),
                ("struct", "P1", "se_struct", "RTSTRUCT", STRUCT),
                ("ct1", "P1", "se_ct", "CT", CT),
                ("ct2", "P1", "se_ct", "CT", CT),
                ("ct3", "P1", "se_ct", "CT", CT),
                ("other", "P2", "se_other", "CT", CT),
            ],
            &[
                ("dose", "plan"),
                ("dose", "ghost"),
                ("dose", "other"),
                ("plan", "struct"),
                ("struct", "ct1"),
            ],
        );
        let be = backend(&root, &db);
        let r = be
            .outgoing_closure(
                &["dose".to_owned()],
                &ClosureOptions {
                    complete_image_series: true,
                },
            )
            .unwrap();
        let mut sops: Vec<&str> = r
            .members
            .iter()
            .map(|(i, _)| i.sop_instance_uid.as_str())
            .collect();
        sops.sort();
        assert_eq!(sops, ["ct1", "ct2", "ct3", "dose", "plan", "struct"]);
        let (plan, reason) = r
            .members
            .iter()
            .find(|(i, _)| i.sop_instance_uid == "plan")
            .unwrap();
        assert_eq!(plan.modality, "RTPLAN");
        assert_eq!(plan.study_instance_uid, "st");
        assert!(matches!(reason, MemberReason::Referenced { by, .. } if by == "dose"));
        assert_eq!(r.other_patient.len(), 1);
        assert_eq!(r.other_patient[0].sop_instance_uid, "other");
        assert_eq!(r.missing.len(), 1);
        assert_eq!(r.missing[0].to, "ghost");
        assert_eq!(r.series_sizes.get("se_ct"), Some(&3));
        assert_eq!(r.series_sizes.get("se_dose"), Some(&2));

        // Without completion only the referenced slice comes along.
        let r = be
            .outgoing_closure(
                &["dose".to_owned()],
                &ClosureOptions {
                    complete_image_series: false,
                },
            )
            .unwrap();
        assert_eq!(r.members.len(), 4);
        let _ = std::fs::remove_dir_all(dir);
    }
}
