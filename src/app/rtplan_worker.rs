use std::sync::{Arc, mpsc};

use dicom_core::{Tag, value::Value as DicomValue};
use dicom_object::{DefaultDicomObject, mem::InMemDicomObject};

use crate::backend::DicomBackend;
use crate::model::{RtControlPoint, RtMlcDefinition, RtPlan, RtPlanBeam};

use super::types::TaskResult;

const TAG_RT_PLAN_LABEL: Tag = Tag(0x300A, 0x0002);
const TAG_RT_PLAN_NAME: Tag = Tag(0x300A, 0x0003);
const TAG_BEAM_SEQ: Tag = Tag(0x300A, 0x00B0);
const TAG_BEAM_NUMBER: Tag = Tag(0x300A, 0x00C0);
const TAG_BEAM_NAME: Tag = Tag(0x300A, 0x00C2);
const TAG_BEAM_DESCRIPTION: Tag = Tag(0x300A, 0x00C3);
const TAG_TREATMENT_MACHINE_NAME: Tag   = Tag(0x300A, 0x00B2);
const TAG_TREATMENT_DELIVERY_TYPE: Tag  = Tag(0x300A, 0x00CE);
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
    let Ok(obj) = backend.get_instance_object(&study_uid, &series_uid, &sop_uid, &sop_class_uid) else {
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

pub(super) fn load_rtplan_for_mlc_dialog(
    backend: Arc<dyn DicomBackend>,
    study_uid: String,
    series_uid: String,
    sop_uid: String,
    sop_class_uid: String,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
) {
    let Ok(obj) = backend.get_instance_object(&study_uid, &series_uid, &sop_uid, &sop_class_uid) else {
        ctx.request_repaint();
        return;
    };

    let Some(plan) = parse_rtplan(&obj) else {
        ctx.request_repaint();
        return;
    };

    let _ = tx.send(TaskResult::RtPlanForMlcDialog { plan });
    ctx.request_repaint();
}

fn parse_rtplan(obj: &DefaultDicomObject) -> Option<RtPlan> {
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
    let DicomValue::Sequence(beam_seq) = beam_elem.value() else { return None };

    let beams: Vec<RtPlanBeam> = beam_seq
        .items()
        .iter()
        .filter_map(parse_beam)
        .collect();

    Some(RtPlan { label, beams })
}

fn parse_beam(obj: &InMemDicomObject) -> Option<RtPlanBeam> {
    let mut mlc_definition: Option<RtMlcDefinition> = None;
    if let Ok(elem) = obj.element(TAG_BEAM_LIMITING_DEVICE_SEQ) {
        if let DicomValue::Sequence(seq) = elem.value() {
            for item in seq.items() {
                let device_type = item_str(item, TAG_RT_BEAM_LIMITING_DEVICE_TYPE);
                let boundaries = item_float_values(item, TAG_LEAF_POSITION_BOUNDARIES);
                let pair_count = item_i32(item, TAG_NUMBER_OF_LEAF_JAW_PAIRS).unwrap_or_default();
                if device_type.starts_with("MLC") && !boundaries.is_empty() && boundaries.len() > pair_count as usize {
                    mlc_definition = Some(RtMlcDefinition {
                        device_type,
                        leaf_boundaries_mm: boundaries,
                    });
                    break;
                }
            }
        }
    }

    let mut state = ControlPointState::default();
    let mut control_points = Vec::new();

    if let Ok(elem) = obj.element(TAG_CONTROL_POINT_SEQ) {
        if let DicomValue::Sequence(seq) = elem.value() {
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

                if let Ok(device_pos_elem) = item.element(TAG_BEAM_LIMITING_DEVICE_POSITION_SEQ) {
                    if let DicomValue::Sequence(seq) = device_pos_elem.value() {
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
                }

                control_points.push(RtControlPoint {
                    index: item_i32(item, TAG_CONTROL_POINT_INDEX).unwrap_or(control_points.len() as i32) as usize,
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
    })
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