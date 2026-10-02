use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::model::overview_view::{OverviewViewOptions, sort_key};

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
    /// Every image a beam of the plan names in its Referenced Reference Image
    /// Sequence (300C,0042) — in practice DRRs. Plan order (beam by beam),
    /// deduplicated by SOP UID. Empty when the plan references none.
    pub referenced_images: Arc<[RtPlanImageRef]>,
}

/// One image a plan's beam names in Referenced Reference Image Sequence
/// (300C,0042), inside Beam Sequence (300A,00B0) or Ion Beam Sequence
/// (300A,03A2). The beam is the item that holds the reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtPlanImageRef {
    /// Beam Number (300A,00C0) of the beam that holds the reference.
    pub beam_number: i32,
    pub sop_uid: String,
    pub sop_class_uid: String,
}

/// A plan-referenced RT Image that the archive actually has: the plan's
/// reference, completed with the address the live query found it at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleRtImage {
    pub beam_number: i32,
    pub study_uid: String,
    pub series_uid: String,
    pub sop_uid: String,
    pub sop_class_uid: String,
}

/// Where the archive keeps each RT Image it lists: SOP Instance UID →
/// (study UID, series UID, SOP Class UID). Filled by the discovery sweep's
/// instance query of every RTIMAGE series; nothing in it is ever retrieved.
pub type RtImageLocations = HashMap<String, (String, String, String)>;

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
    /// Every image the structure set references, in the order its Referenced
    /// Frame of Reference Sequence (3006,0010) lists them. Lets a viewer load
    /// and show the images without waiting for the structure set itself. The
    /// list is trusted as is: a SOP Instance UID names one unchanging object, so
    /// it matches what the structure set would say. Empty when unknown.
    pub referenced_images: Arc<[RtImageRef]>,
}

/// One image an RT Structure Set references: (3006,0010) › RT Referenced Study
/// › RT Referenced Series › Contour Image Sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtImageRef {
    pub study_uid: String,
    pub series_uid: String,
    pub sop_uid: String,
    pub sop_class_uid: String,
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
    /// The RT Images the plan references and the archive has, in plan order.
    /// Taken in last and secondary to everything above: they never change the
    /// grouping, the label, the date, completeness or the filter.
    pub rt_images: Vec<BundleRtImage>,
}

impl RtBundle {
    /// Whether the bundle has all three of plan, structure set and dose — the
    /// "✓ complete" state the card and the row both mark.
    pub fn is_complete(&self) -> bool {
        self.plan.is_some() && self.structure_set.is_some() && !self.doses.is_empty()
    }

    /// Sortable `(date, time)` for "sort by date".
    ///
    /// RT Plan Date/Time is the bundle's own date; a bundle without a plan
    /// falls back to its structure set's. RTDOSE carries no date of its own, so
    /// a dose-only bundle is undated — key `(0, 0)`, which the shared comparator
    /// sorts last in either direction rather than treating as the epoch.
    pub fn sort_key(&self) -> (u32, u32) {
        match (&self.plan, &self.structure_set) {
            (Some(p), _) if !p.plan_date.trim().is_empty() => {
                sort_key(&p.plan_date, &p.plan_time, "")
            }
            (_, Some(s)) => sort_key(&s.ss_date, &s.ss_time, ""),
            (Some(p), None) => sort_key(&p.plan_date, &p.plan_time, ""),
            (None, None) => (0, 0),
        }
    }

