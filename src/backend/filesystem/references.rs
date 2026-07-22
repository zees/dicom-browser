use rusqlite::{OptionalExtension, params};

use crate::backend::BackendError;
use crate::backend::references::{InstanceReference, ReferenceQueryable};
use super::db::{REFERENCES_FROM_SQL, query_references};
use super::scan::FilesystemBackend;

// ---------------------------------------------------------------------------
// ReferenceQueryable implementation
// ---------------------------------------------------------------------------

impl ReferenceQueryable for FilesystemBackend {
    fn references_from(&self, sop_uid: &str) -> Result<Vec<InstanceReference>, BackendError> {
        self.with_db_connection(|conn| query_references(conn, REFERENCES_FROM_SQL, sop_uid, true))
    }

    fn references_to(&self, sop_uid: &str) -> Result<Vec<InstanceReference>, BackendError> {
        self.with_db_connection(|conn| {
            // JOIN instances on the *from* side so that to_study_instance_uid /
            // to_series_instance_uid carry the study/series of the referencing instance.
            // This lets NavigateToSop trigger lazy loading for that instance too.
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
                 WHERE r.to_sop_instance_uid = ?1",
                sop_uid,
                false,
            )
        })
    }

    fn study_series_for_sop(
        &self,
        sop_uid: &str,
    ) -> Result<Option<(String, String)>, BackendError> {
        self.with_db_connection(|conn| {
            let result = conn
                .query_row(
                    "SELECT study_instance_uid, series_instance_uid \
                 FROM instances WHERE sop_instance_uid = ?1",
                    params![sop_uid],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .optional()
                .map_err(|e| BackendError(e.to_string()))?;
            Ok(result)
        })
    }
}
