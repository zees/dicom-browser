use std::collections::HashMap;
use std::sync::{Arc, mpsc};

use std::path::PathBuf;

use dicom_core::{Tag, value::Value as DicomValue};
use dicom_object::{DefaultDicomObject, mem::InMemDicomObject, open_file};
use log::debug;

use crate::backend::DicomBackend;
use crate::dicomhelper::datetime::format_dicom_datetime;
use crate::model::{
    BeamDoseContribution, DoseReferenceEntry, DoseReferenceOverview, PlanPatient, PlanSite,
    PlanSiteCode, RtControlPoint, RtDoseRefPoint, RtMlcDefinition, RtPlan, RtPlanBeam,
};

use super::types::TaskResult;

const TAG_SOP_INSTANCE_UID: Tag = Tag(0x0008, 0x0018);
const TAG_PATIENT_NAME: Tag = Tag(0x0010, 0x0010);
const TAG_PATIENT_ID: Tag = Tag(0x0010, 0x0020);
const TAG_PATIENT_BIRTH_DATE: Tag = Tag(0x0010, 0x0030);
const TAG_PATIENT_SEX: Tag = Tag(0x0010, 0x0040);
const TAG_RT_PLAN_LABEL: Tag = Tag(0x300A, 0x0002);
const TAG_RT_PLAN_NAME: Tag = Tag(0x300A, 0x0003);
const TAG_RT_PLAN_DESCRIPTION: Tag = Tag(0x300A, 0x0004);
const TAG_RT_PLAN_DATE: Tag = Tag(0x300A, 0x0006);
const TAG_RT_PLAN_TIME: Tag = Tag(0x300A, 0x0007);
const TAG_TREATMENT_PROTOCOLS: Tag = Tag(0x300A, 0x0009);
/// Retired, and still written by older planning systems.
const TAG_TREATMENT_SITES: Tag = Tag(0x300A, 0x000B);
const TAG_TREATMENT_SITE: Tag = Tag(0x3010, 0x0077);
const TAG_TREATMENT_SITE_CODE_SEQ: Tag = Tag(0x3010, 0x0078);
const TAG_CODE_VALUE: Tag = Tag(0x0008, 0x0100);
const TAG_CODING_SCHEME_DESIGNATOR: Tag = Tag(0x0008, 0x0102);
const TAG_CODE_MEANING: Tag = Tag(0x0008, 0x0104);
const TAG_BEAM_SEQ: Tag = Tag(0x300A, 0x00B0);
const TAG_BEAM_NUMBER: Tag = Tag(0x300A, 0x00C0);
const TAG_BEAM_NAME: Tag = Tag(0x300A, 0x00C2);
const TAG_BEAM_DESCRIPTION: Tag = Tag(0x300A, 0x00C3);
const TAG_TREATMENT_MACHINE_NAME: Tag = Tag(0x300A, 0x00B2);
const TAG_TREATMENT_DELIVERY_TYPE: Tag = Tag(0x300A, 0x00CE);
const TAG_SOURCE_AXIS_DISTANCE: Tag = Tag(0x300A, 0x00B4);
const TAG_BEAM_LIMITING_DEVICE_SEQ: Tag = Tag(0x300A, 0x00B6);
const TAG_RT_BEAM_LIMITING_DEVICE_TYPE: Tag = Tag(0x300A, 0x00B8);
const TAG_NUMBER_OF_LEAF_JAW_PAIRS: Tag = Tag(0x300A, 0x00BC);
const TAG_LEAF_POSITION_BOUNDARIES: Tag = Tag(0x300A, 0x00BE);
const TAG_CONTROL_POINT_SEQ: Tag = Tag(0x300A, 0x0111);
const TAG_CONTROL_POINT_INDEX: Tag = Tag(0x300A, 0x0112);
const TAG_BEAM_LIMITING_DEVICE_POSITION_SEQ: Tag = Tag(0x300A, 0x011A);
const TAG_LEAF_JAW_POSITIONS: Tag = Tag(0x300A, 0x011C);
const TAG_GANTRY_ANGLE: Tag = Tag(0x300A, 0x011E);
const TAG_GANTRY_ROTATION_DIRECTION: Tag = Tag(0x300A, 0x011F);
const TAG_BEAM_LIMITING_DEVICE_ANGLE: Tag = Tag(0x300A, 0x0120);
const TAG_PATIENT_SUPPORT_ANGLE: Tag = Tag(0x300A, 0x0122);
const TAG_ISOCENTER_POSITION: Tag = Tag(0x300A, 0x012C);
const TAG_CUMULATIVE_METERSET_WEIGHT: Tag = Tag(0x300A, 0x0134);
const TAG_FINAL_CUMULATIVE_METERSET_WEIGHT: Tag = Tag(0x300A, 0x010E);
const TAG_BEAM_METERSET: Tag = Tag(0x300A, 0x0086);