    /// Free-text match over everything the panel prints: the label, the plan's
    /// label and name, the structure set label, and each dose's comment, type
    /// and summation type. Case-insensitive substring.
    pub fn matches_filter(&self, needle_lower: &str) -> bool {
        if needle_lower.is_empty() {
            return true;
        }
        let hit = |s: &str| s.to_lowercase().contains(needle_lower);
        if hit(&self.label) {
            return true;
        }
        if let Some(p) = &self.plan
            && (hit(&p.plan_label) || hit(&p.plan_name))
        {
            return true;
        }
        if let Some(s) = &self.structure_set
            && hit(&s.ss_label)
        {
            return true;
        }
        self.doses
            .iter()
            .any(|d| hit(&d.dose_comment) || hit(&d.dose_type) || hit(&d.dose_summation_type))
    }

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
// Bundle assembly
// ---------------------------------------------------------------------------

/// Group RT instance metadata into bundles.
///
/// **Pure and total** — no retrieval, no I/O, no hidden state. That is what
/// makes the RT bundle cache (plan-37) safe: the cache stores the *ingredients*
/// (`RtPlanInfo` / `RtStructInfo` / `RtDoseInfo`) and never the grouping, and
/// every open re-derives the grouping from scratch over
/// `cached ∪ newly-fetched`. A plan that appears for a structure set already
/// known, a dose that acquires a plan, or a plan that disappears all come out
/// right without any incremental patching of a previous bundle list.
///
/// The grouping rules, in order:
///
/// 1. Every plan opens a bundle, taking the structure set it references
///    (when that structure set is known).
/// 2. Every structure set **not** referenced by any plan opens a standalone
///    bundle. A referenced-but-unresolvable structure set still counts as
///    claimed, so a failed fetch cannot produce a duplicate bundle.
/// 3. Every dose joins the bundle of its referenced plan; failing that, the
///    bundle whose structure set it references; failing that, it opens a
///    standalone bundle of its own.
/// 4. Every plan bundle takes the RT Images its plan references, when
///    `image_locations` says the archive has them. This step only fills
///    `rt_images`: an RT Image never opens a bundle and never changes one.
///
/// `struct_uids` is every structure set in scope, in display order; the ones a
/// plan claims are skipped by rule 2. It is a separate argument from `structs`
/// because a structure set whose fetch failed has a UID but no info, and it
/// must still be claimable.
///
/// Order is caller-controlled and preserved: plan bundles in `plans` order,
/// then standalone structure sets in `struct_uids` order, then orphan doses in
/// `doses` order. Callers must pass deterministic orders — a cached open and a
/// cold open have to produce the same list.
pub fn assemble_bundles(
    plans: &[RtPlanInfo],
    structs: &HashMap<String, RtStructInfo>,
    doses: &[RtDoseInfo],
    struct_uids: &[String],
    image_locations: &RtImageLocations,
) -> Vec<RtBundle> {
    let mut bundles: Vec<RtBundle> = Vec::with_capacity(plans.len() + struct_uids.len());

    // 1. One bundle per plan, with its referenced structure set when known.
    for plan in plans {
        let structure_set = plan
            .referenced_rtstruct_uid
            .as_deref()
            .and_then(|uid| structs.get(uid).cloned());
        let label = RtBundle::compute_label(Some(plan), &[], structure_set.as_ref());
        bundles.push(RtBundle {
            label,
            plan: Some(plan.clone()),
            structure_set,
            doses: vec![],
            rt_images: vec![],
        });
    }

    // 2. Structure sets no plan claims stand on their own. The claimed set is
    //    built from the plans' references rather than from the bundles above,
    //    so a structure set whose fetch failed is still claimed and cannot
    //    reappear as a duplicate standalone bundle.
    let claimed_by_plan: HashSet<&str> = plans
        .iter()
        .filter_map(|p| p.referenced_rtstruct_uid.as_deref())
        .collect();
    for ss_uid in struct_uids {
        if claimed_by_plan.contains(ss_uid.as_str()) {
            continue;
        }
        let info = structs.get(ss_uid).cloned();
        let label = RtBundle::compute_label(None, &[], info.as_ref());
        bundles.push(RtBundle {
            label,
            plan: None,
            structure_set: info,
            doses: vec![],
            rt_images: vec![],
        });
    }

    // 3. Doses join by plan UID, else by structure-set UID, else stand alone.
    for dose in doses {
        let by_plan = dose.referenced_plan_uid.as_deref().and_then(|plan_uid| {
            bundles
                .iter()
                .position(|b| b.plan.as_ref().is_some_and(|p| p.sop_uid == plan_uid))
        });
        let target = by_plan.or_else(|| {
            let ss_uid = dose.referenced_rtstruct_uid.as_deref()?;
            bundles.iter().position(|b| {
                b.structure_set
                    .as_ref()
                    .is_some_and(|s| s.sop_uid == ss_uid)
            })
        });

        match target {
            Some(i) => {
                bundles[i].doses.push(dose.clone());
                bundles[i].label = RtBundle::compute_label(
                    bundles[i].plan.as_ref(),
                    &bundles[i].doses,
                    bundles[i].structure_set.as_ref(),
                );
            }
            None => {
                // Orphan dose. It may still name a structure set we know of —
                // one that is claimed by a plan whose own bundle this dose does
                // not belong to, or one this scope never resolved.
                let ss_info = dose
                    .referenced_rtstruct_uid
                    .as_deref()
                    .and_then(|uid| structs.get(uid).cloned());
                let label =
                    RtBundle::compute_label(None, std::slice::from_ref(dose), ss_info.as_ref());
                bundles.push(RtBundle {
                    label,
                    plan: None,
                    structure_set: ss_info,
                    doses: vec![dose.clone()],
                    rt_images: vec![],
                });
            }
        }
    }

    // 4. RT Images, last: each plan bundle takes the images its plan's beams
    //    reference, where the archive has them. References the archive does
    //    not list are left out; nothing else in the bundle changes.
    for bundle in &mut bundles {
        let Some(plan) = &bundle.plan else {
            continue;
        };
        bundle.rt_images = located_plan_images(&plan.referenced_images, image_locations);
    }

    bundles
}

/// The plan's image references the archive has, in plan order, each SOP UID
/// once (the first beam that names it keeps it).
fn located_plan_images(
    refs: &[RtPlanImageRef],
    image_locations: &RtImageLocations,
) -> Vec<BundleRtImage> {
    let mut seen: HashSet<&str> = HashSet::new();
    refs.iter()
        .filter(|r| seen.insert(r.sop_uid.as_str()))
        .filter_map(|r| {
            let (study_uid, series_uid, sop_class_uid) = image_locations.get(&r.sop_uid)?;
            Some(BundleRtImage {
                beam_number: r.beam_number,
                study_uid: study_uid.clone(),
                series_uid: series_uid.clone(),
                sop_uid: r.sop_uid.clone(),
                // The archive's word over the plan's: it is what retrieval uses.
                sop_class_uid: if sop_class_uid.is_empty() {
                    r.sop_class_uid.clone()
                } else {
                    sop_class_uid.clone()
                },
            })
        })
        .collect()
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

/// Which kind of RT object the sweep is retrieving. Retrieved in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RtFetchStage {
    Plans,
    Structures,
    Doses,
}

impl RtFetchStage {
    /// The phase a sweep in this stage is in: plans and structure sets are
    /// Phase 1, doses Phase 2.
    pub fn phase(self) -> RtBundlePhase {
        match self {
            Self::Plans | Self::Structures => RtBundlePhase::Phase1InProgress,
            Self::Doses => RtBundlePhase::Phase2InProgress,
        }
    }
}

/// How far the sweep has got through one stage's retrievals. Failed
/// retrievals count as done: they are finished, just without a result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RtFetchProgress {
    pub stage: RtFetchStage,
    pub done: usize,
    pub total: usize,
}

