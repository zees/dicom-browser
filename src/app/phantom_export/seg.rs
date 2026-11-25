//! The ROIs as a binary Segmentation (plan-58 §7.3): one segment per ROI,
//! one frame per segment and occupied CT slice, in the CT's geometry.

use dicom_core::{PrimitiveValue, Tag, VR};
use dicom_object::InMemDicomObject;
use phantom::glam::DVec3;
use phantom::{RoiMask, StructureInfo};

use super::{
    CT_IMAGE_STORAGE, CtSeries, Extra, Header, SEG_SERIES_NUMBER, SEGMENTATION_STORAGE, code,
    codes, ds, finish, put, put_seq, sop_ref, strs, text,
};

const TAG_IMAGE_TYPE: Tag = Tag(0x0008, 0x0008);
const TAG_REFERENCED_SERIES_SEQ: Tag = Tag(0x0008, 0x1115);
const TAG_REFERENCED_INSTANCE_SEQ: Tag = Tag(0x0008, 0x114A);
const TAG_DEFINITION_SOURCE_SEQ: Tag = Tag(0x0008, 0x1156);
const TAG_SOURCE_IMAGE_SEQ: Tag = Tag(0x0008, 0x2112);
const TAG_DERIVATION_IMAGE_SEQ: Tag = Tag(0x0008, 0x9124);
const TAG_DERIVATION_CODE_SEQ: Tag = Tag(0x0008, 0x9215);
const TAG_DEVICE_SERIAL_NUMBER: Tag = Tag(0x0018, 0x1000);
const TAG_SLICE_THICKNESS: Tag = Tag(0x0018, 0x0050);
const TAG_SPACING_BETWEEN_SLICES: Tag = Tag(0x0018, 0x0088);
const TAG_SERIES_INSTANCE_UID: Tag = Tag(0x0020, 0x000E);
const TAG_INSTANCE_NUMBER: Tag = Tag(0x0020, 0x0013);
const TAG_IMAGE_POSITION_PATIENT: Tag = Tag(0x0020, 0x0032);
const TAG_IMAGE_ORIENTATION_PATIENT: Tag = Tag(0x0020, 0x0037);
const TAG_FRAME_CONTENT_SEQ: Tag = Tag(0x0020, 0x9111);
const TAG_PLANE_POSITION_SEQ: Tag = Tag(0x0020, 0x9113);
const TAG_PLANE_ORIENTATION_SEQ: Tag = Tag(0x0020, 0x9116);
const TAG_DIMENSION_INDEX_VALUES: Tag = Tag(0x0020, 0x9157);
const TAG_DIMENSION_ORGANIZATION_UID: Tag = Tag(0x0020, 0x9164);
const TAG_DIMENSION_INDEX_POINTER: Tag = Tag(0x0020, 0x9165);
const TAG_FUNCTIONAL_GROUP_POINTER: Tag = Tag(0x0020, 0x9167);
const TAG_DIMENSION_ORGANIZATION_SEQ: Tag = Tag(0x0020, 0x9221);
const TAG_DIMENSION_INDEX_SEQ: Tag = Tag(0x0020, 0x9222);
const TAG_SAMPLES_PER_PIXEL: Tag = Tag(0x0028, 0x0002);
const TAG_PHOTOMETRIC_INTERPRETATION: Tag = Tag(0x0028, 0x0004);
const TAG_NUMBER_OF_FRAMES: Tag = Tag(0x0028, 0x0008);
const TAG_ROWS: Tag = Tag(0x0028, 0x0010);
const TAG_COLUMNS: Tag = Tag(0x0028, 0x0011);
const TAG_PIXEL_SPACING: Tag = Tag(0x0028, 0x0030);
const TAG_BITS_ALLOCATED: Tag = Tag(0x0028, 0x0100);
const TAG_BITS_STORED: Tag = Tag(0x0028, 0x0101);
const TAG_HIGH_BIT: Tag = Tag(0x0028, 0x0102);
const TAG_PIXEL_REPRESENTATION: Tag = Tag(0x0028, 0x0103);
const TAG_LOSSY_IMAGE_COMPRESSION: Tag = Tag(0x0028, 0x2110);
const TAG_PIXEL_MEASURES_SEQ: Tag = Tag(0x0028, 0x9110);
const TAG_PURPOSE_OF_REFERENCE_CODE_SEQ: Tag = Tag(0x0040, 0xA170);
const TAG_SEGMENTATION_TYPE: Tag = Tag(0x0062, 0x0001);
const TAG_REFERENCED_ROI_NUMBER: Tag = Tag(0x3006, 0x0084);
const TAG_SEGMENT_SEQ: Tag = Tag(0x0062, 0x0002);
const TAG_SEGMENTED_PROPERTY_CATEGORY_CODE_SEQ: Tag = Tag(0x0062, 0x0003);
const TAG_SEGMENT_NUMBER: Tag = Tag(0x0062, 0x0004);
const TAG_SEGMENT_LABEL: Tag = Tag(0x0062, 0x0005);
const TAG_SEGMENT_ALGORITHM_TYPE: Tag = Tag(0x0062, 0x0008);
const TAG_SEGMENT_ALGORITHM_NAME: Tag = Tag(0x0062, 0x0009);
const TAG_SEGMENT_IDENTIFICATION_SEQ: Tag = Tag(0x0062, 0x000A);
const TAG_REFERENCED_SEGMENT_NUMBER: Tag = Tag(0x0062, 0x000B);
const TAG_RECOMMENDED_DISPLAY_CIELAB: Tag = Tag(0x0062, 0x000D);
const TAG_SEGMENTED_PROPERTY_TYPE_CODE_SEQ: Tag = Tag(0x0062, 0x000F);
const TAG_CONTENT_LABEL: Tag = Tag(0x0070, 0x0080);
const TAG_CONTENT_DESCRIPTION: Tag = Tag(0x0070, 0x0081);
const TAG_CONTENT_CREATOR_NAME: Tag = Tag(0x0070, 0x0084);
const TAG_SHARED_FG_SEQ: Tag = Tag(0x5200, 0x9229);
const TAG_PER_FRAME_FG_SEQ: Tag = Tag(0x5200, 0x9230);
const TAG_PIXEL_DATA: Tag = Tag(0x7FE0, 0x0010);

