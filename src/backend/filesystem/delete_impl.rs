use std::collections::{HashMap, HashSet};

use log::warn;

use super::db::{
    delete_sops_in_root_txn, file_path_for_sop_in_root, record_for_sop_in_root, records_for_scope,
    referrers_in_root,
};
use super::parser::InstanceRecord;
use super::references::closure_edges_from;
use super::scan::FilesystemBackend;
use crate::backend::BackendError;
use crate::backend::delete::{DeleteCapable, DeleteReport, DeleteScope, DeleteTarget};
use crate::backend::reference_closure::{ClosureOptions, outgoing_closure};

// ---------------------------------------------------------------------------
// DeleteCapable implementation
// ---------------------------------------------------------------------------

fn delete_target_from_record(rec: InstanceRecord) -> DeleteTarget {
    DeleteTarget {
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
        file_path: rec.file_path,
        shared: false,
    }
}

impl DeleteCapable for FilesystemBackend {
    fn collect_reference_closure(&self, sop_uid: &str) -> Result<Vec<DeleteTarget>, BackendError> {
        let root = self.root_path_str();
        self.with_db_connection(|conn| {
            // ── 1. Build the outgoing-reference closure under the active root ──
            // Per instance, never completing image series (plan-78 §7 O2).
            // Only instances present under the active root can be deleted. A
            // node absent here (e.g. referenced but not local, or living under
            // a different root) is skipped entirely — we neither delete it nor
            // traverse through it.
            let mut records: HashMap<String, InstanceRecord> = HashMap::new();
            let closure = outgoing_closure(
                &[sop_uid.to_owned()],
                &ClosureOptions {
                    complete_image_series: false,
                },
                |sop| {
                    let Some(rec) = record_for_sop_in_root(conn, sop, &root)? else {
                        return Ok(Vec::new());
                    };
                    records.insert(sop.to_owned(), rec);
                    closure_edges_from(conn, sop, &root)
                },
                |_| Ok(None),
            )?;
            let mut targets: Vec<DeleteTarget> = closure
                .members
                .into_iter()
                .filter_map(|m| records.remove(&m.sop_uid))
                .map(delete_target_from_record)
                .collect();

            // ── 2. Flag dependencies that are still needed elsewhere ──────────
            // A dependency is "shared" if any instance outside the deletion set
            // references it (i.e. it belongs to another tree too); deleting it
            // would leave that other tree dangling. The selected instance itself
            // is never flagged — it is the explicit target, and its own consumers
            // (e.g. an RT Dose pointing at a deleted RT Plan) do not veto that
            // choice. Flagging cascades: once a node is treated as kept, whatever
            // it in turn depends on is still needed, so we iterate to a fixpoint.
            // Shared targets are still returned (and shown), just de-selected by
            // default so the user can consciously override the warning.
            let root_sop = sop_uid.to_owned();
            let mut deletable: HashSet<String> =
                targets.iter().map(|t| t.sop_instance_uid.clone()).collect();

            // Precompute each candidate's local referrers once (no DB work in the
            // fixpoint loop).
            let mut referrers: HashMap<String, Vec<String>> = HashMap::new();
            for sop in &deletable {
                referrers.insert(sop.clone(), referrers_in_root(conn, sop, &root)?);
            }

            loop {
                let keep: Vec<String> = deletable
                    .iter()
                    .filter(|sop| **sop != root_sop)
                    .filter(|sop| {
                        referrers
                            .get(*sop)
                            .is_some_and(|refs| refs.iter().any(|r| !deletable.contains(r)))
                    })
                    .cloned()
                    .collect();
                if keep.is_empty() {
                    break;
                }
                for sop in keep {
                    deletable.remove(&sop);
                }
            }

            for t in &mut targets {
                t.shared = !deletable.contains(&t.sop_instance_uid);
            }
            Ok(targets)
        })
    }

    fn collect_scope(&self, scope: &DeleteScope) -> Result<Vec<DeleteTarget>, BackendError> {
        // The local index is keyed by each level's own UID; parent UIDs in the
        // scope are only needed by remote backends. The same goes for the
        // patient's study UIDs: the index resolves a patient directly, so the
        // scope covers every indexed study of that patient, not only those the
        // current tree happens to show.
        let (column, value): (&str, &str) = match scope {
            DeleteScope::Patient { patient_id, .. } => ("patient_id", patient_id),
            DeleteScope::Study { study_uid } => ("study_instance_uid", study_uid),
            DeleteScope::Series { series_uid, .. } => ("series_instance_uid", series_uid),
            DeleteScope::Instance { sop_uid, .. } => ("sop_instance_uid", sop_uid),
        };
        let root = self.root_path_str();
        self.with_db_connection(|conn| {
            Ok(records_for_scope(conn, column, value, &root)?
                .into_iter()
                .map(delete_target_from_record)
                .collect())
        })
    }