/// Bytes arriving for one stage's retrievals, between the per-object
/// [`RtFetchProgress`] steps — which, for a few large doses over a slow link,
/// can be minutes apart.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RtTransferProgress {
    pub stage: RtFetchStage,
    /// How far the stage has got, 0..=1, counting the received share of
    /// objects still arriving.
    pub fraction: f32,
    pub bytes: u64,
    pub bytes_per_sec: f64,
    /// Something is arriving whose size the server did not announce, so
    /// `fraction` stands still while bytes flow; the bar animates instead.
    pub indeterminate: bool,
}

/// The background pass that fetches structure sets and anchor doses in full
/// to render the card previews, after a sweep that read them header-only
/// (`DicomBackend::stop_tag_bounds_transfer`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RtPreviewPass {
    /// Objects finished (rendered, unrenderable or failed) of `total`.
    pub done: usize,
    pub total: usize,
    /// Waiting while a viewer loads from the same archive.
    pub paused: bool,
    /// The object being fetched: its received share (0 while its size is
    /// unknown), bytes so far and average rate.
    pub fraction: f32,
    pub bytes: u64,
    pub bytes_per_sec: f64,
    /// Bytes are flowing but the server did not announce the object's size.
    pub indeterminate: bool,
}

/// State of the RT Bundles half of one patient's combined overview tab.
///
/// The patient's own name/ID are not here: the combined tab prints them once
/// in its shared header (`ui::patient_overview`), above both halves.
#[derive(Debug, Clone)]
pub struct RtBundleState {
    pub bundles: Vec<RtBundle>,
    pub phase: RtBundlePhase,
    /// Study UIDs this run queried — every study the patient has. Used both to
    /// detect "same scope" (so a Rescan of the same studies keeps what is on
    /// screen instead of blanking the panel) and to replay a Rescan without
    /// going back to a browser tree.
    pub study_uids: Vec<String>,
    /// Bumped per run; results carrying an older generation are dropped. A
    /// cached phase paints instantly, so a slow reply from a superseded run
    /// must not be allowed to overwrite it (plan-37).
    pub generation: u64,
    /// These bundles came from the RT bundle cache and the live sweep has not
    /// confirmed them yet — the panel says so instead of pretending they are
    /// fresh.
    pub from_cache: bool,
    /// SOP UID → error for objects whose retrieval failed. They are cached as
    /// failures and not retried until the user rescans.
    pub failed_scans: Vec<(String, String)>,
    /// Card previews rendered by the discovery sweep, keyed by the SOP UID
    /// they were rendered from — the anchor RTDOSE for a bundle that has one,
    /// otherwise the RTSTRUCT. Already decoded to RGBA; the panel only uploads
    /// a texture. A bundle with no entry falls back to its status box.
    pub previews: HashMap<String, Arc<crate::model::ThumbImage>>,
    /// Retrieval progress of the stage under way; `None` before the first
    /// retrieval starts and once the sweep is over.
    pub progress: Option<RtFetchProgress>,
    /// Bytes arriving for the stage `progress` names; `None` when the backend
    /// does not report them, and dropped whenever the stage changes.
    pub transfer: Option<RtTransferProgress>,
    /// The background dose-preview pass, while it runs; `None` otherwise.
    /// Runs after the sweep, so `phase` is already `Complete`.
    pub preview_pass: Option<RtPreviewPass>,
    /// Filter / sort / grid-or-list, shared with the Series Overview.
    /// Display only: `bundles` is never reordered or filtered in place — the
    /// collapsing rows' persistent ids are keyed by position in it.
    pub view: OverviewViewOptions,
}

