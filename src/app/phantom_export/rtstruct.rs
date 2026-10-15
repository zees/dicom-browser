//! The ROIs as an RT Structure Set (plan-58 §7.3): per ROI and CT slice, the
//! marching-squares contours of its mask.
//!
//! A pixel centre lies inside a slice's contours (even-odd) exactly when the
//! voxel is in the ROI. Holes are separate, nested loops. Contours are
//! `CLOSED_PLANAR`; with `flag_xor_holes`, an ROI with any hole has all its
//! contours typed `CLOSEDPLANAR_XOR` instead (plan-48).

use dicom_core::{Tag, VR};
use dicom_object::InMemDicomObject;
use phantom::contour::{signed_area, trace};
use phantom::glam::DVec3;
use phantom::{RoiMask, StructureInfo};

use crate::model::phantom::interpreted_type;
use rayon::prelude::*;

use super::{
    CT_IMAGE_STORAGE, CtSeries, Extra, Header, RT_STRUCTURE_SET_STORAGE, RTSTRUCT_SERIES_NUMBER,
    codes, ds, finish, put, put_seq, sop_ref, strs, text,
};

const TAG_SERIES_INSTANCE_UID: Tag = Tag(0x0020, 0x000E);
const TAG_INSTANCE_NUMBER: Tag = Tag(0x0020, 0x0013);
const TAG_FRAME_OF_REFERENCE_UID: Tag = Tag(0x0020, 0x0052);
const TAG_STRUCTURE_SET_LABEL: Tag = Tag(0x3006, 0x0002);
const TAG_STRUCTURE_SET_NAME: Tag = Tag(0x3006, 0x0004);
const TAG_STRUCTURE_SET_DATE: Tag = Tag(0x3006, 0x0008);
const TAG_STRUCTURE_SET_TIME: Tag = Tag(0x3006, 0x0009);
const TAG_REFERENCED_FRAME_OF_REFERENCE_SEQ: Tag = Tag(0x3006, 0x0010);
const TAG_RT_REFERENCED_STUDY_SEQ: Tag = Tag(0x3006, 0x0012);
const TAG_RT_REFERENCED_SERIES_SEQ: Tag = Tag(0x3006, 0x0014);
const TAG_CONTOUR_IMAGE_SEQ: Tag = Tag(0x3006, 0x0016);
const TAG_STRUCTURE_SET_ROI_SEQ: Tag = Tag(0x3006, 0x0020);
const TAG_ROI_NUMBER: Tag = Tag(0x3006, 0x0022);
const TAG_REFERENCED_FRAME_OF_REFERENCE_UID: Tag = Tag(0x3006, 0x0024);
const TAG_ROI_NAME: Tag = Tag(0x3006, 0x0026);
const TAG_ROI_DISPLAY_COLOR: Tag = Tag(0x3006, 0x002A);
const TAG_ROI_GENERATION_ALGORITHM: Tag = Tag(0x3006, 0x0036);
const TAG_ROI_CONTOUR_SEQ: Tag = Tag(0x3006, 0x0039);
const TAG_CONTOUR_SEQ: Tag = Tag(0x3006, 0x0040);
const TAG_CONTOUR_GEOMETRIC_TYPE: Tag = Tag(0x3006, 0x0042);
const TAG_NUMBER_OF_CONTOUR_POINTS: Tag = Tag(0x3006, 0x0046);
const TAG_CONTOUR_DATA: Tag = Tag(0x3006, 0x0050);
const TAG_RT_ROI_OBSERVATIONS_SEQ: Tag = Tag(0x3006, 0x0080);
const TAG_OBSERVATION_NUMBER: Tag = Tag(0x3006, 0x0082);
const TAG_REFERENCED_ROI_NUMBER: Tag = Tag(0x3006, 0x0084);
const TAG_RT_ROI_INTERPRETED_TYPE: Tag = Tag(0x3006, 0x00A4);
const TAG_ROI_INTERPRETER: Tag = Tag(0x3006, 0x00A6);
const TAG_RT_ROI_IDENTIFICATION_CODE_SEQ: Tag = Tag(0x3006, 0x0086);
const TAG_SEGMENTED_PROPERTY_CATEGORY_CODE_SEQ: Tag = Tag(0x0062, 0x0003);
const TAG_THERAPEUTIC_ROLE_CATEGORY_CODE_SEQ: Tag = Tag(0x3010, 0x0064);
const TAG_THERAPEUTIC_ROLE_TYPE_CODE_SEQ: Tag = Tag(0x3010, 0x0065);