/// The image grid a SEG is written on: the source series' frame size,
/// pixel measures, orientation and, per source image, its position and
/// identity. Frames reference the image of their slice.
pub(crate) struct SegGeometry {
    pub rows: usize,
    pub cols: usize,
    /// Pixel Spacing as DICOM orders it: row spacing (between rows), then
    /// column spacing (between columns), mm.
    pub pixel_spacing: [f64; 2],
    pub slice_thickness: Option<f64>,
    pub spacing_between_slices: Option<f64>,
    /// Image Orientation (Patient): row direction, then column direction.
    pub iop: [f64; 6],
    /// The source images, in slice order; a mask's slice index `k` names
    /// `slices[k]`.
    pub slices: Vec<SegSourceSlice>,
    pub source_series_uid: String,
}

/// One image of the source series.
pub(crate) struct SegSourceSlice {
    pub ipp: [f64; 3],
    pub sop_class_uid: String,
    pub sop_instance_uid: String,
}

/// One segment's pixels: a box of the grid (`min` and `dims` as
/// `[column, row, slice]`), occupancy column fastest, then row, then slice.
pub(crate) struct SegmentMask<'a> {
    pub min: [usize; 3],
    pub dims: [usize; 3],
    pub occupancy: &'a [bool],
}

/// What a segment is: its Segment Sequence item, without the number.
pub(crate) struct SegmentDescription {
    pub label: String,
    pub color: [u8; 3],
    /// `AUTOMATIC`, `SEMIAUTOMATIC` or `MANUAL`.
    pub algorithm_type: &'static str,
    /// Required unless the type is `MANUAL`.
    pub algorithm_name: Option<String>,
    pub codes: codes::Codes,
    /// The instance the segment was made from: the Definition Source
    /// Sequence (0008,1156), one item.
    pub definition_source: Option<DefinitionSource>,
}

