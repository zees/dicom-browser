//! Pulling the bundle-level metadata out of an RT object's header.
//!
//! Everything here is a pure function of a (partially read) `DicomObject`: no
//! retrieval, no state. That is what lets the same three `*_info` builders feed
//! both a live scan and the RT bundle cache that stores their output.

use log::warn;

use dicom_core::{Tag, value::Value as DicomValue};
use dicom_object::DefaultDicomObject;

use crate::backend::RetrieveRef;
use crate::model::{RtDoseInfo, RtPlanImageRef, RtPlanInfo, RtStructInfo};

// ---------------------------------------------------------------------------
// DICOM tag constants
// ---------------------------------------------------------------------------

const TAG_RT_PLAN_LABEL: Tag = Tag(0x300A, 0x0002);
const TAG_RT_PLAN_NAME: Tag = Tag(0x300A, 0x0003);
const TAG_RT_PLAN_DATE: Tag = Tag(0x300A, 0x0006);
const TAG_RT_PLAN_TIME: Tag = Tag(0x300A, 0x0007);
const TAG_BEAM_SEQ: Tag = Tag(0x300A, 0x00B0);
const TAG_ION_BEAM_SEQ: Tag = Tag(0x300A, 0x03A2); // RT Ion Plan's BeamSequence
const TAG_REF_STRUCT_SET_SEQ: Tag = Tag(0x300C, 0x0060); // RTPLAN → RTSTRUCT
const TAG_REF_RT_PLAN_SEQ: Tag = Tag(0x300C, 0x0002); // RTDOSE → RTPLAN
const TAG_STRUCT_SET_LABEL: Tag = Tag(0x3006, 0x0002);
const TAG_STRUCT_SET_DATE: Tag = Tag(0x3006, 0x0008);
const TAG_STRUCT_SET_TIME: Tag = Tag(0x3006, 0x0009);
const TAG_STRUCT_SET_ROI_SEQ: Tag = Tag(0x3006, 0x0020);
const TAG_DOSE_COMMENT: Tag = Tag(0x3004, 0x0006);
const TAG_DOSE_TYPE: Tag = Tag(0x3004, 0x0004);
const TAG_DOSE_SUMMATION_TYPE: Tag = Tag(0x3004, 0x000A);
const TAG_REF_SOP_CLASS_UID: Tag = Tag(0x0008, 0x1150);
const TAG_REF_SOP_INSTANCE_UID: Tag = Tag(0x0008, 0x1155);
const TAG_BEAM_NUMBER: Tag = Tag(0x300A, 0x00C0);
const TAG_REF_REFERENCE_IMAGE_SEQ: Tag = Tag(0x300C, 0x0042); // per beam: plan → DRR
const TAG_PLAN_OVERVIEW_SEQ: Tag = Tag(0x300C, 0x0116); // RTDOSE Plan Overview Sequence
const TAG_REF_FRACTION_GROUP_SEQ: Tag = Tag(0x300C, 0x0022); // nested in (300C,0002)
const TAG_REF_BEAM_SEQ: Tag = Tag(0x300C, 0x0004); // nested in (300C,0022)
const TAG_REF_BEAM_NUMBER: Tag = Tag(0x300C, 0x0006);
const TAG_FRAME_OF_REFERENCE: Tag = Tag(0x0020, 0x0052);
// RTDOSE grid geometry (all read by the partial read — they sort before the
// stop tag (300C,0117)):
const TAG_IMAGE_POSITION: Tag = Tag(0x0020, 0x0032);
const TAG_IMAGE_ORIENTATION: Tag = Tag(0x0020, 0x0037);
const TAG_NUMBER_OF_FRAMES: Tag = Tag(0x0028, 0x0008);
const TAG_ROWS: Tag = Tag(0x0028, 0x0010);
const TAG_COLS: Tag = Tag(0x0028, 0x0011);
const TAG_PIXEL_SPACING: Tag = Tag(0x0028, 0x0030);
const TAG_GRID_FRAME_OFFSET_VEC: Tag = Tag(0x3004, 0x000C);

// ---------------------------------------------------------------------------
// Partial-read stop tags
// ---------------------------------------------------------------------------
//
// Discovery only needs a handful of header-level attributes and reference sequences
// from each instance, never the trailing payload. These stop tags are passed to
// `DicomBackend::get_instance_object_until`, whose `read_until` semantics stop at the
// first root element with tag `>= stop_tag` and exclude it. Each stop tag is chosen to
// include everything read below while skipping the heavy payload that follows.

