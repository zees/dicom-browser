/// A single directed reference from one SOP instance to another,
/// identified by the DICOM sequence in which the reference is encoded.
#[derive(Debug, Clone)]
pub struct InstanceReference {
    /// The SOP Instance UID of the instance that contains the reference.
    pub from_sop_instance_uid: String,
    /// The SOP Instance UID being referenced.
    pub to_sop_instance_uid: String,
    /// The SOP Class UID of the referenced instance (as stored in the sequence item).
    pub to_sop_class_uid: String,
    /// Study Instance UID of the referenced instance, if determinable at parse time.
    /// Empty string when the source sequence does not carry study-level context.
    pub to_study_instance_uid: String,
    /// Series Instance UID of the referenced instance, if determinable at parse time.
    /// Empty string when the source sequence does not carry series-level context.
    pub to_series_instance_uid: String,
    /// The DICOM tag of the sequence that carries the reference, e.g. `"(300C,0060)"`.
    #[allow(dead_code)]
    pub sequence_tag: String,
    /// Human-readable name of that sequence, e.g. `"ReferencedStructureSetSequence"`.
    pub sequence_name: String,
    /// `true` if the referenced instance exists in the local DB; `false` if it is
    /// known only through this reference (i.e. not locally available).
    pub available: bool,
    /// Modality of the endpoint instance at the *other* end of this reference
    /// (the target for outgoing references, the referrer for incoming ones).
    /// Taken from the local index when available; otherwise derived from the SOP
    /// Class UID, and empty when neither is known.
    pub modality: String,
}

/// Load state for per-instance reference data.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum RefsLoadState {
    #[default]
    NotLoaded,
    Loading,
    Loaded,
    Error(String),
}

/// Cached reference data for a single SOP instance.
#[derive(Debug, Clone, Default)]
pub struct InstanceReferences {
    /// Instances that this instance references (outgoing).
    pub from: Vec<InstanceReference>,
    /// Instances that reference this instance (incoming).
    pub to: Vec<InstanceReference>,
    pub load_state: RefsLoadState,
}

/// Additional query interface that is only available for the filesystem backend,
/// where a local SQLite index of inter-instance references is maintained.
///
/// This trait is intentionally separate from `DicomBackend` so that `DicomBackend`,
/// `dicomweb.rs`, and `dimse.rs` remain completely unchanged.  Callers obtain a
/// reference to this trait by keeping a second `Option<Arc<dyn ReferenceQueryable>>`
/// alongside the main `Arc<dyn DicomBackend>` in the application state.
pub trait ReferenceQueryable: Send + Sync {
    /// Return all references *from* the given SOP instance to other instances
    /// (i.e. instances that `sop_uid` depends on / points to).
    fn references_from(
        &self,
        sop_uid: &str,
    ) -> Result<Vec<InstanceReference>, crate::backend::BackendError>;

    /// Return all references *to* the given SOP instance
    /// (i.e. instances that reference `sop_uid`).
    fn references_to(
        &self,
        sop_uid: &str,
    ) -> Result<Vec<InstanceReference>, crate::backend::BackendError>;

    /// Look up the (study_instance_uid, series_instance_uid) for a SOP instance
    /// that is known to be present in the local index.
    fn study_series_for_sop(
        &self,
        sop_uid: &str,
    ) -> Result<Option<(String, String)>, crate::backend::BackendError>;

    /// The transitive closure of the outgoing references from `seeds` under
    /// the active root, every member looked up in the index and limited to
    /// the first seed's patient (plan-78 §3).
    fn outgoing_closure(
        &self,
        seeds: &[String],
        opts: &crate::backend::reference_closure::ClosureOptions,
    ) -> Result<crate::backend::reference_closure::ResolvedClosure, crate::backend::BackendError>;
}
