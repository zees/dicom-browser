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

#[derive(Debug, Clone, PartialEq)]
pub struct RtPlanInfo {
    pub sop_uid: String,
    pub study_uid: String,
    pub series_uid: String,
    pub sop_class_uid: String,
    pub plan_label: String,
    pub plan_name: String,
    /// Treatment beams: the distinct Referenced Beam Numbers across the
    /// Fraction Group Sequence (300A,0070). Setup beams, which no fraction
    /// group delivers, are not counted. `None` when the plan has no fraction
    /// groups (the module is User Optional) — the count is then unknown, and
    /// the overview shows none rather than 0.
    pub num_tx_beams: Option<usize>,
    /// SOP UID from ReferencedStructureSetSequence (300C,0060) item 0 → (0008,1155).
    pub referenced_rtstruct_uid: Option<String>,
    /// Raw DICOM DA string from RT Plan Date (300A,0006), e.g. "20240115".
    pub plan_date: String,
    /// Raw DICOM TM string from RT Plan Time (300A,0007), e.g. "143022.000".
    pub plan_time: String,
}

/// One image a plan's beam names in Referenced Reference Image Sequence
/// (300C,0042), inside Beam Sequence (300A,00B0) or Ion Beam Sequence
/// (300A,03A2). The beam is the item that holds the reference. Read from the
/// full plan when a bundle is viewed (plan-57 §7), never by the sweep.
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
/// A viewed bundle carries it until its plan has loaded, then resolves the
/// plan's references against it ([`located_plan_images`]).
pub type RtImageLocations = HashMap<String, (String, String, String)>;

#[derive(Debug, Clone, PartialEq)]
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

#[derive(Debug, Clone, PartialEq)]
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
    /// Grid size and spacing, read with the geometry. None when Rows/Columns
    /// are missing.
    pub grid: Option<DoseGrid>,
    /// Dose Units (3004,0002): GY or RELATIVE; empty when absent. For a
    /// Parametric Map, `GY` when its Real World Value Mapping is in Gy, else
    /// the mapping's unit code.
    pub dose_units: String,
    /// How the grid is stored: an RT Dose, or a Parametric Map (plan-73).
    pub encoding: DoseEncoding,
    /// A Parametric Map's Content Label (0070,0080) — its role:
    /// `RTPLAN_DOSE`, `DVH_DOSEVOLUME`, `LABEL`, …. Empty for an RT Dose.
    pub content_label: String,
}

/// The storage of a dose grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DoseEncoding {
    #[default]
    RtDose,
    /// A Parametric Map (`1.2.840.10008.5.1.4.1.1.30`) whose Real World Value
    /// Mapping is in Gy (plan-73).
    ParametricMap,
}

impl DoseEncoding {
    /// The value stored in the RT bundle cache.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RtDose => "",
            Self::ParametricMap => "pm",
        }
    }

    /// Read back a stored value; anything unknown (an old row's `''`) is an
    /// RT Dose.
    pub fn parse(s: &str) -> Self {
        match s {
            "pm" => Self::ParametricMap,
            _ => Self::RtDose,
        }
    }
}

/// Content Label of a Parametric Map that holds a plan's full dose.
pub const PM_LABEL_PLAN_DOSE: &str = "RTPLAN_DOSE";
/// Content Label of a vendor's per-structure DVH cutout: a dose volume, but
/// never a dose of a bundle.
pub const PM_LABEL_DVH_CUTOUT: &str = "DVH_DOSEVOLUME";

/// The size of an RTDOSE grid, for the bundle tree's dose node (plan-72).
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DoseGrid {
    pub cols: u32,
    pub rows: u32,
    pub frames: u32,
    /// Pixel Spacing (0028,0030): row spacing, column spacing, mm.
    pub pixel_spacing_mm: Option<[f32; 2]>,
    /// The step between the first two Grid Frame Offset Vector entries, mm.
    pub slice_step_mm: Option<f32>,
}