    fn delete_instances(
        &self,
        checked: &[DeleteTarget],
        _all: &[DeleteTarget],
        _max_cover: crate::backend::delete::CoverLevel,
        on_progress: &mut dyn FnMut(usize, usize),
    ) -> Result<DeleteReport, BackendError> {
        let root = self.root_path_str();
        let total = checked.len();
        self.with_db_connection(|conn| {
            let mut report = DeleteReport::default();
            let mut to_purge: Vec<String> = Vec::new();
            let mut deleted_paths: Vec<String> = Vec::new();

            for (idx, target) in checked.iter().enumerate() {
                let sop = &target.sop_instance_uid;
                match file_path_for_sop_in_root(conn, sop, &root, None)? {
                    Some(path) => match trash::delete(&path) {
                        Ok(()) => {
                            report.deleted.push(sop.clone());
                            to_purge.push(sop.clone());
                            deleted_paths.push(path.clone());
                        }
                        Err(e) => {
                            // A file that already vanished is fine — let the row go.
                            if std::path::Path::new(&path).exists() {
                                warn!("[FS] delete: trashing {path} failed: {e}");
                                report.failed.push((sop.clone(), e.to_string()));
                            } else {
                                report.deleted.push(sop.clone());
                                to_purge.push(sop.clone());
                                deleted_paths.push(path.clone());
                            }
                        }
                    },
                    // No file under this root: nothing on disk, but purge any
                    // stray index/reference rows keyed by this SOP.
                    None => {
                        report.deleted.push(sop.clone());
                        to_purge.push(sop.clone());
                    }
                }
                on_progress(idx + 1, total);
            }

            delete_sops_in_root_txn(conn, &to_purge, &root)?;
            self.prune_empty_dirs(&deleted_paths);
            Ok(report)
        })
    }

    fn removal_mode(&self) -> crate::backend::delete::RemovalMode {
        crate::backend::delete::RemovalMode::RecycleBin
    }
}

// ---------------------------------------------------------------------------
// Empty-folder cleanup (plan-34 §3.5)
// ---------------------------------------------------------------------------

impl FilesystemBackend {
    /// Remove directories left empty by a delete, walking upward from each
    /// deleted file and stopping at the archive root.
    ///
    /// With a `patient/study/series` layout, deleting a whole series otherwise
    /// leaves its folders behind. They are invisible to the scan (which filters
    /// to files), so the index is unaffected — they just accumulate.
    ///
    /// `remove_dir` refuses a non-empty directory, which is what terminates the
    /// walk and makes it safe against a concurrent write. Deliberately not
    /// `trash::delete`: an empty directory the app itself created is not user
    /// data worth putting in the recycle bin.
    fn prune_empty_dirs(&self, deleted_paths: &[String]) {
        // Both sides normalized the same way, so `starts_with` is a reliable
        // containment test (DB paths come from `normalize_path_sep`).
        let root = std::path::PathBuf::from(self.root_path_str());
        for path in deleted_paths {
            let mut dir = match std::path::Path::new(path).parent() {
                Some(d) => d.to_path_buf(),
                None => continue,
            };
            // Never remove the root itself, and never step outside it.
            while dir != root && dir.starts_with(&root) {
                if let Err(e) = std::fs::remove_dir(&dir) {
                    log::debug!("[FS] delete: not pruning {}: {e}", dir.display());
                    break;
                }
                log::debug!("[FS] delete: pruned empty {}", dir.display());
                match dir.parent() {
                    Some(p) => dir = p.to_path_buf(),
                    None => break,
                }
            }
        }
    }
}

#[cfg(test)]
mod delete_tests {
    use crate::backend::delete::{DeleteCapable, DeleteTarget};
    use crate::backend::filesystem::FilesystemBackend;
    use crate::backend::filesystem::db::{finalize_db_connection, open_db};
    use crate::config::FileSystemConfig;
    use rusqlite::params;
    use std::path::{Path, PathBuf};
    use uuid::Uuid;

