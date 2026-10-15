//! The ROIs as a binary Segmentation (plan-58 §7.3): one segment per ROI,
//! one frame per segment and occupied CT slice, in the CT's geometry.

use dicom_core::{PrimitiveValue, Tag, VR};
use dicom_object::InMemDicomObject;
use phantom::glam::DVec3;
use phantom::{RoiMask, StructureInfo};

use super::{
    CT_IMAGE_STORAGE, CtSeries, Extra, Header, SEG_SERIES_NUMBER, SEGMENTATION_STORAGE, code, ds,
    finish, put, put_seq, sop_ref, strs, text,
};

const TAG_IMAGE_TYPE: Tag = Tag(0x0008, 0x0008);
const TAG_REFERENCED_SERIES_SEQ: Tag = Tag(0x0008, 0x1115);
const TAG_REFERENCED_INSTANCE_SEQ: Tag = Tag(0x0008, 0x114A);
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
const TAG_SEGMENTED_PROPERTY_TYPE_MODIFIER_CODE_SEQ: Tag = Tag(0x0062, 0x0011);
const TAG_CONTENT_LABEL: Tag = Tag(0x0070, 0x0080);
const TAG_CONTENT_DESCRIPTION: Tag = Tag(0x0070, 0x0081);
const TAG_CONTENT_CREATOR_NAME: Tag = Tag(0x0070, 0x0084);
const TAG_SHARED_FG_SEQ: Tag = Tag(0x5200, 0x9229);
const TAG_PER_FRAME_FG_SEQ: Tag = Tag(0x5200, 0x9230);
const TAG_PIXEL_DATA: Tag = Tag(0x7FE0, 0x0010);