impl RtDoseInfo {
    /// Human-readable label for the dose selection UI:
    /// `"{summation_type}[ — Beam {n}][ — {comment}][ [{dose_type}]]"`; a
    /// Parametric Map shows its Content Label in place of the summation type.
    pub fn selection_label(&self) -> String {
        let mut label = if self.encoding == DoseEncoding::ParametricMap {
            if self.content_label.is_empty() {
                "DOSE".to_owned()
            } else {
                self.content_label.clone()
            }
        } else if self.dose_summation_type.is_empty() {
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
    /// (a full composite dose rather than a per-beam contribution). A
    /// Parametric Map is when its Content Label is `RTPLAN_DOSE`.
    pub fn is_plan_family(&self) -> bool {
        if self.encoding == DoseEncoding::ParametricMap {
            return self.content_label == PM_LABEL_PLAN_DOSE;
        }
        matches!(
            self.dose_summation_type.to_ascii_uppercase().as_str(),
            "PLAN" | "MULTI_PLAN" | "FRACTION"
        )
    }

    /// A Parametric Map that is a vendor DVH cutout (plan-73): small, in a
    /// structure's frame, never a bundle dose.
    pub fn is_dvh_cutout(&self) -> bool {
        self.encoding == DoseEncoding::ParametricMap && self.content_label == PM_LABEL_DVH_CUTOUT
    }

    /// Whether this is a dose a bundle may show: every RT Dose, and a
    /// Parametric Map in Gy with a Dose Type that is not a DVH cutout. A
    /// parametric map of something else (the sweep caches those too, so it
    /// does not read them again) is not.
    pub fn is_bundle_dose(&self) -> bool {
        match self.encoding {
            DoseEncoding::RtDose => true,
            DoseEncoding::ParametricMap => {
                !self.dose_type.is_empty()
                    && self.dose_units.eq_ignore_ascii_case("GY")
                    && !self.is_dvh_cutout()
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Placing doses from other frames of reference (plan-73)
// ---------------------------------------------------------------------------

/// How a viewer places doses whose frame of reference is not its canvas's:
/// the canvas frame and, per registered frame, the rigid transform from that
/// frame into the canvas's (from the Spatial Registrations a baseline
/// references).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DosePlacement {
    pub canvas_for: String,
    pub to_canvas: HashMap<String, crate::model::matrix4::Mat4>,
}

/// Where a dose stands relative to the canvas.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DoseFrame {
    /// In the canvas's frame, or a frame that is not known (lenient: shown as
    /// is, as before frames were checked).
    Canvas,
    /// In another frame, registered to the canvas by this transform.
    Registered(crate::model::matrix4::Mat4),
    /// In another frame no registration reaches: cannot be shown.
    Unregistered,
}

impl DosePlacement {
    pub fn frame_of(&self, for_uid: &str) -> DoseFrame {
        if for_uid.is_empty() || self.canvas_for.is_empty() || for_uid == self.canvas_for {
            return DoseFrame::Canvas;
        }
        match self.to_canvas.get(for_uid) {
            Some(m) => DoseFrame::Registered(*m),
            None => DoseFrame::Unregistered,
        }
    }
}

// ---------------------------------------------------------------------------
// Key Object Selections (plan-73)
// ---------------------------------------------------------------------------

/// Bundle-level metadata of a Key Object Selection document: what the sweep
/// keeps of a `ClinicalBaselines` KOS (and of every other KOS in scope, so
/// nested ones can be expanded).
#[derive(Debug, Clone, PartialEq)]
pub struct KosInfo {
    pub sop_uid: String,
    pub study_uid: String,
    pub series_uid: String,
    pub sop_class_uid: String,
    /// Concept Name (0040,A043) code meaning — the document title, e.g.
    /// "Clinical Baseline".
    pub title: String,
    pub series_description: String,
    /// Raw DA / TM of Content Date (0008,0023) / Content Time (0008,0033).
    pub content_date: String,
    pub content_time: String,
    pub instance_number: Option<i32>,
    /// The KOS's own references, in document order (not expanded).
    pub refs: Vec<KosRefInfo>,
}

/// One instance a KOS references.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct KosRefInfo {
    pub sop_uid: String,
    pub sop_class_uid: String,
    /// Empty when the KOS only had a content-tree reference.
    pub study_uid: String,
    pub series_uid: String,
}

impl KosInfo {
    /// Newest-first comparison key: Content Date/Time, then Instance Number,
    /// then SOP UID (so the choice is total and deterministic).
    fn version_key(&self) -> ((u32, u32), i32, &str) {
        (
            sort_key(&self.content_date, &self.content_time, ""),
            self.instance_number.unwrap_or(i32::MIN),
            self.sop_uid.as_str(),
        )
    }

    /// "Clinical Baseline 2026-05-12 10:48": the title (else the series
    /// description, else "Baseline") and the content date and time.
    pub fn display_label(&self) -> String {
        let name = [self.title.as_str(), self.series_description.as_str()]
            .into_iter()
            .map(str::trim)
            .find(|s| !s.is_empty())
            .unwrap_or("Baseline");
        let d = self.content_date.trim();
        let t = self.content_time.trim();
        let mut label = name.to_owned();
        if d.len() >= 8 && d[..8].bytes().all(|b| b.is_ascii_digit()) {
            label.push_str(&format!(" {}-{}-{}", &d[..4], &d[4..6], &d[6..8]));
            if t.len() >= 4 && t[..4].bytes().all(|b| b.is_ascii_digit()) {
                label.push_str(&format!(" {}:{}", &t[..2], &t[2..4]));
            }
        }
        label
    }
}

pub const SOP_KOS: &str = "1.2.840.10008.5.1.4.1.1.88.59";
const SOP_SEG: &str = "1.2.840.10008.5.1.4.1.1.66.4";
const SOP_REG_SPATIAL: &str = "1.2.840.10008.5.1.4.1.1.66.1";
pub const SOP_PARAMETRIC_MAP: &str = "1.2.840.10008.5.1.4.1.1.30";

/// What a baseline's reference is, for the bundle's summary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KosRefClass {
    Kos,
    ParametricMap,
    Seg,
    Reg,
    /// RT Plan / Structure Set / Dose / Image …: a baseline ignores them —
    /// the standard RT objects form bundles of their own.
    StandardRt,
    Image,
    /// Private and other non-image objects (Raw Data, SR, …).
    Other,
}

fn classify_kos_ref(sop_class_uid: &str) -> KosRefClass {
    const STORAGE: &str = "1.2.840.10008.5.1.4.1.1.";
    match sop_class_uid {
        SOP_KOS => KosRefClass::Kos,
        SOP_PARAMETRIC_MAP => KosRefClass::ParametricMap,
        SOP_SEG => KosRefClass::Seg,
        SOP_REG_SPATIAL => KosRefClass::Reg,
        c if c.starts_with("1.2.840.10008.5.1.4.1.1.481.") => KosRefClass::StandardRt,
        c if c.starts_with(STORAGE) => {
            // SR / KOS (88), Raw Data / REG / SEG / … (66), presentation
            // states (11), encapsulated documents (104), waveforms (9): not
            // images.
            let family = c[STORAGE.len()..].split('.').next().unwrap_or("");
            if matches!(family, "88" | "66" | "11" | "104" | "9") {
                KosRefClass::Other
            } else {
                KosRefClass::Image
            }
        }
        _ => KosRefClass::Other,
    }
}

/// One image series a baseline references (through its nested "3-D Scans"
/// KOS, usually).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaselineImageSeries {
    pub study_uid: String,
    pub series_uid: String,
    pub sop_class_uid: String,
    pub instances: usize,
}

/// What a dose-baseline bundle holds besides its doses (plan-73): the newest
/// version of its KOS and that KOS's references, expanded through nested KOS.
/// References to standard RT objects are not carried: those form bundles of
/// their own and the two representations are never mixed.
#[derive(Debug, Clone, PartialEq)]
pub struct BaselineInfo {
    pub kos: KosInfo,
    /// Every KOS the expansion went through, the root first.
    pub kos_uids: Vec<String>,
    pub segs: Vec<KosRefInfo>,
    pub regs: Vec<KosRefInfo>,
    pub image_series: Vec<BaselineImageSeries>,
    /// DVH cutouts referenced (never shown as doses).
    pub cutouts: usize,
    /// Private or other non-viewable objects referenced (the vendor plan).
    pub private_objects: usize,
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
    /// Set for a bundle built from a dose baseline KOS (plan-73): no plan, no
    /// structure set, its doses are Parametric Maps and the primary one comes
    /// first.
    pub baseline: Option<Box<BaselineInfo>>,
}

impl RtBundle {
    /// Whether the bundle has all three of plan, structure set and dose — the
    /// "✓ complete" state the card and the row both mark.
    pub fn is_complete(&self) -> bool {
        self.plan.is_some() && self.structure_set.is_some() && !self.doses.is_empty()
    }