/// RTSTRUCT: read through ROI Contour Sequence (3006,0039), stopping before RT ROI
/// Observations Sequence (3006,0080).
///
/// The contour data is included deliberately: it buys the ROI outlines drawn on
/// the bundle preview (`super::preview`). Over C-MOVE it has crossed the wire by
/// the time this runs anyway — only parsing is bounded there — so the sweep uses
/// this directly. Where the stop tag bounds the transfer, the sweep reads up to
/// [`TAG_STOP_RTSTRUCT_HEADER`] instead and the preview pass uses this one, for
/// only the structure sets a card draws.
pub(super) const TAG_STOP_RTSTRUCT: Tag = Tag(0x3006, 0x0080);

/// RTSTRUCT header only: up to, not including, ROI Contour Sequence
/// (3006,0039) — the contour payload, megabytes for a clinical structure set.
/// Every attribute `rtstruct_info` reads comes before it. Used where the backend
/// stops the transfer at the stop tag, like [`TAG_STOP_RTDOSE_HEADER`]; the
/// contours are fetched later, in the background, only for the cards that draw
/// them.
pub(super) const TAG_STOP_RTSTRUCT_HEADER: Tag = Tag(0x3006, 0x0039);

/// RTPLAN: read through Referenced Structure Set Sequence (300C,0060). This also
/// covers Beam Sequence (300A,00B0) and an RT Ion Plan's Ion Beam Sequence
/// (300A,03A2), needed for the beam count and for each beam's Referenced
/// Reference Image Sequence (300C,0042) nested in them. RT Plans carry no
/// bulk pixel payload, so the modest extra depth is acceptable.
pub(super) const TAG_STOP_RTPLAN: Tag = Tag(0x300C, 0x0061);

/// RTDOSE: read through Pixel Data (7FE0,0010), which also covers Plan Overview
/// Sequence (300C,0116) — the farthest reference sequence we consult.
///
/// Same reasoning as [`TAG_STOP_RTSTRUCT`]: the dose grid is already on the wire,
/// and parsing it is what lets the sweep render the dose slice on the bundle card
/// without a second retrieval.
pub(super) const TAG_STOP_RTDOSE: Tag = Tag(0x7FE0, 0x0011);

/// RTDOSE header only: up to, not including, Pixel Data (7FE0,0010). Every
/// attribute `dose_info` reads comes before it. Used where the backend stops
/// the transfer at the stop tag (`DicomBackend::stop_tag_bounds_transfer`):
/// the grid is then fetched later, in the background, only for the doses a
/// card shows.
pub(super) const TAG_STOP_RTDOSE_HEADER: Tag = Tag(0x7FE0, 0x0010);

// ---------------------------------------------------------------------------
// DICOM primitive helpers
// ---------------------------------------------------------------------------

fn prim_str(obj: &DefaultDicomObject, tag: Tag) -> String {
    obj.element(tag)
        .ok()
        .and_then(|e| match e.value() {
            DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
            _ => None,
        })
        .unwrap_or_default()
}

fn seq_len(obj: &DefaultDicomObject, tag: Tag) -> usize {
    obj.element(tag)
        .ok()
        .and_then(|e| match e.value() {
            DicomValue::Sequence(seq) => Some(seq.items().len()),
            _ => None,
        })
        .unwrap_or(0)
}

/// Extract the first Referenced SOP Instance UID from a flat sequence tag.
fn first_ref_sop_uid(obj: &DefaultDicomObject, seq_tag: Tag) -> Option<String> {
    let elem = obj.element(seq_tag).ok()?;
    let DicomValue::Sequence(seq) = elem.value() else {
        return None;
    };
    let item = seq.items().first()?;
    let uid = item
        .element(TAG_REF_SOP_INSTANCE_UID)
        .ok()
        .and_then(|e| match e.value() {
            DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
            _ => None,
        })?;
    if uid.is_empty() { None } else { Some(uid) }
}

