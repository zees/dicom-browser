//! [`EditableStore`] for the filesystem backend (plan-55).

use std::path::PathBuf;

use super::scan::FilesystemBackend;
use crate::backend::edit::EditableStore;
use crate::backend::watch::IndexDelta;
use crate::backend::{BackendError, DicomBackend};

impl EditableStore for FilesystemBackend {
    fn root(&self) -> PathBuf {
        self.root_path.clone()
    }

    fn instance_path(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
    ) -> Result<PathBuf, BackendError> {
        // The filesystem `get_instance` resolves the indexed file itself.
        self.get_instance(
            study_instance_uid,
            series_instance_uid,
            sop_instance_uid,
            "",
        )
    }

    fn reindex_files(&self, paths: &[PathBuf]) -> Result<IndexDelta, BackendError> {
        if paths.is_empty() {
            return Ok(IndexDelta::default());
        }
        self.with_db_connection(|conn| self.sync_paths_in(conn, paths, true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::watch::WatchableRoot;
    use crate::config::{FileSystemConfig, StoreLayout};
    use dicom_core::{DataElement, VR};
    use dicom_dictionary_std::tags;
    use dicom_object::{FileMetaTableBuilder, InMemDicomObject};

    const CT: &str = "1.2.840.10008.5.1.4.1.1.2";

    fn temp_env() -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("dcmb-edit-{}", uuid::Uuid::new_v4()));
        let root = dir.join("root");
        std::fs::create_dir_all(&root).unwrap();
        (root, dir.join("cache.db"))
    }

    fn backend(root: &std::path::Path, db: &std::path::Path) -> FilesystemBackend {
        FilesystemBackend::new(
            FileSystemConfig {
                name: None,
                address: root.to_string_lossy().into_owned(),
                query_on_connect: true,
                default_query: None,
                send_only: false,
                store_layout: StoreLayout::default(),
                watch: crate::config::WatchMode::default(),
            },
            db.to_owned(),
        )
    }

    fn write(path: &std::path::Path, sop: &str, study: &str, series: &str, refs: &[&str]) {
        let mut obj = InMemDicomObject::new_empty();
        obj.put(DataElement::new(tags::SOP_CLASS_UID, VR::UI, CT));
        obj.put(DataElement::new(tags::SOP_INSTANCE_UID, VR::UI, sop));
        obj.put(DataElement::new(tags::PATIENT_ID, VR::LO, "PAT"));
        obj.put(DataElement::new(tags::STUDY_INSTANCE_UID, VR::UI, study));
        obj.put(DataElement::new(tags::SERIES_INSTANCE_UID, VR::UI, series));
        obj.put(DataElement::new(tags::MODALITY, VR::CS, "CT"));
        if !refs.is_empty() {
            // Referenced Image Sequence > Referenced SOP Instance UID.
            let items: Vec<InMemDicomObject> = refs
                .iter()
                .map(|r| {
                    let mut item = InMemDicomObject::new_empty();
                    item.put(DataElement::new(tags::REFERENCED_SOP_CLASS_UID, VR::UI, CT));
                    item.put(DataElement::new(
                        tags::REFERENCED_SOP_INSTANCE_UID,
                        VR::UI,
                        *r,
                    ));
                    item
                })
                .collect();
            obj.put(DataElement::new(
                tags::REFERENCED_IMAGE_SEQUENCE,
                VR::SQ,
                dicom_core::value::DataSetSequence::from(items),
            ));
        }
        let file = obj
            .with_meta(
                FileMetaTableBuilder::new()
                    .transfer_syntax("1.2.840.10008.1.2.1")
                    .media_storage_sop_class_uid(CT)
                    .media_storage_sop_instance_uid(sop),
            )
            .unwrap();
        file.write_to_file(path).unwrap();
    }

    fn reference_targets(be: &FilesystemBackend, from: &str) -> Vec<String> {
        be.with_db_connection(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT to_sop_instance_uid FROM instance_references \
                     WHERE from_sop_instance_uid = ?1 ORDER BY 1",
                )
                .unwrap();
            let rows = stmt
                .query_map([from], |r| r.get::<_, String>(0))
                .unwrap()
                .filter_map(|r| r.ok())
                .collect();
            Ok(rows)
        })
        .unwrap()
    }

    #[test]
    fn rewrite_in_place_reports_old_and_new_coordinates() {
        // G1: an edited StudyInstanceUID moves the instance; the study it left
        // must be reported too, or its tree node keeps a phantom instance.
        let (root, db) = temp_env();
        let be = backend(&root, &db);
        let file = root.join("a.dcm");
        write(&file, "1.9.1", "1.9.st.old", "1.9.se", &[]);
        be.sync_paths(std::slice::from_ref(&file)).unwrap();

        write(&file, "1.9.1", "1.9.st.new", "1.9.se", &[]);
        let delta = be.reindex_files(std::slice::from_ref(&file)).unwrap();
        let studies = delta.study_uids();
        assert!(studies.contains(&"1.9.st.old".to_owned()), "{studies:?}");
        assert!(studies.contains(&"1.9.st.new".to_owned()), "{studies:?}");
    }

    #[test]
    fn rewrite_drops_references_that_are_gone() {
        // G2: removing the whole Referenced Image Sequence must remove its rows.
        let (root, db) = temp_env();
        let be = backend(&root, &db);
        let file = root.join("a.dcm");
        write(&file, "1.9.1", "1.9.st", "1.9.se", &["1.9.target"]);
        be.sync_paths(std::slice::from_ref(&file)).unwrap();
        assert_eq!(reference_targets(&be, "1.9.1"), vec!["1.9.target"]);

        write(&file, "1.9.1", "1.9.st", "1.9.se", &[]);
        be.reindex_files(std::slice::from_ref(&file)).unwrap();
        assert!(reference_targets(&be, "1.9.1").is_empty());
    }

    #[test]
    fn rewrite_with_a_new_sop_uid_drops_the_old_uids_references() {
        // G2: references are keyed by SOP UID; an edited SOP UID must not
        // leave the old UID's rows behind.
        let (root, db) = temp_env();
        let be = backend(&root, &db);
        let file = root.join("a.dcm");
        write(&file, "1.9.1", "1.9.st", "1.9.se", &["1.9.target"]);
        be.sync_paths(std::slice::from_ref(&file)).unwrap();

        write(&file, "1.9.2", "1.9.st", "1.9.se", &["1.9.target"]);
        be.reindex_files(std::slice::from_ref(&file)).unwrap();
        assert!(reference_targets(&be, "1.9.1").is_empty());
        assert_eq!(reference_targets(&be, "1.9.2"), vec!["1.9.target"]);
    }

    #[test]
    fn forced_reindex_sees_a_rewrite_within_the_same_second() {
        // G3: the second write lands in the same whole-second mtime, so the
        // watcher's sync cannot tell; the forced reindex must.
        let (root, db) = temp_env();
        let be = backend(&root, &db);
        let file = root.join("a.dcm");
        write(&file, "1.9.1", "1.9.st", "1.9.se.a", &[]);
        be.reindex_files(std::slice::from_ref(&file)).unwrap();
        write(&file, "1.9.1", "1.9.st", "1.9.se.b", &[]);
        // Pin the mtime back to what the index holds, as a same-second
        // rewrite would leave it.
        let indexed = be
            .with_db_connection(|conn| {
                conn.query_row(
                    "SELECT file_mtime FROM instances WHERE sop_instance_uid = '1.9.1'",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(|e| BackendError(e.to_string()))
            })
            .unwrap();
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(indexed as u64);
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(t)
            .unwrap();

        assert!(
            be.sync_paths(std::slice::from_ref(&file))
                .unwrap()
                .is_empty()
        );
        let delta = be.reindex_files(std::slice::from_ref(&file)).unwrap();
        assert!(
            delta
                .touched
                .iter()
                .any(|t| t.series_instance_uid == "1.9.se.b"),
            "{delta:?}"
        );
    }

    #[test]
    fn instance_path_is_the_indexed_file() {
        let (root, db) = temp_env();
        let be = backend(&root, &db);
        let file = root.join("a.dcm");
        write(&file, "1.9.1", "1.9.st", "1.9.se", &[]);
        be.sync_paths(std::slice::from_ref(&file)).unwrap();
        let path = be.instance_path("1.9.st", "1.9.se", "1.9.1").unwrap();
        assert_eq!(path, file);
        assert!(be.contains(&file));
    }
}