    /// A stable identity for selecting the bundle across frames and views: the
    /// SOP Instance UID of its plan, else its structure set, else its first
    /// dose. `bundles` is index-addressed, but an index does not survive a
    /// rescan; a SOP UID names the same object for good.
    pub fn key(&self) -> Option<&str> {
        self.plan
            .as_ref()
            .map(|p| p.sop_uid.as_str())
            .or_else(|| self.structure_set.as_ref().map(|s| s.sop_uid.as_str()))
            .or_else(|| self.doses.first().map(|d| d.sop_uid.as_str()))
    }

    /// Sortable `(date, time)` for "sort by date".
    ///
    /// RT Plan Date/Time is the bundle's own date; a bundle without a plan
    /// falls back to its structure set's. RTDOSE carries no date of its own, so
    /// a dose-only bundle is undated — key `(0, 0)`, which the shared comparator
    /// sorts last in either direction rather than treating as the epoch.
    pub fn sort_key(&self) -> (u32, u32) {
        if let Some(b) = &self.baseline {
            return sort_key(&b.kos.content_date, &b.kos.content_time, "");
        }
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
        if let Some(b) = &self.baseline
            && (hit(&b.kos.title) || hit(&b.kos.series_description))
        {
            return true;
        }
        self.doses.iter().any(|d| {
            hit(&d.dose_comment)
                || hit(&d.dose_type)
                || hit(&d.dose_summation_type)
                || hit(&d.content_label)
        })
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
///
/// 4. Every Key Object Selection whose references — expanded through the
///    nested KOS in `kos` — include a dose Parametric Map is a dose baseline
///    (plan-73). Baselines are grouped by their primary dose (the
///    `RTPLAN_DOSE`, else the first dose map in reference order, direct
///    references before nested ones); each group keeps only its newest KOS
///    (Content Date/Time, Instance Number, SOP UID) and becomes one bundle.
///    A baseline never joins, claims or alters a bundle of rules 1–3 — its
///    references to standard RT objects play no part — and rule 3 never sees
///    a Parametric Map: dose maps only enter bundles through a KOS, and DVH
///    cutouts never do.
///
/// RT Images take no part: a plan's references to them are only read when the
/// bundle is viewed ([`located_plan_images`]), and an RT Image never opens a
/// bundle or changes one.
///
/// `struct_uids` is every structure set in scope, in display order; the ones a
/// plan claims are skipped by rule 2. It is a separate argument from `structs`
/// because a structure set whose fetch failed has a UID but no info, and it
/// must still be claimable.
///
/// Order is caller-controlled and preserved: plan bundles in `plans` order,
/// then standalone structure sets in `struct_uids` order, then orphan doses in
/// `doses` order, then baselines by their KOS's date (then SOP UID). Callers
/// must pass deterministic orders — a cached open and a cold open have to
/// produce the same list.
pub fn assemble_bundles(
    plans: &[RtPlanInfo],
    structs: &HashMap<String, RtStructInfo>,
    doses: &[RtDoseInfo],
    struct_uids: &[String],
    kos: &[KosInfo],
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
            baseline: None,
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
            baseline: None,
        });
    }