/// SOP class an RT Structure Set references its study by (Detached Study
/// Management, retired but what RT systems expect).
const STUDY_COMPONENT_CLASS: &str = "1.2.840.10008.3.1.2.3.1";

/// Contours of one ROI: per CT slice, its loops in patient mm.
struct RoiContours {
    loops: Vec<(usize, Vec<DVec3>)>,
    has_hole: bool,
}

fn contours_of(mask: &RoiMask, ct: &CtSeries) -> RoiContours {
    let g = ct.grid();
    let [w, h, d] = mask.dims;
    let mut loops = Vec::new();
    let mut has_hole = false;
    for kk in 0..d {
        let k = mask.min[2] + kk;
        let plane = &mask.occupancy[kk * w * h..(kk + 1) * w * h];
        if !plane.iter().any(|v| *v) {
            continue;
        }
        for l in trace(plane, w, h) {
            has_hole |= signed_area(&l) < 0.0;
            let points = l
                .iter()
                .map(|[x, y]| {
                    g.voxel_to_world(DVec3::new(
                        mask.min[0] as f64 + x,
                        mask.min[1] as f64 + y,
                        k as f64,
                    ))
                })
                .collect();
            loops.push((k, points));
        }
    }
    RoiContours { loops, has_hole }
}

/// Build the RT Structure Set of `masks` over the CT series `ct`.
pub(super) fn build(
    header: &Header,
    ct: &CtSeries,
    masks: &[RoiMask],
    structures: &[StructureInfo],
) -> Extra {
    let uids = &header.uids;
    let description = format!("Phantom seed {} structures", header.seed());
    let rois: Vec<(&StructureInfo, RoiContours)> = masks
        .par_iter()
        .filter_map(|m| {
            let info = structures.get((m.id as usize).checked_sub(1)?)?;
            Some((info, contours_of(m, ct)))
        })
        .collect();

    let mut obj = header.base(
        RT_STRUCTURE_SET_STORAGE,
        &uids.rtstruct_sop,
        "RTSTRUCT",
        &uids.rtstruct_series,
        RTSTRUCT_SERIES_NUMBER,
        &description,
    );
    let o = &mut obj;
    let (date, time) = header.date_time();
    put(o, TAG_INSTANCE_NUMBER, VR::IS, text("1"));
    put(o, TAG_STRUCTURE_SET_LABEL, VR::SH, text("PHANTOM"));
    put(o, TAG_STRUCTURE_SET_NAME, VR::LO, text(&description));
    put(o, TAG_STRUCTURE_SET_DATE, VR::DA, text(date));
    put(o, TAG_STRUCTURE_SET_TIME, VR::TM, text(time));

    // Referenced frame of reference → study → series → every CT image.
    let mut series = InMemDicomObject::new_empty();
    put(
        &mut series,
        TAG_SERIES_INSTANCE_UID,
        VR::UI,
        text(&uids.series),
    );
    put_seq(
        &mut series,
        TAG_CONTOUR_IMAGE_SEQ,
        (0..ct.len())
            .map(|k| sop_ref(CT_IMAGE_STORAGE, &uids.sop(k)))
            .collect(),
    );
    let mut study = sop_ref(STUDY_COMPONENT_CLASS, &uids.study);
    put_seq(&mut study, TAG_RT_REFERENCED_SERIES_SEQ, vec![series]);
    let mut frame = InMemDicomObject::new_empty();
    put(
        &mut frame,
        TAG_FRAME_OF_REFERENCE_UID,
        VR::UI,
        text(&uids.frame_of_reference),
    );
    put_seq(&mut frame, TAG_RT_REFERENCED_STUDY_SEQ, vec![study]);
    put_seq(o, TAG_REFERENCED_FRAME_OF_REFERENCE_SEQ, vec![frame]);

    put_seq(
        o,
        TAG_STRUCTURE_SET_ROI_SEQ,
        rois.iter()
            .map(|(info, _)| {
                let mut item = InMemDicomObject::new_empty();
                put(
                    &mut item,
                    TAG_ROI_NUMBER,
                    VR::IS,
                    text(&info.id.to_string()),
                );
                put(
                    &mut item,
                    TAG_REFERENCED_FRAME_OF_REFERENCE_UID,
                    VR::UI,
                    text(&uids.frame_of_reference),
                );
                put(&mut item, TAG_ROI_NAME, VR::LO, text(&info.name));
                put(
                    &mut item,
                    TAG_ROI_GENERATION_ALGORITHM,
                    VR::CS,
                    text("AUTOMATIC"),
                );
                item
            })
            .collect(),
    );

    put_seq(
        o,
        TAG_ROI_CONTOUR_SEQ,
        rois.iter()
            .map(|(info, contours)| {
                let kind = if contours.has_hole && header.flag_xor_holes() {
                    "CLOSEDPLANAR_XOR"
                } else {
                    "CLOSED_PLANAR"
                };
                let items = contours
                    .loops
                    .iter()
                    .map(|(k, points)| {
                        let mut c = InMemDicomObject::new_empty();
                        put_seq(
                            &mut c,
                            TAG_CONTOUR_IMAGE_SEQ,
                            vec![sop_ref(CT_IMAGE_STORAGE, &uids.sop(*k))],
                        );
                        put(&mut c, TAG_CONTOUR_GEOMETRIC_TYPE, VR::CS, text(kind));
                        put(
                            &mut c,
                            TAG_NUMBER_OF_CONTOUR_POINTS,
                            VR::IS,
                            text(&points.len().to_string()),
                        );
                        put(
                            &mut c,
                            TAG_CONTOUR_DATA,
                            VR::DS,
                            strs(points.iter().flat_map(|p| p.to_array().map(ds))),
                        );
                        c
                    })
                    .collect();
                let mut item = InMemDicomObject::new_empty();
                let [r, g, b] = info.color;
                put(
                    &mut item,
                    TAG_ROI_DISPLAY_COLOR,
                    VR::IS,
                    strs([r, g, b].map(|v| v.to_string())),
                );
                put_seq(&mut item, TAG_CONTOUR_SEQ, items);
                put(
                    &mut item,
                    TAG_REFERENCED_ROI_NUMBER,
                    VR::IS,
                    text(&info.id.to_string()),
                );
                item
            })
            .collect(),
    );

    put_seq(
        o,
        TAG_RT_ROI_OBSERVATIONS_SEQ,
        rois.iter()
            .enumerate()
            .map(|(n, (info, _))| {
                let mut item = InMemDicomObject::new_empty();
                put(
                    &mut item,
                    TAG_OBSERVATION_NUMBER,
                    VR::IS,
                    text(&(n + 1).to_string()),
                );
                put(
                    &mut item,
                    TAG_REFERENCED_ROI_NUMBER,
                    VR::IS,
                    text(&info.id.to_string()),
                );
                put(
                    &mut item,
                    TAG_RT_ROI_INTERPRETED_TYPE,
                    VR::CS,
                    text(interpreted_type(info)),
                );
                put(&mut item, TAG_ROI_INTERPRETER, VR::PN, text(""));
                // What the ROI is, coded as in the SEG; laterality as a
                // modifier inside the identification code.
                let codes = codes::roi(info);
                put_seq(
                    &mut item,
                    TAG_SEGMENTED_PROPERTY_CATEGORY_CODE_SEQ,
                    vec![codes.category],
                );
                put_seq(
                    &mut item,
                    TAG_RT_ROI_IDENTIFICATION_CODE_SEQ,
                    vec![codes.kind],
                );
                if let Some((category, kind)) = codes.role {
                    put_seq(
                        &mut item,
                        TAG_THERAPEUTIC_ROLE_CATEGORY_CODE_SEQ,
                        vec![category],
                    );
                    put_seq(&mut item, TAG_THERAPEUTIC_ROLE_TYPE_CODE_SEQ, vec![kind]);
                }
                item
            })
            .collect(),
    );

    Extra {
        dirs: header.dirs("RTSTRUCT", &description, &uids.rtstruct_series),
        file_name: "RTSTRUCT.dcm".to_owned(),
        sop_class: RT_STRUCTURE_SET_STORAGE,
        object: finish(obj, RT_STRUCTURE_SET_STORAGE, &uids.rtstruct_sop),
    }
}
