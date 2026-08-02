use super::db::{REFERENCES_FROM_SQL, query_references, record_for_sop_in_root};
use super::scan::FilesystemBackend;
use crate::backend::BackendError;
use crate::backend::references::{InstanceReference, ReferenceQueryable};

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
}