    // 3. Doses join by plan UID, else by structure-set UID, else stand alone.
    //    Parametric Maps only ever enter through a baseline (rule 4).
    for dose in doses.iter().filter(|d| d.encoding == DoseEncoding::RtDose) {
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
                    baseline: None,
                });
            }
        }
    }

    bundles.extend(baseline_bundles(doses, kos));
    bundles
}

/// Rule 4 of [`assemble_bundles`]: one bundle per distinct primary dose, from
/// the newest KOS naming it.
fn baseline_bundles(doses: &[RtDoseInfo], kos: &[KosInfo]) -> Vec<RtBundle> {
    let by_uid: HashMap<&str, &KosInfo> = kos.iter().map(|k| (k.sop_uid.as_str(), k)).collect();
    let dose_maps: HashMap<&str, &RtDoseInfo> = doses
        .iter()
        .filter(|d| d.encoding == DoseEncoding::ParametricMap)
        .map(|d| (d.sop_uid.as_str(), d))
        .collect();

    // Primary dose UID → (newest KOS naming it, its bundle).
    let mut groups: HashMap<String, (&KosInfo, RtBundle)> = HashMap::new();
    for root in kos {
        let (leaves, kos_uids) = expand_kos(root, &by_uid);
        let mut bundle_doses: Vec<RtDoseInfo> = Vec::new();
        let mut cutouts = 0;
        let mut segs = Vec::new();
        let mut regs = Vec::new();
        let mut image_series: Vec<BaselineImageSeries> = Vec::new();
        let mut private_objects = 0;
        for r in &leaves {
            match classify_kos_ref(&r.sop_class_uid) {
                KosRefClass::ParametricMap => match dose_maps.get(r.sop_uid.as_str()) {
                    Some(d) if d.is_bundle_dose() => bundle_doses.push((*d).clone()),
                    Some(d) if d.is_dvh_cutout() => cutouts += 1,
                    // Another parametric map, or one the sweep has not read.
                    _ => private_objects += 1,
                },
                KosRefClass::Seg => segs.push(r.clone()),
                KosRefClass::Reg => regs.push(r.clone()),
                KosRefClass::Image => match image_series
                    .iter_mut()
                    .find(|s| s.series_uid == r.series_uid)
                {
                    Some(s) => s.instances += 1,
                    None => image_series.push(BaselineImageSeries {
                        study_uid: r.study_uid.clone(),
                        series_uid: r.series_uid.clone(),
                        sop_class_uid: r.sop_class_uid.clone(),
                        instances: 1,
                    }),
                },
                KosRefClass::StandardRt | KosRefClass::Kos => {}
                KosRefClass::Other => private_objects += 1,
            }
        }
        if bundle_doses.is_empty() {
            continue;
        }
        // The primary dose leads the list: it is the bundle's key and the dose
        // the viewer opens with.
        if let Some(p) = bundle_doses.iter().position(RtDoseInfo::is_plan_family) {
            let primary = bundle_doses.remove(p);
            bundle_doses.insert(0, primary);
        }
        let primary_uid = bundle_doses[0].sop_uid.clone();
        if let Some((kept, _)) = groups.get(&primary_uid)
            && kept.version_key() >= root.version_key()
        {
            continue;
        }
        let bundle = RtBundle {
            label: root.display_label(),
            plan: None,
            structure_set: None,
            doses: bundle_doses,
            baseline: Some(Box::new(BaselineInfo {
                kos: root.clone(),
                kos_uids,
                segs,
                regs,
                image_series,
                cutouts,
                private_objects,
            })),
        };
        groups.insert(primary_uid, (root, bundle));
    }

    let mut out: Vec<(&KosInfo, RtBundle)> = groups.into_values().collect();
    out.sort_by(|(a, _), (b, _)| {
        sort_key(&a.content_date, &a.content_time, "")
            .cmp(&sort_key(&b.content_date, &b.content_time, ""))
            .then_with(|| a.sop_uid.cmp(&b.sop_uid))
    });
    out.into_iter().map(|(_, b)| b).collect()
}

