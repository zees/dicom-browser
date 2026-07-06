//! Deletion of locally-stored DICOM instances.
//!
//! Deleting DICOM data is only meaningful for the filesystem backend: DIMSE and
//! DICOMweb have no "delete" verb we can send, and FHIR is read-only here. This
//! trait is therefore intentionally separate from [`DicomBackend`], exactly like
//! [`ReferenceQueryable`], and is kept alongside the main backend as a second
//! `Option<Arc<dyn DeleteCapable>>` that is only populated for the filesystem
//! backend.
//!
//! [`DicomBackend`]: crate::backend::DicomBackend
//! [`ReferenceQueryable`]: crate::backend::references::ReferenceQueryable

use crate::backend::BackendError;

/// A single instance that is a candidate for deletion, carrying enough metadata
/// to render the confirmation tree without touching the (often lazily-unloaded)
/// in-memory patient model.
#[derive(Debug, Clone)]
pub struct DeleteTarget {
    #[allow(dead_code)]
    pub patient_id: String,
    #[allow(dead_code)]
    pub patient_name: String,
    pub study_instance_uid: String,
    pub study_date: String,
    pub study_description: String,
    pub series_instance_uid: String,
    pub modality: String,
    pub series_description: String,
    pub sop_instance_uid: String,
    #[allow(dead_code)]
    pub sop_class_uid: String,
    pub instance_number: String,
    /// On-disk location, scoped to the active root.
    #[allow(dead_code)]
    pub file_path: String,
    /// `true` when this instance is still referenced by data *outside* the
    /// deletion set — deleting it would leave dangling references and may
    /// corrupt another tree. Only "Delete tree" sets this; such targets are
    /// shown but de-selected by default in the confirmation tree. Always
    /// `false` for the hierarchy-scope "Delete" command.
    pub shared: bool,
}

/// Hierarchy scope for the simple per-level "Delete" command. The contained
/// string is the identifier of the selected node.
pub enum DeleteScope {
    /// Every instance of a patient (`patient_id`).
    Patient(String),
    /// Every instance of a study (`study_instance_uid`).
    Study(String),
    /// Every instance of a series (`series_instance_uid`).
    Series(String),
    /// A single instance (`sop_instance_uid`).
    Instance(String),
}

/// Outcome of a delete operation.
#[derive(Debug, Default)]
pub struct DeleteReport {
    /// SOP Instance UIDs whose file was moved to the recycle bin (or was already
    /// absent) and whose index rows were removed.
    pub deleted: Vec<String>,
    /// `(sop_instance_uid, error)` for instances whose file could not be removed;
    /// their index rows are kept so they stay browsable.
    pub failed: Vec<(String, String)>,
}

/// Filesystem-only capability to remove instances from the local store.
pub trait DeleteCapable: Send + Sync {
    /// Build the transitive closure of outgoing references starting at `sop_uid`
    /// (the instance itself plus everything it depends on, recursively), limited
    /// to instances present under the active root. Used by "Delete tree".
    fn collect_reference_closure(
        &self,
        sop_uid: &str,
    ) -> Result<Vec<DeleteTarget>, BackendError>;

    /// Enumerate every instance under `scope`, scoped to the active root. Used by
    /// the per-level "Delete" command.
    fn collect_scope(&self, scope: &DeleteScope) -> Result<Vec<DeleteTarget>, BackendError>;

    /// Move each instance's file to the OS recycle bin and delete its index rows
    /// (`instances` + outgoing `instance_references`), scoped to the active root.
    /// `on_progress(done, total)` is invoked after each file is processed.
    fn delete_instances(
        &self,
        sop_uids: &[String],
        on_progress: &mut dyn FnMut(usize, usize),
    ) -> Result<DeleteReport, BackendError>;
}
