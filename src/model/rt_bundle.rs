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
    /// Referenced Beam Number (300C,0006) from ReferencedRTPlanSequence →
    /// ReferencedFractionGroupSequence → ReferencedBeamSequence. Present for
    /// DoseSummationType == BEAM; None otherwise or when absent.
    pub referenced_beam_number: Option<i32>,
    /// Frame of Reference UID (0020,0052); empty when absent.
    pub frame_of_reference_uid: String,
    /// Patient-space AABB of the dose grid (min, max in mm), derived from the
    /// geometry tags during discovery. None when geometry is missing/degenerate.
    pub extent_mm: Option<([f32; 3], [f32; 3])>,
}

impl RtDoseInfo {
    /// Human-readable label for the dose selection UI:
    /// `"{summation_type}[ — Beam {n}][ — {comment}][ [{dose_type}]]"`.
    pub fn selection_label(&self) -> String {
        let mut label = if self.dose_summation_type.is_empty() {
            "DOSE".to_owned()
        } else {
            self.dose_summation_type.clone()
        };
        if let Some(n) = self.referenced_beam_number {
            label.push_str(&format!(" — Beam {n}"));
        }
        if !self.dose_comment.is_empty() {
            label.push_str(&format!(" — {}", self.dose_comment));
        }
        if !self.dose_type.is_empty() && !self.dose_type.eq_ignore_ascii_case("PHYSICAL") {
            label.push_str(&format!(" [{}]", self.dose_type));
        }
        label
    }

    /// True when this dose's summation type belongs to the PLAN family
    /// (a full composite dose rather than a per-beam contribution).
    pub fn is_plan_family(&self) -> bool {
        matches!(
            self.dose_summation_type.to_ascii_uppercase().as_str(),
            "PLAN" | "MULTI_PLAN" | "FRACTION"
        )
    }
}

// ---------------------------------------------------------------------------
// PLAN dose topology
// ---------------------------------------------------------------------------

/// Spatial relationship of a bundle's PLAN-family doses. Decides whether
/// several PLAN doses can be summed automatically (disjoint tiles, e.g. one
/// high-resolution grid per target) or whether the user must choose
/// (overlapping extents, e.g. alternative algorithm calculations).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanDoseTopology {
    /// Zero or one PLAN dose — nothing to classify.
    Single,
    /// ≥ 2 PLAN doses with pairwise disjoint extents → auto-summable tiles.
    DisjointTiles,
    /// ≥ 2 PLAN doses with overlapping extents (or unknown geometry /
    /// differing frames of reference) → the user must decide.
    Overlapping,
}

/// True when the extents of `a` and `b` genuinely overlap: the intersection
/// must be deeper than half the coarser voxel spacing on every axis, so shared
/// tile boundaries and sub-voxel rounding do not count. Unknown extents and
/// differing (non-empty) Frame of Reference UIDs count as overlapping — the
/// conservative answer that routes the decision to the user.
pub fn extents_overlap(a: &RtDoseInfo, b: &RtDoseInfo) -> bool {
    if !a.frame_of_reference_uid.is_empty()
        && !b.frame_of_reference_uid.is_empty()
        && a.frame_of_reference_uid != b.frame_of_reference_uid
    {
        return true;
    }
    let (Some((a_min, a_max)), Some((b_min, b_max))) = (a.extent_mm, b.extent_mm) else {
        return true;
    };
    for axis in 0..3 {
        // Tolerance: half the larger extent-per-cell is unknown here, so use a
        // fixed half-millimetre floor plus half of the coarser box "thickness"
        // heuristic — in practice the AABBs are already padded by half a
        // voxel, so a small fixed epsilon suffices to ignore shared planes.
        const EPS_MM: f32 = 0.5;
        let depth = a_max[axis].min(b_max[axis]) - a_min[axis].max(b_min[axis]);
        if depth <= EPS_MM {
            return false;
        }
    }
    true
}

/// Classify the PLAN-family doses of a bundle by spatial overlap.
pub fn classify_plan_doses(doses: &[RtDoseInfo]) -> PlanDoseTopology {
    let plans: Vec<&RtDoseInfo> = doses.iter().filter(|d| d.is_plan_family()).collect();
    if plans.len() < 2 {
        return PlanDoseTopology::Single;
    }
    for i in 0..plans.len() {
        for j in (i + 1)..plans.len() {
            if extents_overlap(plans[i], plans[j]) {
                return PlanDoseTopology::Overlapping;
            }
        }
    }
    PlanDoseTopology::DisjointTiles
}