/// A KOS's references expanded through the nested KOS known in `by_uid`,
/// breadth first: its own references, then each nested document's in turn.
/// Nested KOS are never leaves; every leaf appears once; a cycle is cut at the
/// first repeat. Also returns every KOS visited, the root first.
fn expand_kos(root: &KosInfo, by_uid: &HashMap<&str, &KosInfo>) -> (Vec<KosRefInfo>, Vec<String>) {
    let mut leaves = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    let mut visited: Vec<String> = vec![root.sop_uid.clone()];
    let mut queue: std::collections::VecDeque<&KosInfo> = std::collections::VecDeque::from([root]);
    while let Some(k) = queue.pop_front() {
        for r in &k.refs {
            let nested = by_uid.get(r.sop_uid.as_str());
            if r.sop_class_uid == SOP_KOS || nested.is_some() {
                if let Some(n) = nested
                    && !visited.contains(&n.sop_uid)
                {
                    visited.push(n.sop_uid.clone());
                    queue.push_back(n);
                }
                continue;
            }
            if seen.insert(r.sop_uid.as_str()) {
                leaves.push(r.clone());
            }
        }
    }
    (leaves, visited)
}

/// The plan's image references the archive has, in plan order, each SOP UID
/// once (the first beam that names it keeps it). References the archive does
/// not list are left out. Run when a viewed bundle's plan has loaded, against
/// the locations the sweep listed.
pub fn located_plan_images(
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
    /// Key Object Selections of dose baselines (plan-73).
    Baselines,
}

impl RtFetchStage {
    /// The phase a sweep in this stage is in: plans and structure sets are
    /// Phase 1, doses and baselines Phase 2.
    pub fn phase(self) -> RtBundlePhase {
        match self {
            Self::Plans | Self::Structures => RtBundlePhase::Phase1InProgress,
            Self::Doses | Self::Baselines => RtBundlePhase::Phase2InProgress,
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
    /// What the bundle tree shows inside each plan and structure set, keyed by
    /// its SOP UID — never by bundle index (a rescan reorders bundles; two
    /// plans share one structure set). Collected by the sweep and its
    /// background pass (plan-72); a branch unfolds once its entry is here.
    pub details: HashMap<String, Arc<crate::model::RtObjectDetail>>,
    /// Retrieval progress of the stage under way; `None` before the first
    /// retrieval starts and once the sweep is over.
    pub progress: Option<RtFetchProgress>,
    /// Bytes arriving for the stage `progress` names; `None` when the backend
    /// does not report them, and dropped whenever the stage changes.
    pub transfer: Option<RtTransferProgress>,
    /// The background dose-preview pass, while it runs; `None` otherwise.
    /// Runs after the sweep, so `phase` is already `Complete`.
    pub preview_pass: Option<RtPreviewPass>,
    /// Every RT Image the last live sweep listed, by SOP UID. Handed to a
    /// viewed bundle, which resolves its plan's DRR references against it once
    /// the plan has loaded (plan-57 §7). Empty until a live query has run.
    pub image_locations: Arc<RtImageLocations>,
    /// Filter / sort / grid-or-list, shared with the Series Overview.
    /// Display only: `bundles` is never reordered or filtered in place — the
    /// collapsing rows' persistent ids are keyed by position in it.
    pub view: OverviewViewOptions,
    /// The selected bundle, by [`RtBundle::key`] — set by clicking its card or
    /// its marker in the Series Overview's timeline (plan-71), and outlined in
    /// both places.
    pub highlight: Option<String>,
    /// Scroll the highlighted bundle into view on the next frame (one-shot):
    /// set when the selection came from the timeline, where the card may be
    /// far down the other half.
    pub scroll_to_highlight: bool,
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
            details: HashMap::new(),
            progress: None,
            transfer: None,
            preview_pass: None,
            image_locations: Arc::default(),
            view: OverviewViewOptions::default(),
            highlight: None,
            scroll_to_highlight: false,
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
            grid: None,
            dose_units: String::new(),
            encoding: DoseEncoding::RtDose,
            content_label: String::new(),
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
            num_tx_beams: Some(2),
            referenced_rtstruct_uid: ref_ss.map(str::to_owned),
            plan_date: String::new(),
            plan_time: String::new(),
        }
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
            &[],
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
            &[],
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
            &[],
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
            &[],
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
            &[],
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
            &[],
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
            &[],
        );
        assert_eq!(with_plan.len(), 1);
        assert_eq!(with_plan[0].doses.len(), 1);

        // The plan is gone from the live set; only the ingredients change.
        let without_plan = assemble_bundles(&[], &structs, &doses, &uids, &[]);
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
        let bundles = assemble_bundles(&[], &HashMap::new(), &[d], &[], &[]);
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
            &[],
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

        let a = assemble_bundles(&plans, &structs, &doses, &uids, &[]);
        let b = assemble_bundles(&plans, &structs, &doses, &uids, &[]);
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
    // located_plan_images — the plan's RT Images, resolved at view time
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