/// Extract the referenced RT Structure Set UID nested inside the Plan Overview
/// Sequence (300C,0116): each item may carry a Referenced Structure Set Sequence
/// (300C,0060) whose first item holds the Referenced SOP Instance UID (0008,1155).
///
/// Newer composite RT Dose objects place the structure-set link here instead of (or
/// in addition to) the top-level Referenced Structure Set Sequence, so this is used
/// as a fallback when the top-level reference is absent. Returns the first non-empty
/// UID found across the Plan Overview items.
fn plan_overview_ref_rtstruct_uid(obj: &DefaultDicomObject) -> Option<String> {
    let elem = obj.element(TAG_PLAN_OVERVIEW_SEQ).ok()?;
    let DicomValue::Sequence(po_seq) = elem.value() else {
        return None;
    };
    for po_item in po_seq.items() {
        let Ok(ss_elem) = po_item.element(TAG_REF_STRUCT_SET_SEQ) else {
            continue;
        };
        let DicomValue::Sequence(ss_seq) = ss_elem.value() else {
            continue;
        };
        for ss_item in ss_seq.items() {
            let uid = ss_item
                .element(TAG_REF_SOP_INSTANCE_UID)
                .ok()
                .and_then(|e| match e.value() {
                    DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
                    _ => None,
                })
                .unwrap_or_default();
            if !uid.is_empty() {
                return Some(uid);
            }
        }
    }
    None
}

/// Referenced Beam Number for a BEAM dose: ReferencedRTPlanSequence (300C,0002)
/// → ReferencedFractionGroupSequence (300C,0022) → ReferencedBeamSequence
/// (300C,0004) → Referenced Beam Number (300C,0006). Returns the first number
/// found; `None` when any level is absent (lenient — plenty of doses omit it).
fn referenced_beam_number(obj: &DefaultDicomObject) -> Option<i32> {
    let elem = obj.element(TAG_REF_RT_PLAN_SEQ).ok()?;
    let DicomValue::Sequence(plan_seq) = elem.value() else {
        return None;
    };
    for plan_item in plan_seq.items() {
        let Ok(fg_elem) = plan_item.element(TAG_REF_FRACTION_GROUP_SEQ) else {
            continue;
        };
        let DicomValue::Sequence(fg_seq) = fg_elem.value() else {
            continue;
        };
        for fg_item in fg_seq.items() {
            let Ok(beam_elem) = fg_item.element(TAG_REF_BEAM_SEQ) else {
                continue;
            };
            let DicomValue::Sequence(beam_seq) = beam_elem.value() else {
                continue;
            };
            for beam_item in beam_seq.items() {
                if let Ok(e) = beam_item.element(TAG_REF_BEAM_NUMBER)
                    && let DicomValue::Primitive(pv) = e.value()
                    && let Ok(n) = pv.to_str().trim().parse::<i32>()
                {
                    return Some(n);
                }
            }
        }
    }
    None
}

/// Every image a beam of the plan names in its Referenced Reference Image
/// Sequence (300C,0042), across Beam Sequence (300A,00B0) and Ion Beam Sequence
/// (300A,03A2), in plan order and each SOP UID once.
///
/// This is the only plan → image link the bundles use. RT Images that only
/// point back at the plan (portal images) are deliberately not followed.
fn plan_image_refs(obj: &DefaultDicomObject) -> Vec<RtPlanImageRef> {
    let item_str = |item: &dicom_object::InMemDicomObject, tag: Tag| -> String {
        item.element(tag)
            .ok()
            .and_then(|e| match e.value() {
                DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
                _ => None,
            })
            .unwrap_or_default()
    };
    let mut refs: Vec<RtPlanImageRef> = Vec::new();
    for beam_seq_tag in [TAG_BEAM_SEQ, TAG_ION_BEAM_SEQ] {
        let Ok(elem) = obj.element(beam_seq_tag) else {
            continue;
        };
        let DicomValue::Sequence(beams) = elem.value() else {
            continue;
        };
        for beam in beams.items() {
            let Ok(ref_elem) = beam.element(TAG_REF_REFERENCE_IMAGE_SEQ) else {
                continue;
            };
            let DicomValue::Sequence(images) = ref_elem.value() else {
                continue;
            };
            let beam_number = match item_str(beam, TAG_BEAM_NUMBER).parse::<i32>() {
                Ok(n) => n,
                Err(_) => {
                    warn!(
                        "[rt_bundle_worker] beam with reference images but no usable Beam Number; skipped"
                    );
                    continue;
                }
            };
            for image in images.items() {
                let sop_uid = item_str(image, TAG_REF_SOP_INSTANCE_UID);
                if sop_uid.is_empty() || refs.iter().any(|r| r.sop_uid == sop_uid) {
                    continue;
                }
                refs.push(RtPlanImageRef {
                    beam_number,
                    sop_uid,
                    sop_class_uid: item_str(image, TAG_REF_SOP_CLASS_UID),
                });
            }
        }
    }
    refs
}