/// Build the Segmentation of `masks` over the CT series `ct`.
pub(super) fn build(
    header: &Header,
    ct: &CtSeries,
    masks: &[RoiMask],
    structures: &[StructureInfo],
) -> Extra {
    let g = ct.grid();
    let uids = &header.uids;
    let (nx, ny) = (g.nx(), g.ny());
    let frame_len = nx * ny;
    let description = format!("Phantom seed {} segments", header.seed());

    // Frames, segment by segment, slice by slice; bits packed across frame
    // boundaries, least significant bit first.
    let mut frames: Vec<(u16, usize)> = Vec::new();
    let mut bits: Vec<u8> = Vec::new();
    for (n, m) in masks.iter().enumerate() {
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

    let mut obj = header.base(
        SEGMENTATION_STORAGE,
        &uids.seg_sop,
        "SEG",
        &uids.seg_series,
        SEG_SERIES_NUMBER,
        &description,
    );
    let o = &mut obj;
    header.put_frame_of_reference(o);
    put(o, TAG_DEVICE_SERIAL_NUMBER, VR::LO, text("0"));
    put(o, TAG_INSTANCE_NUMBER, VR::IS, text("1"));
    put(
        o,
        TAG_IMAGE_TYPE,
        VR::CS,
        strs(["DERIVED", "PRIMARY"].map(String::from)),
    );
    put(o, TAG_CONTENT_LABEL, VR::CS, text("PHANTOM"));
    put(o, TAG_CONTENT_DESCRIPTION, VR::LO, text(&description));
    put(o, TAG_CONTENT_CREATOR_NAME, VR::PN, text(""));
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
        masks
            .iter()
            .enumerate()
            .filter_map(|(n, m)| {
                let info = structures.get((m.id as usize).checked_sub(1)?)?;
                Some(segment_item((n + 1) as u16, info))
            })
            .collect(),
    );

    // Dimensions: segment, then position.
    let dim_uid = uids.other("seg-dimensions");
    let mut org = InMemDicomObject::new_empty();
    put(
        &mut org,
        TAG_DIMENSION_ORGANIZATION_UID,
        VR::UI,
        text(&dim_uid),
    );
    put_seq(o, TAG_DIMENSION_ORGANIZATION_SEQ, vec![org]);
    let dim = |index: Tag, group: Tag| {
        let mut item = InMemDicomObject::new_empty();
        put(
            &mut item,
            TAG_DIMENSION_ORGANIZATION_UID,
            VR::UI,
            text(&dim_uid),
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
    let (row, col) = (g.direction.x_axis, g.direction.y_axis);
    let mut measures = InMemDicomObject::new_empty();
    put(
        &mut measures,
        TAG_PIXEL_SPACING,
        VR::DS,
        strs([ds(g.spacing[1]), ds(g.spacing[0])]),
    );
    put(
        &mut measures,
        TAG_SLICE_THICKNESS,
        VR::DS,
        text(&ds(g.slab_thickness_mm)),
    );
    put(
        &mut measures,
        TAG_SPACING_BETWEEN_SLICES,
        VR::DS,
        text(&ds(g.spacing[2])),
    );
    let mut orientation = InMemDicomObject::new_empty();
    put(
        &mut orientation,
        TAG_IMAGE_ORIENTATION_PATIENT,
        VR::DS,
        strs([row.x, row.y, row.z, col.x, col.y, col.z].map(ds)),
    );
    let mut shared = InMemDicomObject::new_empty();
    put_seq(&mut shared, TAG_PIXEL_MEASURES_SEQ, vec![measures]);
    put_seq(&mut shared, TAG_PLANE_ORIENTATION_SEQ, vec![orientation]);
    put_seq(o, TAG_SHARED_FG_SEQ, vec![shared]);

    // Per-frame functional groups.
    let per_frame = frames
        .iter()
        .map(|&(segment, k)| {
            let ct_sop = uids.sop(k);
            let mut source = sop_ref(CT_IMAGE_STORAGE, &ct_sop);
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
            let ipp = g.voxel_to_world(DVec3::new(0.0, 0.0, k as f64));
            let mut position = InMemDicomObject::new_empty();
            put(
                &mut position,
                TAG_IMAGE_POSITION_PATIENT,
                VR::DS,
                strs(ipp.to_array().map(ds)),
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
        text(&uids.series),
    );
    put_seq(
        &mut series,
        TAG_REFERENCED_INSTANCE_SEQ,
        (0..ct.len())
            .map(|k| sop_ref(CT_IMAGE_STORAGE, &uids.sop(k)))
            .collect(),
    );
    put_seq(o, TAG_REFERENCED_SERIES_SEQ, vec![series]);

    put(o, TAG_PIXEL_DATA, VR::OB, PrimitiveValue::U8(bits.into()));

    Extra {
        dirs: header.dirs("SEG", &description, &uids.seg_series),
        file_name: "SEG.dcm".to_owned(),
        sop_class: SEGMENTATION_STORAGE,
        object: finish(obj, SEGMENTATION_STORAGE, &uids.seg_sop),
    }
}

/// One item of the Segment Sequence.
fn segment_item(number: u16, info: &StructureInfo) -> InMemDicomObject {
    let mut item = InMemDicomObject::new_empty();
    put(
        &mut item,
        TAG_SEGMENT_NUMBER,
        VR::US,
        PrimitiveValue::from(number),
    );
    put(&mut item, TAG_SEGMENT_LABEL, VR::LO, text(&info.name));
    put(
        &mut item,
        TAG_SEGMENT_ALGORITHM_TYPE,
        VR::CS,
        text("AUTOMATIC"),
    );
    put(
        &mut item,
        TAG_SEGMENT_ALGORITHM_NAME,
        VR::LO,
        text("dicom-browser phantom"),
    );
    put_seq(
        &mut item,
        TAG_SEGMENTED_PROPERTY_CATEGORY_CODE_SEQ,
        vec![code("123037004", "SCT", "Anatomical Structure")],
    );
    let (base, side) = match info.key.rsplit_once('_') {
        Some((base, "l")) => (base, Some(code("7771000", "SCT", "Left"))),
        Some((base, "r")) => (base, Some(code("24028007", "SCT", "Right"))),
        _ => (info.key.as_str(), None),
    };
    let (value, meaning) = property_type(base);
    let mut kind = code(value, "SCT", meaning);
    if let Some(side) = side {
        put_seq(
            &mut kind,
            TAG_SEGMENTED_PROPERTY_TYPE_MODIFIER_CODE_SEQ,
            vec![side],
        );
    }
    put_seq(&mut item, TAG_SEGMENTED_PROPERTY_TYPE_CODE_SEQ, vec![kind]);
    put(
        &mut item,
        TAG_RECOMMENDED_DISPLAY_CIELAB,
        VR::US,
        PrimitiveValue::U16(srgb_to_dicom_lab(info.color).into_iter().collect()),
    );
    item
}

/// SNOMED CT code of a structure, by its key without laterality.
fn property_type(key: &str) -> (&'static str, &'static str) {
    match key {
        "external" => ("38266002", "Entire body"),
        "brain" => ("12738006", "Brain"),
        "eye" => ("81745001", "Eye"),
        "lens" => ("78076003", "Lens of eye"),
        "skull" => ("89546000", "Skull"),
        "ventricles_lat" => ("66720007", "Lateral ventricle"),
        "optic_nerve" => ("18234004", "Optic nerve"),
        "lacrimal" => ("13561001", "Lacrimal gland"),
        "mandible" => ("91609006", "Mandible"),
        "teeth" => ("38199008", "Tooth"),
        "oral_cavity" => ("74262004", "Oral cavity"),
        "hippocampus" => ("5300000", "Hippocampus"),
        "brainstem" => ("15926001", "Brainstem"),
        "cerebellum" => ("113305005", "Cerebellum"),
        "pituitary" => ("56329008", "Pituitary"),
        "spinal_cord" => ("2748008", "Spinal cord"),
        "esophagus" => ("32849002", "Esophagus"),
        "larynx" => ("4596009", "Larynx"),
        "trachea" => ("44567001", "Trachea"),
        "thyroid" => ("69748006", "Thyroid"),
        "parotid" => ("45289007", "Parotid gland"),
        "submandibular" => ("54019009", "Submandibular gland"),
        "hyoid" => ("21387005", "Hyoid bone"),
        "carotid" => ("69105007", "Carotid Artery"),
        "jugular" => ("12123001", "Internal jugular vein"),
        "vertebral_a" => ("85234005", "Vertebral artery"),
        "c1" => ("14806007", "C1 vertebra"),
        "c2" => ("39976000", "C2 vertebra"),
        "c3" => ("113205007", "C3 vertebra"),
        "c4" => ("5329002", "C4 vertebra"),
        "c5" => ("36978003", "C5 vertebra"),
        "c6" => ("36054005", "C6 vertebra"),
        "c7" => ("87391001", "C7 vertebra"),
        "t1" => ("64864005", "T1 vertebra"),
        "t2" => ("53733008", "T2 vertebra"),
        "t3" => ("1626008", "T3 vertebra"),
        _ => ("85756007", "Tissue"),
    }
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