// ── Dose Reference / Fraction Scheme tags (DoseReference Viewer) ──────────────
const TAG_DOSE_REFERENCE_SEQ: Tag = Tag(0x300A, 0x0010);
const TAG_DOSE_REFERENCE_NUMBER: Tag = Tag(0x300A, 0x0012);
const TAG_DOSE_REFERENCE_UID: Tag = Tag(0x300A, 0x0013);
const TAG_DOSE_REFERENCE_STRUCTURE_TYPE: Tag = Tag(0x300A, 0x0014);
const TAG_DOSE_REFERENCE_DESCRIPTION: Tag = Tag(0x300A, 0x0016);
const TAG_DOSE_REFERENCE_POINT_COORDINATES: Tag = Tag(0x300A, 0x0018);
const TAG_DOSE_REFERENCE_TYPE: Tag = Tag(0x300A, 0x0020);
const TAG_DELIVERY_MAXIMUM_DOSE: Tag = Tag(0x300A, 0x0023);
const TAG_TARGET_MINIMUM_DOSE: Tag = Tag(0x300A, 0x0025);
const TAG_TARGET_PRESCRIPTION_DOSE: Tag = Tag(0x300A, 0x0026);
const TAG_TARGET_MAXIMUM_DOSE: Tag = Tag(0x300A, 0x0027);
const TAG_DOSE_VALUE_PURPOSE: Tag = Tag(0x300A, 0x061D);
const TAG_DOSE_VALUE_INTERPRETATION: Tag = Tag(0x300A, 0x068B);
const TAG_REFERENCED_ROI_NUMBER: Tag = Tag(0x3006, 0x0084);
const TAG_FRACTION_GROUP_SEQ: Tag = Tag(0x300A, 0x0070);
const TAG_FRACTION_GROUP_NUMBER: Tag = Tag(0x300A, 0x0071);
const TAG_NUMBER_OF_FRACTIONS_PLANNED: Tag = Tag(0x300A, 0x0078);
const TAG_REFERENCED_BEAM_SEQ: Tag = Tag(0x300C, 0x0004);
const TAG_REFERENCED_BEAM_NUMBER: Tag = Tag(0x300C, 0x0006);
const TAG_BEAM_DOSE: Tag = Tag(0x300A, 0x0084);
const TAG_REFERENCED_DOSE_REFERENCE_UID: Tag = Tag(0x300A, 0x0083);
const TAG_REFERENCED_DOSE_REFERENCE_SEQ: Tag = Tag(0x300C, 0x0050);
const TAG_REFERENCED_DOSE_REFERENCE_NUMBER: Tag = Tag(0x300C, 0x0051);
const TAG_CUMULATIVE_DOSE_REFERENCE_COEFFICIENT: Tag = Tag(0x300A, 0x010C);