/// True when two extents are identical within `tol_mm` on every bound —
/// used to hint "same region, likely alternative calculations" in the UI.
pub fn extents_identical(a: &RtDoseInfo, b: &RtDoseInfo, tol_mm: f32) -> bool {
    let (Some((a_min, a_max)), Some((b_min, b_max))) = (a.extent_mm, b.extent_mm) else {
        return false;
    };
    (0..3).all(|k| (a_min[k] - b_min[k]).abs() <= tol_mm && (a_max[k] - b_max[k]).abs() <= tol_mm)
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
        if let Some(p) = plan
            && !p.plan_label.is_empty()
        {
            return p.plan_label.clone();
        }
        for d in doses {
            if !d.dose_comment.is_empty() {
                return d.dose_comment.clone();
            }
        }
        if let Some(s) = structure_set
            && !s.ss_label.is_empty()
        {
            return s.ss_label.clone();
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

#[cfg(test)]
mod tests {
    use super::*;

    fn dose(summation: &str, for_uid: &str, extent: Option<([f32; 3], [f32; 3])>) -> RtDoseInfo {
        RtDoseInfo {
            sop_uid: String::new(),
            study_uid: String::new(),
            series_uid: String::new(),
            sop_class_uid: String::new(),
            dose_comment: String::new(),
            dose_type: String::new(),
            dose_summation_type: summation.to_owned(),
            referenced_plan_uid: None,
            referenced_rtstruct_uid: None,
            referenced_beam_number: None,
            frame_of_reference_uid: for_uid.to_owned(),
            extent_mm: extent,
        }
    }

    #[test]
    fn selection_label_variants() {
        let mut d = dose("BEAM", "", None);
        d.referenced_beam_number = Some(3);
        d.dose_comment = "Field 3 LAO".to_owned();
        assert_eq!(d.selection_label(), "BEAM — Beam 3 — Field 3 LAO");

        let mut d = dose("PLAN", "", None);
        d.dose_type = "EFFECTIVE".to_owned();
        assert_eq!(d.selection_label(), "PLAN [EFFECTIVE]");

        let mut d = dose("", "", None);
        d.dose_type = "PHYSICAL".to_owned();
        assert_eq!(d.selection_label(), "DOSE");
    }

    #[test]
    fn disjoint_tiles_classify_as_disjoint() {
        let a = dose("PLAN", "1.2.3", Some(([0.0, 0.0, 0.0], [50.0, 50.0, 50.0])));
        let b = dose(
            "PLAN",
            "1.2.3",
            Some(([60.0, 0.0, 0.0], [110.0, 50.0, 50.0])),
        );
        assert_eq!(
            classify_plan_doses(&[a, b]),
            PlanDoseTopology::DisjointTiles
        );
    }

    #[test]
    fn shared_boundary_is_not_overlap() {
        let a = dose("PLAN", "1.2.3", Some(([0.0, 0.0, 0.0], [50.0, 50.0, 50.0])));
        let b = dose(
            "PLAN",
            "1.2.3",
            Some(([50.0, 0.0, 0.0], [100.0, 50.0, 50.0])),
        );
        assert!(!extents_overlap(&a, &b));
        assert_eq!(
            classify_plan_doses(&[a, b]),
            PlanDoseTopology::DisjointTiles
        );
    }

    #[test]
    fn identical_extents_classify_as_overlapping() {
        let a = dose("PLAN", "1.2.3", Some(([0.0, 0.0, 0.0], [50.0, 50.0, 50.0])));
        let b = dose("PLAN", "1.2.3", Some(([0.0, 0.0, 0.0], [50.0, 50.0, 50.0])));
        assert!(extents_identical(&a, &b, 1.0));
        assert_eq!(classify_plan_doses(&[a, b]), PlanDoseTopology::Overlapping);
    }

    #[test]
    fn partial_overlap_classifies_as_overlapping() {
        let a = dose("PLAN", "1.2.3", Some(([0.0, 0.0, 0.0], [50.0, 50.0, 50.0])));
        let b = dose(
            "PLAN",
            "1.2.3",
            Some(([40.0, 0.0, 0.0], [90.0, 50.0, 50.0])),
        );
        assert_eq!(classify_plan_doses(&[a, b]), PlanDoseTopology::Overlapping);
    }

    #[test]
    fn missing_extent_classifies_as_overlapping() {
        let a = dose("PLAN", "1.2.3", Some(([0.0, 0.0, 0.0], [50.0, 50.0, 50.0])));
        let b = dose("PLAN", "1.2.3", None);
        assert_eq!(classify_plan_doses(&[a, b]), PlanDoseTopology::Overlapping);
    }

    #[test]
    fn differing_frame_of_reference_classifies_as_overlapping() {
        let a = dose("PLAN", "1.2.3", Some(([0.0, 0.0, 0.0], [50.0, 50.0, 50.0])));
        let b = dose(
            "PLAN",
            "9.9.9",
            Some(([60.0, 0.0, 0.0], [110.0, 50.0, 50.0])),
        );
        assert_eq!(classify_plan_doses(&[a, b]), PlanDoseTopology::Overlapping);
    }

    #[test]
    fn beam_doses_do_not_participate_in_topology() {
        let a = dose("PLAN", "1.2.3", Some(([0.0, 0.0, 0.0], [50.0, 50.0, 50.0])));
        let b = dose("BEAM", "1.2.3", Some(([0.0, 0.0, 0.0], [50.0, 50.0, 50.0])));
        let c = dose("BEAM", "1.2.3", Some(([0.0, 0.0, 0.0], [50.0, 50.0, 50.0])));
        assert_eq!(classify_plan_doses(&[a, b, c]), PlanDoseTopology::Single);
    }
}