impl RtBundleState {
    /// A fresh state for a run that has not produced anything yet.
    pub fn starting(study_uids: Vec<String>, generation: u64) -> Self {
        Self {
            bundles: Vec::new(),
            phase: RtBundlePhase::Phase1InProgress,
            study_uids,
            generation,
            from_cache: false,
            failed_scans: Vec::new(),
            previews: HashMap::new(),
            progress: None,
            transfer: None,
            preview_pass: None,
            view: OverviewViewOptions::default(),
        }
    }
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

    // -----------------------------------------------------------------------
    // assemble_bundles — the scenarios the RT bundle cache must survive
    // -----------------------------------------------------------------------

    fn plan(sop: &str, label: &str, ref_ss: Option<&str>) -> RtPlanInfo {
        RtPlanInfo {
            sop_uid: sop.to_owned(),
            study_uid: "ST".to_owned(),
            series_uid: format!("SE.{sop}"),
            sop_class_uid: "1.2.840.10008.5.1.4.1.1.481.5".to_owned(),
            plan_label: label.to_owned(),
            plan_name: String::new(),
            num_beams: 2,
            referenced_rtstruct_uid: ref_ss.map(str::to_owned),
            plan_date: String::new(),
            plan_time: String::new(),
            referenced_images: Default::default(),
        }
    }

    /// Assembly without any RT Image in the archive — what every scenario
    /// below that predates RT Images is about.
    fn assemble_bundles(
        plans: &[RtPlanInfo],
        structs: &HashMap<String, RtStructInfo>,
        doses: &[RtDoseInfo],
        struct_uids: &[String],
    ) -> Vec<RtBundle> {
        super::assemble_bundles(plans, structs, doses, struct_uids, &RtImageLocations::new())
    }

