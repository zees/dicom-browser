//! What the RT bundle tree shows *inside* a plan and a structure set (plan-72):
//! the dose references, the beams and the ROIs.
//!
//! Display summaries, not the viewers' full types: the tree never needs a
//! control point or a contour, and these are serialised into the RT bundle
//! cache (`rt_detail`). The builders live next to the parsers they wrap —
//! `dicomhelper::rt::plan::plan_detail` and `dicomhelper::rt::structure_set::struct_detail`
//! — so the tree reads the same attributes the viewers do.
//!
//! Collected by the RT bundle sweep wherever it holds the full object anyway,
//! and by its background pass for the rest; never fetched on demand.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::model::{DoseReferenceEntry, RtDoseInfo};

/// The contents of one plan or structure set, keyed by its SOP UID in
/// `RtBundleState::details`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum RtObjectDetail {
    Plan(RtPlanDetail),
    Struct(RtStructDetail),
}

impl RtObjectDetail {
    pub fn as_plan(&self) -> Option<&RtPlanDetail> {
        match self {
            Self::Plan(p) => Some(p),
            Self::Struct(_) => None,
        }
    }

    pub fn as_struct(&self) -> Option<&RtStructDetail> {
        match self {
            Self::Struct(s) => Some(s),
            Self::Plan(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RtPlanDetail {
    /// RT Plan Description (300A,0004).
    pub description: String,
    pub fraction_groups: Vec<FractionGroupSummary>,
    pub dose_refs: Vec<DoseRefSummary>,
    /// Beam Sequence (or Ion Beam Sequence) order.
    pub beams: Vec<BeamSummary>,
    pub is_ion: bool,
    /// False for a plan with no (Ion) Beam Sequence at all — a brachy plan, or
    /// one carrying dose references only. The tree says so instead of showing
    /// an empty "Beams (0)".
    pub has_beam_sequence: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FractionGroupSummary {
    /// Fraction Group Number (300A,0071).
    pub number: i32,
    /// Number of Fractions Planned (300A,0078).
    pub fractions_planned: Option<i32>,
    /// Referenced Beam Numbers (300C,0006) the group delivers.
    pub beam_numbers: Vec<i32>,
}

/// One Dose Reference Sequence (300A,0010) item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DoseRefSummary {
    pub number: i32,
    pub description: String,
    /// TARGET / ORGAN_AT_RISK.
    pub ref_type: String,
    /// POINT / VOLUME / COORDINATES / SITE.
    pub structure_type: String,
    /// Referenced ROI Number (3006,0084), into the plan's structure set.
    pub roi_number: Option<i32>,
    pub prescription_gy: Option<f32>,
    pub min_gy: Option<f32>,
    pub max_gy: Option<f32>,
    pub delivery_max_gy: Option<f32>,
    /// Dose Reference Point Coordinates (300A,0018), patient mm.
    pub point_mm: Option<[f32; 3]>,
}

impl From<&DoseReferenceEntry> for DoseRefSummary {
    fn from(e: &DoseReferenceEntry) -> Self {
        Self {
            number: e.number,
            description: e.description.clone(),
            ref_type: e.ref_type.clone(),
            structure_type: e.structure_type.clone(),
            roi_number: e.referenced_roi_number,
            prescription_gy: e.target_prescription_dose,
            min_gy: e.target_min_dose,
            max_gy: e.target_max_dose,
            delivery_max_gy: e.delivery_maximum_dose,
            point_mm: e.point_coordinates,
        }
    }
}

/// One (Ion) Beam Sequence item, with what its fraction group says about it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BeamSummary {
    pub number: i32,
    pub name: String,
    pub description: String,
    /// TREATMENT / SETUP / … (300A,00CE). Empty when absent, which the
    /// standard reads as TREATMENT.
    pub delivery_type: String,
    /// STATIC / DYNAMIC (300A,00C4).
    pub beam_type: String,
    /// PHOTON / ELECTRON / PROTON / ION / … (300A,00C6).
    pub radiation_type: String,
    /// Nominal Beam Energy (300A,0114) of the first control point that has it.
    pub energy: Option<f32>,
    pub machine: String,
    /// Gantry angle at the first and the last control point.
    pub gantry_start_deg: Option<f32>,
    pub gantry_end_deg: Option<f32>,
    /// Gantry Rotation Direction (300A,011F) at the first control point:
    /// CW / CC / NONE.
    pub rotation: String,
    pub collimator_deg: Option<f32>,
    pub couch_deg: Option<f32>,
    pub control_points: usize,
    /// Beam Meterset (300A,0086) from the fraction group.
    pub meterset: Option<f32>,
    /// Primary Dosimeter Unit (300A,00B3) as written; empty when absent.
    pub meterset_unit: String,
    /// Beam Dose (300A,0084), Gy per fraction, from the fraction group.
    pub beam_dose_gy: Option<f32>,
}

impl BeamSummary {
    pub fn is_setup(&self) -> bool {
        self.delivery_type.eq_ignore_ascii_case("SETUP")
    }

    /// An arc: the gantry moves between the first and the last control point.
    pub fn is_arc(&self) -> bool {
        matches!(
            (self.gantry_start_deg, self.gantry_end_deg),
            (Some(a), Some(b)) if (a - b).abs() > 0.05
        ) || matches!(self.rotation.as_str(), "CW" | "CC")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RtStructDetail {
    /// Structure Set ROI Sequence order.
    pub rois: Vec<RoiSummary>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoiSummary {
    pub number: i32,
    pub name: String,
    /// RT ROI Interpreted Type (3006,00A4); empty when absent.
    pub interpreted_type: String,
    /// ROI Display Color (3006,002A).
    pub color: Option<[u8; 3]>,
    /// ROI Generation Algorithm (3006,0036).
    pub generation_algorithm: String,
}

// ---------------------------------------------------------------------------
// Links between the plan, the structure set and the doses
// ---------------------------------------------------------------------------

/// Where a dose reference's ROI number leads.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RoiLink<'a> {
    /// The structure set has the ROI.
    Resolved(&'a RoiSummary),
    /// The structure set is known and does not have it — a data problem.
    NotInStructureSet(i32),
    /// No structure set to look in, or its detail is not in yet. Not a problem
    /// with the data, so the tree shows the bare number.
    StructureSetUnknown(i32),
    /// The dose reference names no ROI (a point or a site).
    None,
}

/// The ROI `dose_ref` refers to, looked up in the bundle's structure set.
pub fn roi_for<'a>(dose_ref: &DoseRefSummary, ss: Option<&'a RtStructDetail>) -> RoiLink<'a> {
    let Some(n) = dose_ref.roi_number else {
        return RoiLink::None;
    };
    match ss {
        None => RoiLink::StructureSetUnknown(n),
        Some(ss) => match ss.rois.iter().find(|r| r.number == n) {
            Some(roi) => RoiLink::Resolved(roi),
            None => RoiLink::NotInStructureSet(n),
        },
    }
}

/// ROI number → the dose references that name it, in plan order: the reverse
/// of [`roi_for`], for marking ROIs in the Structures branch.
pub fn refs_by_roi(plan: &RtPlanDetail) -> HashMap<i32, Vec<&DoseRefSummary>> {
    let mut map: HashMap<i32, Vec<&DoseRefSummary>> = HashMap::new();
    for r in &plan.dose_refs {
        if let Some(n) = r.roi_number {
            map.entry(n).or_default().push(r);
        }
    }
    map
}

/// The beam a BEAM dose was calculated for.
pub fn beam_for_dose<'a>(dose: &RtDoseInfo, plan: &'a RtPlanDetail) -> Option<&'a BeamSummary> {
    let n = dose.referenced_beam_number?;
    plan.beams.iter().find(|b| b.number == n)
}

/// Display rank of an RT ROI Interpreted Type: the body outline, then targets
/// from the outside in, then organs, then the rest, untyped last. Display-only:
/// [`RtStructDetail::rois`] keeps its file order.
pub fn roi_type_order(interpreted_type: &str) -> u8 {
    match interpreted_type.trim().to_ascii_uppercase().as_str() {
        "EXTERNAL" => 0,
        "PTV" => 1,
        "CTV" => 2,
        "GTV" => 3,
        "ORGAN" => 4,
        "AVOIDANCE" => 5,
        "" => 7,
        _ => 6,
    }
}

/// Which group an ROI type falls into, for structure sets long enough to be
/// split into sub-branches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RoiGroup {
    Targets,
    Organs,
    Other,
}

impl RoiGroup {
    pub fn of(interpreted_type: &str) -> Self {
        match roi_type_order(interpreted_type) {
            1..=3 => Self::Targets,
            4 | 5 => Self::Organs,
            _ => Self::Other,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Targets => "Targets",
            Self::Organs => "Organs",
            Self::Other => "Other",
        }
    }
}

/// Indices into `ss.rois` in display order: by [`roi_type_order`], then ROI
/// number, then file position.
pub fn rois_display_order(ss: &RtStructDetail) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..ss.rois.len()).collect();
    idx.sort_by_key(|&i| {
        let r = &ss.rois[i];
        (roi_type_order(&r.interpreted_type), r.number, i)
    });
    idx
}