#[derive(Clone, Default)]
struct ControlPointState {
    gantry_angle_deg: f32,
    gantry_rotation_direction: String,
    collimator_angle_deg: f32,
    patient_support_angle_deg: f32,
    isocenter_mm: Option<[f32; 3]>,
    jaws_x_mm: Option<[f32; 2]>,
    jaws_y_mm: Option<[f32; 2]>,
    mlc_leaf_positions_mm: Option<Vec<f32>>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn load_rtplan_into_mpr(
    backend: Arc<dyn DicomBackend>,
    study_uid: String,
    series_uid: String,
    sop_uid: String,
    sop_class_uid: String,
    tab_idx: usize,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
) {
    let Ok(obj) = backend.get_instance_object(&study_uid, &series_uid, &sop_uid, &sop_class_uid)
    else {
        ctx.request_repaint();
        return;
    };

    let Some(plan) = parse_rtplan(&obj) else {
        ctx.request_repaint();
        return;
    };

    let _ = tx.send(TaskResult::RtPlanReady { tab_idx, plan });
    ctx.request_repaint();
}

/// Load an RT Plan and parse it for the in-pane MLC Viewer tab. Always emits a
/// result — `None` on failure — so the tab's loading spinner is cleared.
#[allow(clippy::too_many_arguments)]
pub(super) fn load_rtplan_for_mlc_tab(
    backend: Arc<dyn DicomBackend>,
    study_uid: String,
    series_uid: String,
    sop_uid: String,
    sop_class_uid: String,
    tab_idx: usize,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
) {
    let plan = backend
        .get_instance_object(&study_uid, &series_uid, &sop_uid, &sop_class_uid)
        .ok()
        .and_then(|obj| parse_rtplan(&obj));

    let _ = tx.send(TaskResult::RtPlanForMlcTab { tab_idx, plan });
    ctx.request_repaint();
}

/// Open a local RT Plan file directly (no backend) and parse it for the MLC
/// Viewer tab. Used when the plan was loaded from disk (e.g. double-clicked /
/// passed on the command line) and is therefore not available through any
/// active backend.
pub(super) fn load_rtplan_for_mlc_tab_from_path(
    path: PathBuf,
    tab_idx: usize,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
) {
    let plan = open_file(&path).ok().and_then(|obj| parse_rtplan(&obj));

    let _ = tx.send(TaskResult::RtPlanForMlcTab { tab_idx, plan });
    ctx.request_repaint();
}

/// Load an RT Plan and parse its dose-reference overview for the in-pane
/// DoseReference Viewer tab. Always emits a result (with an empty overview on
/// failure) so the tab's loading spinner is cleared.
#[allow(clippy::too_many_arguments)]
pub(super) fn load_dose_ref_overview(
    backend: Arc<dyn DicomBackend>,
    study_uid: String,
    series_uid: String,
    sop_uid: String,
    sop_class_uid: String,
    tab_idx: usize,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
) {
    let overview = backend
        .get_instance_object(&study_uid, &series_uid, &sop_uid, &sop_class_uid)
        .ok()
        .and_then(|obj| parse_dose_reference_overview(&obj))
        .unwrap_or_else(|| DoseReferenceOverview {
            plan_label: "RT Plan".to_owned(),
            plan_datetime: String::new(),
            references: Vec::new(),
        });

    let _ = tx.send(TaskResult::DoseRefOverviewReady { tab_idx, overview });
    ctx.request_repaint();
}

/// Open a local RT Plan file directly (no backend) and parse its dose-reference
/// overview for the in-pane DoseReference Viewer tab. Mirrors
/// [`load_dose_ref_overview`] for plans loaded from disk. Always emits a result
/// (with an empty overview on failure) so the tab's loading spinner is cleared.
pub(super) fn load_dose_ref_overview_from_path(
    path: PathBuf,
    tab_idx: usize,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
) {
    let overview = open_file(&path)
        .ok()
        .and_then(|obj| parse_dose_reference_overview(&obj))
        .unwrap_or_else(|| DoseReferenceOverview {
            plan_label: "RT Plan".to_owned(),
            plan_datetime: String::new(),
            references: Vec::new(),
        });

    let _ = tx.send(TaskResult::DoseRefOverviewReady { tab_idx, overview });
    ctx.request_repaint();
}

/// Parse the Dose Reference Sequence (300A,0010) and compute, for every dose
/// reference, the dose contributed by each beam. See the module-level docs on
/// `crate::model::rt_dose_ref` and the standard sections C.8.8.10 / .13 / .14.
fn parse_dose_reference_overview(obj: &DefaultDicomObject) -> Option<DoseReferenceOverview> {
    let plan_label = {
        let label = prim_str(obj, TAG_RT_PLAN_LABEL);
        let name = prim_str(obj, TAG_RT_PLAN_NAME);
        if !label.is_empty() {
            label
        } else if !name.is_empty() {
            name
        } else {
            "RT Plan".to_owned()
        }
    };

    // 1. Dose Reference Sequence → entries + lookups.
    let dr_elem = obj.element(TAG_DOSE_REFERENCE_SEQ).ok()?;
    let DicomValue::Sequence(dr_seq) = dr_elem.value() else {
        return None;
    };

    let mut references: Vec<DoseReferenceEntry> = Vec::new();
    let mut number_to_idx: HashMap<i32, usize> = HashMap::new();
    let mut uid_to_number: HashMap<String, i32> = HashMap::new();

    for item in dr_seq.items() {
        let Some(number) = item_i32(item, TAG_DOSE_REFERENCE_NUMBER) else {
            continue;
        };
        let uid = item_str(item, TAG_DOSE_REFERENCE_UID);
        number_to_idx.insert(number, references.len());
        if !uid.is_empty() {
            uid_to_number.insert(uid.clone(), number);
        }
        references.push(DoseReferenceEntry {
            number,
            uid,
            structure_type: item_str(item, TAG_DOSE_REFERENCE_STRUCTURE_TYPE),
            description: item_str(item, TAG_DOSE_REFERENCE_DESCRIPTION),
            referenced_roi_number: item_i32(item, TAG_REFERENCED_ROI_NUMBER),
            point_coordinates: item_vec3(item, TAG_DOSE_REFERENCE_POINT_COORDINATES),
            ref_type: item_str(item, TAG_DOSE_REFERENCE_TYPE),
            target_prescription_dose: item_f32(item, TAG_TARGET_PRESCRIPTION_DOSE),
            target_min_dose: item_f32(item, TAG_TARGET_MINIMUM_DOSE),
            target_max_dose: item_f32(item, TAG_TARGET_MAXIMUM_DOSE),
            delivery_maximum_dose: item_f32(item, TAG_DELIVERY_MAXIMUM_DOSE),
            dose_value_purpose: item_str(item, TAG_DOSE_VALUE_PURPOSE),
            dose_value_interpretation: item_str(item, TAG_DOSE_VALUE_INTERPRETATION),
            calculated_dose: None,
            contributions: Vec::new(),
        });
    }

    if references.is_empty() {
        return None;
    }

    // 2. Beam Sequence → beam name + per-dose-reference final CDRC (mechanism b).
    let mut beam_names: HashMap<i32, String> = HashMap::new();
    let mut beam_coeffs: HashMap<i32, HashMap<i32, f32>> = HashMap::new();

    if let Ok(elem) = obj.element(TAG_BEAM_SEQ)
        && let DicomValue::Sequence(seq) = elem.value()
    {
        for beam in seq.items() {
            let Some(beam_number) = item_i32(beam, TAG_BEAM_NUMBER) else {
                continue;
            };
            beam_names.insert(beam_number, item_str(beam, TAG_BEAM_NAME));

            let mut coeffs: HashMap<i32, f32> = HashMap::new();
            if let Ok(cp_elem) = beam.element(TAG_CONTROL_POINT_SEQ)
                && let DicomValue::Sequence(cp_seq) = cp_elem.value()
            {
                for cp in cp_seq.items() {
                    let Ok(rdr_elem) = cp.element(TAG_REFERENCED_DOSE_REFERENCE_SEQ) else {
                        continue;
                    };
                    let DicomValue::Sequence(rdr_seq) = rdr_elem.value() else {
                        continue;
                    };
                    for rdr in rdr_seq.items() {
                        let Some(dr_num) = item_i32(rdr, TAG_REFERENCED_DOSE_REFERENCE_NUMBER)
                        else {
                            continue;
                        };
                        if let Some(coeff) =
                            item_f32(rdr, TAG_CUMULATIVE_DOSE_REFERENCE_COEFFICIENT)
                        {
                            // Keep the largest (i.e. final) coefficient per reference.
                            let slot = coeffs.entry(dr_num).or_insert(coeff);
                            if coeff > *slot {
                                *slot = coeff;
                            }
                        }
                    }
                }
            }
            beam_coeffs.insert(beam_number, coeffs);
        }
    }

    // 3 + 4. Fraction Group Sequence → resolve coeff(b, d) and push contributions.
    if let Ok(elem) = obj.element(TAG_FRACTION_GROUP_SEQ)
        && let DicomValue::Sequence(seq) = elem.value()
    {
        for fg in seq.items() {
            let fg_number = item_i32(fg, TAG_FRACTION_GROUP_NUMBER).unwrap_or_default();
            let fractions = item_i32(fg, TAG_NUMBER_OF_FRACTIONS_PLANNED).unwrap_or(0);

            // Fallback 3: the group references exactly one dose reference.
            let group_single_dr =
                fg.element(TAG_REFERENCED_DOSE_REFERENCE_SEQ)
                    .ok()
                    .and_then(|e| match e.value() {
                        DicomValue::Sequence(s) => {
                            let nums: Vec<i32> = s
                                .items()
                                .iter()
                                .filter_map(|it| item_i32(it, TAG_REFERENCED_DOSE_REFERENCE_NUMBER))
                                .collect();
                            (nums.len() == 1).then(|| nums[0])
                        }
                        _ => None,
                    });

            let Ok(rb_elem) = fg.element(TAG_REFERENCED_BEAM_SEQ) else {
                continue;
            };
            let DicomValue::Sequence(rb_seq) = rb_elem.value() else {
                continue;
            };
            for rb in rb_seq.items() {
                let Some(beam_number) = item_i32(rb, TAG_REFERENCED_BEAM_NUMBER) else {
                    continue;
                };
                let Some(beam_dose) = item_f32(rb, TAG_BEAM_DOSE) else {
                    continue;
                };
                let beam_name = beam_names.get(&beam_number).cloned().unwrap_or_default();

                // Priority 1: per-control-point cumulative coefficients (mechanism b).
                let coeffs = beam_coeffs.get(&beam_number).filter(|m| !m.is_empty());
                if let Some(map) = coeffs {
                    for (&dr_num, &coeff) in map {
                        push_contribution(
                            &mut references,
                            &number_to_idx,
                            dr_num,
                            beam_number,
                            &beam_name,
                            fg_number,
                            fractions,
                            beam_dose,
                            coeff,
                        );
                    }
                    continue;
                }

                // Priority 2: beam-level Referenced Dose Reference UID.
                let ref_dr_uid = item_str(rb, TAG_REFERENCED_DOSE_REFERENCE_UID);
                if let Some(&dr_num) = uid_to_number
                    .get(&ref_dr_uid)
                    .filter(|_| !ref_dr_uid.is_empty())
                {
                    push_contribution(
                        &mut references,
                        &number_to_idx,
                        dr_num,
                        beam_number,
                        &beam_name,
                        fg_number,
                        fractions,
                        beam_dose,
                        1.0,
                    );
                    continue;
                }

                // Priority 3: the fraction group's single dose reference.
                if let Some(dr_num) = group_single_dr {
                    push_contribution(
                        &mut references,
                        &number_to_idx,
                        dr_num,
                        beam_number,
                        &beam_name,
                        fg_number,
                        fractions,
                        beam_dose,
                        1.0,
                    );
                }
            }
        }
    }

    // Finalize: stable ordering + totals.
    for entry in &mut references {
        entry
            .contributions
            .sort_by_key(|c| (c.fraction_group_number, c.beam_number));
        if !entry.contributions.is_empty() {
            entry.calculated_dose = Some(entry.contributions.iter().map(|c| c.dose_total).sum());
        }
    }

    Some(DoseReferenceOverview {
        plan_label,
        plan_datetime: format_dicom_datetime(
            &prim_str(obj, TAG_RT_PLAN_DATE),
            &prim_str(obj, TAG_RT_PLAN_TIME),
        ),
        references,
    })
}

/// Append one beam's dose contribution to the dose reference identified by
/// `dr_number` (no-op if the number is unknown).
#[allow(clippy::too_many_arguments)]
fn push_contribution(
    references: &mut [DoseReferenceEntry],
    number_to_idx: &HashMap<i32, usize>,
    dr_number: i32,
    beam_number: i32,
    beam_name: &str,
    fraction_group_number: i32,
    fractions: i32,
    beam_dose_per_fraction: f32,
    coefficient: f32,
) {
    let Some(&idx) = number_to_idx.get(&dr_number) else {
        return;
    };
    references[idx].contributions.push(BeamDoseContribution {
        beam_number,
        beam_name: beam_name.to_owned(),
        fraction_group_number,
        fractions,
        beam_dose_per_fraction,
        coefficient,
        dose_total: fractions as f32 * beam_dose_per_fraction * coefficient,
    });
}

/// Parse an RT Plan object into the model the MLC Viewer renders. Returns
/// `None` when the object carries no Beam Sequence. Also used directly (off the
/// worker path) by the attribute editor's MLC preview dialog, where the plan
/// file is already loaded.
pub(crate) fn parse_rtplan(obj: &DefaultDicomObject) -> Option<RtPlan> {
    let plan_label = prim_str(obj, TAG_RT_PLAN_LABEL);
    let plan_name = prim_str(obj, TAG_RT_PLAN_NAME);
    let label = if !plan_label.is_empty() {
        plan_label
    } else if !plan_name.is_empty() {
        plan_name
    } else {
        "RT Plan".to_owned()
    };

    let beam_elem = obj.element(TAG_BEAM_SEQ).ok()?;
    let DicomValue::Sequence(beam_seq) = beam_elem.value() else {
        return None;
    };

    let mut beams: Vec<RtPlanBeam> = beam_seq.items().iter().filter_map(parse_beam).collect();
    attach_fraction_group_data(obj, &mut beams);

    Some(RtPlan {
        label,
        description: prim_str(obj, TAG_RT_PLAN_DESCRIPTION),
        site: parse_plan_site(obj),
        sop_instance_uid: prim_str(obj, TAG_SOP_INSTANCE_UID),
        datetime: format_dicom_datetime(
            &prim_str(obj, TAG_RT_PLAN_DATE),
            &prim_str(obj, TAG_RT_PLAN_TIME),
        ),
        beams,
        patient: PlanPatient {
            name: prim_str(obj, TAG_PATIENT_NAME),
            id: prim_str(obj, TAG_PATIENT_ID),
            birth_date: prim_str(obj, TAG_PATIENT_BIRTH_DATE),
            sex: prim_str(obj, TAG_PATIENT_SEX),
        },
        dose_ref_points: parse_dose_ref_points(obj),
    })
}

/// The plan's own statement of the site it treats, from whichever of the three
/// tags the writer happened to use — see [`PlanSite`].
///
/// All of it is optional, all of it degrades to nothing, and what was found is
/// logged: whether a given planning system writes any of this is a question
/// best answered from a log line about a real plan.
fn parse_plan_site(obj: &DefaultDicomObject) -> PlanSite {
    // (300A,000B) is VM 1-n, and `to_str` joins multiple values with a
    // backslash. Left as-is: every consumer tokenises, and a backslash is not
    // part of a word.
    let text: Vec<String> = [
        TAG_TREATMENT_SITE,
        TAG_TREATMENT_SITES,
        TAG_TREATMENT_PROTOCOLS,
    ]
    .iter()
    .map(|&tag| prim_str(obj, tag))
    .filter(|s| !s.is_empty())
    .collect();

    let codes: Vec<PlanSiteCode> = obj
        .element_opt(TAG_TREATMENT_SITE_CODE_SEQ)
        .ok()
        .flatten()
        .and_then(|elem| match elem.value() {
            DicomValue::Sequence(seq) => Some(seq.items()),
            _ => None,
        })
        .map(|items| {
            items
                .iter()
                .map(|item| PlanSiteCode {
                    scheme: item_str(item, TAG_CODING_SCHEME_DESIGNATOR),
                    value: item_str(item, TAG_CODE_VALUE),
                    meaning: item_str(item, TAG_CODE_MEANING),
                })
                .filter(|c| !c.value.is_empty() || !c.meaning.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let site = PlanSite { text, codes };
    if site.is_empty() {
        log::debug!(
            "[rtplan] no treatment site: (3010,0077), (3010,0078) and (300A,000B) all absent or empty"
        );
    } else {
        log::debug!(
            "[rtplan] treatment site: text {:?}, codes {:?}",
            site.text,
            site.codes
                .iter()
                .map(|c| format!("{}:{} '{}'", c.scheme, c.value, c.meaning))
                .collect::<Vec<_>>()
        );
    }
    site
}

/// Dose references of structure type COORDINATES that carry Dose Reference Point
/// Coordinates. Other structure types (POINT/VOLUME/SITE) describe an ROI rather
/// than a free point, so they are skipped even when they happen to have a point.
///
/// Built on top of [`parse_dose_reference_overview`] so the calculated dose is
/// the very same number the DoseReference Viewer shows.
fn parse_dose_ref_points(obj: &DefaultDicomObject) -> Vec<RtDoseRefPoint> {
    let Some(overview) = parse_dose_reference_overview(obj) else {
        return Vec::new();
    };

    let mut points = Vec::new();
    for entry in &overview.references {
        if entry.structure_type != "COORDINATES" {
            continue;
        }
        let Some(point_mm) = entry.point_coordinates else {
            debug!(
                "dose reference {} is COORDINATES but carries no (300A,0018) point",
                entry.number
            );
            continue;
        };
        points.push(RtDoseRefPoint {
            number: entry.number,
            description: entry.description.clone(),
            point_mm,
            calculated_dose_gy: entry.calculated_dose,
        });
    }
    points
}

fn parse_beam(obj: &InMemDicomObject) -> Option<RtPlanBeam> {
    let mut mlc_definition: Option<RtMlcDefinition> = None;
    if let Ok(elem) = obj.element(TAG_BEAM_LIMITING_DEVICE_SEQ)
        && let DicomValue::Sequence(seq) = elem.value()
    {
        for item in seq.items() {
            let device_type = item_str(item, TAG_RT_BEAM_LIMITING_DEVICE_TYPE);
            let boundaries = item_float_values(item, TAG_LEAF_POSITION_BOUNDARIES);
            let pair_count = item_i32(item, TAG_NUMBER_OF_LEAF_JAW_PAIRS).unwrap_or_default();
            if device_type.starts_with("MLC")
                && !boundaries.is_empty()
                && boundaries.len() > pair_count as usize
            {
                mlc_definition = Some(RtMlcDefinition {
                    device_type,
                    leaf_boundaries_mm: boundaries,
                });
                break;
            }
        }
    }

    let mut state = ControlPointState::default();
    let mut control_points = Vec::new();

    if let Ok(elem) = obj.element(TAG_CONTROL_POINT_SEQ)
        && let DicomValue::Sequence(seq) = elem.value()
    {
        for item in seq.items() {
            if let Some(value) = item_f32(item, TAG_GANTRY_ANGLE) {
                state.gantry_angle_deg = value;
            }
            {
                let dir = item_str(item, TAG_GANTRY_ROTATION_DIRECTION);
                if !dir.is_empty() {
                    state.gantry_rotation_direction = dir;
                }
            }
            if let Some(value) = item_f32(item, TAG_BEAM_LIMITING_DEVICE_ANGLE) {
                state.collimator_angle_deg = value;
            }
            if let Some(value) = item_f32(item, TAG_PATIENT_SUPPORT_ANGLE) {
                state.patient_support_angle_deg = value;
            }
            if let Some(value) = item_vec3(item, TAG_ISOCENTER_POSITION) {
                state.isocenter_mm = Some(value);
            }

            if let Ok(device_pos_elem) = item.element(TAG_BEAM_LIMITING_DEVICE_POSITION_SEQ)
                && let DicomValue::Sequence(seq) = device_pos_elem.value()
            {
                for pos_item in seq.items() {
                    let device_type = item_str(pos_item, TAG_RT_BEAM_LIMITING_DEVICE_TYPE);
                    let positions = item_float_values(pos_item, TAG_LEAF_JAW_POSITIONS);
                    match device_type.as_str() {
                        "X" | "ASYMX" if positions.len() >= 2 => {
                            state.jaws_x_mm = Some(sorted_pair(positions[0], positions[1]));
                        }
                        "Y" | "ASYMY" if positions.len() >= 2 => {
                            state.jaws_y_mm = Some(sorted_pair(positions[0], positions[1]));
                        }
                        _ if device_type.starts_with("MLC") && !positions.is_empty() => {
                            state.mlc_leaf_positions_mm = Some(positions);
                        }
                        _ => {}
                    }
                }
            }

            // Unlike the geometry above, the cumulative weights are not carried
            // forward from the previous control point: they are required on every
            // control point of a beam that has them, and inheriting a stale value
            // would fabricate a zero-meterset segment.
            control_points.push(RtControlPoint {
                index: item_i32(item, TAG_CONTROL_POINT_INDEX)
                    .unwrap_or(control_points.len() as i32) as usize,
                cumulative_meterset_weight: item_f32(item, TAG_CUMULATIVE_METERSET_WEIGHT),
                cumulative_dose_ref_coeff: max_dose_ref_coeff(item),
                gantry_angle_deg: state.gantry_angle_deg,
                gantry_rotation_direction: state.gantry_rotation_direction.clone(),
                collimator_angle_deg: state.collimator_angle_deg,
                patient_support_angle_deg: state.patient_support_angle_deg,
                isocenter_mm: state.isocenter_mm,
                jaws_x_mm: state.jaws_x_mm,
                jaws_y_mm: state.jaws_y_mm,
                mlc_leaf_positions_mm: state.mlc_leaf_positions_mm.clone(),
            });
        }
    }

    if control_points.is_empty() {
        return None;
    }

    Some(RtPlanBeam {
        number: item_i32(obj, TAG_BEAM_NUMBER).unwrap_or_default(),
        name: item_str(obj, TAG_BEAM_NAME),
        description: item_str(obj, TAG_BEAM_DESCRIPTION),
        treatment_machine_name: item_str(obj, TAG_TREATMENT_MACHINE_NAME),
        source_axis_distance_mm: item_f32(obj, TAG_SOURCE_AXIS_DISTANCE),
        treatment_delivery_type: item_str(obj, TAG_TREATMENT_DELIVERY_TYPE),
        mlc: mlc_definition,
        control_points,
        final_cumulative_meterset_weight: item_f32(obj, TAG_FINAL_CUMULATIVE_METERSET_WEIGHT),
        // Filled in by `attach_fraction_group_data`: these live in the fraction
        // group, not on the beam.
        beam_meterset: None,
        beam_dose_gy: None,
        fractions: None,
    })
}

/// The largest CumulativeDoseReferenceCoefficient (300A,010C) across a control
/// point's Referenced Dose Reference Sequence. A beam may reference several dose
/// references; the largest is the one that tracks the beam's own progress, which
/// is the same convention `parse_dose_reference_overview` uses.
fn max_dose_ref_coeff(cp: &InMemDicomObject) -> Option<f32> {
    let elem = cp.element(TAG_REFERENCED_DOSE_REFERENCE_SEQ).ok()?;
    let DicomValue::Sequence(seq) = elem.value() else {
        return None;
    };
    seq.items()
        .iter()
        .filter_map(|it| item_f32(it, TAG_CUMULATIVE_DOSE_REFERENCE_COEFFICIENT))
        .fold(None, |acc: Option<f32>, v| {
            Some(acc.map_or(v, |a| a.max(v)))
        })
}

/// Copies BeamMeterset / BeamDose / NumberOfFractionsPlanned from the fraction
/// groups onto the beams they reference.
///
/// These attributes describe how a beam is *used* in a fraction scheme, so they
/// sit in FractionGroupSequence → ReferencedBeamSequence rather than on the beam
/// itself. A beam referenced from several fraction groups keeps the first one
/// seen; splitting a beam across groups is not something the viewer models.
fn attach_fraction_group_data(obj: &DefaultDicomObject, beams: &mut [RtPlanBeam]) {
    let Ok(elem) = obj.element(TAG_FRACTION_GROUP_SEQ) else {
        return;
    };
    let DicomValue::Sequence(seq) = elem.value() else {
        return;
    };

    /// BeamMeterset (MU), BeamDose (Gy per fraction), NumberOfFractionsPlanned.
    struct FractionUse {
        meterset: Option<f32>,
        dose_gy: Option<f32>,
        fractions: Option<i32>,
    }

    let mut by_number: HashMap<i32, FractionUse> = HashMap::new();
    for fg in seq.items() {
        let fractions = item_i32(fg, TAG_NUMBER_OF_FRACTIONS_PLANNED);
        let Ok(rb_elem) = fg.element(TAG_REFERENCED_BEAM_SEQ) else {
            continue;
        };
        let DicomValue::Sequence(rb_seq) = rb_elem.value() else {
            continue;
        };
        for rb in rb_seq.items() {
            let Some(number) = item_i32(rb, TAG_REFERENCED_BEAM_NUMBER) else {
                continue;
            };
            by_number.entry(number).or_insert(FractionUse {
                meterset: item_f32(rb, TAG_BEAM_METERSET),
                dose_gy: item_f32(rb, TAG_BEAM_DOSE),
                fractions,
            });
        }
    }

    for beam in beams {
        if let Some(use_) = by_number.get(&beam.number) {
            beam.beam_meterset = use_.meterset;
            beam.beam_dose_gy = use_.dose_gy;
            beam.fractions = use_.fractions;
        }
    }
}

fn prim_str(obj: &DefaultDicomObject, tag: Tag) -> String {
    obj.element_opt(tag)
        .ok()
        .flatten()
        .and_then(|e| e.to_str().ok())
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

fn item_str(obj: &InMemDicomObject, tag: Tag) -> String {
    obj.element_opt(tag)
        .ok()
        .flatten()
        .and_then(|e| e.to_str().ok())
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

fn item_i32(obj: &InMemDicomObject, tag: Tag) -> Option<i32> {
    obj.element_opt(tag).ok().flatten()?.to_int::<i32>().ok()
}

fn item_f32(obj: &InMemDicomObject, tag: Tag) -> Option<f32> {
    obj.element_opt(tag).ok().flatten()?.to_float32().ok()
}

fn item_float_values(obj: &InMemDicomObject, tag: Tag) -> Vec<f32> {
    obj.element_opt(tag)
        .ok()
        .flatten()
        .and_then(|e| e.strings().ok())
        .map(|values| {
            values
                .iter()
                .filter_map(|s| s.trim().parse::<f32>().ok())
                .collect()
        })
        .unwrap_or_default()
}

fn item_vec3(obj: &InMemDicomObject, tag: Tag) -> Option<[f32; 3]> {
    let values = item_float_values(obj, tag);
    if values.len() < 3 {
        return None;
    }
    Some([values[0], values[1], values[2]])
}

fn sorted_pair(a: f32, b: f32) -> [f32; 2] {
    if a <= b { [a, b] } else { [b, a] }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dicom_core::value::DataSetSequence;
    use dicom_core::{DataElement, VR};
    use dicom_object::FileMetaTableBuilder;

    /// A multi-valued DS element, as a file parsed off disk would carry it
    /// (`PrimitiveValue::Strs`, one string per value — not one backslash-joined
    /// string, which `item_float_values` does not split).
    fn ds(tag: Tag, values: &[&str]) -> DataElement<InMemDicomObject> {
        let strs: Vec<String> = values.iter().map(|v| (*v).to_owned()).collect();
        DataElement::new(
            tag,
            VR::DS,
            dicom_core::PrimitiveValue::Strs(dicom_core::value::C::from_vec(strs)),
        )
    }

    fn dose_ref(
        number: &str,
        structure_type: &str,
        desc: &str,
        point: Option<&[&str]>,
    ) -> InMemDicomObject {
        let mut elems = vec![
            DataElement::new(TAG_DOSE_REFERENCE_NUMBER, VR::IS, number),
            DataElement::new(TAG_DOSE_REFERENCE_STRUCTURE_TYPE, VR::CS, structure_type),
            DataElement::new(TAG_DOSE_REFERENCE_DESCRIPTION, VR::LO, desc),
        ];
        if let Some(p) = point {
            elems.push(ds(TAG_DOSE_REFERENCE_POINT_COORDINATES, p));
        }
        InMemDicomObject::from_element_iter(elems)
    }

    fn with_plan_meta(inner: InMemDicomObject) -> DefaultDicomObject {
        let meta = FileMetaTableBuilder::new()
            .media_storage_sop_class_uid("1.2.840.10008.5.1.4.1.1.481.5")
            .media_storage_sop_instance_uid("1.0.plan")
            .transfer_syntax("1.2.840.10008.1.2.1")
            .build()
            .unwrap();
        inner.with_exact_meta(meta)
    }

    /// A plan carrying nothing but a Dose Reference Sequence.
    fn as_plan(items: Vec<InMemDicomObject>) -> DefaultDicomObject {
        with_plan_meta(InMemDicomObject::from_element_iter(vec![DataElement::new(
            TAG_DOSE_REFERENCE_SEQ,
            VR::SQ,
            DicomValue::Sequence(DataSetSequence::from(items)),
        )]))
    }

    #[test]
    fn only_coordinates_dose_references_with_a_point_become_marker_points() {
        let obj = as_plan(vec![
            // Kept.
            dose_ref(
                "1",
                "COORDINATES",
                "Ref Point A",
                Some(&["-12.5", "3", "-70.25"]),
            ),
            // Skipped: not a free point.
            dose_ref("2", "VOLUME", "PTV", None),
            dose_ref("3", "SITE", "Prostate", None),
            // Skipped: an ROI point, not COORDINATES.
            dose_ref("4", "POINT", "ROI point", Some(&["1", "2", "3"])),
            // Skipped: COORDINATES without the coordinates.
            dose_ref("5", "COORDINATES", "No point", None),
            // Kept, description may be empty.
            dose_ref("6", "COORDINATES", "", Some(&["0", "0", "0"])),
        ]);

        let points = parse_dose_ref_points(&obj);

        let got: Vec<(i32, &str, [f32; 3])> = points
            .iter()
            .map(|p| (p.number, p.description.as_str(), p.point_mm))
            .collect();
        assert_eq!(
            got,
            vec![
                (1, "Ref Point A", [-12.5, 3.0, -70.25]),
                (6, "", [0.0, 0.0, 0.0]),
            ]
        );
        // No fraction scheme in this plan, so nothing can be attributed.
        assert!(points.iter().all(|p| p.calculated_dose_gy.is_none()));
    }

    /// The point's calculated dose is the one the DoseReference Viewer shows:
    /// `fractions × BeamDose × CumulativeDoseReferenceCoefficient`, summed over
    /// the beams — here 20 × 2.5 Gy × 1.0 for the single beam.
    #[test]
    fn a_coordinates_point_carries_the_calculated_dose() {
        let dr_item = dose_ref("7", "COORDINATES", "Ref A", Some(&["1", "2", "3"]));
        let cp = InMemDicomObject::from_element_iter(vec![DataElement::new(
            TAG_REFERENCED_DOSE_REFERENCE_SEQ,
            VR::SQ,
            DicomValue::Sequence(DataSetSequence::from(vec![
                InMemDicomObject::from_element_iter(vec![
                    DataElement::new(TAG_REFERENCED_DOSE_REFERENCE_NUMBER, VR::IS, "7"),
                    ds(TAG_CUMULATIVE_DOSE_REFERENCE_COEFFICIENT, &["1.0"]),
                ]),
            ])),
        )]);
        let beam = InMemDicomObject::from_element_iter(vec![
            DataElement::new(TAG_BEAM_NUMBER, VR::IS, "1"),
            DataElement::new(TAG_BEAM_NAME, VR::LO, "B1"),
            DataElement::new(
                TAG_CONTROL_POINT_SEQ,
                VR::SQ,
                DicomValue::Sequence(DataSetSequence::from(vec![cp])),
            ),
        ]);
        let fg = InMemDicomObject::from_element_iter(vec![
            DataElement::new(TAG_FRACTION_GROUP_NUMBER, VR::IS, "1"),
            DataElement::new(TAG_NUMBER_OF_FRACTIONS_PLANNED, VR::IS, "20"),
            DataElement::new(
                TAG_REFERENCED_BEAM_SEQ,
                VR::SQ,
                DicomValue::Sequence(DataSetSequence::from(vec![
                    InMemDicomObject::from_element_iter(vec![
                        DataElement::new(TAG_REFERENCED_BEAM_NUMBER, VR::IS, "1"),
                        ds(TAG_BEAM_DOSE, &["2.5"]),
                    ]),
                ])),
            ),
        ]);

        let inner = InMemDicomObject::from_element_iter(vec![
            DataElement::new(
                TAG_DOSE_REFERENCE_SEQ,
                VR::SQ,
                DicomValue::Sequence(DataSetSequence::from(vec![dr_item])),
            ),
            DataElement::new(
                TAG_BEAM_SEQ,
                VR::SQ,
                DicomValue::Sequence(DataSetSequence::from(vec![beam])),
            ),
            DataElement::new(
                TAG_FRACTION_GROUP_SEQ,
                VR::SQ,
                DicomValue::Sequence(DataSetSequence::from(vec![fg])),
            ),
        ]);

        let points = parse_dose_ref_points(&with_plan_meta(inner));
        assert_eq!(points.len(), 1);
        let dose = points[0].calculated_dose_gy.expect("calculated dose");
        assert!((dose - 50.0).abs() < 1e-3, "expected 50 Gy, got {dose}");
    }

    #[test]
    fn a_plan_without_a_dose_reference_sequence_yields_no_points() {
        let obj = with_plan_meta(InMemDicomObject::from_element_iter(vec![DataElement::new(
            TAG_RT_PLAN_LABEL,
            VR::SH,
            "Plan",
        )]));

        assert!(parse_dose_ref_points(&obj).is_empty());
    }
}