/// The source of a segment's definition (PS3.3 Table C.8.20-4).
pub(crate) struct DefinitionSource {
    pub sop_class_uid: String,
    pub sop_instance_uid: String,
    /// Referenced ROI Number (3006,0084): the ROI Number in the referenced
    /// instance. Required when that is an RT Structure Set.
    pub roi_number: Option<i64>,
}

/// Content Identification of a SEG.
pub(crate) struct SegContent<'a> {
    pub label: &'a str,
    pub description: &'a str,
    pub creator: &'a str,
}

/// The core of a BINARY Segmentation: everything that follows from the
/// masks and the grid. `obj` already carries the SOP common, patient, study,
/// series, frame of reference and equipment attributes; this adds the image,
/// segmentation, multi-frame functional groups, dimension organisation and
/// pixel data. Segment `n` (1-based) is `segments[n - 1]`; frames go segment
/// by segment, slice by slice, one per slice the segment has a pixel on.
pub(crate) fn write_binary_seg(
    obj: &mut InMemDicomObject,
    geometry: &SegGeometry,
    content: &SegContent,
    segments: &[(SegmentDescription, SegmentMask)],
    dimension_uid: &str,
) {
    let g = geometry;
    let (nx, ny) = (g.cols, g.rows);
    let frame_len = nx * ny;

    // Frames, segment by segment, slice by slice; bits packed across frame
    // boundaries, least significant bit first.
    let mut frames: Vec<(u16, usize)> = Vec::new();
    let mut bits: Vec<u8> = Vec::new();
    for (n, (_, m)) in segments.iter().enumerate() {
        let segment = (n + 1) as u16;
        let plane_len = m.dims[0] * m.dims[1];
        for kk in 0..m.dims[2] {
            let plane = &m.occupancy[kk * plane_len..(kk + 1) * plane_len];
            if !plane.iter().any(|v| *v) {
                continue;
            }
            let start = frames.len() * frame_len;
            frames.push((segment, m.min[2] + kk));
            bits.resize((start + frame_len).div_ceil(8), 0);
            for (p, _) in plane.iter().enumerate().filter(|(_, v)| **v) {
                let (ii, jj) = (p % m.dims[0], p / m.dims[0]);
                let bit = start + (m.min[1] + jj) * nx + m.min[0] + ii;
                bits[bit >> 3] |= 1 << (bit & 7);
            }
        }
    }
    if bits.len() % 2 == 1 {
        bits.push(0);
    }

    let o = obj;
    put(o, TAG_INSTANCE_NUMBER, VR::IS, text("1"));
    put(
        o,
        TAG_IMAGE_TYPE,
        VR::CS,
        strs(["DERIVED", "PRIMARY"].map(String::from)),
    );
    put(o, TAG_CONTENT_LABEL, VR::CS, text(content.label));
    put(o, TAG_CONTENT_DESCRIPTION, VR::LO, text(content.description));
    put(o, TAG_CONTENT_CREATOR_NAME, VR::PN, text(content.creator));
    put(o, TAG_SAMPLES_PER_PIXEL, VR::US, PrimitiveValue::from(1u16));
    put(
        o,
        TAG_PHOTOMETRIC_INTERPRETATION,
        VR::CS,
        text("MONOCHROME2"),
    );
    put(o, TAG_ROWS, VR::US, PrimitiveValue::from(ny as u16));
    put(o, TAG_COLUMNS, VR::US, PrimitiveValue::from(nx as u16));
    put(o, TAG_BITS_ALLOCATED, VR::US, PrimitiveValue::from(1u16));
    put(o, TAG_BITS_STORED, VR::US, PrimitiveValue::from(1u16));
    put(o, TAG_HIGH_BIT, VR::US, PrimitiveValue::from(0u16));
    put(
        o,
        TAG_PIXEL_REPRESENTATION,
        VR::US,
        PrimitiveValue::from(0u16),
    );
    put(o, TAG_LOSSY_IMAGE_COMPRESSION, VR::CS, text("00"));
    put(o, TAG_SEGMENTATION_TYPE, VR::CS, text("BINARY"));
    put(
        o,
        TAG_NUMBER_OF_FRAMES,
        VR::IS,
        text(&frames.len().to_string()),
    );

    put_seq(
        o,
        TAG_SEGMENT_SEQ,
        segments
            .iter()
            .enumerate()
            .map(|(n, (d, _))| segment_item((n + 1) as u16, d))
            .collect(),
    );

    // Dimensions: segment, then position.
    let mut org = InMemDicomObject::new_empty();
    put(
        &mut org,
        TAG_DIMENSION_ORGANIZATION_UID,
        VR::UI,
        text(dimension_uid),
    );
    put_seq(o, TAG_DIMENSION_ORGANIZATION_SEQ, vec![org]);
    let dim = |index: Tag, group: Tag| {
        let mut item = InMemDicomObject::new_empty();
        put(
            &mut item,
            TAG_DIMENSION_ORGANIZATION_UID,
            VR::UI,
            text(dimension_uid),
        );
        put(
            &mut item,
            TAG_DIMENSION_INDEX_POINTER,
            VR::AT,
            PrimitiveValue::Tags(std::iter::once(index).collect()),
        );
        put(
            &mut item,
            TAG_FUNCTIONAL_GROUP_POINTER,
            VR::AT,
            PrimitiveValue::Tags(std::iter::once(group).collect()),
        );
        item
    };
    put_seq(
        o,
        TAG_DIMENSION_INDEX_SEQ,
        vec![
            dim(
                TAG_REFERENCED_SEGMENT_NUMBER,
                TAG_SEGMENT_IDENTIFICATION_SEQ,
            ),
            dim(TAG_IMAGE_POSITION_PATIENT, TAG_PLANE_POSITION_SEQ),
        ],
    );

    // Shared functional groups: pixel measures and orientation.
    let mut measures = InMemDicomObject::new_empty();
    put(
        &mut measures,
        TAG_PIXEL_SPACING,
        VR::DS,
        strs(g.pixel_spacing.map(ds)),
    );
    if let Some(t) = g.slice_thickness {
        put(&mut measures, TAG_SLICE_THICKNESS, VR::DS, text(&ds(t)));
    }
    if let Some(s) = g.spacing_between_slices {
        put(
            &mut measures,
            TAG_SPACING_BETWEEN_SLICES,
            VR::DS,
            text(&ds(s)),
        );
    }
    let mut orientation = InMemDicomObject::new_empty();
    put(
        &mut orientation,
        TAG_IMAGE_ORIENTATION_PATIENT,
        VR::DS,
        strs(g.iop.map(ds)),
    );
    let mut shared = InMemDicomObject::new_empty();
    put_seq(&mut shared, TAG_PIXEL_MEASURES_SEQ, vec![measures]);
    put_seq(&mut shared, TAG_PLANE_ORIENTATION_SEQ, vec![orientation]);
    put_seq(o, TAG_SHARED_FG_SEQ, vec![shared]);

    // Per-frame functional groups.
    let per_frame = frames
        .iter()
        .map(|&(segment, k)| {
            let image = &g.slices[k];
            let mut source = sop_ref(&image.sop_class_uid, &image.sop_instance_uid);
            put_seq(
                &mut source,
                TAG_PURPOSE_OF_REFERENCE_CODE_SEQ,
                vec![code(
                    "121322",
                    "DCM",
                    "Source image for image processing operation",
                )],
            );
            let mut derivation = InMemDicomObject::new_empty();
            put_seq(&mut derivation, TAG_SOURCE_IMAGE_SEQ, vec![source]);
            put_seq(
                &mut derivation,
                TAG_DERIVATION_CODE_SEQ,
                vec![code("113076", "DCM", "Segmentation")],
            );

            let mut content = InMemDicomObject::new_empty();
            put(
                &mut content,
                TAG_DIMENSION_INDEX_VALUES,
                VR::UL,
                PrimitiveValue::U32([segment as u32, k as u32 + 1].into()),
            );
            let mut position = InMemDicomObject::new_empty();
            put(
                &mut position,
                TAG_IMAGE_POSITION_PATIENT,
                VR::DS,
                strs(image.ipp.map(ds)),
            );
            let mut ident = InMemDicomObject::new_empty();
            put(
                &mut ident,
                TAG_REFERENCED_SEGMENT_NUMBER,
                VR::US,
                PrimitiveValue::from(segment),
            );

            let mut item = InMemDicomObject::new_empty();
            put_seq(&mut item, TAG_DERIVATION_IMAGE_SEQ, vec![derivation]);
            put_seq(&mut item, TAG_FRAME_CONTENT_SEQ, vec![content]);
            put_seq(&mut item, TAG_PLANE_POSITION_SEQ, vec![position]);
            put_seq(&mut item, TAG_SEGMENT_IDENTIFICATION_SEQ, vec![ident]);
            item
        })
        .collect();
    put_seq(o, TAG_PER_FRAME_FG_SEQ, per_frame);

    // The source series (Common Instance Reference): the SEG viewer finds
    // its background volume through it.
    let mut series = InMemDicomObject::new_empty();
    put(
        &mut series,
        TAG_SERIES_INSTANCE_UID,
        VR::UI,
        text(&g.source_series_uid),
    );
    put_seq(
        &mut series,
        TAG_REFERENCED_INSTANCE_SEQ,
        g.slices
            .iter()
            .map(|s| sop_ref(&s.sop_class_uid, &s.sop_instance_uid))
            .collect(),
    );
    put_seq(o, TAG_REFERENCED_SERIES_SEQ, vec![series]);

    put(o, TAG_PIXEL_DATA, VR::OB, PrimitiveValue::U8(bits.into()));
}

