//! The ROIs as an RT Structure Set (plan-58 §7.3): per ROI and CT slice, the
//! marching-squares contours of its mask, each vertex moved onto the ROI's
//! boundary between the two pixel centres it separates
//! ([`Phantom::roi_contours`]).
//!
//! A pixel centre lies inside a slice's contours (even-odd) exactly when the
//! voxel is in the ROI. Holes are separate, nested loops. Contours are
//! `CLOSED_PLANAR`; with `flag_xor_holes`, an ROI with any hole has all its
//! contours typed `CLOSEDPLANAR_XOR` instead (plan-48).
//!
//! Two profiles (plan-58 §7.4). **BRTO**: contours on the CT slices, each
//! referencing its image. **HDSS**: contours on the internal grid's planes,
//! with one ROI-level Source Pixel Planes Characteristics item describing
//! them and no image references. Both name the CT series in a Source Series
//! Information item, and both list every ROI, so ROI numbers match across
//! exports; an ROI with no contour has no Contour Sequence.

use dicom_core::{Tag, VR};
use dicom_object::InMemDicomObject;
use phantom::contour::signed_area;
use phantom::glam::DVec3;
use phantom::{Grid, Phantom, RoiMask, StructureInfo};

use crate::model::phantom::interpreted_type;
use rayon::prelude::*;

use super::{
    CT_IMAGE_STORAGE, CT_SERIES_NUMBER, CtSeries, Extra, Header, RT_STRUCTURE_SET_STORAGE,
    RTSTRUCT_SERIES_NUMBER, codes, ds, finish, grid_label, put, put_seq, sop_ref, strs, text,
};
use dicom_core::PrimitiveValue;

const TAG_SERIES_DATE: Tag = Tag(0x0008, 0x0021);
const TAG_SERIES_TIME: Tag = Tag(0x0008, 0x0031);
const TAG_MODALITY: Tag = Tag(0x0008, 0x0060);
const TAG_SERIES_DESCRIPTION: Tag = Tag(0x0008, 0x103E);
const TAG_SERIES_INSTANCE_UID: Tag = Tag(0x0020, 0x000E);
const TAG_SERIES_NUMBER: Tag = Tag(0x0020, 0x0011);
const TAG_SPACING_BETWEEN_SLICES: Tag = Tag(0x0018, 0x0088);
const TAG_IMAGE_POSITION_PATIENT: Tag = Tag(0x0020, 0x0032);
const TAG_IMAGE_ORIENTATION_PATIENT: Tag = Tag(0x0020, 0x0037);
const TAG_NUMBER_OF_FRAMES: Tag = Tag(0x0028, 0x0008);
const TAG_ROWS: Tag = Tag(0x0028, 0x0010);
const TAG_COLUMNS: Tag = Tag(0x0028, 0x0011);
const TAG_PIXEL_SPACING: Tag = Tag(0x0028, 0x0030);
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
const TAG_SOURCE_PIXEL_PLANES_CHARACTERISTICS_SEQ: Tag = Tag(0x3006, 0x004A);
const TAG_SOURCE_SERIES_INFORMATION_SEQ: Tag = Tag(0x3006, 0x004C);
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

/// Where the contours of a structure set lie, and which grid its masks are
/// on.
pub(crate) enum Planes<'a> {
    /// BRTO: the CT slices; the masks are on the CT grid.
    Ct,
    /// HDSS: the planes of this (internal) grid; the masks are on it.
    Internal(&'a Grid),
}

impl Planes<'_> {
    fn name(&self) -> &'static str {
        match self {
            Planes::Ct => "BRTO",
            Planes::Internal(_) => "HDSS",
        }
    }
}

/// Contours of one ROI: per plane `k` of the contour grid, its loops in
/// patient mm.
#[derive(Default)]
struct RoiContours {
    loops: Vec<(usize, Vec<DVec3>)>,
    has_hole: bool,
}