    fn temp_env() -> (PathBuf, PathBuf, String) {
        let dir = std::env::temp_dir().join(format!("dcmb-del-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("cache.db");
        let root = dir.to_string_lossy().into_owned();
        (dir, db, root)
    }

    /// Seed instances (under `root`) and their outgoing reference edges.
    fn seed(db: &Path, root: &str, sops: &[&str], refs: &[(&str, &str)]) {
        let sep = std::path::MAIN_SEPARATOR;
        let conn = open_db(db).unwrap();
        for sop in sops {
            conn.execute(
                "INSERT INTO instances (file_path, file_mtime, patient_id, patient_name, \
                 patient_birth_date, patient_sex, study_instance_uid, study_date, \
                 study_description, accession_number, series_instance_uid, series_number, \
                 modality, series_description, sop_instance_uid, sop_class_uid, instance_number) \
                 VALUES (?1,0,'p','n','','','st','','','','se','','CT','',?2,'','')",
                params![format!("{root}{sep}{sop}.dcm"), sop],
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

    /// Sorted `(sop, shared)` pairs from a closure result.
    fn sorted_flags(targets: Vec<DeleteTarget>) -> Vec<(String, bool)> {
        let mut v: Vec<(String, bool)> = targets
            .into_iter()
            .map(|t| (t.sop_instance_uid, t.shared))
            .collect();
        v.sort();
        v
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

    /// A delete under a `patient/study/series` layout must take the now-empty
    /// folders with it, but never the archive root itself (plan-34 §3.5).
    #[test]
    fn prune_removes_empty_ancestors_but_not_the_root() {
        let (dir, db, root) = temp_env();
        let series_dir = dir
            .join("PAT001_Doe")
            .join("20260902_Head")
            .join("CT_Axial");
        std::fs::create_dir_all(&series_dir).unwrap();
        let file = series_dir.join("img.dcm");
        std::fs::write(&file, b"x").unwrap();

        let conn = open_db(&db).unwrap();
        conn.execute(
            "INSERT INTO instances (file_path, file_mtime, patient_id, patient_name,
                 patient_birth_date, patient_sex, study_instance_uid, study_date,
                 study_description, accession_number, series_instance_uid, series_number,
                 modality, series_description, sop_instance_uid, sop_class_uid, instance_number)
             VALUES (?1, 0, 'PAT001', 'Doe', '', '', 'st', '', '', '', 'se', '', 'CT', '', 's1', '', '')",
            params![file.to_string_lossy().into_owned()],
        )
        .unwrap();
        finalize_db_connection(conn).unwrap();

        let be = backend(&root, &db);
        let target = DeleteTarget {
            patient_id: "PAT001".to_owned(),
            patient_name: "Doe".to_owned(),
            study_instance_uid: "st".to_owned(),
            study_date: String::new(),
            study_description: String::new(),
            series_instance_uid: "se".to_owned(),
            modality: "CT".to_owned(),
            series_description: String::new(),
            sop_instance_uid: "s1".to_owned(),
            sop_class_uid: String::new(),
            instance_number: String::new(),
            file_path: file.to_string_lossy().into_owned(),
            shared: false,
        };
        let report = be
            .delete_instances(
                std::slice::from_ref(&target),
                std::slice::from_ref(&target),
                crate::backend::delete::CoverLevel::Instance,
                &mut |_, _| {},
            )
            .unwrap();
        assert_eq!(report.deleted, vec!["s1".to_owned()]);

        assert!(!series_dir.exists(), "series folder not pruned");
        assert!(
            !dir.join("PAT001_Doe").exists(),
            "patient folder not pruned"
        );
        assert!(dir.exists(), "archive root must survive");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn closure_deletes_exclusive_tree() {
        // plan → structset → ct, nothing shared: the whole tree is deletable and
        // nothing is flagged as shared.
        let (dir, db, root) = temp_env();
        seed(
            &db,
            &root,
            &["plan", "structset", "ct"],
            &[("plan", "structset"), ("structset", "ct")],
        );
        let flags = sorted_flags(
            backend(&root, &db)
                .collect_reference_closure("plan")
                .unwrap(),
        );
        assert_eq!(
            flags,
            vec![
                ("ct".to_owned(), false),
                ("plan".to_owned(), false),
                ("structset".to_owned(), false),
            ]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn closure_flags_shared_dependency() {
        // Two plans share a structure set (and its CT). Deleting planA's tree
        // still lists the shared structset + ct, but flags them as shared (so the
        // UI de-selects them) because planB still needs them. planA is not shared.
        let (dir, db, root) = temp_env();
        seed(
            &db,
            &root,
            &["planA", "planB", "structset", "ct"],
            &[
                ("planA", "structset"),
                ("planB", "structset"),
                ("structset", "ct"),
            ],
        );
        let flags = sorted_flags(
            backend(&root, &db)
                .collect_reference_closure("planA")
                .unwrap(),
        );
        assert_eq!(
            flags,
            vec![
                ("ct".to_owned(), true),
                ("planA".to_owned(), false),
                ("structset".to_owned(), true),
            ]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn closure_terminates_on_reference_cycle() {
        // a ↔ b cycle: the walk must terminate and return both nodes, unshared.
        let (dir, db, root) = temp_env();
        seed(&db, &root, &["a", "b"], &[("a", "b"), ("b", "a")]);
        let flags = sorted_flags(backend(&root, &db).collect_reference_closure("a").unwrap());
        assert_eq!(
            flags,
            vec![("a".to_owned(), false), ("b".to_owned(), false)]
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
