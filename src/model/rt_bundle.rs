/// Shared data types for the RT Bundle viewer.
///
/// These are used by both `app::rt_bundle_worker` (assembly logic) and
/// `ui::rt_bundle_viewer` (egui rendering), mirroring the pattern of `crate::model`.

// ---------------------------------------------------------------------------
// Component types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct RtPlanInfo {
    pub sop_uid: String,
    pub study_uid: String,
    pub series_uid: String,
    pub sop_class_uid: String,
    pub plan_label: String,
    pub plan_name: String,
    pub num_beams: usize,
    /// SOP UID from ReferencedStructureSetSequence (300C,0060) item 0 → (0008,1155).
    pub referenced_rtstruct_uid: Option<String>,
    /// Raw DICOM DA string from RT Plan Date (300A,0006), e.g. "20240115".
    pub plan_date: String,
    /// Raw DICOM TM string from RT Plan Time (300A,0007), e.g. "143022.000".
    pub plan_time: String,
}

#[derive(Debug, Clone)]
pub struct RtStructInfo {
    pub sop_uid: String,
    pub study_uid: String,
    pub series_uid: String,
    pub sop_class_uid: String,
    pub ss_label: String,
    pub num_rois: usize,
    /// Raw DICOM DA string from Structure Set Date (3006,0008).
    pub ss_date: String,
    /// Raw DICOM TM string from Structure Set Time (3006,0009).
    pub ss_time: String,
}

#[derive(Debug, Clone)]
pub struct RtDoseInfo {
    pub sop_uid: String,
    pub study_uid: String,
    pub series_uid: String,
    pub sop_class_uid: String,
    pub dose_comment: String,
    pub dose_type: String,
    pub dose_summation_type: String,
    /// From ReferencedRTPlanSequence (300C,0002) item 0 → (0008,1155). Primary link key.
    pub referenced_plan_uid: Option<String>,
    /// From ReferencedStructureSetSequence (300C,0060) item 0 → (0008,1155). Fallback link key.
    pub referenced_rtstruct_uid: Option<String>,
}

// ---------------------------------------------------------------------------
// Bundle
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct RtBundle {
    /// Display label. Priority: plan_label > dose_comment > ss_label > "Unknown Bundle".
    pub label: String,
    pub plan: Option<RtPlanInfo>,
    pub structure_set: Option<RtStructInfo>,
    pub doses: Vec<RtDoseInfo>,
}

impl RtBundle {
    pub fn compute_label(
        plan: Option<&RtPlanInfo>,
        doses: &[RtDoseInfo],
        structure_set: Option<&RtStructInfo>,
    ) -> String {
        if let Some(p) = plan {
            if !p.plan_label.is_empty() {
                return p.plan_label.clone();
            }
        }
        for d in doses {
            if !d.dose_comment.is_empty() {
                return d.dose_comment.clone();
            }
        }
        if let Some(s) = structure_set {
            if !s.ss_label.is_empty() {
                return s.ss_label.clone();
            }
        }
        "Unknown Bundle".to_owned()
    }
}

// ---------------------------------------------------------------------------
// App-level state
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum RtBundlePhase {
    Phase1InProgress,
    Phase2InProgress,
    Complete,
    Error(String),
}

#[derive(Debug, Clone)]
pub struct RtBundleState {
    pub bundles: Vec<RtBundle>,
    pub phase: RtBundlePhase,
    /// Human-readable description of the query scope, shown in the panel header.
    pub scope_label: String,
    /// Index into `DicomBrowserApp::patients` for the patient that owns these bundles.
    pub pi: usize,
}