    fn ss(sop: &str, label: &str) -> RtStructInfo {
        RtStructInfo {
            sop_uid: sop.to_owned(),
            study_uid: "ST".to_owned(),
            series_uid: format!("SE.{sop}"),
            sop_class_uid: "1.2.840.10008.5.1.4.1.1.481.3".to_owned(),
            ss_label: label.to_owned(),
            num_rois: 7,
            ss_date: String::new(),
            ss_time: String::new(),
            referenced_images: Default::default(),
        }
    }

    fn linked_dose(sop: &str, ref_plan: Option<&str>, ref_ss: Option<&str>) -> RtDoseInfo {
        let mut d = dose("PLAN", "1.2.3", Some(([0.0, 0.0, 0.0], [50.0, 50.0, 50.0])));
        d.sop_uid = sop.to_owned();
        d.referenced_plan_uid = ref_plan.map(str::to_owned);
        d.referenced_rtstruct_uid = ref_ss.map(str::to_owned);
        d
    }

    fn struct_map(items: &[RtStructInfo]) -> HashMap<String, RtStructInfo> {
        items
            .iter()
            .map(|s| (s.sop_uid.clone(), s.clone()))
            .collect()
    }

    /// A new plan referencing a structure set that was already known claims it —
    /// no duplicate standalone structure-set bundle appears alongside.
    #[test]
    fn plan_claims_known_structure_set() {
        let structs = struct_map(&[ss("SS1", "Organs")]);
        let bundles = assemble_bundles(
            &[plan("P1", "Plan A", Some("SS1"))],
            &structs,
            &[],
            &["SS1".to_owned()],
        );
        assert_eq!(bundles.len(), 1);
        assert_eq!(bundles[0].label, "Plan A");
        assert_eq!(bundles[0].structure_set.as_ref().unwrap().sop_uid, "SS1");
    }

    /// A structure set no plan references stands on its own.
    #[test]
    fn unreferenced_structure_set_is_standalone() {
        let structs = struct_map(&[ss("SS1", "Organs"), ss("SS2", "Spare")]);
        let bundles = assemble_bundles(
            &[plan("P1", "Plan A", Some("SS1"))],
            &structs,
            &[],
            &["SS1".to_owned(), "SS2".to_owned()],
        );
        assert_eq!(bundles.len(), 2);
        assert_eq!(bundles[1].label, "Spare");
        assert!(bundles[1].plan.is_none());
    }

    /// A structure set a plan references but whose fetch failed is still
    /// claimed: a missing info must not resurrect it as a second bundle.
    #[test]
    fn claimed_but_unfetched_structure_set_makes_no_duplicate() {
        let bundles = assemble_bundles(
            &[plan("P1", "Plan A", Some("SS1"))],
            &HashMap::new(),
            &[],
            &["SS1".to_owned()],
        );
        assert_eq!(bundles.len(), 1);
        assert!(bundles[0].structure_set.is_none());
    }