/// Planned fractions: the sum over the fraction groups. `None` when no group
/// states a number.
pub fn total_fractions(plan: &RtPlanDetail) -> Option<i32> {
    let counts: Vec<i32> = plan
        .fraction_groups
        .iter()
        .filter_map(|g| g.fractions_planned)
        .collect();
    (!counts.is_empty()).then(|| counts.iter().sum())
}

/// "28 fx · 7 Tx beams + 1 setup" — what the plan header adds once the
/// detail is in. Parts the plan does not state are left out.
pub fn plan_line(plan: &RtPlanDetail) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(fx) = total_fractions(plan) {
        parts.push(format!("{fx} fx"));
    }
    if plan.has_beam_sequence {
        let setup = plan.beams.iter().filter(|b| b.is_setup()).count();
        let tx = plan.beams.len() - setup;
        let mut beams = format!("{tx} Tx beam{}", if tx == 1 { "" } else { "s" });
        if setup > 0 {
            beams.push_str(&format!(" + {setup} setup"));
        }
        parts.push(beams);
    } else {
        parts.push("no beams".to_owned());
    }
    parts.join(" · ")
}

/// The gantry part of a beam line: `G 180°`, or `G 181° → 179° CC` for an arc.
pub fn gantry_text(beam: &BeamSummary) -> Option<String> {
    let start = beam.gantry_start_deg?;
    if !beam.is_arc() {
        return Some(format!("G {}°", fmt_angle(start)));
    }
    let end = beam.gantry_end_deg.unwrap_or(start);
    let mut s = format!("G {}° → {}°", fmt_angle(start), fmt_angle(end));
    if matches!(beam.rotation.as_str(), "CW" | "CC") {
        s.push(' ');
        s.push_str(&beam.rotation);
    }
    Some(s)
}