/// Build the Segmentation of `masks` over the CT series `ct`.
pub(crate) fn build(
    header: &Header,
    ct: &CtSeries,
    masks: &[RoiMask],
    structures: &[StructureInfo],
) -> Extra {
    let g = ct.grid();
    let uids = &header.uids;
    let description = header.series_description(&format!(" SEG {}", ct.grid_label()));

    let (row, col) = (g.direction.x_axis, g.direction.y_axis);
    let geometry = SegGeometry {
        rows: g.ny(),
        cols: g.nx(),
        pixel_spacing: [g.spacing[1], g.spacing[0]],
        slice_thickness: Some(g.slab_thickness_mm),
        spacing_between_slices: Some(g.spacing[2]),
        iop: [row.x, row.y, row.z, col.x, col.y, col.z],
        slices: (0..ct.len())
            .map(|k| SegSourceSlice {
                ipp: g.voxel_to_world(DVec3::new(0.0, 0.0, k as f64)).to_array(),
                sop_class_uid: CT_IMAGE_STORAGE.to_owned(),
                sop_instance_uid: uids.sop(k),
            })
            .collect(),
        source_series_uid: uids.series.clone(),
    };
    let segments: Vec<(SegmentDescription, SegmentMask)> = masks
        .iter()
        .filter_map(|m| {
            let info = structures.get((m.id as usize).checked_sub(1)?)?;
            Some((
                SegmentDescription {
                    label: info.name.clone(),
                    color: info.color,
                    algorithm_type: "AUTOMATIC",
                    algorithm_name: Some("dicom-browser phantom".to_owned()),
                    codes: codes::segment(info, header.geometric()),
                    definition_source: None,
                },
                SegmentMask {
                    min: m.min,
                    dims: m.dims,
                    occupancy: &m.occupancy,
                },
            ))
        })
        .collect();

    let mut obj = header.base(
        SEGMENTATION_STORAGE,
        &uids.seg_sop,
        "SEG",
        &uids.seg_series,
        SEG_SERIES_NUMBER,
        &description,
    );
    header.put_frame_of_reference(&mut obj);
    put(&mut obj, TAG_DEVICE_SERIAL_NUMBER, VR::LO, text("0"));
    write_binary_seg(
        &mut obj,
        &geometry,
        &SegContent {
            label: "PHANTOM",
            description: &description,
            creator: "",
        },
        &segments,
        &uids.other("seg-dimensions"),
    );

    Extra {
        dirs: header.dirs("SEG", &description, &uids.seg_series),
        file_name: "SEG.dcm".to_owned(),
        sop_class: SEGMENTATION_STORAGE,
        object: finish(obj, SEGMENTATION_STORAGE, &uids.seg_sop),
    }
}