fn contours_of(phantom: &Phantom, mask: &RoiMask, g: &Grid) -> RoiContours {
    let mut has_hole = false;
    let loops = phantom
        .roi_contours(mask, g)
        .into_iter()
        .map(|(k, l)| {
            has_hole |= signed_area(&l) < 0.0;
            let points = l
                .iter()
                .map(|[x, y]| g.voxel_to_world(DVec3::new(*x, *y, k as f64)))
                .collect();
            (k, points)
        })
        .collect();
    RoiContours { loops, has_hole }
}

/// Contour Data of `points`: to the micrometre, or to 10 µm where that
/// would not fit the 64 KiB a DS value can hold in explicit VR (a body
/// outline on a fine grid). Both are far below a pixel; vertices keep at
/// least 0.05 pixel from every pixel centre, so neither moves one across.
fn contour_data(points: &[DVec3]) -> Vec<String> {
    const MAX_LEN: usize = 65534;
    let at = |scale: f64| -> Vec<String> {
        points
            .iter()
            .flat_map(|p| p.to_array().map(|v| ds((v * scale).round() / scale)))
            .collect()
    };
    let fine = at(1e3);
    let len = fine.iter().map(|s| s.len() + 1).sum::<usize>();
    if len <= MAX_LEN { fine } else { at(1e2) }
}

/// One Source Series Information item (3006,004C) for the image series
/// the contours were drawn on. Every attribute is Type 1, so an empty value
/// is an error, not an empty element.
fn source_series_item(values: &[(Tag, VR, &str, &str)]) -> Result<InMemDicomObject, String> {
    let mut item = InMemDicomObject::new_empty();
    for &(tag, vr, name, value) in values {
        if value.trim().is_empty() {
            return Err(format!("Source Series Information: no {name}"));
        }
        put(&mut item, tag, vr, text(value));
    }
    Ok(item)
}

/// The Source Series Information item of the CT series `ct`.
fn ct_source_series(header: &Header, ct: &CtSeries) -> Result<InMemDicomObject, String> {
    let (date, time) = header.date_time();
    let description = ct.series_description();
    let number = CT_SERIES_NUMBER.to_string();
    source_series_item(&[
        (TAG_MODALITY, VR::CS, "Modality", "CT"),
        (TAG_SERIES_DATE, VR::DA, "Series Date", date),
        (TAG_SERIES_TIME, VR::TM, "Series Time", time),
        (
            TAG_SERIES_DESCRIPTION,
            VR::LO,
            "Series Description",
            &description,
        ),
        (TAG_SERIES_NUMBER, VR::IS, "Series Number", &number),
        (
            TAG_SERIES_INSTANCE_UID,
            VR::UI,
            "Series Instance UID",
            &header.uids.series,
        ),
    ])
}

/// The Source Pixel Planes Characteristics item of an HDSS structure set:
/// the internal grid's planes the contours lie on.
fn source_pixel_planes(g: &Grid) -> InMemDicomObject {
    let (row, col) = (g.direction.x_axis, g.direction.y_axis);
    let mut item = InMemDicomObject::new_empty();
    let i = &mut item;
    put(
        i,
        TAG_PIXEL_SPACING,
        VR::DS,
        strs([ds(g.spacing[1]), ds(g.spacing[0])]),
    );
    put(
        i,
        TAG_SPACING_BETWEEN_SLICES,
        VR::DS,
        text(&ds(g.spacing[2])),
    );
    put(
        i,
        TAG_IMAGE_ORIENTATION_PATIENT,
        VR::DS,
        strs([row.x, row.y, row.z, col.x, col.y, col.z].map(ds)),
    );
    put(
        i,
        TAG_IMAGE_POSITION_PATIENT,
        VR::DS,
        strs(g.origin.to_array().map(ds)),
    );
    put(i, TAG_NUMBER_OF_FRAMES, VR::IS, text(&g.nz().to_string()));
    put(i, TAG_ROWS, VR::US, PrimitiveValue::from(g.ny() as u16));
    put(i, TAG_COLUMNS, VR::US, PrimitiveValue::from(g.nx() as u16));
    item
}