    /// The brief's case: a bundle held only RTSTRUCT + RTDOSE, then a plan
    /// shows up. Re-assembly yields ONE bundle, not a plan bundle beside an
    /// orphaned struct/dose bundle.
    #[test]
    fn plan_appearing_later_absorbs_struct_and_dose() {
        let structs = struct_map(&[ss("SS1", "Organs")]);
        let uids = ["SS1".to_owned()];

        // Before: no plan — struct bundle with the dose attached by SS UID.
        let before = assemble_bundles(
            &[],
            &structs,
            &[linked_dose("D1", None, Some("SS1"))],
            &uids,
        );
        assert_eq!(before.len(), 1);
        assert!(before[0].plan.is_none());
        assert_eq!(before[0].doses.len(), 1);

        // After: the plan arrives. Same dose, same struct, still one bundle.
        let after = assemble_bundles(
            &[plan("P1", "Plan A", Some("SS1"))],
            &structs,
            &[linked_dose("D1", None, Some("SS1"))],
            &uids,
        );
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].plan.as_ref().unwrap().sop_uid, "P1");
        assert_eq!(after[0].structure_set.as_ref().unwrap().sop_uid, "SS1");
        assert_eq!(after[0].doses.len(), 1);
    }

    /// A new dose for an existing plan joins that plan's bundle by plan UID.
    #[test]
    fn new_dose_joins_existing_plan() {
        let structs = struct_map(&[ss("SS1", "Organs")]);
        let bundles = assemble_bundles(
            &[
                plan("P1", "Plan A", Some("SS1")),
                plan("P2", "Plan B", None),
            ],
            &structs,
            &[
                linked_dose("D1", Some("P1"), None),
                linked_dose("D2", Some("P1"), None),
                linked_dose("D3", Some("P2"), None),
            ],
            &["SS1".to_owned()],
        );
        assert_eq!(bundles.len(), 2);
        assert_eq!(bundles[0].doses.len(), 2);
        assert_eq!(bundles[1].doses.len(), 1);
    }

    /// A plan deleted from the archive: its structure set becomes standalone
    /// and its dose re-homes onto it. This is the case an incremental patch of
    /// a previous bundle list would get wrong.
    #[test]
    fn removed_plan_rehomes_struct_and_dose() {
        let structs = struct_map(&[ss("SS1", "Organs")]);
        let doses = [linked_dose("D1", Some("P1"), Some("SS1"))];
        let uids = ["SS1".to_owned()];

        let with_plan = assemble_bundles(
            &[plan("P1", "Plan A", Some("SS1"))],
            &structs,
            &doses,
            &uids,
        );
        assert_eq!(with_plan.len(), 1);
        assert_eq!(with_plan[0].doses.len(), 1);

        // The plan is gone from the live set; only the ingredients change.
        let without_plan = assemble_bundles(&[], &structs, &doses, &uids);
        assert_eq!(without_plan.len(), 1);
        assert!(without_plan[0].plan.is_none());
        assert_eq!(
            without_plan[0].structure_set.as_ref().unwrap().sop_uid,
            "SS1"
        );
        assert_eq!(
            without_plan[0].doses.len(),
            1,
            "dose re-homes by RTSTRUCT UID"
        );
    }

    /// A dose referencing neither a known plan nor a known structure set opens
    /// a bundle of its own.
    #[test]
    fn orphan_dose_opens_its_own_bundle() {
        let mut d = linked_dose("D1", Some("P_MISSING"), None);
        d.dose_comment = "Legacy dose".to_owned();
        let bundles = assemble_bundles(&[], &HashMap::new(), &[d], &[]);
        assert_eq!(bundles.len(), 1);
        assert_eq!(bundles[0].label, "Legacy dose");
        assert!(bundles[0].plan.is_none() && bundles[0].structure_set.is_none());
    }

    /// Two plans sharing one structure set produce two bundles, both carrying
    /// the same structure set info.
    #[test]
    fn two_plans_share_one_structure_set() {
        let structs = struct_map(&[ss("SS1", "Organs")]);
        let bundles = assemble_bundles(
            &[
                plan("P1", "Plan A", Some("SS1")),
                plan("P2", "Plan B", Some("SS1")),
            ],
            &structs,
            &[],
            &["SS1".to_owned()],
        );
        assert_eq!(bundles.len(), 2);
        assert_eq!(bundles[0].structure_set.as_ref().unwrap().sop_uid, "SS1");
        assert_eq!(bundles[1].structure_set.as_ref().unwrap().sop_uid, "SS1");
    }

    /// Same ingredients in, same list out — a cached open and a cold open must
    /// not disagree on order or labels.
    #[test]
    fn assembly_is_deterministic() {
        let structs = struct_map(&[ss("SS1", "Organs"), ss("SS2", "Spare")]);
        let plans = [
            plan("P1", "Plan A", Some("SS1")),
            plan("P2", "Plan B", None),
        ];
        let doses = [
            linked_dose("D1", Some("P1"), None),
            linked_dose("D2", None, Some("SS2")),
        ];
        let uids = ["SS1".to_owned(), "SS2".to_owned()];

        let a = assemble_bundles(&plans, &structs, &doses, &uids);
        let b = assemble_bundles(&plans, &structs, &doses, &uids);
        let key = |v: &[RtBundle]| {
            v.iter()
                .map(|x| {
                    (
                        x.label.clone(),
                        x.plan.as_ref().map(|p| p.sop_uid.clone()),
                        x.structure_set.as_ref().map(|s| s.sop_uid.clone()),
                        x.doses
                            .iter()
                            .map(|d| d.sop_uid.clone())
                            .collect::<Vec<_>>(),
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(key(&a), key(&b));
    }

    // -----------------------------------------------------------------------
    // assemble_bundles — RT Images, taken in last
    // -----------------------------------------------------------------------

    fn img_ref(beam: i32, sop: &str) -> RtPlanImageRef {
        RtPlanImageRef {
            beam_number: beam,
            sop_uid: sop.to_owned(),
            sop_class_uid: "1.2.840.10008.5.1.4.1.1.481.1".to_owned(),
        }
    }

    fn locations(sops: &[&str]) -> RtImageLocations {
        sops.iter()
            .map(|s| {
                (
                    (*s).to_owned(),
                    (
                        "ST".to_owned(),
                        "SE.DRR".to_owned(),
                        "1.2.840.10008.5.1.4.1.1.481.1".to_owned(),
                    ),
                )
            })
            .collect()
    }

    /// Label, plan, structure set, doses and completeness of one bundle.
    type BundleShape = (String, Option<String>, Option<String>, Vec<String>, bool);

    /// Everything but `rt_images`, for comparing two assemblies.
    fn bundle_shape(v: &[RtBundle]) -> Vec<BundleShape> {
        v.iter()
            .map(|b| {
                (
                    b.label.clone(),
                    b.plan.as_ref().map(|p| p.sop_uid.clone()),
                    b.structure_set.as_ref().map(|s| s.sop_uid.clone()),
                    b.doses.iter().map(|d| d.sop_uid.clone()).collect(),
                    b.is_complete(),
                )
            })
            .collect()
    }

    /// RT Images change nothing but `rt_images`: same bundles, same order,
    /// same labels and completeness with or without them.
    #[test]
    fn rt_images_only_fill_rt_images() {
        let structs = struct_map(&[ss("SS1", "Organs"), ss("SS2", "Spare")]);
        let mut p1 = plan("P1", "Plan A", Some("SS1"));
        p1.referenced_images = vec![img_ref(1, "DRR1"), img_ref(2, "DRR2")].into();
        let plans = [p1, plan("P2", "Plan B", None)];
        let doses = [
            linked_dose("D1", Some("P1"), None),
            linked_dose("D2", None, Some("SS2")),
        ];
        let uids = ["SS1".to_owned(), "SS2".to_owned()];

        let without = assemble_bundles(&plans, &structs, &doses, &uids);
        let with = super::assemble_bundles(
            &plans,
            &structs,
            &doses,
            &uids,
            &locations(&["DRR1", "DRR2", "PORTAL"]),
        );
        assert_eq!(bundle_shape(&without), bundle_shape(&with));
        assert!(without.iter().all(|b| b.rt_images.is_empty()));
        let sops: Vec<&str> = with[0].rt_images.iter().map(|i| i.sop_uid.as_str()).collect();
        assert_eq!(sops, ["DRR1", "DRR2"], "plan order");
        assert_eq!(with[0].rt_images[1].beam_number, 2);
        assert_eq!(with[0].rt_images[0].series_uid, "SE.DRR");
        assert!(
            with[1..].iter().all(|b| b.rt_images.is_empty()),
            "an image only the archive lists joins nothing"
        );
    }

    /// A reference the archive does not list is left out.
    #[test]
    fn unlocated_image_references_are_skipped() {
        let mut p = plan("P1", "Plan A", None);
        p.referenced_images = vec![img_ref(1, "GONE"), img_ref(1, "DRR1")].into();
        let bundles =
            super::assemble_bundles(&[p], &HashMap::new(), &[], &[], &locations(&["DRR1"]));
        assert_eq!(bundles[0].rt_images.len(), 1);
        assert_eq!(bundles[0].rt_images[0].sop_uid, "DRR1");
    }

    /// The same image named by two beams is listed once, under the first.
    #[test]
    fn duplicate_image_references_are_removed() {
        let mut p = plan("P1", "Plan A", None);
        p.referenced_images =
            vec![img_ref(1, "DRR1"), img_ref(2, "DRR1"), img_ref(2, "DRR2")].into();
        let bundles = super::assemble_bundles(
            &[p],
            &HashMap::new(),
            &[],
            &[],
            &locations(&["DRR1", "DRR2"]),
        );
        let got: Vec<(i32, &str)> = bundles[0]
            .rt_images
            .iter()
            .map(|i| (i.beam_number, i.sop_uid.as_str()))
            .collect();
        assert_eq!(got, [(1, "DRR1"), (2, "DRR2")]);
    }

    // -----------------------------------------------------------------------
    // Display keys — what the panel sorts and filters on
    // -----------------------------------------------------------------------

    fn bundle_of(p: Option<RtPlanInfo>, s: Option<RtStructInfo>, d: Vec<RtDoseInfo>) -> RtBundle {
        RtBundle {
            label: RtBundle::compute_label(p.as_ref(), &d, s.as_ref()),
            plan: p,
            structure_set: s,
            doses: d,
            rt_images: vec![],
        }
    }

    #[test]
    fn a_bundle_is_complete_only_with_all_three_components() {
        assert!(
            bundle_of(
                Some(plan("P1", "Prostate", Some("SS1"))),
                Some(ss("SS1", "Struct")),
                vec![linked_dose("D1", Some("P1"), None)]
            )
            .is_complete()
        );
        assert!(
            !bundle_of(
                Some(plan("P1", "Prostate", None)),
                Some(ss("SS1", "S")),
                vec![]
            )
            .is_complete()
        );
        assert!(!bundle_of(None, Some(ss("SS1", "S")), vec![]).is_complete());
    }

    #[test]
    fn the_bundle_date_is_the_plans_and_falls_back_to_the_structure_sets() {
        let mut p = plan("P1", "Prostate", Some("SS1"));
        p.plan_date = "20240115".to_owned();
        p.plan_time = "143022.000".to_owned();
        let mut s = ss("SS1", "Struct");
        s.ss_date = "20231201".to_owned();

        let with_plan = bundle_of(Some(p.clone()), Some(s.clone()), vec![]);
        assert_eq!(with_plan.sort_key(), (20240115, 14 * 3600 + 30 * 60 + 22));

        // A plan without a date of its own defers to the structure set.
        let mut undated = p.clone();
        undated.plan_date = String::new();
        undated.plan_time = String::new();
        let fallback = bundle_of(Some(undated), Some(s.clone()), vec![]);
        assert_eq!(fallback.sort_key(), (20231201, 0));

        // Structure-set-only bundles use their own date.
        assert_eq!(bundle_of(None, Some(s), vec![]).sort_key(), (20231201, 0));
    }

    #[test]
    fn a_dose_only_bundle_is_undated_rather_than_dated_to_the_epoch() {
        // RTDOSE carries no date, so this must come out as the "unknown" key
        // the shared comparator sorts last — not as (0, 0) meaning 1st Jan 0.
        let b = bundle_of(None, None, vec![linked_dose("D1", None, None)]);
        assert_eq!(b.sort_key(), (0, 0));
    }

    #[test]
    fn the_filter_reaches_every_component_the_panel_prints() {
        let mut p = plan("P1", "Prostate IMRT", Some("SS1"));
        p.plan_name = "PROST_70Gy".to_owned();
        let mut d = linked_dose("D1", Some("P1"), None);
        d.dose_comment = "Boost phase".to_owned();
        let b = bundle_of(Some(p), Some(ss("SS1", "Pelvis ROIs")), vec![d]);

        assert!(b.matches_filter(""), "an empty filter matches everything");
        assert!(b.matches_filter("prostate"), "label / plan label");
        assert!(b.matches_filter("70gy"), "plan name");
        assert!(b.matches_filter("pelvis"), "structure set label");
        assert!(b.matches_filter("boost"), "dose comment");
        assert!(b.matches_filter("plan"), "dose summation type");
        assert!(!b.matches_filter("lung"));
    }
}