/// Radiation type and energy, as a planner writes them: `6X`, `9E`,
/// `PROTON 150 MeV`. Empty when neither is known.
pub fn energy_text(beam: &BeamSummary) -> String {
    let kind = beam.radiation_type.trim().to_ascii_uppercase();
    let e = beam.energy.map(fmt_energy);
    match (kind.as_str(), e) {
        ("PHOTON", Some(e)) => format!("{e}X"),
        ("ELECTRON", Some(e)) => format!("{e}E"),
        ("", Some(e)) => format!("{e} MeV"),
        (k, Some(e)) => format!("{k} {e} MeV"),
        (k, None) => k.to_owned(),
    }
}

fn fmt_angle(deg: f32) -> String {
    if (deg - deg.round()).abs() < 0.05 {
        format!("{}", deg.round() as i32)
    } else {
        format!("{deg:.1}")
    }
}

fn fmt_energy(e: f32) -> String {
    if (e - e.round()).abs() < 0.01 {
        format!("{}", e.round() as i32)
    } else {
        format!("{e:.1}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roi(number: i32, name: &str, ty: &str) -> RoiSummary {
        RoiSummary {
            number,
            name: name.to_owned(),
            interpreted_type: ty.to_owned(),
            color: None,
            generation_algorithm: String::new(),
        }
    }

    fn dref(number: i32, roi: Option<i32>) -> DoseRefSummary {
        DoseRefSummary {
            number,
            description: String::new(),
            ref_type: "TARGET".to_owned(),
            structure_type: "VOLUME".to_owned(),
            roi_number: roi,
            prescription_gy: Some(70.0),
            min_gy: None,
            max_gy: None,
            delivery_max_gy: None,
            point_mm: None,
        }
    }

    fn beam(number: i32, delivery: &str, start: f32, end: f32, rot: &str) -> BeamSummary {
        BeamSummary {
            number,
            name: format!("B{number}"),
            description: String::new(),
            delivery_type: delivery.to_owned(),
            beam_type: String::new(),
            radiation_type: "PHOTON".to_owned(),
            energy: Some(6.0),
            machine: String::new(),
            gantry_start_deg: Some(start),
            gantry_end_deg: Some(end),
            rotation: rot.to_owned(),
            collimator_deg: None,
            couch_deg: None,
            control_points: 2,
            meterset: None,
            meterset_unit: String::new(),
            beam_dose_gy: None,
        }
    }

    fn plan(beams: Vec<BeamSummary>, fx: &[Option<i32>]) -> RtPlanDetail {
        RtPlanDetail {
            description: String::new(),
            fraction_groups: fx
                .iter()
                .enumerate()
                .map(|(i, &f)| FractionGroupSummary {
                    number: i as i32 + 1,
                    fractions_planned: f,
                    beam_numbers: Vec::new(),
                })
                .collect(),
            dose_refs: vec![dref(1, Some(3)), dref(2, Some(3)), dref(3, None)],
            has_beam_sequence: !beams.is_empty(),
            beams,
            is_ion: false,
        }
    }

    #[test]
    fn a_dose_reference_resolves_to_its_roi_or_says_why_not() {
        let ss = RtStructDetail {
            rois: vec![roi(3, "PTV_70", "PTV")],
        };
        match roi_for(&dref(1, Some(3)), Some(&ss)) {
            RoiLink::Resolved(r) => assert_eq!(r.name, "PTV_70"),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            roi_for(&dref(1, Some(9)), Some(&ss)),
            RoiLink::NotInStructureSet(9)
        );
        assert_eq!(
            roi_for(&dref(1, Some(9)), None),
            RoiLink::StructureSetUnknown(9)
        );
        assert_eq!(roi_for(&dref(1, None), Some(&ss)), RoiLink::None);
    }

    #[test]
    fn two_references_on_one_roi_are_both_listed_in_plan_order() {
        let p = plan(vec![], &[]);
        let by = refs_by_roi(&p);
        let nums: Vec<i32> = by[&3].iter().map(|r| r.number).collect();
        assert_eq!(nums, [1, 2]);
        assert_eq!(by.len(), 1, "a reference without an ROI is not listed");
    }

    #[test]
    fn a_beam_dose_finds_its_beam() {
        let p = plan(
            vec![beam(1, "", 0.0, 0.0, ""), beam(2, "", 0.0, 0.0, "")],
            &[],
        );
        let mut d = RtDoseInfo {
            sop_uid: String::new(),
            study_uid: String::new(),
            series_uid: String::new(),
            sop_class_uid: String::new(),
            dose_comment: String::new(),
            dose_type: String::new(),
            dose_summation_type: "BEAM".to_owned(),
            referenced_plan_uid: None,
            referenced_rtstruct_uid: None,
            referenced_beam_number: Some(2),
            frame_of_reference_uid: String::new(),
            extent_mm: None,
            grid: None,
            dose_units: String::new(),
            encoding: crate::model::DoseEncoding::RtDose,
            content_label: String::new(),
        };
        assert_eq!(beam_for_dose(&d, &p).map(|b| b.name.as_str()), Some("B2"));
        d.referenced_beam_number = Some(7);
        assert!(beam_for_dose(&d, &p).is_none());
    }

    #[test]
    fn rois_sort_by_type_and_keep_file_order_within_a_type() {
        let ss = RtStructDetail {
            rois: vec![
                roi(5, "Rectum", "ORGAN"),
                roi(1, "BODY", "EXTERNAL"),
                roi(9, "Marker", ""),
                roi(3, "PTV", "PTV"),
                roi(2, "Bladder", "ORGAN"),
                roi(2, "Dup", "ORGAN"),
            ],
        };
        let names: Vec<&str> = rois_display_order(&ss)
            .into_iter()
            .map(|i| ss.rois[i].name.as_str())
            .collect();
        assert_eq!(names, ["BODY", "PTV", "Bladder", "Dup", "Rectum", "Marker"]);
        assert_eq!(RoiGroup::of("ctv"), RoiGroup::Targets);
        assert_eq!(RoiGroup::of("AVOIDANCE"), RoiGroup::Organs);
        assert_eq!(RoiGroup::of("EXTERNAL"), RoiGroup::Other);
    }

    #[test]
    fn the_plan_line_counts_fractions_and_setup_beams() {
        let p = plan(
            vec![
                beam(1, "TREATMENT", 0.0, 0.0, ""),
                beam(2, "", 90.0, 90.0, ""),
                beam(3, "SETUP", 0.0, 0.0, ""),
            ],
            &[Some(25), Some(3)],
        );
        assert_eq!(plan_line(&p), "28 fx · 2 Tx beams + 1 setup");
        let p = plan(vec![beam(1, "", 0.0, 0.0, "")], &[None]);
        assert_eq!(plan_line(&p), "1 Tx beam");
        let p = plan(vec![], &[Some(5)]);
        assert_eq!(plan_line(&p), "5 fx · no beams");
    }

    #[test]
    fn arcs_and_static_beams_read_differently() {
        assert_eq!(
            gantry_text(&beam(1, "", 180.0, 180.0, "NONE")).as_deref(),
            Some("G 180°")
        );
        assert_eq!(
            gantry_text(&beam(1, "", 181.0, 179.0, "CC")).as_deref(),
            Some("G 181° → 179° CC")
        );
        // A full arc returns to its start angle; the direction still says arc.
        assert_eq!(
            gantry_text(&beam(1, "", 180.0, 180.0, "CW")).as_deref(),
            Some("G 180° → 180° CW")
        );
        let mut b = beam(1, "", 0.0, 0.0, "");
        b.gantry_start_deg = None;
        assert_eq!(gantry_text(&b), None);
    }

    #[test]
    fn energies_read_as_planners_write_them() {
        let mut b = beam(1, "", 0.0, 0.0, "");
        assert_eq!(energy_text(&b), "6X");
        b.radiation_type = "ELECTRON".to_owned();
        b.energy = Some(9.0);
        assert_eq!(energy_text(&b), "9E");
        b.radiation_type = "PROTON".to_owned();
        b.energy = Some(150.5);
        assert_eq!(energy_text(&b), "PROTON 150.5 MeV");
        b.energy = None;
        assert_eq!(energy_text(&b), "PROTON");
    }

    #[test]
    fn a_detail_survives_the_cache_round_trip() {
        let d = RtObjectDetail::Plan(plan(vec![beam(1, "", 0.0, 0.0, "")], &[Some(5)]));
        let json = serde_json::to_string(&d).unwrap();
        assert_eq!(serde_json::from_str::<RtObjectDetail>(&json).unwrap(), d);
    }
}
