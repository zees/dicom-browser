//! A prescription-only RT Plan (plan-61 §7.5), as virtual-ct writes it: RT
//! General Plan with geometry PATIENT and the RT Structure Set it refers
//! to, and RT Prescription with one Dose Reference per target. No beams, no
//! fraction group: it is what links the RT Dose to the structure set, and it
//! names the dose each target should hold.

use dicom_core::{Tag, VR};
use dicom_object::InMemDicomObject;
use phantom::StructureInfo;

use crate::model::phantom::target_dose_gy;

use super::{
    Extra, Header, RT_PLAN_STORAGE, RT_STRUCTURE_SET_STORAGE, RTPLAN_SERIES_NUMBER, ds, finish,
    put, put_seq, sop_ref, text,
};

const TAG_INSTANCE_NUMBER: Tag = Tag(0x0020, 0x0013);
const TAG_OPERATORS_NAME: Tag = Tag(0x0008, 0x1070);
const TAG_RT_PLAN_LABEL: Tag = Tag(0x300A, 0x0002);
const TAG_RT_PLAN_NAME: Tag = Tag(0x300A, 0x0003);
const TAG_RT_PLAN_DATE: Tag = Tag(0x300A, 0x0006);
const TAG_RT_PLAN_TIME: Tag = Tag(0x300A, 0x0007);
const TAG_RT_PLAN_GEOMETRY: Tag = Tag(0x300A, 0x000C);
const TAG_DOSE_REFERENCE_SEQ: Tag = Tag(0x300A, 0x0010);
const TAG_DOSE_REFERENCE_NUMBER: Tag = Tag(0x300A, 0x0012);
const TAG_DOSE_REFERENCE_UID: Tag = Tag(0x300A, 0x0013);
const TAG_DOSE_REFERENCE_STRUCTURE_TYPE: Tag = Tag(0x300A, 0x0014);
const TAG_DOSE_REFERENCE_DESCRIPTION: Tag = Tag(0x300A, 0x0016);
const TAG_DOSE_REFERENCE_TYPE: Tag = Tag(0x300A, 0x0020);
const TAG_TARGET_PRESCRIPTION_DOSE: Tag = Tag(0x300A, 0x0026);
const TAG_DOSE_VALUE_PURPOSE: Tag = Tag(0x300A, 0x061D);
const TAG_DOSE_VALUE_INTERPRETATION: Tag = Tag(0x300A, 0x068B);
const TAG_REFERENCED_ROI_NUMBER: Tag = Tag(0x3006, 0x0084);
const TAG_REFERENCED_STRUCTURE_SET_SEQ: Tag = Tag(0x300C, 0x0060);

/// RT Plan Label of every phantom plan (virtual-ct's).
pub(super) const PLAN_LABEL: &str = "PHANTOM_PLAN";

/// A dose as it is written: to the mGy the RT Dose stores.
pub(super) fn rounded_gy(gy: f32) -> f64 {
    (gy as f64 * 1000.0).round() / 1000.0
}

/// The targets of `structures` with their dose, in structure order.
pub(super) fn targets(structures: &[StructureInfo]) -> Vec<(&StructureInfo, f32)> {
    structures
        .iter()
        .filter_map(|s| target_dose_gy(s).map(|d| (s, d)))
        .collect()
}

/// Build the plan for the RT Structure Set of this export, whose ROI numbers
/// are the structure ids; `grid_name` names the dose grid ("1 mm").
pub(super) fn build(header: &Header, structures: &[StructureInfo], grid_name: &str) -> Extra {
    let uids = &header.uids;
    let description = header.series_description(&format!(" RTPLAN {grid_name}"));
    let mut obj = header.base(
        RT_PLAN_STORAGE,
        &uids.rtplan_sop,
        "RTPLAN",
        &uids.rtplan_series,
        RTPLAN_SERIES_NUMBER,
        &description,
    );
    let o = &mut obj;
    header.put_frame_of_reference(o);
    let (date, time) = header.date_time();
    put(o, TAG_INSTANCE_NUMBER, VR::IS, text("1"));
    put(o, TAG_OPERATORS_NAME, VR::PN, text(""));
    put(o, TAG_RT_PLAN_LABEL, VR::SH, text(PLAN_LABEL));
    put(o, TAG_RT_PLAN_NAME, VR::LO, text(&description));
    put(o, TAG_RT_PLAN_DATE, VR::DA, text(date));
    put(o, TAG_RT_PLAN_TIME, VR::TM, text(time));
    put(o, TAG_RT_PLAN_GEOMETRY, VR::CS, text("PATIENT"));
    // Type 1C: required with geometry PATIENT.
    put_seq(
        o,
        TAG_REFERENCED_STRUCTURE_SET_SEQ,
        vec![sop_ref(RT_STRUCTURE_SET_STORAGE, &uids.rtstruct_sop)],
    );

    let references: Vec<InMemDicomObject> = targets(structures)
        .into_iter()
        .enumerate()
        .map(|(n, (info, gy))| {
            let mut item = InMemDicomObject::new_empty();
            let i = &mut item;
            put(
                i,
                TAG_DOSE_REFERENCE_NUMBER,
                VR::IS,
                text(&(n + 1).to_string()),
            );
            put(
                i,
                TAG_DOSE_REFERENCE_UID,
                VR::UI,
                text(&uids.other(&format!("dose-reference-{}", info.id))),
            );
            put(i, TAG_DOSE_REFERENCE_STRUCTURE_TYPE, VR::CS, text("VOLUME"));
            put(i, TAG_DOSE_REFERENCE_DESCRIPTION, VR::LO, text(&info.name));
            put(
                i,
                TAG_REFERENCED_ROI_NUMBER,
                VR::IS,
                text(&info.id.to_string()),
            );
            put(i, TAG_DOSE_REFERENCE_TYPE, VR::CS, text("TARGET"));
            put(i, TAG_DOSE_VALUE_PURPOSE, VR::CS, text("QA"));
            put(i, TAG_DOSE_VALUE_INTERPRETATION, VR::CS, text("ACTUAL"));
            put(
                i,
                TAG_TARGET_PRESCRIPTION_DOSE,
                VR::DS,
                text(&ds(rounded_gy(gy))),
            );
            item
        })
        .collect();
    if !references.is_empty() {
        put_seq(o, TAG_DOSE_REFERENCE_SEQ, references);
    }

    Extra {
        dirs: header.dirs("RTPLAN", &description, &uids.rtplan_series),
        file_name: "RTPLAN.dcm".to_owned(),
        sop_class: RT_PLAN_STORAGE,
        object: finish(obj, RT_PLAN_STORAGE, &uids.rtplan_sop),
    }
}
