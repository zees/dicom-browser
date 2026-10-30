use crate::app::types::TabId;
use std::collections::HashMap;
use std::sync::{Arc, mpsc};

use std::path::PathBuf;

use dicom_core::{Tag, value::Value as DicomValue};
use dicom_object::{DefaultDicomObject, mem::InMemDicomObject, open_file};
use log::debug;

use crate::backend::DicomBackend;
use crate::dicomhelper::datetime::format_dicom_datetime;
use crate::model::{
    BeamDoseContribution, BeamSummary, DoseRefSummary, DoseReferenceEntry, DoseReferenceOverview,
    DosimeterUnit, FractionGroupSummary, MlcEncoding, PatientPosition, PlanPatient, PlanSite,
    PlanSiteCode, RtControlPoint, RtDoseRefPoint, RtMlcDefinition, RtMlcLayer, RtPlan, RtPlanBeam,
    RtPlanDetail, RtPlanImageRef, RtPrescriptionTarget,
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
const TAG_BEAM_TYPE: Tag = Tag(0x300A, 0x00C4);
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
const TAG_PRIMARY_DOSIMETER_UNIT: Tag = Tag(0x300A, 0x00B3);
const TAG_RADIATION_TYPE: Tag = Tag(0x300A, 0x00C6);
const TAG_NOMINAL_BEAM_ENERGY: Tag = Tag(0x300A, 0x0114);

// ── RT Ion Plan (C.8.8.25) ───────────────────────────────────────────────────
// An RT Ion Plan renames the beam-level sequences but fills them with the same
// attributes, so every reader below asks for the photon tag and then this one.
const TAG_ION_BEAM_SEQ: Tag = Tag(0x300A, 0x03A2);
const TAG_ION_BEAM_LIMITING_DEVICE_SEQ: Tag = Tag(0x300A, 0x03A4);
const TAG_ION_CONTROL_POINT_SEQ: Tag = Tag(0x300A, 0x03A8);
/// VirtualSourceAxisDistances — FL, VM 2 (X, Y). Ion beams carry this instead
/// of SourceAxisDistance: the scanning magnets give each axis its own source.
const TAG_VIRTUAL_SOURCE_AXIS_DISTANCES: Tag = Tag(0x300A, 0x030A);

const BEAM_SEQS: [Tag; 2] = [TAG_BEAM_SEQ, TAG_ION_BEAM_SEQ];
const CONTROL_POINT_SEQS: [Tag; 2] = [TAG_CONTROL_POINT_SEQ, TAG_ION_CONTROL_POINT_SEQ];
const BEAM_LIMITING_DEVICE_SEQS: [Tag; 2] = [
    TAG_BEAM_LIMITING_DEVICE_SEQ,
    TAG_ION_BEAM_LIMITING_DEVICE_SEQ,
];

// ── Enhanced RT Beam Limiting Device module (plan 28) ────────────────────────
/// EnhancedRTBeamLimitingDeviceSequence — beam-level geometry.
const TAG_ENHANCED_BLD_SEQ: Tag = Tag(0x3008, 0x00A1);
/// EnhancedRTBeamLimitingOpeningSequence — per control point.
const TAG_ENHANCED_BLD_OPENING_SEQ: Tag = Tag(0x3008, 0x00A2);
/// EnhancedRTBeamLimitingDeviceDefinitionFlag — `YES` switches the route.
const TAG_ENHANCED_BLD_FLAG: Tag = Tag(0x3008, 0x00A3);
const TAG_DEVICE_INDEX: Tag = Tag(0x3010, 0x0039);
const TAG_DEVICE_LABEL: Tag = Tag(0x3010, 0x002D);
const TAG_DEVICE_TYPE_CODE_SEQ: Tag = Tag(0x3010, 0x002E);
const TAG_BLD_PROXIMAL_DISTANCE: Tag = Tag(0x300A, 0x0642);
const TAG_BEAM_MODIFIER_ORIENTATION_ANGLE: Tag = Tag(0x300A, 0x0645);
const TAG_PARALLEL_DELIMITER_DEVICE_SEQ: Tag = Tag(0x300A, 0x0647);
const TAG_PARALLEL_DELIMITER_BOUNDARIES: Tag = Tag(0x300A, 0x0649);
const TAG_PARALLEL_DELIMITER_OPENING_MODE: Tag = Tag(0x300A, 0x064E);
const TAG_REFERENCED_DEVICE_INDEX: Tag = Tag(0x300A, 0x0607);
const TAG_PARALLEL_DELIMITER_POSITIONS: Tag = Tag(0x300A, 0x064A);

/// DCM code value of *Leaf Pairs* in DeviceTypeCodeSequence.
const CODE_LEAF_PAIRS: &str = "130331";
/// DCM code value of *Jaw Pair* in DeviceTypeCodeSequence.
const CODE_JAW_PAIR: &str = "130330";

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
const TAG_REFERENCED_STRUCTURE_SET_SEQ: Tag = Tag(0x300C, 0x0060);
const TAG_REFERENCED_SOP_INSTANCE_UID: Tag = Tag(0x0008, 0x1155);
const TAG_REFERENCED_SOP_CLASS_UID: Tag = Tag(0x0008, 0x1150);
/// Per beam: plan → DRR.
const TAG_REF_REFERENCE_IMAGE_SEQ: Tag = Tag(0x300C, 0x0042);
const TAG_PATIENT_SETUP_SEQ: Tag = Tag(0x300A, 0x0180);
const TAG_PATIENT_SETUP_NUMBER: Tag = Tag(0x300A, 0x0182);
const TAG_PATIENT_POSITION: Tag = Tag(0x0018, 0x5100);
const TAG_REFERENCED_PATIENT_SETUP_NUMBER: Tag = Tag(0x300C, 0x006A);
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
    /// One slot per MLC layer, carried forward between control points exactly
    /// like the geometry above.
    mlc_leaf_positions_mm: Vec<Option<Vec<f32>>>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn load_rtplan_into_mpr(
    backend: Arc<dyn DicomBackend>,
    study_uid: String,
    series_uid: String,
    sop_uid: String,
    sop_class_uid: String,
    tab_id: TabId,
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
    // The DRRs the beams name; the tab resolves them against the archive's
    // RT Image list when it has one (opened from a bundle).
    let image_refs = plan_image_refs(&obj);

    let _ = tx.send(TaskResult::RtPlanReady {
        tab_id,
        plan,
        image_refs,
    });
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
    tab_id: TabId,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
) {
    let plan = backend
        .get_instance_object(&study_uid, &series_uid, &sop_uid, &sop_class_uid)
        .ok()
        .and_then(|obj| parse_rtplan(&obj))
        .filter(|plan| !plan.beams.is_empty());

    let _ = tx.send(TaskResult::RtPlanForMlcTab { tab_id, plan });
    ctx.request_repaint();
}

/// Open a local RT Plan file directly (no backend) and parse it for the MLC
/// Viewer tab. Used when the plan was loaded from disk (e.g. double-clicked /
/// passed on the command line) and is therefore not available through any
/// active backend.
pub(super) fn load_rtplan_for_mlc_tab_from_path(
    path: PathBuf,
    tab_id: TabId,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
) {
    let plan = open_file(&path)
        .ok()
        .and_then(|obj| parse_rtplan(&obj))
        .filter(|plan| !plan.beams.is_empty());

    let _ = tx.send(TaskResult::RtPlanForMlcTab { tab_id, plan });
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
    tab_id: TabId,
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

    let _ = tx.send(TaskResult::DoseRefOverviewReady { tab_id, overview });
    ctx.request_repaint();
}

/// Open a local RT Plan file directly (no backend) and parse its dose-reference
/// overview for the in-pane DoseReference Viewer tab. Mirrors
/// [`load_dose_ref_overview`] for plans loaded from disk. Always emits a result
/// (with an empty overview on failure) so the tab's loading spinner is cleared.
pub(super) fn load_dose_ref_overview_from_path(
    path: PathBuf,
    tab_id: TabId,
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

    let _ = tx.send(TaskResult::DoseRefOverviewReady { tab_id, overview });
    ctx.request_repaint();
}

/// Parse the Dose Reference Sequence (300A,0010) and compute, for every dose
/// reference, the dose contributed by each beam. See the module-level docs on
/// `crate::model::rt_dose_ref` and the standard sections C.8.8.10 / .13 / .14.
pub(super) fn parse_dose_reference_overview(
    obj: &InMemDicomObject,
) -> Option<DoseReferenceOverview> {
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

    // 2. (Ion) Beam Sequence → beam name + per-dose-reference final CDRC
    //    (mechanism b).
    let mut beam_names: HashMap<i32, String> = HashMap::new();
    let mut beam_coeffs: HashMap<i32, HashMap<i32, f32>> = HashMap::new();

    for beam in first_sequence(obj, &BEAM_SEQS).unwrap_or_default() {
        let Some(beam_number) = item_i32(beam, TAG_BEAM_NUMBER) else {
            continue;
        };
        beam_names.insert(beam_number, item_str(beam, TAG_BEAM_NAME));

        let mut coeffs: HashMap<i32, f32> = HashMap::new();
        for cp in first_sequence(beam, &CONTROL_POINT_SEQS).unwrap_or_default() {
            let Ok(rdr_elem) = cp.element(TAG_REFERENCED_DOSE_REFERENCE_SEQ) else {
                continue;
            };
            let DicomValue::Sequence(rdr_seq) = rdr_elem.value() else {
                continue;
            };
            for rdr in rdr_seq.items() {
                let Some(dr_num) = item_i32(rdr, TAG_REFERENCED_DOSE_REFERENCE_NUMBER) else {
                    continue;
                };
                if let Some(coeff) = item_f32(rdr, TAG_CUMULATIVE_DOSE_REFERENCE_COEFFICIENT) {
                    // Keep the largest (i.e. final) coefficient per reference.
                    let slot = coeffs.entry(dr_num).or_insert(coeff);
                    if coeff > *slot {
                        *slot = coeff;
                    }
                }
            }
        }
        beam_coeffs.insert(beam_number, coeffs);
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

pub(super) fn parse_rtplan(obj: &DefaultDicomObject) -> Option<RtPlan> {
    let plan_label = prim_str(obj, TAG_RT_PLAN_LABEL);
    let plan_name = prim_str(obj, TAG_RT_PLAN_NAME);
    let label = if !plan_label.is_empty() {
        plan_label
    } else if !plan_name.is_empty() {
        plan_name
    } else {
        "RT Plan".to_owned()
    };

    // A plan without beams is still a plan: its dose references prescribe to
    // targets (the DVH pane's conformity metrics), whatever delivers the dose.
    let beam_items = first_sequence(obj, &BEAM_SEQS).unwrap_or_default();
    if beam_items.is_empty() {
        debug!("[rtplan] no (Ion) Beam Sequence: plan carries dose references only");
    }
    let mut beams: Vec<RtPlanBeam> = beam_items.iter().filter_map(parse_beam).collect();
    attach_fraction_group_data(obj, &mut beams);
    attach_patient_positions(obj, &mut beams);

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
        prescription_targets: parse_prescription_targets(obj),
        referenced_structure_set_uid: first_sequence_item(obj, TAG_REFERENCED_STRUCTURE_SET_SEQ)
            .map(|item| item_str(&item, TAG_REFERENCED_SOP_INSTANCE_UID))
            .filter(|uid| !uid.is_empty()),
    })
}

/// What the RT bundle tree shows inside a plan (plan-72): its fraction
/// groups, dose references and beams.
///
/// Reads only what sorts before (300C,0061), so the sweep's partial plan read
/// (`TAG_STOP_RTPLAN`) gives the same detail as the full object. The dose
/// references come from [`parse_dose_reference_overview`], the parser the
/// DoseReference viewer uses. The beams are read here rather than through
/// [`parse_rtplan`]: the tree wants every beam as written — setup beams and
/// beams without control points included — and none of the MLC geometry,
/// whose parsing (and its warnings) would run for every plan in scope.
pub(super) fn plan_detail(obj: &InMemDicomObject) -> RtPlanDetail {
    let dose_refs = parse_dose_reference_overview(obj)
        .map(|o| o.references.iter().map(DoseRefSummary::from).collect())
        .unwrap_or_default();

    // Beam number → (meterset, Gy per fraction), first group that names it.
    let mut fraction_groups = Vec::new();
    let mut beam_use: HashMap<i32, (Option<f32>, Option<f32>)> = HashMap::new();
    for fg in first_sequence(obj, &[TAG_FRACTION_GROUP_SEQ]).unwrap_or_default() {
        let mut beam_numbers = Vec::new();
        for rb in first_sequence(fg, &[TAG_REFERENCED_BEAM_SEQ]).unwrap_or_default() {
            let Some(n) = item_i32(rb, TAG_REFERENCED_BEAM_NUMBER) else {
                continue;
            };
            beam_numbers.push(n);
            beam_use
                .entry(n)
                .or_insert((item_f32(rb, TAG_BEAM_METERSET), item_f32(rb, TAG_BEAM_DOSE)));
        }
        fraction_groups.push(FractionGroupSummary {
            number: item_i32(fg, TAG_FRACTION_GROUP_NUMBER).unwrap_or_default(),
            fractions_planned: item_i32(fg, TAG_NUMBER_OF_FRACTIONS_PLANNED),
            beam_numbers,
        });
    }

    let is_ion = first_sequence(obj, &[TAG_BEAM_SEQ]).is_none()
        && first_sequence(obj, &[TAG_ION_BEAM_SEQ]).is_some();
    let beam_items = first_sequence(obj, &BEAM_SEQS);
    let beams = beam_items
        .unwrap_or_default()
        .iter()
        .map(|beam| {
            let number = item_i32(beam, TAG_BEAM_NUMBER).unwrap_or_default();
            let cps = first_sequence(beam, &CONTROL_POINT_SEQS).unwrap_or_default();
            let first = cps.first();
            let at_first = |tag| first.and_then(|cp| item_f32(cp, tag));
            // Later control points state only what changes, so the gantry at
            // the end is the last one stated.
            let gantry_end = cps
                .iter()
                .rev()
                .find_map(|cp| item_f32(cp, TAG_GANTRY_ANGLE));
            let (meterset, beam_dose_gy) = beam_use.get(&number).copied().unwrap_or_default();
            BeamSummary {
                number,
                name: item_str(beam, TAG_BEAM_NAME),
                description: item_str(beam, TAG_BEAM_DESCRIPTION),
                delivery_type: item_str(beam, TAG_TREATMENT_DELIVERY_TYPE),
                beam_type: item_str(beam, TAG_BEAM_TYPE),
                radiation_type: item_str(beam, TAG_RADIATION_TYPE),
                energy: cps
                    .iter()
                    .find_map(|cp| item_f32(cp, TAG_NOMINAL_BEAM_ENERGY)),
                machine: item_str(beam, TAG_TREATMENT_MACHINE_NAME),
                gantry_start_deg: at_first(TAG_GANTRY_ANGLE),
                gantry_end_deg: gantry_end,
                rotation: first
                    .map(|cp| item_str(cp, TAG_GANTRY_ROTATION_DIRECTION))
                    .unwrap_or_default(),
                collimator_deg: at_first(TAG_BEAM_LIMITING_DEVICE_ANGLE),
                couch_deg: at_first(TAG_PATIENT_SUPPORT_ANGLE),
                control_points: cps.len(),
                meterset,
                meterset_unit: item_str(beam, TAG_PRIMARY_DOSIMETER_UNIT),
                beam_dose_gy,
            }
        })
        .collect();

    RtPlanDetail {
        description: prim_str(obj, TAG_RT_PLAN_DESCRIPTION),
        fraction_groups,
        dose_refs,
        beams,
        is_ion,
        has_beam_sequence: beam_items.is_some(),
    }
}

/// Every image a beam of the plan names in its Referenced Reference Image
/// Sequence (300C,0042), across Beam Sequence (300A,00B0) and Ion Beam Sequence
/// (300A,03A2), in plan order and each SOP UID once. Setup beams included:
/// their DRRs are the ones a setup check wants.
///
/// This is the only plan → image link a bundle uses. RT Images that only
/// point back at the plan (portal images) are deliberately not followed.
/// Read from the full plan the viewer loads anyway, so the RT bundle sweep
/// never needs the beams (plan-57 §7).
pub(super) fn plan_image_refs(obj: &InMemDicomObject) -> Vec<RtPlanImageRef> {
    let mut refs: Vec<RtPlanImageRef> = Vec::new();
    for beam in BEAM_SEQS
        .iter()
        .filter_map(|&tag| first_sequence(obj, &[tag]))
        .flatten()
    {
        let Some(images) = first_sequence(beam, &[TAG_REF_REFERENCE_IMAGE_SEQ]) else {
            continue;
        };
        let Some(beam_number) = item_i32(beam, TAG_BEAM_NUMBER) else {
            log::warn!("[rtplan] beam with reference images but no usable Beam Number; skipped");
            continue;
        };
        for image in images {
            let sop_uid = item_str(image, TAG_REFERENCED_SOP_INSTANCE_UID);
            if sop_uid.is_empty() || refs.iter().any(|r| r.sop_uid == sop_uid) {
                continue;
            }
            refs.push(RtPlanImageRef {
                beam_number,
                sop_uid,
                sop_class_uid: item_str(image, TAG_REFERENCED_SOP_CLASS_UID),
            });
        }
    }
    refs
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

/// Dose references that prescribe a dose to a target volume: Dose Reference
/// Type TARGET, Structure Type VOLUME, with both a Referenced ROI Number and a
/// Target Prescription Dose. Anything short of that cannot feed a conformity
/// index and is skipped with a debug line saying why.
fn parse_prescription_targets(obj: &DefaultDicomObject) -> Vec<RtPrescriptionTarget> {
    let Some(overview) = parse_dose_reference_overview(obj) else {
        return Vec::new();
    };

    let mut targets = Vec::new();
    for entry in &overview.references {
        if entry.ref_type != "TARGET" || entry.structure_type != "VOLUME" {
            continue;
        }
        let (Some(roi_number), Some(dose)) =
            (entry.referenced_roi_number, entry.target_prescription_dose)
        else {
            debug!(
                "dose reference {} is a TARGET VOLUME without {}; no conformity metrics",
                entry.number,
                if entry.referenced_roi_number.is_none() {
                    "a Referenced ROI Number (3006,0084)"
                } else {
                    "a Target Prescription Dose (300A,0026)"
                }
            );
            continue;
        };
        if !dose.is_finite() || dose <= 0.0 {
            debug!(
                "dose reference {}: Target Prescription Dose {dose} is not a positive dose",
                entry.number
            );
            continue;
        }
        targets.push(RtPrescriptionTarget {
            number: entry.number,
            description: entry.description.clone(),
            roi_number,
            prescription_dose_gy: dose,
        });
    }
    targets
}

/// What one entry of an enhanced device definition drives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeviceRole {
    /// An MLC layer, by its index into [`RtMlcDefinition::layers`].
    Mlc(usize),
    JawX,
    JawY,
}

/// How a control point's leaf and jaw positions are addressed.
enum MlcSource {
    /// Classic BeamLimitingDevicePositionSequence, keyed by
    /// RTBeamLimitingDeviceType. Empty for a beam with no MLC at all.
    Classic { by_type: HashMap<String, usize> },
    /// EnhancedRTBeamLimitingOpeningSequence, keyed by ReferencedDeviceIndex.
    Enhanced { by_index: HashMap<i32, DeviceRole> },
}

fn parse_beam(obj: &InMemDicomObject) -> Option<RtPlanBeam> {
    let beam_name = item_str(obj, TAG_BEAM_NAME);

    // The flag is a claim; the data is the evidence. When it says YES but the
    // enhanced sequence is absent or unusable we fall back to the classic route.
    let claims_enhanced = item_str(obj, TAG_ENHANCED_BLD_FLAG).eq_ignore_ascii_case("YES");
    let enhanced = claims_enhanced
        .then(|| parse_enhanced_mlc(obj, &beam_name))
        .flatten();
    if claims_enhanced && enhanced.is_none() {
        log::warn!(
            "[rtplan] beam '{beam_name}': EnhancedRTBeamLimitingDeviceDefinitionFlag \
             (3008,00A3) is YES but (3008,00A1) is absent or unusable; \
             falling back to BeamLimitingDeviceSequence"
        );
    }
    let classic = parse_classic_mlc(obj, &beam_name);

    let (mlc_definition, source) = match enhanced {
        Some((def, by_index)) => (Some(def), MlcSource::Enhanced { by_index }),
        None => match classic.clone() {
            Some((def, by_type)) => (Some(def), MlcSource::Classic { by_type }),
            None => (
                None,
                MlcSource::Classic {
                    by_type: HashMap::new(),
                },
            ),
        },
    };

    let n_layers = mlc_definition.as_ref().map_or(0, |m| m.layers.len());
    let control_points = parse_control_points(obj, &source, n_layers, &beam_name);
    if control_points.is_empty() {
        return None;
    }

    // A plan carrying both encodings is a QA finding either way: they must agree.
    if let (MlcSource::Enhanced { .. }, Some((classic_def, by_type))) = (&source, classic) {
        let other = parse_control_points(
            obj,
            &MlcSource::Classic { by_type },
            classic_def.layers.len(),
            &beam_name,
        );
        cross_check_encodings(
            &beam_name,
            mlc_definition.as_ref(),
            &control_points,
            &classic_def,
            &other,
        );
    }

    Some(RtPlanBeam {
        number: item_i32(obj, TAG_BEAM_NUMBER).unwrap_or_default(),
        source_axis_distance_mm: source_axis_distance(obj, &beam_name),
        primary_dosimeter_unit: primary_dosimeter_unit(obj, &beam_name),
        name: beam_name,
        description: item_str(obj, TAG_BEAM_DESCRIPTION),
        treatment_machine_name: item_str(obj, TAG_TREATMENT_MACHINE_NAME),
        beam_type: item_str(obj, TAG_BEAM_TYPE),
        treatment_delivery_type: item_str(obj, TAG_TREATMENT_DELIVERY_TYPE),
        mlc: mlc_definition,
        control_points,
        final_cumulative_meterset_weight: item_f32(obj, TAG_FINAL_CUMULATIVE_METERSET_WEIGHT),
        // Filled in by `attach_fraction_group_data`: these live in the fraction
        // group, not on the beam.
        beam_meterset: None,
        beam_dose_gy: None,
        fractions: None,
        // Filled in by `attach_patient_positions`, from the patient setup this
        // beam references.
        patient_position: None,
    })
}

/// Walks ControlPointSequence, resolving the geometry that is carried forward
/// from one control point to the next.
///
/// Split out from [`parse_beam`] so the same walk serves both encodings and can
/// be run twice on a plan that carries both, for the cross-check.
fn parse_control_points(
    obj: &InMemDicomObject,
    source: &MlcSource,
    n_layers: usize,
    beam_name: &str,
) -> Vec<RtControlPoint> {
    let mut state = ControlPointState {
        mlc_leaf_positions_mm: vec![None; n_layers],
        ..Default::default()
    };
    let mut control_points = Vec::new();
    let mut dropped_devices = 0usize;

    for item in first_sequence(obj, &CONTROL_POINT_SEQS).unwrap_or_default() {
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

        match source {
            MlcSource::Classic { by_type } => {
                if let Ok(pos_elem) = item.element(TAG_BEAM_LIMITING_DEVICE_POSITION_SEQ)
                    && let DicomValue::Sequence(pos_seq) = pos_elem.value()
                {
                    for pos_item in pos_seq.items() {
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
                                // An item whose type matches no declared layer is
                                // dropped: before plan-28 it would overwrite a good
                                // layer's positions, which is the bug this fixes.
                                match by_type.get(&device_type) {
                                    Some(&l) if l < n_layers => {
                                        state.mlc_leaf_positions_mm[l] = Some(positions);
                                    }
                                    _ => dropped_devices += 1,
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            MlcSource::Enhanced { by_index } => {
                if let Ok(open_elem) = item.element(TAG_ENHANCED_BLD_OPENING_SEQ)
                    && let DicomValue::Sequence(open_seq) = open_elem.value()
                {
                    for open in open_seq.items() {
                        let positions = item_float_values(open, TAG_PARALLEL_DELIMITER_POSITIONS);
                        if positions.is_empty() {
                            continue;
                        }
                        let role = item_i32(open, TAG_REFERENCED_DEVICE_INDEX)
                            .and_then(|i| by_index.get(&i).copied());
                        match role {
                            Some(DeviceRole::Mlc(l)) if l < n_layers => {
                                state.mlc_leaf_positions_mm[l] = Some(positions);
                            }
                            Some(DeviceRole::JawX) if positions.len() >= 2 => {
                                state.jaws_x_mm = Some(sorted_pair(positions[0], positions[1]));
                            }
                            Some(DeviceRole::JawY) if positions.len() >= 2 => {
                                state.jaws_y_mm = Some(sorted_pair(positions[0], positions[1]));
                            }
                            // A dangling ReferencedDeviceIndex must not displace a
                            // good layer, so it is dropped rather than guessed at.
                            _ => dropped_devices += 1,
                        }
                    }
                }
            }
        }

        // Unlike the geometry above, the cumulative weights are not carried
        // forward from the previous control point: they are required on every
        // control point of a beam that has them, and inheriting a stale value
        // would fabricate a zero-meterset segment.
        control_points.push(RtControlPoint {
            index: item_i32(item, TAG_CONTROL_POINT_INDEX).unwrap_or(control_points.len() as i32)
                as usize,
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

    if dropped_devices > 0 {
        debug!(
            "[rtplan] beam '{beam_name}': dropped {dropped_devices} beam-limiting-device \
             position item(s) that resolve to no declared device"
        );
    }
    control_points
}

/// Splits an `MLC*` device type into its travel axis and its layer suffix:
/// `MLCX` → `('X', None)`, `MLCX2` → `('X', Some(2))`.
///
/// A suffixed type is a vendor extension of an Enumerated Value — formally
/// illegal, harmless in practice (a reader that does not know the value simply
/// fails to match it) and widely deployed, so it must be read.
fn split_mlc_type(device_type: &str) -> Option<(char, Option<u32>)> {
    let t = device_type.trim().to_ascii_uppercase();
    let rest = t.strip_prefix("MLC")?;
    let mut chars = rest.chars();
    let axis = chars.next()?;
    if axis != 'X' && axis != 'Y' {
        return None;
    }
    let suffix = chars.as_str();
    if suffix.is_empty() {
        return Some((axis, None));
    }
    suffix.parse::<u32>().ok().map(|n| (axis, Some(n)))
}

/// Every `MLC*` device in BeamLimitingDeviceSequence (300A,00B6), as an ordered
/// layer list plus the device-type → layer index map the control points join on.
///
/// Unlike the pre-plan-28 reader this does not stop at the first MLC: a
/// dual-layer machine writes two (`MLCX1` and `MLCX2`), and taking one device's
/// boundaries with the other's positions silently misdraws the aperture.
fn parse_classic_mlc(
    obj: &InMemDicomObject,
    beam_name: &str,
) -> Option<(RtMlcDefinition, HashMap<String, usize>)> {
    let items = first_sequence(obj, &BEAM_LIMITING_DEVICE_SEQS)?;

    // (axis, suffix, device type, boundaries)
    let mut found: Vec<(char, Option<u32>, String, Vec<f32>)> = Vec::new();
    for item in items {
        let device_type = item_str(item, TAG_RT_BEAM_LIMITING_DEVICE_TYPE);
        let Some((axis, suffix)) = split_mlc_type(&device_type) else {
            continue;
        };
        let boundaries = item_float_values(item, TAG_LEAF_POSITION_BOUNDARIES);
        let pair_count = item_i32(item, TAG_NUMBER_OF_LEAF_JAW_PAIRS).unwrap_or_default();
        if boundaries.is_empty() || boundaries.len() <= pair_count as usize {
            continue;
        }
        if found.iter().any(|f| f.2 == device_type) {
            log::warn!(
                "[rtplan] beam '{beam_name}': BeamLimitingDeviceSequence declares \
                 '{device_type}' twice; keeping the first"
            );
            continue;
        }
        found.push((axis, suffix, device_type, boundaries));
    }
    if found.is_empty() {
        return None;
    }

    // Ordered by the numeric suffix for a stable layer index. The suffix is an
    // *index*, not a physical order: this encoding carries no device distances,
    // so nothing here may be labelled proximal or distal.
    found.sort_by_key(|f| f.1.unwrap_or(0));

    let layered = found.len() > 1 || found[0].1.is_some();
    if found.len() > 1 {
        let mixed_axes = found.iter().any(|f| f.0 != found[0].0);
        let stray = found.iter().any(|f| f.1.is_none());
        if mixed_axes || stray {
            log::warn!(
                "[rtplan] beam '{beam_name}': inconsistent MLC device types {:?}; \
                 keeping every layer in suffix order and guessing nothing further",
                found.iter().map(|f| f.2.as_str()).collect::<Vec<_>>()
            );
        }
    } else if found[0].1.is_some() {
        log::warn!(
            "[rtplan] beam '{beam_name}': '{}' carries a layer suffix but has no \
             partner device; read as a single layer",
            found[0].2
        );
    }

    let encoding = if layered {
        MlcEncoding::VendorLayered
    } else {
        MlcEncoding::Enumerated
    };
    if layered {
        log::info!(
            "[rtplan] beam '{beam_name}': non-standard RTBeamLimitingDeviceType \
             value(s) {:?} accepted as a {}-layer MLC",
            found.iter().map(|f| f.2.as_str()).collect::<Vec<_>>(),
            found.len()
        );
    }
    debug!(
        "[rtplan] beam '{beam_name}': MLC layers {:?}",
        found
            .iter()
            .map(|f| format!("{} ({} boundaries)", f.2, f.3.len()))
            .collect::<Vec<_>>()
    );

    let mut by_type = HashMap::new();
    let layers: Vec<RtMlcLayer> = found
        .into_iter()
        .enumerate()
        .map(|(l, (axis, suffix, device_type, boundaries))| {
            by_type.insert(device_type.clone(), l);
            RtMlcLayer {
                label: match suffix {
                    Some(n) => format!("{axis}{n}"),
                    None => axis.to_string(),
                },
                device_type,
                leaf_boundaries_mm: boundaries,
                travel_angle_deg: if axis == 'Y' { 90.0 } else { 0.0 },
                // The vendor encoding carries no distances at all.
                proximal_distance_mm: None,
            }
        })
        .collect();

    Some((RtMlcDefinition { layers, encoding }, by_type))
}

/// The Enhanced RT Beam Limiting Device module: the layer list plus the
/// DeviceIndex → role map the per-control-point openings join on.
///
/// Values here need no conversion — the boundaries and positions are already
/// isocentre-projected and bank-major, exactly as the classic encoding writes
/// them, so they drop straight into the same representation.
fn parse_enhanced_mlc(
    obj: &InMemDicomObject,
    beam_name: &str,
) -> Option<(RtMlcDefinition, HashMap<i32, DeviceRole>)> {
    let elem = obj.element(TAG_ENHANCED_BLD_SEQ).ok()?;
    let DicomValue::Sequence(seq) = elem.value() else {
        return None;
    };

    let mut jaws: Vec<(i32, DeviceRole)> = Vec::new();
    // (device index, layer) before ordering.
    let mut mlc: Vec<(i32, RtMlcLayer)> = Vec::new();

    for item in seq.items() {
        let Some(device_index) = item_i32(item, TAG_DEVICE_INDEX) else {
            debug!("[rtplan] beam '{beam_name}': enhanced device without (3010,0039); skipped");
            continue;
        };
        let label = item_str(item, TAG_DEVICE_LABEL);
        let code = device_type_code(item);
        let angle = item_f32(item, TAG_BEAM_MODIFIER_ORIENTATION_ANGLE).unwrap_or(0.0);
        let delimiter = first_sequence_item(item, TAG_PARALLEL_DELIMITER_DEVICE_SEQ);

        let is_mlc = match code.as_deref() {
            Some(CODE_LEAF_PAIRS) => true,
            Some(CODE_JAW_PAIR) => false,
            other => {
                let guess = delimiter.is_some();
                debug!(
                    "[rtplan] beam '{beam_name}': device {device_index} has \
                     DeviceTypeCodeSequence {other:?}; classified as {} from the \
                     presence of (300A,0647)",
                    if guess { "an MLC" } else { "a jaw" }
                );
                guess
            }
        };

        if !is_mlc {
            // A jaw we cannot place on an axis is dropped rather than guessed at.
            match angle.rem_euclid(180.0) {
                a if !(1.0..=179.0).contains(&a) => jaws.push((device_index, DeviceRole::JawX)),
                a if (a - 90.0).abs() < 1.0 => jaws.push((device_index, DeviceRole::JawY)),
                _ => log::warn!(
                    "[rtplan] beam '{beam_name}': jaw device {device_index} \
                     ('{label}') has BeamModifierOrientationAngle {angle}°, which \
                     lies on neither axis; dropped"
                ),
            }
            continue;
        }

        let Some(delimiter) = delimiter else {
            log::warn!(
                "[rtplan] beam '{beam_name}': MLC device {device_index} ('{label}') \
                 carries no ParallelRTBeamDelimiterDeviceSequence (300A,0647); dropped"
            );
            continue;
        };
        let mode = item_str(&delimiter, TAG_PARALLEL_DELIMITER_OPENING_MODE);
        if !mode.is_empty() && !mode.eq_ignore_ascii_case("VARIABLE") {
            log::warn!(
                "[rtplan] beam '{beam_name}': MLC device {device_index} ('{label}') \
                 has ParallelRTBeamDelimiterOpeningMode '{mode}'; only VARIABLE is \
                 read, so the layer is dropped rather than misread"
            );
            continue;
        }
        let boundaries = item_float_values(&delimiter, TAG_PARALLEL_DELIMITER_BOUNDARIES);
        if boundaries.len() < 2 {
            log::warn!(
                "[rtplan] beam '{beam_name}': MLC device {device_index} ('{label}') \
                 carries {} leaf boundaries; dropped",
                boundaries.len()
            );
            continue;
        }

        let axis = if (angle.rem_euclid(180.0) - 90.0).abs() < 45.0 {
            'Y'
        } else {
            'X'
        };
        mlc.push((
            device_index,
            RtMlcLayer {
                device_type: if label.is_empty() {
                    format!("MLC{axis}")
                } else {
                    label.clone()
                },
                label: if label.is_empty() {
                    axis.to_string()
                } else {
                    label.trim_start_matches("MLC").to_owned()
                },
                leaf_boundaries_mm: boundaries,
                travel_angle_deg: angle,
                proximal_distance_mm: item_f32(item, TAG_BLD_PROXIMAL_DISTANCE),
            },
        ));
    }

    if mlc.is_empty() {
        return None;
    }

    // Ordered proximal → distal where the distances say so, sequence order
    // otherwise. `sort_by` is stable, so equal or absent distances keep it.
    mlc.sort_by(
        |a, b| match (a.1.proximal_distance_mm, b.1.proximal_distance_mm) {
            (Some(x), Some(y)) => x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal),
            _ => std::cmp::Ordering::Equal,
        },
    );

    debug!(
        "[rtplan] beam '{beam_name}': enhanced MLC layers {:?}",
        mlc.iter()
            .map(|(i, l)| format!(
                "#{i} '{}' ({} boundaries, {}°, proximal {:?} mm)",
                l.label,
                l.leaf_boundaries_mm.len(),
                l.travel_angle_deg,
                l.proximal_distance_mm
            ))
            .collect::<Vec<_>>()
    );

    let mut by_index: HashMap<i32, DeviceRole> = jaws.into_iter().collect();
    let mut layers = Vec::with_capacity(mlc.len());
    for (l, (device_index, layer)) in mlc.into_iter().enumerate() {
        by_index.insert(device_index, DeviceRole::Mlc(l));
        layers.push(layer);
    }

    Some((
        RtMlcDefinition {
            layers,
            encoding: MlcEncoding::Enhanced,
        },
        by_index,
    ))
}

/// Code Value (0008,0100) of the first DeviceTypeCodeSequence (3010,002E) item.
fn device_type_code(item: &InMemDicomObject) -> Option<String> {
    let code = first_sequence_item(item, TAG_DEVICE_TYPE_CODE_SEQ)?;
    let v = item_str(&code, TAG_CODE_VALUE);
    (!v.is_empty()).then_some(v)
}

/// Items of the first of `tags` that is present as a sequence — how the photon
/// and ion spellings of a beam-level sequence are read alike (see
/// [`BEAM_SEQS`]). `None` when none of them is present.
fn first_sequence<'a>(obj: &'a InMemDicomObject, tags: &[Tag]) -> Option<&'a [InMemDicomObject]> {
    tags.iter()
        .find_map(|&tag| match obj.element_opt(tag).ok().flatten()?.value() {
            DicomValue::Sequence(seq) => Some(seq.items()),
            _ => None,
        })
}

/// SourceAxisDistance (300A,00B4) of a photon beam, or the mean of an ion
/// beam's VirtualSourceAxisDistances (300A,030A).
///
/// The viewer projects every beam from a single point source; an ion beam's
/// two virtual sources (one per scanning magnet) are typically within a few
/// percent of each other, so their mean is the honest single-point reading.
fn source_axis_distance(obj: &InMemDicomObject, beam_name: &str) -> Option<f32> {
    if let Some(sad) = item_f32(obj, TAG_SOURCE_AXIS_DISTANCE) {
        return Some(sad);
    }
    let virtual_sads = item_float_values(obj, TAG_VIRTUAL_SOURCE_AXIS_DISTANCES);
    if virtual_sads.is_empty() {
        return None;
    }
    let mean = virtual_sads.iter().sum::<f32>() / virtual_sads.len() as f32;
    debug!(
        "[rtplan] beam '{beam_name}': VirtualSourceAxisDistances {virtual_sads:?} mm; \
         projecting from their mean, {mean} mm"
    );
    Some(mean)
}

/// PrimaryDosimeterUnit (300A,00B3). Optional in an RT Plan, where MU is what
/// every consumer assumed before it was read; required in an RT Ion Plan, where
/// it may be `NP`. An unknown value is `None`, so the meterset stays relative
/// instead of being labelled with a unit it is not in.
fn primary_dosimeter_unit(obj: &InMemDicomObject, beam_name: &str) -> Option<DosimeterUnit> {
    let raw = item_str(obj, TAG_PRIMARY_DOSIMETER_UNIT);
    if raw.is_empty() {
        return Some(DosimeterUnit::Mu);
    }
    let unit = DosimeterUnit::parse(&raw);
    if unit.is_none() {
        log::warn!(
            "[rtplan] beam '{beam_name}': PrimaryDosimeterUnit (300A,00B3) is '{raw}', \
             not MU, NP or MINUTE; its meterset is shown as a fraction of the beam"
        );
    }
    unit
}

fn first_sequence_item(obj: &InMemDicomObject, tag: Tag) -> Option<InMemDicomObject> {
    let elem = obj.element_opt(tag).ok().flatten()?;
    let DicomValue::Sequence(seq) = elem.value() else {
        return None;
    };
    seq.items().first().cloned()
}

/// Compares the two encodings of the same beam when a plan carries both.
///
/// For a QA browser a mismatch is a finding, not noise — but it is only ever a
/// warning: the authoritative (enhanced) reading is what gets displayed either
/// way, so a disagreement can never change what is on screen.
fn cross_check_encodings(
    beam_name: &str,
    enhanced_def: Option<&RtMlcDefinition>,
    enhanced_cps: &[RtControlPoint],
    classic_def: &RtMlcDefinition,
    classic_cps: &[RtControlPoint],
) {
    let Some(enhanced_def) = enhanced_def else {
        return;
    };
    if enhanced_def.layers.len() != classic_def.layers.len() {
        log::warn!(
            "[rtplan] beam '{beam_name}': the enhanced encoding declares {} MLC \
             layer(s) and the classic one {}; showing the enhanced reading",
            enhanced_def.layers.len(),
            classic_def.layers.len()
        );
        return;
    }

    let mut worst = 0.0_f32;
    let mut where_: Option<(usize, usize, usize)> = None;
    let note = |v: f32, l: usize, cp: usize, i: usize, worst: &mut f32, w: &mut Option<_>| {
        if v > *worst {
            *worst = v;
            *w = Some((l, cp, i));
        }
    };

    for (l, (a, b)) in enhanced_def
        .layers
        .iter()
        .zip(&classic_def.layers)
        .enumerate()
    {
        for (i, (&x, &y)) in a
            .leaf_boundaries_mm
            .iter()
            .zip(&b.leaf_boundaries_mm)
            .enumerate()
        {
            note((x - y).abs(), l, usize::MAX, i, &mut worst, &mut where_);
        }
    }
    for (cp, (a, b)) in enhanced_cps.iter().zip(classic_cps).enumerate() {
        for l in 0..enhanced_def.layers.len() {
            let (Some(x), Some(y)) = (a.mlc_positions(l), b.mlc_positions(l)) else {
                continue;
            };
            for (i, (&p, &q)) in x.iter().zip(y).enumerate() {
                note((p - q).abs(), l, cp, i, &mut worst, &mut where_);
            }
        }
    }

    if worst > crate::model::LEAF_MOVE_EPS_MM
        && let Some((l, cp, i)) = where_
    {
        let at = if cp == usize::MAX {
            format!("leaf boundary {i}")
        } else {
            format!("control point {cp}, leaf position {i}")
        };
        log::warn!(
            "[rtplan] beam '{beam_name}': the enhanced and classic MLC encodings \
             disagree by up to {worst:.2} mm (layer {l}, {at}); showing the \
             enhanced reading"
        );
    }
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

    /// BeamMeterset (in the beam's PrimaryDosimeterUnit), BeamDose (Gy per
    /// fraction), NumberOfFractionsPlanned.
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

/// Attach each beam's PatientPosition, in two hops: the beam references a
/// patient setup (300C,006A), and the setup states the position (0018,5100).
///
/// Everything about it degrades. A plan carrying **exactly one** setup hands it
/// to every beam whether or not the reference is present or resolves — a single
/// setup cannot mean anything else, and a dangling reference is common enough
/// that refusing it would leave FFS plans reading as HFS, which is the very bug
/// this exists to stop. A plan with several setups and no usable reference
/// leaves the beam at `None` and says so, because guessing between two
/// positions is a coin toss on the patient's left and right.
fn attach_patient_positions(obj: &DefaultDicomObject, beams: &mut [RtPlanBeam]) {
    let mut by_setup: HashMap<i32, PatientPosition> = HashMap::new();
    if let Ok(elem) = obj.element(TAG_PATIENT_SETUP_SEQ)
        && let DicomValue::Sequence(seq) = elem.value()
    {
        for item in seq.items() {
            let Some(number) = item_i32(item, TAG_PATIENT_SETUP_NUMBER) else {
                continue;
            };
            let raw = item_str(item, TAG_PATIENT_POSITION);
            match PatientPosition::parse(&raw) {
                Some(position) => {
                    by_setup.insert(number, position);
                }
                None => log::warn!(
                    "[rtplan] patient setup {number}: PatientPosition (0018,5100) is '{raw}', \
                     not one of the eight defined values; beam geometry falls back to the \
                     image series"
                ),
            }
        }
    }
    if by_setup.is_empty() {
        debug!(
            "[rtplan] no usable PatientSetupSequence (300A,0180); beam geometry falls back to \
             the image series' PatientPosition"
        );
        return;
    }

    // The sole setup, when there is only one — the fallback for beams whose
    // reference is missing or dangling.
    let sole = (by_setup.len() == 1).then(|| *by_setup.values().next().expect("len == 1"));

    // Beam number → referenced setup number. Read from the sequence rather than
    // carried on `RtPlanBeam`, which has no business holding a parse-time
    // cross-reference. Paired by BeamNumber, not by position: `parse_beam`
    // drops beams with no control points, so the indices do not line up.
    let mut referenced: HashMap<i32, i32> = HashMap::new();
    for item in first_sequence(obj, &BEAM_SEQS).unwrap_or_default() {
        if let (Some(beam_number), Some(setup_number)) = (
            item_i32(item, TAG_BEAM_NUMBER),
            item_i32(item, TAG_REFERENCED_PATIENT_SETUP_NUMBER),
        ) {
            referenced.insert(beam_number, setup_number);
        }
    }

    for beam in beams {
        let position = referenced
            .get(&beam.number)
            .and_then(|setup| by_setup.get(setup).copied())
            .or(sole);
        match position {
            Some(position) => beam.patient_position = Some(position),
            None => log::warn!(
                "[rtplan] beam '{}' references patient setup {:?}, which the plan's \
                 {} setups do not define; beam geometry falls back to the image series",
                beam.name,
                referenced.get(&beam.number),
                by_setup.len()
            ),
        }
    }
}

fn prim_str(obj: &InMemDicomObject, tag: Tag) -> String {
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

/// A multi-valued numeric attribute, whatever VR carries it.
///
/// The classic RT attributes are string-valued — `LeafPositionBoundaries` and
/// `LeafJawPositions` are both DS — but the second-generation ones are binary:
/// `ParallelRTBeamDelimiterBoundaries` and `ParallelRTBeamDelimiterPositions`
/// are **FD**. Reading only the string form silently yields an empty vector for
/// the enhanced encoding, which reads downstream as "this device has no leaves".
fn item_float_values(obj: &InMemDicomObject, tag: Tag) -> Vec<f32> {
    let Some(elem) = obj.element_opt(tag).ok().flatten() else {
        return Vec::new();
    };
    if let Ok(values) = elem.strings() {
        return values
            .iter()
            .filter_map(|s| s.trim().parse::<f32>().ok())
            .collect();
    }
    elem.to_multi_float32().unwrap_or_default()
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

    /// A multi-valued FD element — binary doubles, which is what the
    /// second-generation RT attributes actually carry. Encoding the enhanced
    /// fixtures as DS instead is what let a reader that only handled string VRs
    /// pass its tests and then find no MLC at all in a real file.
    fn fd(tag: Tag, values: &[f64]) -> DataElement<InMemDicomObject> {
        DataElement::new(
            tag,
            VR::FD,
            dicom_core::PrimitiveValue::F64(dicom_core::value::C::from_slice(values)),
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

    /// Only TARGET · VOLUME references with both an ROI and a prescription dose
    /// become prescription targets; everything else stays out.
    #[test]
    fn prescription_targets_need_a_target_volume_roi_and_a_dose() {
        let target =
            |number: &str, structure: &str, ty: &str, roi: Option<&str>, rx: Option<&str>| {
                let mut item = dose_ref(number, structure, "", None);
                item.put(DataElement::new(TAG_DOSE_REFERENCE_TYPE, VR::CS, ty));
                if let Some(roi) = roi {
                    item.put(DataElement::new(TAG_REFERENCED_ROI_NUMBER, VR::IS, roi));
                }
                if let Some(rx) = rx {
                    item.put(ds(TAG_TARGET_PRESCRIPTION_DOSE, &[rx]));
                }
                item
            };
        let obj = as_plan(vec![
            target("1", "VOLUME", "TARGET", Some("3"), Some("60")),
            // Skipped: organ at risk.
            target("2", "VOLUME", "ORGAN_AT_RISK", Some("4"), Some("20")),
            // Skipped: a point, not a volume.
            target("3", "POINT", "TARGET", Some("5"), Some("60")),
            // Skipped: no ROI to evaluate.
            target("4", "VOLUME", "TARGET", None, Some("60")),
            // Skipped: no prescription dose.
            target("5", "VOLUME", "TARGET", Some("6"), None),
            // Skipped: zero is not a prescription.
            target("6", "VOLUME", "TARGET", Some("7"), Some("0")),
            target("7", "VOLUME", "TARGET", Some("8"), Some("48.5")),
        ]);

        let got: Vec<(i32, i32, f32)> = parse_prescription_targets(&obj)
            .iter()
            .map(|t| (t.number, t.roi_number, t.prescription_dose_gy))
            .collect();
        assert_eq!(got, vec![(1, 3, 60.0), (7, 8, 48.5)]);
    }

    /// A plan with dose references but no Beam Sequence (a phantom or QA plan)
    /// still parses: its prescription targets must reach the DVH pane.
    #[test]
    fn a_plan_without_beams_keeps_its_prescription_targets() {
        let mut item = dose_ref("1", "VOLUME", "Sphere", None);
        item.put(DataElement::new(TAG_DOSE_REFERENCE_TYPE, VR::CS, "TARGET"));
        item.put(DataElement::new(TAG_REFERENCED_ROI_NUMBER, VR::IS, "2"));
        item.put(ds(TAG_TARGET_PRESCRIPTION_DOSE, &["1"]));

        let plan = parse_rtplan(&as_plan(vec![item])).expect("a beamless plan is still a plan");
        assert!(plan.beams.is_empty());
        assert_eq!(plan.prescription_targets.len(), 1);
        assert_eq!(plan.prescription_targets[0].roi_number, 2);
    }

    // ── MLC parsing (plan 28) ────────────────────────────────────────────────

    fn seq(tag: Tag, items: Vec<InMemDicomObject>) -> DataElement<InMemDicomObject> {
        DataElement::new(
            tag,
            VR::SQ,
            DicomValue::Sequence(DataSetSequence::from(items)),
        )
    }

    /// A `BeamLimitingDeviceSequence` item declaring an MLC device.
    fn bld_mlc(device_type: &str, boundaries: &[&str]) -> InMemDicomObject {
        InMemDicomObject::from_element_iter(vec![
            DataElement::new(TAG_RT_BEAM_LIMITING_DEVICE_TYPE, VR::CS, device_type),
            DataElement::new(
                TAG_NUMBER_OF_LEAF_JAW_PAIRS,
                VR::IS,
                (boundaries.len() - 1).to_string(),
            ),
            ds(TAG_LEAF_POSITION_BOUNDARIES, boundaries),
        ])
    }

    /// One `BeamLimitingDevicePositionSequence` item.
    fn bld_pos(device_type: &str, positions: &[&str]) -> InMemDicomObject {
        InMemDicomObject::from_element_iter(vec![
            DataElement::new(TAG_RT_BEAM_LIMITING_DEVICE_TYPE, VR::CS, device_type),
            ds(TAG_LEAF_JAW_POSITIONS, positions),
        ])
    }

    /// A control point carrying the given classic device-position items.
    fn classic_cp(index: i32, weight: &str, items: Vec<InMemDicomObject>) -> InMemDicomObject {
        InMemDicomObject::from_element_iter(vec![
            DataElement::new(TAG_CONTROL_POINT_INDEX, VR::IS, index.to_string()),
            ds(TAG_CUMULATIVE_METERSET_WEIGHT, &[weight]),
            seq(TAG_BEAM_LIMITING_DEVICE_POSITION_SEQ, items),
        ])
    }

    /// What a two-pair bank writes: bank A then bank B, as DICOM lays it out.
    const BANK1: [&str; 4] = ["-30", "-20", "30", "20"];
    const BANK2: [&str; 4] = ["-35", "-25", "35", "25"];
    /// The same two banks as FD, for the enhanced fixtures.
    const BANK1_FD: [f64; 4] = [-30.0, -20.0, 30.0, 20.0];
    const BANK2_FD: [f64; 4] = [-35.0, -25.0, 35.0, 25.0];

    /// A dual-layer beam in the vendor encoding: `MLCX1` (2 pairs of 10 mm,
    /// −10…10) stacked with `MLCX2` (2 pairs of 10 mm, −5…15 — offset by half a
    /// leaf, which is the whole point of the geometry).
    fn vendor_dual_beam() -> InMemDicomObject {
        InMemDicomObject::from_element_iter(vec![
            DataElement::new(TAG_BEAM_NUMBER, VR::IS, "1"),
            DataElement::new(TAG_BEAM_NAME, VR::LO, "dual"),
            seq(
                TAG_BEAM_LIMITING_DEVICE_SEQ,
                vec![
                    bld_mlc("MLCX1", &["-10", "0", "10"]),
                    bld_mlc("MLCX2", &["-5", "5", "15"]),
                ],
            ),
            seq(
                TAG_CONTROL_POINT_SEQ,
                vec![
                    classic_cp(
                        0,
                        "0",
                        vec![
                            bld_pos("ASYMX", &["-40", "40"]),
                            bld_pos("ASYMY", &["-20", "20"]),
                            bld_pos("MLCX1", &BANK1),
                            bld_pos("MLCX2", &BANK2),
                        ],
                    ),
                    classic_cp(
                        1,
                        "1",
                        vec![bld_pos("MLCX1", &BANK1), bld_pos("MLCX2", &BANK2)],
                    ),
                ],
            ),
        ])
    }

    #[test]
    fn a_vendor_dual_layer_beam_reads_as_two_layers() {
        let beam = parse_beam(&vendor_dual_beam()).expect("beam");
        let mlc = beam.mlc.as_ref().expect("mlc");

        assert_eq!(mlc.encoding, MlcEncoding::VendorLayered);
        assert!(mlc.is_layered());
        assert_eq!(
            mlc.layers
                .iter()
                .map(|l| (l.device_type.as_str(), l.label.as_str()))
                .collect::<Vec<_>>(),
            vec![("MLCX1", "X1"), ("MLCX2", "X2")]
        );
        // Each layer keeps its *own* boundaries: reading one layer's positions
        // against the other's grid is exactly the bug this replaces.
        assert_eq!(mlc.layers[0].leaf_boundaries_mm, vec![-10.0, 0.0, 10.0]);
        assert_eq!(mlc.layers[1].leaf_boundaries_mm, vec![-5.0, 5.0, 15.0]);
        // This encoding carries no distances, so nothing may claim an order.
        assert!(mlc.layers.iter().all(|l| l.proximal_distance_mm.is_none()));
        assert!(mlc.is_coaxial());

        // …and its own positions, on every control point.
        for cp in &beam.control_points {
            assert_eq!(cp.mlc_positions(0), Some(&[-30.0, -20.0, 30.0, 20.0][..]));
            assert_eq!(cp.mlc_positions(1), Some(&[-35.0, -25.0, 35.0, 25.0][..]));
        }
        // Jaws are still carried forward from the control point that stated them.
        assert_eq!(beam.control_points[1].jaws_x_mm, Some([-40.0, 40.0]));
        assert_eq!(beam.control_points[1].jaws_y_mm, Some([-20.0, 20.0]));
    }

    #[test]
    fn a_two_layer_beam_is_not_readable_as_a_single_layer() {
        // The regression this plan exists for: the definition loop used to stop
        // at the first MLC device and the control-point loop to keep the last,
        // so the two halves of the parse disagreed about which layer they had
        // picked and the aperture came out silently wrong.
        let beam = parse_beam(&vendor_dual_beam()).expect("beam");
        let mlc = beam.mlc.as_ref().expect("mlc");
        assert_eq!(mlc.layers.len(), 2);
        assert_eq!(beam.control_points[0].mlc_leaf_positions_mm.len(), 2);
        assert_ne!(
            beam.control_points[0].mlc_positions(0),
            beam.control_points[0].mlc_positions(1)
        );
    }

    #[test]
    fn a_conventional_beam_still_reads_as_one_enumerated_layer() {
        let beam = InMemDicomObject::from_element_iter(vec![
            DataElement::new(TAG_BEAM_NUMBER, VR::IS, "1"),
            seq(
                TAG_BEAM_LIMITING_DEVICE_SEQ,
                vec![
                    bld_mlc("MLCY", &["-10", "0", "10"]),
                    // A jaw device must not be mistaken for a leaf bank.
                    InMemDicomObject::from_element_iter(vec![DataElement::new(
                        TAG_RT_BEAM_LIMITING_DEVICE_TYPE,
                        VR::CS,
                        "ASYMX",
                    )]),
                ],
            ),
            seq(
                TAG_CONTROL_POINT_SEQ,
                vec![classic_cp(0, "0", vec![bld_pos("MLCY", &BANK1)])],
            ),
        ]);
        let mlc = parse_beam(&beam).expect("beam").mlc.expect("mlc");
        assert_eq!(mlc.encoding, MlcEncoding::Enumerated);
        assert!(!mlc.is_layered());
        assert_eq!(mlc.layer_summary(), "Y");
        // The enumerated type is mapped onto the angle, not the other way round.
        assert_eq!(mlc.layers[0].travel_angle_deg, 90.0);
        assert!(mlc.layers[0].travel_is_y());
    }

    #[test]
    fn a_position_item_matching_no_declared_layer_is_dropped() {
        // A stray device used to overwrite the single position slot and silently
        // displace a good layer.
        let beam = InMemDicomObject::from_element_iter(vec![
            DataElement::new(TAG_BEAM_NUMBER, VR::IS, "1"),
            seq(
                TAG_BEAM_LIMITING_DEVICE_SEQ,
                vec![bld_mlc("MLCX1", &["-10", "0", "10"])],
            ),
            seq(
                TAG_CONTROL_POINT_SEQ,
                vec![classic_cp(
                    0,
                    "0",
                    vec![
                        bld_pos("MLCX1", &BANK1),
                        bld_pos("MLCX9", &["0", "0", "0", "0"]),
                    ],
                )],
            ),
        ]);
        let beam = parse_beam(&beam).expect("beam");
        assert_eq!(beam.mlc.as_ref().unwrap().layers.len(), 1);
        assert_eq!(
            beam.control_points[0].mlc_positions(0),
            Some(&[-30.0, -20.0, 30.0, 20.0][..])
        );
    }

    #[test]
    fn a_beam_without_any_mlc_has_none() {
        let beam = InMemDicomObject::from_element_iter(vec![
            DataElement::new(TAG_BEAM_NUMBER, VR::IS, "1"),
            seq(
                TAG_CONTROL_POINT_SEQ,
                vec![classic_cp(0, "0", vec![bld_pos("ASYMX", &["-40", "40"])])],
            ),
        ]);
        let beam = parse_beam(&beam).expect("beam");
        assert!(beam.mlc.is_none());
        assert!(!beam.control_points[0].has_mlc_positions());
        assert_eq!(beam.moving_leaves(), None);
        assert!(beam.moving_leaves_per_layer().is_empty());
    }

    #[test]
    fn multi_valued_numbers_are_read_from_string_and_binary_vrs_alike() {
        // The classic RT attributes are DS; the second-generation ones are FD.
        // Reading only the string form left every enhanced device with no
        // boundaries and no positions, which the rest of the parser could only
        // read as "this beam has no MLC".
        let obj = InMemDicomObject::from_element_iter(vec![
            ds(TAG_LEAF_POSITION_BOUNDARIES, &["-10", "0", "10"]),
            fd(TAG_PARALLEL_DELIMITER_BOUNDARIES, &[-10.0, 0.0, 10.0]),
            fd(TAG_PARALLEL_DELIMITER_POSITIONS, &[-30.5, 30.5]),
        ]);
        assert_eq!(
            item_float_values(&obj, TAG_LEAF_POSITION_BOUNDARIES),
            vec![-10.0, 0.0, 10.0]
        );
        assert_eq!(
            item_float_values(&obj, TAG_PARALLEL_DELIMITER_BOUNDARIES),
            vec![-10.0, 0.0, 10.0]
        );
        assert_eq!(
            item_float_values(&obj, TAG_PARALLEL_DELIMITER_POSITIONS),
            vec![-30.5, 30.5]
        );
        // An absent attribute is empty, not an error.
        assert!(item_float_values(&obj, TAG_LEAF_JAW_POSITIONS).is_empty());
    }

    // ── RT Ion Plan ──────────────────────────────────────────────────────────

    /// A one-beam RT Ion Plan: Ion Beam / Ion Control Point / Ion Beam Limiting
    /// Device sequences where a photon plan has the classic ones, a pair of
    /// virtual source distances instead of one SAD, and a dose reference the
    /// control points accumulate towards.
    fn ion_plan() -> DefaultDicomObject {
        let ion_cp = |index: i32, weight: &str, coeff: &str| {
            InMemDicomObject::from_element_iter(vec![
                DataElement::new(TAG_CONTROL_POINT_INDEX, VR::IS, index.to_string()),
                ds(TAG_CUMULATIVE_METERSET_WEIGHT, &[weight]),
                ds(TAG_GANTRY_ANGLE, &["90"]),
                seq(
                    TAG_BEAM_LIMITING_DEVICE_POSITION_SEQ,
                    vec![bld_pos("MLCX", &BANK1)],
                ),
                seq(
                    TAG_REFERENCED_DOSE_REFERENCE_SEQ,
                    vec![InMemDicomObject::from_element_iter(vec![
                        DataElement::new(TAG_REFERENCED_DOSE_REFERENCE_NUMBER, VR::IS, "1"),
                        ds(TAG_CUMULATIVE_DOSE_REFERENCE_COEFFICIENT, &[coeff]),
                    ])],
                ),
            ])
        };
        let beam = InMemDicomObject::from_element_iter(vec![
            DataElement::new(TAG_BEAM_NUMBER, VR::IS, "1"),
            DataElement::new(TAG_BEAM_NAME, VR::LO, "G90"),
            DataElement::new(TAG_REFERENCED_PATIENT_SETUP_NUMBER, VR::IS, "1"),
            DataElement::new(TAG_PRIMARY_DOSIMETER_UNIT, VR::CS, "NP"),
            fd(TAG_VIRTUAL_SOURCE_AXIS_DISTANCES, &[2000.0, 2400.0]),
            seq(
                TAG_ION_BEAM_LIMITING_DEVICE_SEQ,
                vec![bld_mlc("MLCX", &["-10", "0", "10"])],
            ),
            seq(
                TAG_ION_CONTROL_POINT_SEQ,
                vec![ion_cp(0, "0", "0"), ion_cp(1, "1", "0.4")],
            ),
        ]);
        let fg = InMemDicomObject::from_element_iter(vec![
            DataElement::new(TAG_FRACTION_GROUP_NUMBER, VR::IS, "1"),
            DataElement::new(TAG_NUMBER_OF_FRACTIONS_PLANNED, VR::IS, "10"),
            seq(
                TAG_REFERENCED_BEAM_SEQ,
                vec![InMemDicomObject::from_element_iter(vec![
                    DataElement::new(TAG_REFERENCED_BEAM_NUMBER, VR::IS, "1"),
                    ds(TAG_BEAM_DOSE, &["2"]),
                    ds(TAG_BEAM_METERSET, &["150"]),
                ])],
            ),
        ]);
        let setup = InMemDicomObject::from_element_iter(vec![
            DataElement::new(TAG_PATIENT_SETUP_NUMBER, VR::IS, "1"),
            DataElement::new(TAG_PATIENT_POSITION, VR::CS, "FFS"),
        ]);
        with_plan_meta(InMemDicomObject::from_element_iter(vec![
            DataElement::new(TAG_RT_PLAN_LABEL, VR::SH, "Proton"),
            seq(
                TAG_DOSE_REFERENCE_SEQ,
                vec![dose_ref("1", "COORDINATES", "Ref", Some(&["0", "0", "0"]))],
            ),
            seq(TAG_FRACTION_GROUP_SEQ, vec![fg]),
            seq(TAG_PATIENT_SETUP_SEQ, vec![setup]),
            seq(TAG_ION_BEAM_SEQ, vec![beam]),
        ]))
    }

    #[test]
    fn an_ion_plan_reads_its_beams_from_the_ion_sequences() {
        let plan = parse_rtplan(&ion_plan()).expect("ion plan");
        assert_eq!(plan.beams.len(), 1);
        let beam = &plan.beams[0];
        assert_eq!(beam.name, "G90");
        assert_eq!(beam.control_points.len(), 2);
        assert_eq!(beam.control_points[1].gantry_angle_deg, 90.0);
        assert_eq!(
            beam.control_points[1].mlc_positions(0),
            Some(&[-30.0, -20.0, 30.0, 20.0][..])
        );
        let mlc = beam
            .mlc
            .as_ref()
            .expect("mlc from IonBeamLimitingDeviceSequence");
        assert_eq!(mlc.layers[0].leaf_boundaries_mm, vec![-10.0, 0.0, 10.0]);
        // The two virtual sources collapse onto their mean.
        assert_eq!(beam.source_axis_distance_mm, Some(2200.0));
        // Fraction scheme and patient setup are shared with the photon IOD.
        assert_eq!(beam.beam_meterset, Some(150.0));
        assert_eq!(beam.primary_dosimeter_unit, Some(DosimeterUnit::Particles));
        assert_eq!(
            beam.segment_meterset().unit,
            crate::model::MetersetUnit::Absolute(DosimeterUnit::Particles)
        );
        assert_eq!(beam.fractions, Some(10));
        assert_eq!(beam.patient_position, PatientPosition::parse("FFS"));
    }

    /// 10 fractions × 2 Gy × the final coefficient 0.4, found on the ion
    /// control points, attributed to the named beam.
    #[test]
    fn an_ion_plan_attributes_dose_through_its_ion_control_points() {
        let overview = parse_dose_reference_overview(&ion_plan()).expect("overview");
        let contributions = &overview.references[0].contributions;
        assert_eq!(contributions.len(), 1);
        assert_eq!(contributions[0].beam_name, "G90");
        assert!((contributions[0].coefficient - 0.4).abs() < 1e-6);
        let dose = overview.references[0].calculated_dose.expect("dose");
        assert!((dose - 8.0).abs() < 1e-4, "expected 8 Gy, got {dose}");
    }

    /// Parses a real dual-layer plan, in either encoding.
    ///
    /// Opt-in and machine-independent per the repo rule: point
    /// `MLC_DUAL_TEST_FILE` at an RT Plan file and this checks that at least one
    /// beam reads as layered with usable positions on every layer. No-ops when
    /// the variable is unset, so the suite stays portable. Synthetic fixtures
    /// cover the encodings themselves — this is the one that would have caught
    /// a fixture written in the wrong VR.
    #[test]
    fn a_real_dual_layer_plan_reads_as_layered() {
        let Ok(path) = std::env::var("MLC_DUAL_TEST_FILE") else {
            return;
        };
        let obj = open_file(&path).unwrap_or_else(|e| panic!("opening {path}: {e}"));
        let plan =
            parse_rtplan(&obj).unwrap_or_else(|| panic!("{path} did not parse as an RT Plan"));

        let mut layered = 0;
        for beam in &plan.beams {
            let Some(mlc) = beam.mlc.as_ref() else {
                println!("beam '{}': no MLC", beam.name);
                continue;
            };
            println!(
                "beam '{}': {:?} {} — {} control points",
                beam.name,
                mlc.encoding,
                mlc.layer_summary(),
                beam.control_points.len()
            );
            for (l, layer) in mlc.layers.iter().enumerate() {
                let with_positions = beam
                    .control_points
                    .iter()
                    .filter(|cp| cp.mlc_positions(l).is_some())
                    .count();
                println!(
                    "  layer {l} '{}' ({}): {} boundaries, proximal {:?} mm, \
                     positions on {with_positions}/{} control points",
                    layer.label,
                    layer.device_type,
                    layer.leaf_boundaries_mm.len(),
                    layer.proximal_distance_mm,
                    beam.control_points.len(),
                );
                assert!(
                    layer.leaf_boundaries_mm.len() >= 2,
                    "layer {l} of beam '{}' has no usable leaf boundaries",
                    beam.name
                );
                assert!(
                    with_positions > 0,
                    "layer {l} of beam '{}' has no leaf positions on any control point",
                    beam.name
                );
            }
            if mlc.is_layered() {
                layered += 1;
            }
        }
        assert!(
            layered > 0,
            "{path} has no beam with more than one MLC layer"
        );
    }

    #[test]
    fn split_mlc_type_reads_the_axis_and_the_suffix() {
        assert_eq!(split_mlc_type("MLCX"), Some(('X', None)));
        assert_eq!(split_mlc_type("MLCY"), Some(('Y', None)));
        assert_eq!(split_mlc_type("MLCX1"), Some(('X', Some(1))));
        assert_eq!(split_mlc_type(" mlcy2 "), Some(('Y', Some(2))));
        // Not an MLC, or not one that can be placed on an axis.
        assert_eq!(split_mlc_type("ASYMX"), None);
        assert_eq!(split_mlc_type("MLCZ"), None);
        assert_eq!(split_mlc_type("MLCX1A"), None);
    }

    // ── Enhanced RT Beam Limiting Device module ──────────────────────────────

    fn code_seq(tag: Tag, value: &str, meaning: &str) -> DataElement<InMemDicomObject> {
        seq(
            tag,
            vec![InMemDicomObject::from_element_iter(vec![
                DataElement::new(TAG_CODE_VALUE, VR::SH, value),
                DataElement::new(TAG_CODING_SCHEME_DESIGNATOR, VR::SH, "DCM"),
                DataElement::new(TAG_CODE_MEANING, VR::LO, meaning),
            ])],
        )
    }

    /// One enhanced MLC device definition, with an explicit opening mode.
    fn enh_mlc_mode(
        index: i32,
        label: &str,
        boundaries: &[f64],
        proximal: f64,
        mode: &str,
    ) -> InMemDicomObject {
        InMemDicomObject::from_element_iter(vec![
            DataElement::new(
                TAG_DEVICE_INDEX,
                VR::US,
                dicom_core::PrimitiveValue::U16(dicom_core::value::C::from_slice(&[index as u16])),
            ),
            DataElement::new(TAG_DEVICE_LABEL, VR::LO, label),
            code_seq(TAG_DEVICE_TYPE_CODE_SEQ, CODE_LEAF_PAIRS, "Leaf Pairs"),
            fd(TAG_BLD_PROXIMAL_DISTANCE, &[proximal]),
            fd(TAG_BEAM_MODIFIER_ORIENTATION_ANGLE, &[0.0]),
            seq(
                TAG_PARALLEL_DELIMITER_DEVICE_SEQ,
                vec![InMemDicomObject::from_element_iter(vec![
                    DataElement::new(TAG_PARALLEL_DELIMITER_OPENING_MODE, VR::CS, mode),
                    fd(TAG_PARALLEL_DELIMITER_BOUNDARIES, boundaries),
                ])],
            ),
        ])
    }

    fn enh_mlc(index: i32, label: &str, boundaries: &[f64], proximal: f64) -> InMemDicomObject {
        enh_mlc_mode(index, label, boundaries, proximal, "VARIABLE")
    }

    /// One enhanced jaw device definition; the orientation angle places it on an
    /// axis, replacing the MLCX/MLCY enumeration.
    fn enh_jaw(index: i32, label: &str, angle: f64) -> InMemDicomObject {
        InMemDicomObject::from_element_iter(vec![
            DataElement::new(
                TAG_DEVICE_INDEX,
                VR::US,
                dicom_core::PrimitiveValue::U16(dicom_core::value::C::from_slice(&[index as u16])),
            ),
            DataElement::new(TAG_DEVICE_LABEL, VR::LO, label),
            code_seq(TAG_DEVICE_TYPE_CODE_SEQ, CODE_JAW_PAIR, "Jaw Pair"),
            fd(TAG_BEAM_MODIFIER_ORIENTATION_ANGLE, &[angle]),
        ])
    }

    /// One `EnhancedRTBeamLimitingOpeningSequence` item.
    fn enh_open(index: i32, positions: &[f64]) -> InMemDicomObject {
        InMemDicomObject::from_element_iter(vec![
            DataElement::new(
                TAG_REFERENCED_DEVICE_INDEX,
                VR::US,
                dicom_core::PrimitiveValue::U16(dicom_core::value::C::from_slice(&[index as u16])),
            ),
            fd(TAG_PARALLEL_DELIMITER_POSITIONS, positions),
        ])
    }

    fn enhanced_cp(index: i32, weight: &str, items: Vec<InMemDicomObject>) -> InMemDicomObject {
        InMemDicomObject::from_element_iter(vec![
            DataElement::new(TAG_CONTROL_POINT_INDEX, VR::IS, index.to_string()),
            ds(TAG_CUMULATIVE_METERSET_WEIGHT, &[weight]),
            seq(TAG_ENHANCED_BLD_OPENING_SEQ, items),
        ])
    }

    /// The same machine as [`vendor_dual_beam`], written the standard way — and
    /// with no classic BeamLimitingDeviceSequence at all, as the reference file
    /// has it, so the parser must build the whole beam from the enhanced module.
    fn enhanced_dual_beam() -> InMemDicomObject {
        InMemDicomObject::from_element_iter(vec![
            DataElement::new(TAG_BEAM_NUMBER, VR::IS, "1"),
            DataElement::new(TAG_BEAM_NAME, VR::LO, "dual"),
            DataElement::new(TAG_ENHANCED_BLD_FLAG, VR::CS, "YES"),
            seq(
                TAG_ENHANCED_BLD_SEQ,
                vec![
                    enh_jaw(1, "X Jaws", 0.0),
                    enh_jaw(2, "Y Jaws", 90.0),
                    // MLCX1 is declared first, but MLCX2 is the *proximal*
                    // device: the suffix runs opposite to the physical order on
                    // the reference machine, so the distance has to win.
                    enh_mlc(3, "MLCX1", &[-10.0, 0.0, 10.0], 399.0),
                    enh_mlc(4, "MLCX2", &[-5.0, 5.0, 15.0], 309.0),
                ],
            ),
            seq(
                TAG_CONTROL_POINT_SEQ,
                vec![
                    enhanced_cp(
                        0,
                        "0",
                        vec![
                            enh_open(1, &[-40.0, 40.0]),
                            enh_open(2, &[-20.0, 20.0]),
                            enh_open(3, &BANK1_FD),
                            enh_open(4, &BANK2_FD),
                        ],
                    ),
                    // Only the moving devices are restated; the jaws carry forward.
                    enhanced_cp(1, "1", vec![enh_open(3, &BANK1_FD), enh_open(4, &BANK2_FD)]),
                ],
            ),
        ])
    }

    #[test]
    fn the_enhanced_encoding_builds_a_beam_on_its_own() {
        let beam = parse_beam(&enhanced_dual_beam()).expect("beam");
        let mlc = beam.mlc.as_ref().expect("mlc");

        assert_eq!(mlc.encoding, MlcEncoding::Enhanced);
        // Ordered proximal → distal by the distance, which puts MLCX2 first —
        // the reverse of both the declaration order and the suffix.
        assert_eq!(
            mlc.layers
                .iter()
                .map(|l| (l.label.as_str(), l.proximal_distance_mm))
                .collect::<Vec<_>>(),
            vec![("X2", Some(309.0)), ("X1", Some(399.0))]
        );
        assert_eq!(mlc.layers[0].leaf_boundaries_mm, vec![-5.0, 5.0, 15.0]);
        assert_eq!(mlc.layers[1].leaf_boundaries_mm, vec![-10.0, 0.0, 10.0]);

        // Positions are bank-major and already isocentre-projected, so they drop
        // straight into the same representation — no reordering, no scaling.
        for cp in &beam.control_points {
            assert_eq!(cp.mlc_positions(0), Some(&[-35.0, -25.0, 35.0, 25.0][..]));
            assert_eq!(cp.mlc_positions(1), Some(&[-30.0, -20.0, 30.0, 20.0][..]));
        }
        // Jaws travel the same path: placed on an axis by orientation angle,
        // stated once and inherited by every later control point.
        assert_eq!(beam.control_points[1].jaws_x_mm, Some([-40.0, 40.0]));
        assert_eq!(beam.control_points[1].jaws_y_mm, Some([-20.0, 20.0]));
    }

    #[test]
    fn the_two_encodings_describe_the_same_machine() {
        // Both fixtures are one geometry written two ways, so — up to the order
        // the enhanced encoding's distances impose — they must parse to the same
        // layer count and the same boundaries.
        let vendor = parse_beam(&vendor_dual_beam()).expect("beam");
        let enhanced = parse_beam(&enhanced_dual_beam()).expect("beam");
        let (a, b) = (vendor.mlc.unwrap(), enhanced.mlc.unwrap());

        assert_eq!(a.layers.len(), b.layers.len());
        let bounds = |d: &RtMlcDefinition| {
            let mut v: Vec<Vec<f32>> = d
                .layers
                .iter()
                .map(|l| l.leaf_boundaries_mm.clone())
                .collect();
            v.sort_by(|x, y| x[0].partial_cmp(&y[0]).unwrap());
            v
        };
        assert_eq!(bounds(&a), bounds(&b));
        assert!(a.is_coaxial() && b.is_coaxial());
    }

    #[test]
    fn a_dangling_referenced_device_index_is_dropped() {
        let beam = InMemDicomObject::from_element_iter(vec![
            DataElement::new(TAG_BEAM_NUMBER, VR::IS, "1"),
            DataElement::new(TAG_ENHANCED_BLD_FLAG, VR::CS, "YES"),
            seq(
                TAG_ENHANCED_BLD_SEQ,
                vec![
                    enh_mlc(3, "MLCX1", &[-10.0, 0.0, 10.0], 399.0),
                    enh_mlc(4, "MLCX2", &[-5.0, 5.0, 15.0], 309.0),
                ],
            ),
            seq(
                TAG_CONTROL_POINT_SEQ,
                vec![enhanced_cp(
                    0,
                    "0",
                    vec![
                        enh_open(3, &BANK1_FD),
                        enh_open(4, &BANK2_FD),
                        // A reference to a device the definition never declared.
                        enh_open(99, &[0.0, 0.0, 0.0, 0.0]),
                    ],
                )],
            ),
        ]);
        let beam = parse_beam(&beam).expect("beam");
        // Layer 0 is MLCX2 (proximal), layer 1 MLCX1 — and neither is displaced.
        assert_eq!(
            beam.control_points[0].mlc_positions(0),
            Some(&[-35.0, -25.0, 35.0, 25.0][..])
        );
        assert_eq!(
            beam.control_points[0].mlc_positions(1),
            Some(&[-30.0, -20.0, 30.0, 20.0][..])
        );
    }

    #[test]
    fn the_flag_is_a_claim_and_the_data_is_the_evidence() {
        // (3008,00A3) says YES but no enhanced sequence follows: fall back to
        // the classic route rather than losing the beam's MLC altogether.
        let mut elems: Vec<DataElement<InMemDicomObject>> =
            vendor_dual_beam().into_iter().collect();
        elems.push(DataElement::new(TAG_ENHANCED_BLD_FLAG, VR::CS, "YES"));
        let mlc = parse_beam(&InMemDicomObject::from_element_iter(elems))
            .expect("beam")
            .mlc
            .expect("mlc");
        assert_eq!(mlc.encoding, MlcEncoding::VendorLayered);
        assert_eq!(mlc.layers.len(), 2);
    }

    #[test]
    fn an_unreadable_opening_mode_drops_only_that_layer() {
        // Only VARIABLE is understood; another defined term may lay the
        // positions out differently, so that layer is dropped rather than
        // misread — and the layer beside it survives.
        let beam = InMemDicomObject::from_element_iter(vec![
            DataElement::new(TAG_BEAM_NUMBER, VR::IS, "1"),
            DataElement::new(TAG_ENHANCED_BLD_FLAG, VR::CS, "YES"),
            seq(
                TAG_ENHANCED_BLD_SEQ,
                vec![
                    enh_mlc(3, "MLCX1", &[-10.0, 0.0, 10.0], 399.0),
                    enh_mlc_mode(4, "MLCX2", &[-5.0, 5.0, 15.0], 309.0, "FIXED"),
                ],
            ),
            seq(
                TAG_CONTROL_POINT_SEQ,
                vec![enhanced_cp(
                    0,
                    "0",
                    vec![enh_open(3, &BANK1_FD), enh_open(4, &BANK2_FD)],
                )],
            ),
        ]);
        let mlc = parse_beam(&beam).expect("beam").mlc.expect("mlc");
        assert_eq!(mlc.layers.len(), 1);
        assert_eq!(mlc.layers[0].label, "X1");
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

#[cfg(test)]
mod image_ref_tests {
    use super::*;
    use dicom_core::value::DataSetSequence;
    use dicom_core::{DataElement, VR};

    fn image_ref_item(sop: &str) -> InMemDicomObject {
        InMemDicomObject::from_element_iter(vec![
            DataElement::new(
                TAG_REFERENCED_SOP_CLASS_UID,
                VR::UI,
                "1.2.840.10008.5.1.4.1.1.481.1",
            ),
            DataElement::new(TAG_REFERENCED_SOP_INSTANCE_UID, VR::UI, sop),
        ])
    }

    fn beam_item(number: Option<&str>, images: &[&str]) -> InMemDicomObject {
        let mut elems = Vec::new();
        if let Some(n) = number {
            elems.push(DataElement::new(TAG_BEAM_NUMBER, VR::IS, n));
        }
        if !images.is_empty() {
            elems.push(DataElement::new(
                TAG_REF_REFERENCE_IMAGE_SEQ,
                VR::SQ,
                DicomValue::Sequence(DataSetSequence::from(
                    images.iter().map(|s| image_ref_item(s)).collect::<Vec<_>>(),
                )),
            ));
        }
        InMemDicomObject::from_element_iter(elems)
    }

    fn plan_object(seq_tag: Tag, beams: Vec<InMemDicomObject>) -> InMemDicomObject {
        InMemDicomObject::from_element_iter(vec![DataElement::new(
            seq_tag,
            VR::SQ,
            DicomValue::Sequence(DataSetSequence::from(beams)),
        )])
    }

    /// A photon plan: each beam's references come with that beam's number, in
    /// plan order; a beam without references contributes nothing.
    #[test]
    fn photon_plan_image_refs_carry_their_beam() {
        let obj = plan_object(
            TAG_BEAM_SEQ,
            vec![
                beam_item(Some("1"), &["DRR1"]),
                beam_item(Some("2"), &[]),
                beam_item(Some("3"), &["DRR3a", "DRR3b"]),
            ],
        );
        let refs = plan_image_refs(&obj);
        let got: Vec<(i32, &str)> = refs
            .iter()
            .map(|r| (r.beam_number, r.sop_uid.as_str()))
            .collect();
        assert_eq!(got, [(1, "DRR1"), (3, "DRR3a"), (3, "DRR3b")]);
        assert_eq!(refs[0].sop_class_uid, "1.2.840.10008.5.1.4.1.1.481.1");
    }

    /// An RT Ion Plan keeps its beams in Ion Beam Sequence.
    #[test]
    fn ion_plan_image_refs_are_read() {
        let obj = plan_object(TAG_ION_BEAM_SEQ, vec![beam_item(Some("7"), &["DRR7"])]);
        let refs = plan_image_refs(&obj);
        assert_eq!(refs.len(), 1);
        assert_eq!((refs[0].beam_number, refs[0].sop_uid.as_str()), (7, "DRR7"));
    }

    /// The same image named twice is kept once, under the first beam; a beam
    /// without a usable number cannot own a reference and is skipped.
    #[test]
    fn plan_image_refs_are_deduplicated_and_need_a_beam_number() {
        let obj = plan_object(
            TAG_BEAM_SEQ,
            vec![
                beam_item(Some("1"), &["DRR"]),
                beam_item(Some("2"), &["DRR", "DRR2"]),
                beam_item(None, &["ORPHAN"]),
            ],
        );
        let got: Vec<(i32, String)> = plan_image_refs(&obj)
            .into_iter()
            .map(|r| (r.beam_number, r.sop_uid))
            .collect();
        assert_eq!(got, [(1, "DRR".to_owned()), (2, "DRR2".to_owned())]);
    }

    /// What the bundle used to show at once, the tab now gets once the plan has
    /// loaded: the plan's references resolved against the sweep's locations
    /// give the list assembly used to give.
    #[test]
    fn resolving_the_loaded_plan_gives_the_bundle_list() {
        let obj = plan_object(
            TAG_BEAM_SEQ,
            vec![
                beam_item(Some("1"), &["DRR1", "GONE"]),
                beam_item(Some("2"), &["DRR2"]),
            ],
        );
        let locations: crate::model::RtImageLocations = ["DRR1", "DRR2"]
            .iter()
            .map(|s| {
                (
                    (*s).to_owned(),
                    ("ST".to_owned(), "SE.DRR".to_owned(), String::new()),
                )
            })
            .collect();
        let got = crate::model::located_plan_images(&plan_image_refs(&obj), &locations);
        let expected = vec![
            crate::model::BundleRtImage {
                beam_number: 1,
                study_uid: "ST".to_owned(),
                series_uid: "SE.DRR".to_owned(),
                sop_uid: "DRR1".to_owned(),
                // The archive listed no class: the plan's own is kept.
                sop_class_uid: "1.2.840.10008.5.1.4.1.1.481.1".to_owned(),
            },
            crate::model::BundleRtImage {
                beam_number: 2,
                study_uid: "ST".to_owned(),
                series_uid: "SE.DRR".to_owned(),
                sop_uid: "DRR2".to_owned(),
                sop_class_uid: "1.2.840.10008.5.1.4.1.1.481.1".to_owned(),
            },
        ];
        assert_eq!(got, expected);
    }
}

/// The bundle tree's plan detail (plan-72).
#[cfg(test)]
mod detail_tests {
    use super::*;
    use dicom_core::value::DataSetSequence;
    use dicom_core::{DataElement, VR};

    fn dose_ref(number: &str, structure_type: &str, desc: &str) -> InMemDicomObject {
        item(vec![
            el(TAG_DOSE_REFERENCE_NUMBER, VR::IS, number),
            el(TAG_DOSE_REFERENCE_STRUCTURE_TYPE, VR::CS, structure_type),
            el(TAG_DOSE_REFERENCE_DESCRIPTION, VR::LO, desc),
        ])
    }

    fn el(tag: Tag, vr: VR, v: &str) -> DataElement<InMemDicomObject> {
        DataElement::new(tag, vr, v)
    }

    fn seq(tag: Tag, items: Vec<InMemDicomObject>) -> DataElement<InMemDicomObject> {
        DataElement::new(
            tag,
            VR::SQ,
            DicomValue::Sequence(DataSetSequence::from(items)),
        )
    }

    fn item(elems: Vec<DataElement<InMemDicomObject>>) -> InMemDicomObject {
        InMemDicomObject::from_element_iter(elems)
    }

    /// An arc treatment beam, a static setup beam, two fraction groups, a
    /// target and an OAR dose reference — and trailing attributes past the
    /// sweep's plan stop tag (300C,0061).
    fn tree_plan() -> InMemDicomObject {
        let cp = |gantry: Option<&str>, extra: Vec<DataElement<InMemDicomObject>>| {
            let mut e = vec![];
            if let Some(g) = gantry {
                e.push(el(TAG_GANTRY_ANGLE, VR::DS, g));
            }
            e.extend(extra);
            item(e)
        };
        let arc = item(vec![
            el(TAG_TREATMENT_MACHINE_NAME, VR::SH, "TrueBeam"),
            el(TAG_PRIMARY_DOSIMETER_UNIT, VR::CS, "MU"),
            el(TAG_BEAM_NUMBER, VR::IS, "1"),
            el(TAG_BEAM_NAME, VR::LO, "ARC1"),
            el(TAG_BEAM_TYPE, VR::CS, "DYNAMIC"),
            el(TAG_RADIATION_TYPE, VR::CS, "PHOTON"),
            el(TAG_TREATMENT_DELIVERY_TYPE, VR::CS, "TREATMENT"),
            seq(
                TAG_CONTROL_POINT_SEQ,
                vec![
                    cp(
                        Some("181"),
                        vec![
                            el(TAG_NOMINAL_BEAM_ENERGY, VR::DS, "6"),
                            el(TAG_GANTRY_ROTATION_DIRECTION, VR::CS, "CC"),
                            el(TAG_BEAM_LIMITING_DEVICE_ANGLE, VR::DS, "30"),
                            el(TAG_PATIENT_SUPPORT_ANGLE, VR::DS, "0"),
                        ],
                    ),
                    cp(Some("90"), vec![]),
                    cp(Some("179"), vec![]),
                    cp(None, vec![]),
                ],
            ),
        ]);
        let setup = item(vec![
            el(TAG_BEAM_NUMBER, VR::IS, "9"),
            el(TAG_BEAM_NAME, VR::LO, "kV-AP"),
            el(TAG_TREATMENT_DELIVERY_TYPE, VR::CS, "SETUP"),
        ]);
        let rb = |n: &str, mu: &str, gy: &str| {
            item(vec![
                el(TAG_BEAM_DOSE, VR::DS, gy),
                el(TAG_BEAM_METERSET, VR::DS, mu),
                el(TAG_REFERENCED_BEAM_NUMBER, VR::IS, n),
            ])
        };
        let mut target = dose_ref("1", "VOLUME", "PTV 70");
        target.put(el(TAG_DOSE_REFERENCE_TYPE, VR::CS, "TARGET"));
        target.put(el(TAG_TARGET_PRESCRIPTION_DOSE, VR::DS, "70"));
        target.put(el(TAG_REFERENCED_ROI_NUMBER, VR::IS, "3"));
        let mut oar = dose_ref("2", "VOLUME", "Rectum");
        oar.put(el(TAG_DOSE_REFERENCE_TYPE, VR::CS, "ORGAN_AT_RISK"));
        oar.put(el(TAG_REFERENCED_ROI_NUMBER, VR::IS, "9"));
        item(vec![
            el(TAG_RT_PLAN_DESCRIPTION, VR::ST, "Prostate VMAT"),
            seq(TAG_DOSE_REFERENCE_SEQ, vec![target, oar]),
            seq(
                TAG_FRACTION_GROUP_SEQ,
                vec![
                    item(vec![
                        el(TAG_FRACTION_GROUP_NUMBER, VR::IS, "1"),
                        el(TAG_NUMBER_OF_FRACTIONS_PLANNED, VR::IS, "25"),
                        seq(TAG_REFERENCED_BEAM_SEQ, vec![rb("1", "245.3", "2")]),
                    ]),
                    item(vec![
                        el(TAG_FRACTION_GROUP_NUMBER, VR::IS, "2"),
                        el(TAG_NUMBER_OF_FRACTIONS_PLANNED, VR::IS, "3"),
                        seq(TAG_REFERENCED_BEAM_SEQ, vec![rb("1", "999", "9")]),
                    ]),
                ],
            ),
            seq(TAG_BEAM_SEQ, vec![arc, setup]),
            seq(
                TAG_REFERENCED_STRUCTURE_SET_SEQ,
                vec![item(vec![el(
                    TAG_REFERENCED_SOP_INSTANCE_UID,
                    VR::UI,
                    "SS1",
                )])],
            ),
            // Past the sweep's stop tag: never read by `plan_detail`.
            el(Tag(0x300E, 0x0002), VR::CS, "APPROVED"),
        ])
    }

    #[test]
    fn plan_detail_reads_beams_fraction_groups_and_dose_references() {
        let d = plan_detail(&tree_plan());
        assert_eq!(d.description, "Prostate VMAT");
        assert!(d.has_beam_sequence && !d.is_ion);

        let fg: Vec<(i32, Option<i32>, Vec<i32>)> = d
            .fraction_groups
            .iter()
            .map(|g| (g.number, g.fractions_planned, g.beam_numbers.clone()))
            .collect();
        assert_eq!(fg, [(1, Some(25), vec![1]), (2, Some(3), vec![1])]);

        assert_eq!(d.dose_refs.len(), 2);
        assert_eq!(d.dose_refs[0].roi_number, Some(3));
        assert_eq!(d.dose_refs[0].prescription_gy, Some(70.0));
        assert_eq!(d.dose_refs[1].ref_type, "ORGAN_AT_RISK");

        let arc = &d.beams[0];
        assert_eq!((arc.number, arc.name.as_str()), (1, "ARC1"));
        assert_eq!(arc.gantry_start_deg, Some(181.0));
        assert_eq!(arc.gantry_end_deg, Some(179.0), "last gantry stated");
        assert_eq!(arc.rotation, "CC");
        assert_eq!(arc.control_points, 4);
        assert_eq!(arc.energy, Some(6.0));
        assert_eq!(arc.collimator_deg, Some(30.0));
        assert_eq!(arc.meterset, Some(245.3), "first fraction group wins");
        assert_eq!(arc.beam_dose_gy, Some(2.0));
        assert_eq!(arc.meterset_unit, "MU");
        assert!(arc.is_arc());

        // A setup beam without control points is still listed.
        let setup = &d.beams[1];
        assert!(setup.is_setup());
        assert_eq!(setup.control_points, 0);
        assert_eq!(setup.gantry_start_deg, None);
    }

    /// The sweep builds the detail from its partial read (stop tag 300C,0061);
    /// it must equal the one built from the whole plan.
    #[test]
    fn the_partial_plan_read_gives_the_same_detail() {
        let full = tree_plan();
        let partial = InMemDicomObject::from_element_iter(
            full.iter()
                .filter(|e| e.header().tag < Tag(0x300C, 0x0061))
                .cloned(),
        );
        assert!(partial.element(Tag(0x300E, 0x0002)).is_err());
        assert_eq!(plan_detail(&partial), plan_detail(&full));
    }

    #[test]
    fn a_plan_without_dose_references_or_beams_is_still_a_detail() {
        let d = plan_detail(&item(vec![el(TAG_RT_PLAN_LABEL, VR::SH, "Brachy")]));
        assert!(d.dose_refs.is_empty());
        assert!(d.beams.is_empty());
        assert!(!d.has_beam_sequence);

        let ion = item(vec![seq(
            TAG_ION_BEAM_SEQ,
            vec![item(vec![el(TAG_BEAM_NUMBER, VR::IS, "1")])],
        )]);
        let d = plan_detail(&ion);
        assert!(d.is_ion && d.has_beam_sequence);
        assert_eq!(d.beams.len(), 1);
    }
}