/// One item of the Segment Sequence.
fn segment_item(number: u16, d: &SegmentDescription) -> InMemDicomObject {
    let mut item = InMemDicomObject::new_empty();
    put(
        &mut item,
        TAG_SEGMENT_NUMBER,
        VR::US,
        PrimitiveValue::from(number),
    );
    put(&mut item, TAG_SEGMENT_LABEL, VR::LO, text(&d.label));
    put(
        &mut item,
        TAG_SEGMENT_ALGORITHM_TYPE,
        VR::CS,
        text(d.algorithm_type),
    );
    if let Some(name) = &d.algorithm_name {
        put(&mut item, TAG_SEGMENT_ALGORITHM_NAME, VR::LO, text(name));
    }
    put_seq(
        &mut item,
        TAG_SEGMENTED_PROPERTY_CATEGORY_CODE_SEQ,
        vec![d.codes.category.clone()],
    );
    put_seq(
        &mut item,
        TAG_SEGMENTED_PROPERTY_TYPE_CODE_SEQ,
        vec![d.codes.kind.clone()],
    );
    put(
        &mut item,
        TAG_RECOMMENDED_DISPLAY_CIELAB,
        VR::US,
        PrimitiveValue::U16(srgb_to_dicom_lab(d.color).into_iter().collect()),
    );
    if let Some(source) = &d.definition_source {
        let mut reference = sop_ref(&source.sop_class_uid, &source.sop_instance_uid);
        if let Some(roi) = source.roi_number {
            put(
                &mut reference,
                TAG_REFERENCED_ROI_NUMBER,
                VR::IS,
                text(&roi.to_string()),
            );
        }
        put_seq(&mut item, TAG_DEFINITION_SOURCE_SEQ, vec![reference]);
    }
    item
}