    /// The located images come in plan order, completed with the address the
    /// archive listed them at; an image only the archive lists joins nothing.
    #[test]
    fn plan_images_are_located_in_plan_order() {
        let refs = [img_ref(1, "DRR1"), img_ref(2, "DRR2")];
        let got = located_plan_images(&refs, &locations(&["DRR2", "DRR1", "PORTAL"]));
        let sops: Vec<&str> = got.iter().map(|i| i.sop_uid.as_str()).collect();
        assert_eq!(sops, ["DRR1", "DRR2"], "plan order");
        assert_eq!(got[1].beam_number, 2);
        assert_eq!(got[0].series_uid, "SE.DRR");
        assert_eq!(got[0].study_uid, "ST");
    }

    /// A reference the archive does not list is left out.
    #[test]
    fn unlocated_image_references_are_skipped() {
        let refs = [img_ref(1, "GONE"), img_ref(1, "DRR1")];
        let got = located_plan_images(&refs, &locations(&["DRR1"]));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].sop_uid, "DRR1");
        assert!(located_plan_images(&refs, &RtImageLocations::new()).is_empty());
    }

    /// The same image named by two beams is listed once, under the first.
    #[test]
    fn duplicate_image_references_are_removed() {
        let refs = [img_ref(1, "DRR1"), img_ref(2, "DRR1"), img_ref(2, "DRR2")];
        let got: Vec<(i32, String)> = located_plan_images(&refs, &locations(&["DRR1", "DRR2"]))
            .into_iter()
            .map(|i| (i.beam_number, i.sop_uid))
            .collect();
        assert_eq!(got, [(1, "DRR1".to_owned()), (2, "DRR2".to_owned())]);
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
            baseline: None,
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

    // -----------------------------------------------------------------------
    // assemble_bundles rule 4 — dose baselines (plan-73)
    // -----------------------------------------------------------------------

    const CT: &str = "1.2.840.10008.5.1.4.1.1.2";
    const MR: &str = "1.2.840.10008.5.1.4.1.1.4";
    const RAW: &str = "1.2.840.10008.5.1.4.1.1.66";
    const RTPLAN: &str = "1.2.840.10008.5.1.4.1.1.481.5";
    const RTSTRUCT: &str = "1.2.840.10008.5.1.4.1.1.481.3";
    const RTDOSE: &str = "1.2.840.10008.5.1.4.1.1.481.2";

    fn pm(sop: &str, label: &str) -> RtDoseInfo {
        let mut d = dose("", "1.2.3.ct", Some(([0.0; 3], [50.0; 3])));
        d.sop_uid = sop.to_owned();
        d.sop_class_uid = SOP_PARAMETRIC_MAP.to_owned();
        d.encoding = DoseEncoding::ParametricMap;
        d.content_label = label.to_owned();
        d.dose_type = "PHYSICAL".to_owned();
        d.dose_units = "GY".to_owned();
        d
    }

    fn r(class: &str, sop: &str) -> KosRefInfo {
        KosRefInfo {
            sop_uid: sop.to_owned(),
            sop_class_uid: class.to_owned(),
            study_uid: "ST".to_owned(),
            series_uid: format!("SE.{class}"),
        }
    }

    fn kos(sop: &str, date: &str, time: &str, refs: Vec<KosRefInfo>) -> KosInfo {
        KosInfo {
            sop_uid: sop.to_owned(),
            study_uid: "ST".to_owned(),
            series_uid: "SE.KO".to_owned(),
            sop_class_uid: SOP_KOS.to_owned(),
            title: "Clinical Baseline".to_owned(),
            series_description: "ClinicalBaselines".to_owned(),
            content_date: date.to_owned(),
            content_time: time.to_owned(),
            instance_number: None,
            refs,
        }
    }

    fn baselines(b: &[RtBundle]) -> Vec<&RtBundle> {
        b.iter().filter(|b| b.baseline.is_some()).collect()
    }

    /// A KOS without a dose map is no baseline, and a dose map no KOS names
    /// is no bundle of any kind.
    #[test]
    fn a_kos_without_a_dose_map_makes_no_bundle() {
        let k = kos("K1", "20260512", "", vec![r(SOP_SEG, "SEG1"), r(CT, "CT1")]);
        let bundles =
            assemble_bundles(&[], &HashMap::new(), &[pm("PM1", "RTPLAN_DOSE")], &[], &[k]);
        assert!(bundles.is_empty(), "{bundles:?}");
    }

    /// The baseline bundle: the plan dose first, the cutouts counted, the
    /// SEGs, REGs and image series summarised, the private objects counted.
    #[test]
    fn a_baseline_holds_its_dose_maps_and_summarises_the_rest() {
        let k = kos(
            "K1",
            "20260512",
            "104812",
            vec![
                r(SOP_PARAMETRIC_MAP, "CUT1"),
                r(SOP_PARAMETRIC_MAP, "PM1"),
                r(SOP_SEG, "SEG1"),
                r(SOP_REG_SPATIAL, "REG1"),
                r(CT, "CT1"),
                r(CT, "CT2"),
                r(RAW, "PRIV1"),
                r("1.2.276.0.20.1.1.1", "PRIV2"),
            ],
        );
        let doses = [pm("PM1", "RTPLAN_DOSE"), pm("CUT1", "DVH_DOSEVOLUME")];
        let bundles = assemble_bundles(&[], &HashMap::new(), &doses, &[], &[k]);
        assert_eq!(bundles.len(), 1);
        let b = &bundles[0];
        assert_eq!(b.label, "Clinical Baseline 2026-05-12 10:48");
        assert_eq!(b.key(), Some("PM1"));
        assert_eq!(b.doses.len(), 1, "cutouts are never doses");
        assert!(!b.is_complete());
        assert_eq!(b.sort_key(), (20260512, 10 * 3600 + 48 * 60 + 12));
        let info = b.baseline.as_ref().unwrap();
        assert_eq!(info.cutouts, 1);
        assert_eq!(info.segs.len(), 1);
        assert_eq!(info.regs.len(), 1);
        assert_eq!(info.image_series.len(), 1);
        assert_eq!(info.image_series[0].instances, 2);
        assert_eq!(info.private_objects, 2);
        assert!(b.matches_filter("baseline") && b.matches_filter("rtplan_dose"));
    }

    /// The image sets usually come through nested "3-D Scans" KOS, and an
    /// earlier baseline may hold a body SEG: the expansion reaches both. The
    /// plan dose leads even when a nested document names its dose first.
    #[test]
    fn nested_kos_are_expanded_and_the_plan_dose_leads() {
        let scans = kos("SCANS", "", "", vec![r(MR, "MR1"), r(CT, "CT1")]);
        let earlier = kos("K0", "20260101", "", vec![r(SOP_SEG, "BODY")]);
        let k = kos(
            "K1",
            "20260512",
            "",
            vec![
                r(SOP_PARAMETRIC_MAP, "OLD"),
                r(SOP_KOS, "SCANS"),
                r(SOP_KOS, "K0"),
                r(SOP_PARAMETRIC_MAP, "PM1"),
                r(SOP_SEG, "SEG1"),
            ],
        );
        let doses = [pm("OLD", "LABEL"), pm("PM1", "RTPLAN_DOSE")];
        let bundles = assemble_bundles(&[], &HashMap::new(), &doses, &[], &[scans, earlier, k]);
        let b = baselines(&bundles);
        assert_eq!(b.len(), 1, "only K1 names a dose");
        let uids: Vec<&str> = b[0].doses.iter().map(|d| d.sop_uid.as_str()).collect();
        assert_eq!(uids, ["PM1", "OLD"]);
        let info = b[0].baseline.as_ref().unwrap();
        assert_eq!(info.kos_uids, ["K1", "SCANS", "K0"]);
        assert_eq!(info.image_series.len(), 2);
        let segs: Vec<&str> = info.segs.iter().map(|s| s.sop_uid.as_str()).collect();
        assert_eq!(segs, ["SEG1", "BODY"]);
    }

    /// A cycle between two KOS ends the expansion instead of looping.
    #[test]
    fn a_kos_reference_cycle_terminates() {
        let a = kos(
            "A",
            "20260512",
            "",
            vec![r(SOP_KOS, "B"), r(SOP_PARAMETRIC_MAP, "PM1")],
        );
        let b = kos(
            "B",
            "20260511",
            "",
            vec![r(SOP_KOS, "A"), r(SOP_SEG, "SEG1")],
        );
        let bundles = assemble_bundles(
            &[],
            &HashMap::new(),
            &[pm("PM1", "RTPLAN_DOSE")],
            &[],
            &[a, b],
        );
        // Both reach PM1: one bundle, from the newer KOS.
        assert_eq!(bundles.len(), 1);
        let info = bundles[0].baseline.as_ref().unwrap();
        assert_eq!(info.kos.sop_uid, "A");
        assert_eq!(info.segs.len(), 1);
    }

    /// Two versions of a baseline (same primary dose): one bundle, the newest
    /// version's, and nothing of the older one left over.
    #[test]
    fn of_two_versions_only_the_newest_baseline_is_kept() {
        let refs = || vec![r(SOP_PARAMETRIC_MAP, "PM1"), r(SOP_SEG, "SEG1")];
        let old = kos("K.OLD", "20260512", "100000", refs());
        let new = kos("K.NEW", "20260512", "110000", refs());
        for order in [[old.clone(), new.clone()], [new.clone(), old.clone()]] {
            let bundles = assemble_bundles(
                &[],
                &HashMap::new(),
                &[pm("PM1", "RTPLAN_DOSE")],
                &[],
                &order,
            );
            assert_eq!(bundles.len(), 1);
            assert_eq!(bundles[0].baseline.as_ref().unwrap().kos.sop_uid, "K.NEW");
        }
        // Same date and time: the instance number decides.
        let mut a = kos("K.A", "20260512", "", refs());
        let mut b = kos("K.B", "20260512", "", refs());
        a.instance_number = Some(2);
        b.instance_number = Some(1);
        let bundles = assemble_bundles(
            &[],
            &HashMap::new(),
            &[pm("PM1", "RTPLAN_DOSE")],
            &[],
            &[a, b],
        );
        assert_eq!(bundles[0].baseline.as_ref().unwrap().kos.sop_uid, "K.A");
    }

    /// Two baselines with different primary doses are two treatments — the
    /// later one may list the earlier dose too — in KOS date order.
    #[test]
    fn baselines_with_different_primary_doses_are_two_bundles() {
        let first = kos("K1", "20250101", "", vec![r(SOP_PARAMETRIC_MAP, "PM.A")]);
        let second = kos(
            "K2",
            "20260101",
            "",
            vec![r(SOP_PARAMETRIC_MAP, "PM.A"), r(SOP_PARAMETRIC_MAP, "PM.B")],
        );
        let doses = [pm("PM.A", "LABEL"), pm("PM.B", "RTPLAN_DOSE")];
        let bundles = assemble_bundles(&[], &HashMap::new(), &doses, &[], &[second, first]);
        let keys: Vec<Option<&str>> = bundles.iter().map(RtBundle::key).collect();
        assert_eq!(keys, [Some("PM.A"), Some("PM.B")], "date order");
        assert_eq!(bundles[1].doses.len(), 2, "the earlier dose is listed too");
    }

    /// A baseline that also references a standard plan, structure set and RT
    /// Dose: the standard bundle is exactly what it is without the KOS, and
    /// the baseline carries no RT Dose.
    #[test]
    fn a_baseline_never_mixes_with_the_standard_rt_objects() {
        let structs = struct_map(&[ss("SS1", "Organs")]);
        let plans = [plan("P1", "ThreeMetsPlan", Some("SS1"))];
        let rt_dose = linked_dose("D1", Some("P1"), None);
        let without = assemble_bundles(
            &plans,
            &structs,
            std::slice::from_ref(&rt_dose),
            &["SS1".to_owned()],
            &[],
        );
        let k = kos(
            "K1",
            "20260512",
            "",
            vec![
                r(RTPLAN, "P1"),
                r(RTSTRUCT, "SS1"),
                r(RTDOSE, "D1"),
                r(SOP_PARAMETRIC_MAP, "PM1"),
                r(SOP_SEG, "SEG1"),
            ],
        );
        let with = assemble_bundles(
            &plans,
            &structs,
            &[rt_dose, pm("PM1", "RTPLAN_DOSE")],
            &["SS1".to_owned()],
            &[k],
        );
        assert_eq!(with.len(), 2);
        let plan_bundle = &with[0];
        assert_eq!(plan_bundle.key(), without[0].key());
        assert_eq!(plan_bundle.label, without[0].label);
        assert_eq!(plan_bundle.doses, without[0].doses);
        assert!(plan_bundle.baseline.is_none());
        let baseline = &with[1];
        assert!(baseline.plan.is_none() && baseline.structure_set.is_none());
        assert!(
            baseline
                .doses
                .iter()
                .all(|d| d.encoding == DoseEncoding::ParametricMap)
        );
    }

    /// A dose map no baseline names never becomes an orphan dose bundle.
    #[test]
    fn a_dose_map_is_never_an_orphan_dose_bundle() {
        let bundles = assemble_bundles(
            &[],
            &HashMap::new(),
            &[pm("PM1", "RTPLAN_DOSE"), pm("CUT1", "DVH_DOSEVOLUME")],
            &[],
            &[],
        );
        assert!(bundles.is_empty());
    }

    /// Same ingredients in any order, same list out.
    #[test]
    fn baseline_assembly_is_deterministic() {
        let ks = [
            kos("K2", "20260101", "", vec![r(SOP_PARAMETRIC_MAP, "PM.B")]),
            kos("K1", "20250101", "", vec![r(SOP_PARAMETRIC_MAP, "PM.A")]),
            kos("K3", "20260101", "", vec![r(SOP_PARAMETRIC_MAP, "PM.C")]),
        ];
        let doses = [
            pm("PM.A", "RTPLAN_DOSE"),
            pm("PM.B", "RTPLAN_DOSE"),
            pm("PM.C", "RTPLAN_DOSE"),
        ];
        let keys = |ks: &[KosInfo]| -> Vec<String> {
            assemble_bundles(&[], &HashMap::new(), &doses, &[], ks)
                .iter()
                .map(|b| b.key().unwrap().to_owned())
                .collect()
        };
        let mut reversed = ks.clone();
        reversed.reverse();
        assert_eq!(keys(&ks), ["PM.A", "PM.B", "PM.C"]);
        assert_eq!(keys(&ks), keys(&reversed));
    }

    #[test]
    fn a_dose_map_is_labelled_and_classified_by_its_content_label() {
        let p = pm("PM1", "RTPLAN_DOSE");
        assert_eq!(p.selection_label(), "RTPLAN_DOSE");
        assert!(p.is_plan_family() && p.is_bundle_dose());
        let l = pm("PM2", "LABEL");
        assert!(!l.is_plan_family() && l.is_bundle_dose());
        let mut not_gy = pm("PM3", "LABEL");
        not_gy.dose_units = String::new();
        assert!(!not_gy.is_bundle_dose());
    }
}