/// Build the RT Structure Set of `masks`, the ROI masks of `phantom` (on
/// the grid `planes` names), for the CT series `ct`. Fails when the CT series lacks a value the Source
/// Series Information needs.
pub(crate) fn build(
    header: &Header,
    ct: &CtSeries,
    planes: &Planes,
    masks: &[RoiMask],
    phantom: &Phantom,
) -> Result<Extra, String> {
    let uids = &header.uids;
    let structures = phantom.structures();
    let contour_grid = match planes {
        Planes::Ct => ct.grid(),
        Planes::Internal(g) => g,
    };
    let grid_name = match planes {
        Planes::Ct => ct.grid_label(),
        Planes::Internal(g) => grid_label(g),
    };
    let description = header.series_description(&format!(" RTSS {} {grid_name}", planes.name()));
    let source_series = ct_source_series(header, ct)?;
    // Every ROI, in structure order, whether or not it has a voxel here.
    let rois: Vec<(&StructureInfo, RoiContours)> = structures
        .par_iter()
        .filter(|info| info.roi)
        .map(|info| {
            let contours = masks
                .iter()
                .find(|m| m.id == info.id)
                .map(|m| contours_of(phantom, m, contour_grid))
                .unwrap_or_default();
            (info, contours)
        })
        .collect();
    let pixel_planes = match planes {
        Planes::Ct => None,
        Planes::Internal(g) => Some(source_pixel_planes(g)),
    };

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
    put_seq(o, TAG_SOURCE_SERIES_INFORMATION_SEQ, vec![source_series]);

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
                        if pixel_planes.is_none() {
                            put_seq(
                                &mut c,
                                TAG_CONTOUR_IMAGE_SEQ,
                                vec![sop_ref(CT_IMAGE_STORAGE, &uids.sop(*k))],
                            );
                        }
                        put(&mut c, TAG_CONTOUR_GEOMETRIC_TYPE, VR::CS, text(kind));
                        put(
                            &mut c,
                            TAG_NUMBER_OF_CONTOUR_POINTS,
                            VR::IS,
                            text(&points.len().to_string()),
                        );
                        put(&mut c, TAG_CONTOUR_DATA, VR::DS, strs(contour_data(points)));
                        c
                    })
                    .collect::<Vec<_>>();
                let mut item = InMemDicomObject::new_empty();
                let [r, g, b] = info.color;
                put(
                    &mut item,
                    TAG_ROI_DISPLAY_COLOR,
                    VR::IS,
                    strs([r, g, b].map(|v| v.to_string())),
                );
                if let Some(planes) = &pixel_planes {
                    put_seq(
                        &mut item,
                        TAG_SOURCE_PIXEL_PLANES_CHARACTERISTICS_SEQ,
                        vec![planes.clone()],
                    );
                }
                if !items.is_empty() {
                    put_seq(&mut item, TAG_CONTOUR_SEQ, items);
                }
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
                let codes = codes::roi(info, header.geometric());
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

    Ok(Extra {
        dirs: header.dirs("RTSTRUCT", &description, &uids.rtstruct_series),
        file_name: "RTSTRUCT.dcm".to_owned(),
        sop_class: RT_STRUCTURE_SET_STORAGE,
        object: finish(obj, RT_STRUCTURE_SET_STORAGE, &uids.rtstruct_sop),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_series_needs_every_value() {
        let values = [
            (TAG_MODALITY, VR::CS, "Modality", "CT"),
            (TAG_SERIES_DESCRIPTION, VR::LO, "Series Description", " "),
        ];
        let err = source_series_item(&values).unwrap_err();
        assert!(err.contains("Series Description"), "{err}");
        assert!(source_series_item(&values[..1]).is_ok());
    }
}
