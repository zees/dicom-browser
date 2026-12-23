//! Deletion of DICOM instances.
//!
//! Supported by the filesystem backend (files go to the OS recycle bin) and by
//! DICOMweb backends via the non-standard DELETE extension implemented e.g. by
//! the DICOM Gateway (`DELETE {base}/studies/{s}[/series/{r}[/instances/{i}]]`,
//! not part of PS3.18). DIMSE has no delete verb and FHIR is read-only here.
//! This trait is intentionally separate from [`DicomBackend`], exactly like
//! [`ReferenceQueryable`], and is kept alongside the main backend as a second
//! `Option<Arc<dyn DeleteCapable>>` that is only populated for backends that
//! can delete.
//!
//! [`DicomBackend`]: crate::backend::DicomBackend
//! [`ReferenceQueryable`]: crate::backend::references::ReferenceQueryable

use crate::backend::BackendError;

/// Move one file to the OS recycle bin.
///
/// On macOS the `trash` crate's default asks Finder over Apple Events, which
/// fails with "Not authorised to send Apple events to Finder" (-1743) unless the
/// user has granted Automation permission, and always fails without a console
/// (CI, launchd). `NSFileManager` needs no permission; the cost is that Finder's
/// "Put Back" is not offered for the item.
pub fn move_to_recycle_bin(path: impl AsRef<std::path::Path>) -> Result<(), trash::Error> {
    #[cfg(target_os = "macos")]
    {
        use trash::macos::{DeleteMethod, TrashContextExtMacos};
        let mut ctx = trash::TrashContext::default();
        ctx.set_delete_method(DeleteMethod::NsFileManager);
        ctx.delete(path)
    }
    #[cfg(not(target_os = "macos"))]
    {
        trash::delete(path)
    }
}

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

/// Hierarchy scope for the simple per-level "Delete" command. Variants carry
/// the full UID path down to the selected node: remote backends need the
/// parent UIDs to build resource URLs, while the filesystem backend keys on
/// the last element only.
pub enum DeleteScope {
    /// Every instance of a patient, given as the studies the browser tree
    /// shows for that patient.
    ///
    /// The study UIDs are carried rather than re-derived from `patient_id`
    /// because a patient node on a remote backend is a client-side grouping of
    /// study query results — it has no server-side identity. Re-finding it with
    /// a QIDO `PatientID` query depends on the server's matching semantics,
    /// which are not dependable: one gateway returns nothing at all for IDs
    /// containing `_`, and a looser matcher would return studies the user never
    /// saw. Enumerating the listed studies is exact on every backend and keeps
    /// the delete set equal to what the user is looking at. The filesystem
    /// backend ignores the list and keys on `patient_id` against its own index.
    Patient {
        patient_id: String,
        study_uids: Vec<String>,
    },
    /// Every instance of a study.
    Study { study_uid: String },
    /// Every instance of a series.
    Series {
        study_uid: String,
        series_uid: String,
    },
    /// A single instance.
    Instance {
        study_uid: String,
        series_uid: String,
        sop_uid: String,
    },
}

impl DeleteScope {
    /// The highest hierarchy level at which a delete request may claim to
    /// cover "everything" for this scope. An enumeration under an `Instance`
    /// scope contains one instance; even if the user checks all of it, that is
    /// no license to delete the whole series.
    pub fn max_cover(&self) -> CoverLevel {
        match self {
            DeleteScope::Patient { .. } | DeleteScope::Study { .. } => CoverLevel::Study,
            DeleteScope::Series { .. } => CoverLevel::Series,
            DeleteScope::Instance { .. } => CoverLevel::Instance,
        }
    }
}

/// Highest hierarchy level a delete cover may be claimed at (see
/// [`DeleteScope::max_cover`]). Ordered: `Instance < Series < Study`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CoverLevel {
    Instance,
    Series,
    Study,
}

/// What deletion physically does on a backend; drives the confirmation-tab
/// wording.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemovalMode {
    /// Files are moved to the OS recycle bin (recoverable).
    RecycleBin,
    /// Instances are permanently deleted on a remote server.
    RemoteArchive,
}

/// Outcome of a delete operation.
#[derive(Debug, Default)]
pub struct DeleteReport {
    /// SOP Instance UIDs that were removed (or were already absent).
    pub deleted: Vec<String>,
    /// `(sop_instance_uid, error)` for instances that could not be removed;
    /// they stay browsable.
    pub failed: Vec<(String, String)>,
}

/// Capability to remove instances from a backend's store.
pub trait DeleteCapable: Send + Sync {
    /// Build the transitive closure of outgoing references starting at `sop_uid`
    /// (the instance itself plus everything it depends on, recursively), limited
    /// to instances present under the active root. Used by "Delete tree";
    /// filesystem-only — remote backends return an error (the UI never offers
    /// Delete tree for them).
    fn collect_reference_closure(&self, sop_uid: &str) -> Result<Vec<DeleteTarget>, BackendError>;

    /// Enumerate every instance under `scope`. Used by the per-level "Delete"
    /// command to populate the confirmation tree.
    fn collect_scope(&self, scope: &DeleteScope) -> Result<Vec<DeleteTarget>, BackendError>;

    /// Delete the `checked` instances. `all` is the full enumerated set the
    /// user selected from and `max_cover` the scope's cover ceiling: backends
    /// that delete via per-level HTTP requests (DICOMweb) use them to coalesce
    /// a fully-checked series/study into a single request. The filesystem
    /// backend ignores both and processes `checked` instance by instance.
    /// `on_progress(done, total)` is invoked as instances are processed.
    fn delete_instances(
        &self,
        checked: &[DeleteTarget],
        all: &[DeleteTarget],
        max_cover: CoverLevel,
        on_progress: &mut dyn FnMut(usize, usize),
    ) -> Result<DeleteReport, BackendError>;

    /// What deletion physically does on this backend (confirmation-tab wording).
    fn removal_mode(&self) -> RemovalMode;
}