/// sRGB → DICOM-encoded CIELab (PS3.3 C.10.7.1.1: L* 0–100, a*/b* −128–127,
/// each scaled to 0–65535), D65 white. The inverse of the SEG viewer's
/// conversion.
fn srgb_to_dicom_lab([r, g, b]: [u8; 3]) -> [u16; 3] {
    let lin = |c: u8| {
        let c = c as f64 / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let (r, g, b) = (lin(r), lin(g), lin(b));
    let x = (0.4124 * r + 0.3576 * g + 0.1805 * b) / 0.95047;
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let z = (0.0193 * r + 0.1192 * g + 0.9505 * b) / 1.08883;
    let f = |t: f64| {
        if t > 0.008856 {
            t.cbrt()
        } else {
            7.787 * t + 16.0 / 116.0
        }
    };
    let (fx, fy, fz) = (f(x), f(y), f(z));
    let l = 116.0 * fy - 16.0;
    let a = 500.0 * (fx - fy);
    let bb = 200.0 * (fy - fz);
    let enc =
        |v: f64, lo: f64, span: f64| (((v - lo) / span).clamp(0.0, 1.0) * 65535.0).round() as u16;
    [
        enc(l, 0.0, 100.0),
        enc(a, -128.0, 255.0),
        enc(bb, -128.0, 255.0),
    ]
}