/// Parse a multi-valued numeric attribute (DS/IS list) into floats. Values may
/// arrive pre-split by the parser or as one backslash-joined string.
fn float_list(obj: &DefaultDicomObject, tag: Tag) -> Option<Vec<f32>> {
    let values: Vec<f32> = obj
        .element(tag)
        .ok()?
        .strings()
        .ok()?
        .iter()
        .flat_map(|s| s.split('\\'))
        .filter_map(|s| s.trim().parse::<f32>().ok())
        .collect();
    if values.is_empty() {
        None
    } else {
        Some(values)
    }
}

fn usize_at(obj: &DefaultDicomObject, tag: Tag) -> Option<usize> {
    obj.element(tag)
        .ok()
        .and_then(|e| e.to_int::<u32>().ok())
        .map(|v| v as usize)
}

/// Patient-space AABB of an RTDOSE grid, computed from header geometry only
/// (no pixel data needed). The box spans the oriented voxel grid padded by
/// half a spacing on every side. `None` when the geometry is missing or
/// degenerate — callers treat that as "extent unknown".
fn dose_extent_mm(obj: &DefaultDicomObject) -> Option<([f32; 3], [f32; 3])> {
    let ipp = float_list(obj, TAG_IMAGE_POSITION).filter(|v| v.len() >= 3)?;
    let spacing = float_list(obj, TAG_PIXEL_SPACING).filter(|v| v.len() >= 2)?;
    let (row_sp, col_sp) = (spacing[0], spacing[1]);
    let rows = usize_at(obj, TAG_ROWS)?;
    let cols = usize_at(obj, TAG_COLS)?;
    if rows == 0 || cols == 0 || row_sp <= 0.0 || col_sp <= 0.0 {
        return None;
    }
    let nframes = usize_at(obj, TAG_NUMBER_OF_FRAMES).unwrap_or(1).max(1);

    // IOP: first triplet = direction of increasing column index, second =
    // increasing row index (same convention as the MPR viewer). Identity when
    // absent — RT doses are usually axis-aligned.
    let iop = float_list(obj, TAG_IMAGE_ORIENTATION)
        .filter(|v| v.len() >= 6)
        .unwrap_or_else(|| vec![1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
    let col_dir = [iop[0], iop[1], iop[2]];
    let row_dir = [iop[3], iop[4], iop[5]];
    let normal = [
        col_dir[1] * row_dir[2] - col_dir[2] * row_dir[1],
        col_dir[2] * row_dir[0] - col_dir[0] * row_dir[2],
        col_dir[0] * row_dir[1] - col_dir[1] * row_dir[0],
    ];

    // Per-frame offsets along the normal; a single frame defaults to [0].
    // Taken relative to the first entry: an absolute vector (starting at the
    // IPP's position) would otherwise shift the extent by that position again.
    let offsets = float_list(obj, TAG_GRID_FRAME_OFFSET_VEC).unwrap_or_else(|| vec![0.0; nframes]);
    let off_first = offsets.first().copied().unwrap_or(0.0);
    let (off_lo, off_hi) = offsets
        .iter()
        .map(|o| o - off_first)
        .fold((0.0_f32, 0.0_f32), |(lo, hi), o| (lo.min(o), hi.max(o)));
    let slice_sp = if offsets.len() >= 2 {
        ((offsets[1] - offsets[0]).abs()).max(f32::EPSILON)
    } else {
        1.0
    };

    // Voxel-centre parameter ranges padded by half a spacing on every side.
    let c_range = [-0.5, cols as f32 - 0.5];
    let r_range = [-0.5, rows as f32 - 0.5];
    let k_range = [off_lo - slice_sp / 2.0, off_hi + slice_sp / 2.0];

    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for &c in &c_range {
        for &r in &r_range {
            for &k in &k_range {
                for axis in 0..3 {
                    let p = ipp[axis]
                        + col_dir[axis] * c * col_sp
                        + row_dir[axis] * r * row_sp
                        + normal[axis] * k;
                    min[axis] = min[axis].min(p);
                    max[axis] = max[axis].max(p);
                }
            }
        }
    }
    if min.iter().any(|v| !v.is_finite()) || max.iter().any(|v| !v.is_finite()) {
        return None;
    }
    Some((min, max))
}

// ---------------------------------------------------------------------------
// Info builders
// ---------------------------------------------------------------------------
//
// One per RT modality, each turning a header-only object plus the reference it
// was fetched by into the bundle-level metadata. These are the values the RT
// bundle cache stores, so a change to any of them means bumping
// `rt_bundle_cache::RT_SCAN_GEN`.

/// Bundle-level RTPLAN metadata.
pub(super) fn plan_info(item: &RetrieveRef, obj: &DefaultDicomObject) -> RtPlanInfo {
    RtPlanInfo {
        sop_uid: item.sop_uid.clone(),
        study_uid: item.study_uid.clone(),
        series_uid: item.series_uid.clone(),
        sop_class_uid: item.sop_class_uid.clone(),
        plan_label: prim_str(obj, TAG_RT_PLAN_LABEL),
        plan_name: prim_str(obj, TAG_RT_PLAN_NAME),
        plan_date: prim_str(obj, TAG_RT_PLAN_DATE),
        plan_time: prim_str(obj, TAG_RT_PLAN_TIME),
        // A plan carries one or the other, never both.
        num_beams: seq_len(obj, TAG_BEAM_SEQ).max(seq_len(obj, TAG_ION_BEAM_SEQ)),
        referenced_rtstruct_uid: first_ref_sop_uid(obj, TAG_REF_STRUCT_SET_SEQ),
        referenced_images: plan_image_refs(obj).into(),
    }
}

/// Bundle-level RTSTRUCT metadata.
pub(super) fn rtstruct_info(item: &RetrieveRef, obj: &DefaultDicomObject) -> RtStructInfo {
    RtStructInfo {
        sop_uid: item.sop_uid.clone(),
        study_uid: item.study_uid.clone(),
        series_uid: item.series_uid.clone(),
        sop_class_uid: item.sop_class_uid.clone(),
        ss_label: prim_str(obj, TAG_STRUCT_SET_LABEL),
        ss_date: prim_str(obj, TAG_STRUCT_SET_DATE),
        ss_time: prim_str(obj, TAG_STRUCT_SET_TIME),
        num_rois: seq_len(obj, TAG_STRUCT_SET_ROI_SEQ),
        // The viewer's own parser, so the list is the one the viewer would
        // derive from the full object — it loads the images from this list
        // without waiting for that object. (3006,0010) sorts before the stop
        // tag, so the partial read has it.
        referenced_images: super::super::rtstruct_worker::parse_referenced_images(obj)
            .into_iter()
            .map(Into::into)
            .collect(),
    }
}

/// Bundle-level RTDOSE metadata.
pub(super) fn dose_info(item: &RetrieveRef, obj: &DefaultDicomObject) -> RtDoseInfo {
    // Prefer the top-level Referenced Structure Set Sequence; fall back to a
    // structure-set reference nested in the Plan Overview Sequence (newer
    // composite doses carry the link there).
    let referenced_rtstruct_uid = first_ref_sop_uid(obj, TAG_REF_STRUCT_SET_SEQ)
        .or_else(|| plan_overview_ref_rtstruct_uid(obj));
    let extent_mm = dose_extent_mm(obj);
    if extent_mm.is_none() {
        warn!(
            "[rt_bundle_worker] RTDOSE {}: grid extent unknown",
            item.sop_uid
        );
    }
    RtDoseInfo {
        sop_uid: item.sop_uid.clone(),
        study_uid: item.study_uid.clone(),
        series_uid: item.series_uid.clone(),
        sop_class_uid: item.sop_class_uid.clone(),
        dose_comment: prim_str(obj, TAG_DOSE_COMMENT),
        dose_type: prim_str(obj, TAG_DOSE_TYPE),
        dose_summation_type: prim_str(obj, TAG_DOSE_SUMMATION_TYPE),
        referenced_plan_uid: first_ref_sop_uid(obj, TAG_REF_RT_PLAN_SEQ),
        referenced_rtstruct_uid,
        referenced_beam_number: referenced_beam_number(obj),
        frame_of_reference_uid: prim_str(obj, TAG_FRAME_OF_REFERENCE),
        extent_mm,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dicom_core::value::DataSetSequence;
    use dicom_core::{DataElement, VR};
    use dicom_object::{FileMetaTableBuilder, InMemDicomObject};

    fn ref_ss_item(inst_uid: &str) -> InMemDicomObject {
        InMemDicomObject::from_element_iter(vec![DataElement::new(
            TAG_REF_SOP_INSTANCE_UID,
            VR::UI,
            inst_uid,
        )])
    }

    /// Wrap a root `InMemDicomObject` in the minimal file meta needed for a
    /// `DefaultDicomObject`.
    fn with_meta(inner: InMemDicomObject) -> DefaultDicomObject {
        let meta = FileMetaTableBuilder::new()
            .media_storage_sop_class_uid("1.2.840.10008.5.1.4.1.1.481.2") // RT Dose
            .media_storage_sop_instance_uid("1.0.dose")
            .transfer_syntax("1.2.840.10008.1.2.1")
            .build()
            .unwrap();
        inner.with_exact_meta(meta)
    }

    /// A Plan Overview Sequence item carrying a nested Referenced Structure Set
    /// Sequence yields its Referenced SOP Instance UID.
    #[test]
    fn plan_overview_yields_nested_rtstruct_uid() {
        let po_item = InMemDicomObject::from_element_iter(vec![DataElement::new(
            TAG_REF_STRUCT_SET_SEQ,
            VR::SQ,
            DicomValue::Sequence(DataSetSequence::from(vec![ref_ss_item("1.2.3.rtstruct")])),
        )]);
        let root = InMemDicomObject::from_element_iter(vec![DataElement::new(
            TAG_PLAN_OVERVIEW_SEQ,
            VR::SQ,
            DicomValue::Sequence(DataSetSequence::from(vec![po_item])),
        )]);
        let obj = with_meta(root);

        assert_eq!(
            plan_overview_ref_rtstruct_uid(&obj).as_deref(),
            Some("1.2.3.rtstruct")
        );
    }

    /// No Plan Overview Sequence (or no nested reference) yields `None`.
    #[test]
    fn plan_overview_absent_yields_none() {
        let obj = with_meta(InMemDicomObject::from_element_iter(vec![DataElement::new(
            TAG_DOSE_TYPE,
            VR::CS,
            "PHYSICAL",
        )]));
        assert_eq!(plan_overview_ref_rtstruct_uid(&obj), None);
    }

    /// Nested ReferencedFractionGroup → ReferencedBeam → Referenced Beam Number
    /// is found through all three sequence levels.
    #[test]
    fn referenced_beam_number_found_through_nesting() {
        let beam_item = InMemDicomObject::from_element_iter(vec![DataElement::new(
            TAG_REF_BEAM_NUMBER,
            VR::IS,
            "3",
        )]);
        let fg_item = InMemDicomObject::from_element_iter(vec![DataElement::new(
            TAG_REF_BEAM_SEQ,
            VR::SQ,
            DicomValue::Sequence(DataSetSequence::from(vec![beam_item])),
        )]);
        let plan_item = InMemDicomObject::from_element_iter(vec![DataElement::new(
            TAG_REF_FRACTION_GROUP_SEQ,
            VR::SQ,
            DicomValue::Sequence(DataSetSequence::from(vec![fg_item])),
        )]);
        let root = InMemDicomObject::from_element_iter(vec![DataElement::new(
            TAG_REF_RT_PLAN_SEQ,
            VR::SQ,
            DicomValue::Sequence(DataSetSequence::from(vec![plan_item])),
        )]);
        assert_eq!(referenced_beam_number(&with_meta(root)), Some(3));
    }

    /// A plan reference without the fraction-group nesting yields `None`.
    #[test]
    fn referenced_beam_number_absent_yields_none() {
        let plan_item = InMemDicomObject::from_element_iter(vec![DataElement::new(
            TAG_REF_SOP_INSTANCE_UID,
            VR::UI,
            "1.2.3.plan",
        )]);
        let root = InMemDicomObject::from_element_iter(vec![DataElement::new(
            TAG_REF_RT_PLAN_SEQ,
            VR::SQ,
            DicomValue::Sequence(DataSetSequence::from(vec![plan_item])),
        )]);
        assert_eq!(referenced_beam_number(&with_meta(root)), None);
    }

    fn image_ref_item(sop: &str) -> InMemDicomObject {
        InMemDicomObject::from_element_iter(vec![
            DataElement::new(TAG_REF_SOP_CLASS_UID, VR::UI, "1.2.840.10008.5.1.4.1.1.481.1"),
            DataElement::new(TAG_REF_SOP_INSTANCE_UID, VR::UI, sop),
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

    fn plan_object(seq_tag: Tag, beams: Vec<InMemDicomObject>) -> DefaultDicomObject {
        with_meta(InMemDicomObject::from_element_iter(vec![DataElement::new(
            seq_tag,
            VR::SQ,
            DicomValue::Sequence(DataSetSequence::from(beams)),
        )]))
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

    fn geometry_object(ipp: &str, iop: Option<&str>) -> DefaultDicomObject {
        geometry_object_with_offsets(ipp, iop, "0\\3\\6\\9\\12")
    }

    fn geometry_object_with_offsets(
        ipp: &str,
        iop: Option<&str>,
        offsets: &str,
    ) -> DefaultDicomObject {
        let mut elems = vec![
            DataElement::new(TAG_IMAGE_POSITION, VR::DS, ipp),
            DataElement::new(TAG_ROWS, VR::US, dicom_core::PrimitiveValue::from(10_u16)),
            DataElement::new(TAG_COLS, VR::US, dicom_core::PrimitiveValue::from(20_u16)),
            DataElement::new(TAG_NUMBER_OF_FRAMES, VR::IS, "5"),
            DataElement::new(TAG_PIXEL_SPACING, VR::DS, "2\\1"),
            DataElement::new(TAG_GRID_FRAME_OFFSET_VEC, VR::DS, offsets),
        ];
        if let Some(iop) = iop {
            elems.push(DataElement::new(TAG_IMAGE_ORIENTATION, VR::DS, iop));
        }
        with_meta(InMemDicomObject::from_element_iter(elems))
    }

    /// Axis-aligned grid: extent spans the voxel grid padded by half a spacing.
    /// 20 cols × 1 mm, 10 rows × 2 mm, offsets 0..12 with 3 mm slices.
    #[test]
    fn dose_extent_axis_aligned() {
        let obj = geometry_object("100\\200\\300", Some("1\\0\\0\\0\\1\\0"));
        let (min, max) = dose_extent_mm(&obj).expect("extent");
        assert!((min[0] - 99.5).abs() < 1e-3 && (max[0] - 119.5).abs() < 1e-3);
        assert!((min[1] - 199.0).abs() < 1e-3 && (max[1] - 219.0).abs() < 1e-3);
        assert!((min[2] - 298.5).abs() < 1e-3 && (max[2] - 313.5).abs() < 1e-3);
    }

    /// An absolute vector (starting at the IPP's z) and a descending one give
    /// the extent of the planes they actually describe.
    #[test]
    fn dose_extent_absolute_and_descending_offsets() {
        let iop = Some("1\\0\\0\\0\\1\\0");
        let abs = geometry_object_with_offsets("100\\200\\300", iop, "300\\303\\306\\309\\312");
        let (min, max) = dose_extent_mm(&abs).expect("extent");
        assert!((min[2] - 298.5).abs() < 1e-3 && (max[2] - 313.5).abs() < 1e-3);
        let desc = geometry_object_with_offsets("100\\200\\300", iop, "0\\-3\\-6\\-9\\-12");
        let (min, max) = dose_extent_mm(&desc).expect("extent");
        assert!((min[2] - 286.5).abs() < 1e-3 && (max[2] - 301.5).abs() < 1e-3);
    }

    /// Rows/columns swapped into Y/X by a rotated IOP still produce a valid box.
    #[test]
    fn dose_extent_rotated_iop() {
        let obj = geometry_object("0\\0\\0", Some("0\\1\\0\\1\\0\\0"));
        let (min, max) = dose_extent_mm(&obj).expect("extent");
        // Columns (1 mm × 20) now run along Y; rows (2 mm × 10) along X.
        assert!((min[1] - -0.5).abs() < 1e-3 && (max[1] - 19.5).abs() < 1e-3);
        assert!((min[0] - -1.0).abs() < 1e-3 && (max[0] - 19.0).abs() < 1e-3);
    }

    /// Missing Image Position → extent unknown.
    #[test]
    fn dose_extent_missing_geometry_yields_none() {
        let obj = with_meta(InMemDicomObject::from_element_iter(vec![
            DataElement::new(TAG_ROWS, VR::US, dicom_core::PrimitiveValue::from(10_u16)),
            DataElement::new(TAG_COLS, VR::US, dicom_core::PrimitiveValue::from(20_u16)),
        ]));
        assert_eq!(dose_extent_mm(&obj), None);
    }
}
