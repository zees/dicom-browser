//! Pulling the bundle-level metadata out of an RT object's header — or out of
//! an archive's answer to an instance-level query that asked for the same
//! attributes (plan-57).
//!
//! Everything here is a pure function of a (partially read) data set: no
//! retrieval, no state. That is what lets the same three `*_info` builders feed
//! both a live scan and the RT bundle cache that stores their output, and run
//! unchanged on a retrieved header and on a C-FIND / QIDO-RS identifier — so the
//! two paths cannot drift. [`query_keys`] says what a query has to ask for, next
//! to the tags the builders read.

use std::collections::BTreeSet;

use log::warn;

use dicom_core::header::Header;
use dicom_core::value::DataSetSequence;
use dicom_core::{DataElement, PrimitiveValue, Tag, VR, value::Value as DicomValue};
use dicom_object::InMemDicomObject;

use crate::app::dose_worker::{DosePmRole, dose_pm_role, pm_geometry, rwvm};
use crate::backend::InstanceRef;
use crate::model::{DoseEncoding, DoseGrid, KosInfo, RtDoseInfo, RtPlanInfo, RtStructInfo};
use crate::rt_bundle_cache::RtKind;

// ---------------------------------------------------------------------------
// DICOM tag constants
// ---------------------------------------------------------------------------

const TAG_RT_PLAN_LABEL: Tag = Tag(0x300A, 0x0002);
const TAG_RT_PLAN_NAME: Tag = Tag(0x300A, 0x0003);
const TAG_RT_PLAN_DATE: Tag = Tag(0x300A, 0x0006);
const TAG_RT_PLAN_TIME: Tag = Tag(0x300A, 0x0007);
const TAG_FRACTION_GROUP_SEQ: Tag = Tag(0x300A, 0x0070);
const TAG_REF_STRUCT_SET_SEQ: Tag = Tag(0x300C, 0x0060); // RTPLAN → RTSTRUCT
const TAG_REF_RT_PLAN_SEQ: Tag = Tag(0x300C, 0x0002); // RTDOSE → RTPLAN
const TAG_STRUCT_SET_LABEL: Tag = Tag(0x3006, 0x0002);
const TAG_STRUCT_SET_DATE: Tag = Tag(0x3006, 0x0008);
const TAG_STRUCT_SET_TIME: Tag = Tag(0x3006, 0x0009);
const TAG_REF_FRAME_OF_REF_SEQ: Tag = Tag(0x3006, 0x0010);
const TAG_RT_REF_STUDY_SEQ: Tag = Tag(0x3006, 0x0012);
const TAG_RT_REF_SERIES_SEQ: Tag = Tag(0x3006, 0x0014);
const TAG_CONTOUR_IMAGE_SEQ: Tag = Tag(0x3006, 0x0016);
const TAG_STRUCT_SET_ROI_SEQ: Tag = Tag(0x3006, 0x0020);
const TAG_ROI_NUMBER: Tag = Tag(0x3006, 0x0022);
const TAG_SERIES_INSTANCE_UID: Tag = Tag(0x0020, 0x000E);
const TAG_DOSE_COMMENT: Tag = Tag(0x3004, 0x0006);
const TAG_DOSE_TYPE: Tag = Tag(0x3004, 0x0004);
const TAG_DOSE_SUMMATION_TYPE: Tag = Tag(0x3004, 0x000A);
const TAG_DOSE_UNITS: Tag = Tag(0x3004, 0x0002);
const TAG_REF_SOP_CLASS_UID: Tag = Tag(0x0008, 0x1150);
const TAG_REF_SOP_INSTANCE_UID: Tag = Tag(0x0008, 0x1155);
const TAG_PLAN_OVERVIEW_SEQ: Tag = Tag(0x300C, 0x0116); // RTDOSE Plan Overview Sequence
const TAG_REF_FRACTION_GROUP_SEQ: Tag = Tag(0x300C, 0x0020); // nested in (300C,0002)
const TAG_REF_BEAM_SEQ: Tag = Tag(0x300C, 0x0004); // nested in (300C,0020) / (300A,0070)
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
// Key Object Selection header (plan-73):
const TAG_CONCEPT_NAME_CODE_SEQ: Tag = Tag(0x0040, 0xA043);
const TAG_CODE_MEANING: Tag = Tag(0x0008, 0x0104);
const TAG_SERIES_DESCRIPTION: Tag = Tag(0x0008, 0x103E);
const TAG_CONTENT_DATE: Tag = Tag(0x0008, 0x0023);
const TAG_CONTENT_TIME: Tag = Tag(0x0008, 0x0033);
const TAG_INSTANCE_NUMBER: Tag = Tag(0x0020, 0x0013);

// ---------------------------------------------------------------------------
// Partial-read stop tags
// ---------------------------------------------------------------------------
//
// Discovery only needs a handful of header-level attributes and reference sequences
// from each instance, never the trailing payload. These stop tags are passed to
// `DicomBackend::get_instance_object_until`, whose `read_until` semantics stop at the
// first root element with tag `>= stop_tag` and exclude it. Each stop tag is chosen to
// include everything read below while skipping the heavy payload that follows.

/// RTSTRUCT: read through RT ROI Observations Sequence (3006,0080).
///
/// The contour data (3006,0039) is included deliberately: it buys the ROI
/// outlines drawn on the bundle preview (`super::preview`). Over C-MOVE it has
/// crossed the wire by the time this runs anyway — only parsing is bounded
/// there — so the sweep uses this directly. Where the stop tag bounds the
/// transfer, the sweep reads up to [`TAG_STOP_RTSTRUCT_HEADER`] instead and the
/// background pass uses this one.
///
/// The observations sort after the contours and carry each ROI's interpreted
/// type, which the bundle tree shows (plan-72) — a few hundred bytes on top of
/// the contours.
pub(super) const TAG_STOP_RTSTRUCT: Tag = Tag(0x3006, 0x0081);

/// RTSTRUCT header only: up to, not including, ROI Contour Sequence
/// (3006,0039) — the contour payload, megabytes for a clinical structure set.
/// Every attribute `rtstruct_info` reads comes before it. Used where the backend
/// stops the transfer at the stop tag, like [`TAG_STOP_RTDOSE_HEADER`]; the
/// contours are fetched later, in the background, only for the cards that draw
/// them.
pub(super) const TAG_STOP_RTSTRUCT_HEADER: Tag = Tag(0x3006, 0x0039);

/// RTPLAN: read through Referenced Structure Set Sequence (300C,0060).
///
/// Fraction Group Sequence (300A,0070), which gives the beam count, sorts
/// before Beam Sequence (300A,00B0); but (300C,0060) sorts after it, so the
/// stop tag cannot move up past the beams. RT Plans carry no bulk pixel
/// payload, so the extra depth is acceptable.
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

/// Parametric Map header (plan-73): through the Per-frame Functional Groups
/// (5200,9230), which hold every frame's position — the extent. Everything
/// else `dose_pm_info` reads comes before; the float pixels (7FE0,0008) after.
pub(super) const TAG_STOP_PM_HEADER: Tag = Tag(0x5200, 0x9231);

/// Key Object Selection: the whole document — it is small, and its references
/// (0040,A375 / 0040,A730) are what it is read for.
pub(super) const TAG_STOP_KOS: Tag = Tag(0x7FE0, 0x0000);

// ---------------------------------------------------------------------------
// Query keys
// ---------------------------------------------------------------------------
//
// What an instance-level query has to ask for so the builders below find
// every attribute they read. Kept beside the builders on purpose: a builder
// that starts reading a new attribute and a template that forgets it is the
// one way the query path could silently disagree with the retrieve path, and
// the perfect-SCP test catches exactly that.

/// An empty return key.
fn key(tag: Tag, vr: VR) -> DataElement<InMemDicomObject> {
    DataElement::new(tag, vr, PrimitiveValue::Empty)
}

/// A sequence return key: one item holding the nested keys (PS3.4
/// C.2.2.1.3). A zero-length sequence key ("everything") is avoided — its
/// meaning varies between archives.
fn seq_key(
    tag: Tag,
    nested: impl IntoIterator<Item = DataElement<InMemDicomObject>>,
) -> DataElement<InMemDicomObject> {
    DataElement::new(
        tag,
        VR::SQ,
        DicomValue::Sequence(DataSetSequence::from(vec![
            InMemDicomObject::from_element_iter(nested),
        ])),
    )
}

/// The return keys a query must ask for, as a C-FIND identifier fragment:
/// top-level keys, and sequence keys carrying one item of nested keys. The
/// same template becomes QIDO-RS `includefield` paths.
pub(super) fn query_keys(kind: RtKind) -> InMemDicomObject {
    let ref_sop = || key(TAG_REF_SOP_INSTANCE_UID, VR::UI);
    let ref_beams = || seq_key(TAG_REF_BEAM_SEQ, [key(TAG_REF_BEAM_NUMBER, VR::IS)]);
    let elems = match kind {
        RtKind::Plan => vec![
            key(TAG_RT_PLAN_LABEL, VR::SH),
            key(TAG_RT_PLAN_NAME, VR::LO),
            key(TAG_RT_PLAN_DATE, VR::DA),
            key(TAG_RT_PLAN_TIME, VR::TM),
            seq_key(TAG_FRACTION_GROUP_SEQ, [ref_beams()]),
            seq_key(TAG_REF_STRUCT_SET_SEQ, [ref_sop()]),
        ],
        RtKind::Struct => vec![
            key(TAG_STRUCT_SET_LABEL, VR::SH),
            key(TAG_STRUCT_SET_DATE, VR::DA),
            key(TAG_STRUCT_SET_TIME, VR::TM),
            // Only counted; one nested key so the items come back at all.
            seq_key(TAG_STRUCT_SET_ROI_SEQ, [key(TAG_ROI_NUMBER, VR::IS)]),
            seq_key(
                TAG_REF_FRAME_OF_REF_SEQ,
                [seq_key(
                    TAG_RT_REF_STUDY_SEQ,
                    [
                        ref_sop(),
                        seq_key(
                            TAG_RT_REF_SERIES_SEQ,
                            [
                                key(TAG_SERIES_INSTANCE_UID, VR::UI),
                                seq_key(
                                    TAG_CONTOUR_IMAGE_SEQ,
                                    [key(TAG_REF_SOP_CLASS_UID, VR::UI), ref_sop()],
                                ),
                            ],
                        ),
                    ],
                )],
            ),
        ],
        // Key Object Selections are always retrieved: their references are
        // too deep a tree to ask an archive for.
        RtKind::Kos => Vec::new(),
        RtKind::Dose => vec![
            key(TAG_DOSE_COMMENT, VR::LO),
            key(TAG_DOSE_TYPE, VR::CS),
            key(TAG_DOSE_SUMMATION_TYPE, VR::CS),
            key(TAG_DOSE_UNITS, VR::CS),
            seq_key(
                TAG_REF_RT_PLAN_SEQ,
                [
                    ref_sop(),
                    seq_key(TAG_REF_FRACTION_GROUP_SEQ, [ref_beams()]),
                ],
            ),
            seq_key(TAG_REF_STRUCT_SET_SEQ, [ref_sop()]),
            seq_key(
                TAG_PLAN_OVERVIEW_SEQ,
                [seq_key(TAG_REF_STRUCT_SET_SEQ, [ref_sop()])],
            ),
            key(TAG_FRAME_OF_REFERENCE, VR::UI),
            key(TAG_IMAGE_POSITION, VR::DS),
            key(TAG_IMAGE_ORIENTATION, VR::DS),
            key(TAG_NUMBER_OF_FRAMES, VR::IS),
            key(TAG_ROWS, VR::US),
            key(TAG_COLS, VR::US),
            key(TAG_PIXEL_SPACING, VR::DS),
            key(TAG_GRID_FRAME_OFFSET_VEC, VR::DS),
        ],
    };
    InMemDicomObject::from_element_iter(elems)
}

/// Whether a query answer carries everything [`query_keys`] asked for, so the
/// builders can trust it.
///
/// Every key of the template must be **present**. An empty value is fine: it
/// means "answered, absent in this object". Every returned sequence item must
/// carry every nested key the template's item asked for — an item with its
/// leaves dropped is the shape of an archive that answers sequences only
/// halfway. Anything else is incomplete, and the instance is retrieved
/// instead.
///
/// This cannot see a sequence cut down to its first few items; that is what
/// the per-archive verification is for.
pub(super) fn query_answer_complete(kind: RtKind, answer: &InMemDicomObject) -> bool {
    covers(&query_keys(kind), answer)
}

fn covers(template: &InMemDicomObject, answer: &InMemDicomObject) -> bool {
    template.iter().all(|want| {
        let Ok(got) = answer.element(want.tag()) else {
            return false;
        };
        let DicomValue::Sequence(want_seq) = want.value() else {
            return true;
        };
        let Some(item_template) = want_seq.items().first() else {
            return true;
        };
        match got.value() {
            DicomValue::Sequence(items) => items.items().iter().all(|i| covers(item_template, i)),
            // A zero-length value where a sequence was asked for: answered,
            // and the object has none.
            DicomValue::Primitive(p) => p.to_str().trim().is_empty(),
            DicomValue::PixelSequence(_) => false,
        }
    })
}

// ---------------------------------------------------------------------------
// DICOM primitive helpers
// ---------------------------------------------------------------------------

fn prim_str(obj: &InMemDicomObject, tag: Tag) -> String {
    obj.element(tag)
        .ok()
        .and_then(|e| match e.value() {
            DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
            _ => None,
        })
        .unwrap_or_default()
}

fn seq_items(obj: &InMemDicomObject, tag: Tag) -> Option<&[InMemDicomObject]> {
    match obj.element(tag).ok()?.value() {
        DicomValue::Sequence(seq) => Some(seq.items()),
        _ => None,
    }
}

fn seq_len(obj: &InMemDicomObject, tag: Tag) -> usize {
    seq_items(obj, tag).map_or(0, <[_]>::len)
}

/// Extract the first Referenced SOP Instance UID from a flat sequence tag.
fn first_ref_sop_uid(obj: &InMemDicomObject, seq_tag: Tag) -> Option<String> {
    let item = seq_items(obj, seq_tag)?.first()?;
    let uid = prim_str(item, TAG_REF_SOP_INSTANCE_UID);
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
fn plan_overview_ref_rtstruct_uid(obj: &InMemDicomObject) -> Option<String> {
    seq_items(obj, TAG_PLAN_OVERVIEW_SEQ)?
        .iter()
        .filter_map(|po_item| seq_items(po_item, TAG_REF_STRUCT_SET_SEQ))
        .flatten()
        .map(|ss_item| prim_str(ss_item, TAG_REF_SOP_INSTANCE_UID))
        .find(|uid| !uid.is_empty())
}

/// The Referenced Beam Numbers (300C,0006) of every Referenced Beam Sequence
/// (300C,0004) item in `groups`, in order.
fn referenced_beam_numbers(groups: &[InMemDicomObject]) -> impl Iterator<Item = i32> + '_ {
    groups
        .iter()
        .filter_map(|fg| seq_items(fg, TAG_REF_BEAM_SEQ))
        .flatten()
        .filter_map(|beam| prim_str(beam, TAG_REF_BEAM_NUMBER).parse::<i32>().ok())
}

/// Referenced Beam Number for a BEAM dose: ReferencedRTPlanSequence (300C,0002)
/// → ReferencedFractionGroupSequence (300C,0020) → ReferencedBeamSequence
/// (300C,0004) → Referenced Beam Number (300C,0006). Returns the first number
/// found; `None` when any level is absent (lenient — plenty of doses omit it).
fn referenced_beam_number(obj: &InMemDicomObject) -> Option<i32> {
    seq_items(obj, TAG_REF_RT_PLAN_SEQ)?
        .iter()
        .filter_map(|plan_item| seq_items(plan_item, TAG_REF_FRACTION_GROUP_SEQ))
        .find_map(|groups| referenced_beam_numbers(groups).next())
}

/// How many beams the plan delivers: the distinct Referenced Beam Numbers
/// across every Fraction Group Sequence (300A,0070) item. Fraction groups name
/// only the beams that are delivered, so setup beams drop out; and a beam two
/// groups share counts once, which summing Number of Beams (300A,0080) would
/// not.
///
/// `None` when the count is unknown: the RT Fraction Scheme Module is User
/// Optional, and a plan without it (or whose groups reference no beams — a
/// brachy plan) says nothing about its beams. The overview then shows no
/// count rather than 0.
fn num_tx_beams(obj: &InMemDicomObject) -> Option<usize> {
    let groups = seq_items(obj, TAG_FRACTION_GROUP_SEQ)?;
    let distinct: BTreeSet<i32> = referenced_beam_numbers(groups).collect();
    (!distinct.is_empty()).then_some(distinct.len())
}

/// Parse a multi-valued numeric attribute (DS/IS list) into floats. Values may
/// arrive pre-split by the parser or as one backslash-joined string.
fn float_list(obj: &InMemDicomObject, tag: Tag) -> Option<Vec<f32>> {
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

fn usize_at(obj: &InMemDicomObject, tag: Tag) -> Option<usize> {
    obj.element(tag)
        .ok()
        .and_then(|e| e.to_int::<u32>().ok())
        .map(|v| v as usize)
}

/// Patient-space AABB of an RTDOSE grid, computed from header geometry only
/// (no pixel data needed). The box spans the oriented voxel grid padded by
/// half a spacing on every side. `None` when the geometry is missing or
/// degenerate — callers treat that as "extent unknown".
fn dose_extent_mm(obj: &InMemDicomObject) -> Option<([f32; 3], [f32; 3])> {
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

/// Grid size and spacing of an RTDOSE, from the same header attributes as
/// [`dose_extent_mm`]. `None` without Rows and Columns.
fn dose_grid(obj: &InMemDicomObject) -> Option<DoseGrid> {
    let rows = usize_at(obj, TAG_ROWS)? as u32;
    let cols = usize_at(obj, TAG_COLS)? as u32;
    let frames = usize_at(obj, TAG_NUMBER_OF_FRAMES).unwrap_or(1).max(1) as u32;
    let pixel_spacing_mm = float_list(obj, TAG_PIXEL_SPACING)
        .filter(|v| v.len() >= 2)
        .map(|v| [v[0], v[1]]);
    let slice_step_mm = float_list(obj, TAG_GRID_FRAME_OFFSET_VEC)
        .filter(|v| v.len() >= 2)
        .map(|v| (v[1] - v[0]).abs());
    Some(DoseGrid {
        cols,
        rows,
        frames,
        pixel_spacing_mm,
        slice_step_mm,
    })
}

// ---------------------------------------------------------------------------
// Info builders
// ---------------------------------------------------------------------------
//
// One per RT modality, each turning a header-only object (or a query answer)
// plus the reference it was fetched by into the bundle-level metadata. These
// are the values the RT bundle cache stores, so a change to any of them means
// bumping `rt_bundle_cache::RT_SCAN_GEN` — and, for a new attribute, adding it
// to `query_keys`.

/// Bundle-level RTPLAN metadata.
pub(in crate::app) fn plan_info(item: &InstanceRef, obj: &InMemDicomObject) -> RtPlanInfo {
    RtPlanInfo {
        sop_uid: item.sop_uid.clone(),
        study_uid: item.study_uid.clone(),
        series_uid: item.series_uid.clone(),
        sop_class_uid: item.sop_class_uid.clone(),
        plan_label: prim_str(obj, TAG_RT_PLAN_LABEL),
        plan_name: prim_str(obj, TAG_RT_PLAN_NAME),
        plan_date: prim_str(obj, TAG_RT_PLAN_DATE),
        plan_time: prim_str(obj, TAG_RT_PLAN_TIME),
        num_tx_beams: num_tx_beams(obj),
        referenced_rtstruct_uid: first_ref_sop_uid(obj, TAG_REF_STRUCT_SET_SEQ),
    }
}

/// Bundle-level RTSTRUCT metadata.
pub(in crate::app) fn rtstruct_info(item: &InstanceRef, obj: &InMemDicomObject) -> RtStructInfo {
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
pub(in crate::app) fn dose_info(item: &InstanceRef, obj: &InMemDicomObject) -> RtDoseInfo {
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
        grid: dose_grid(obj),
        dose_units: prim_str(obj, TAG_DOSE_UNITS),
        encoding: DoseEncoding::RtDose,
        content_label: String::new(),
    }
}

/// Bundle-level metadata of a Parametric Map, from its header (plan-73).
///
/// Every map the sweep reads is kept, the ones that are no dose too — their
/// `dose_units` and `dose_type` say so ([`RtDoseInfo::is_bundle_dose`]) — so
/// none is read again on the next open. A DVH cutout keeps its Content Label.
pub(in crate::app) fn dose_pm_info(item: &InstanceRef, obj: &InMemDicomObject) -> RtDoseInfo {
    let role = dose_pm_role(obj);
    let content_label = match &role {
        Some(DosePmRole::Dose { content_label }) => content_label.clone(),
        Some(DosePmRole::DvhCutout) => crate::model::rt_bundle::PM_LABEL_DVH_CUTOUT.to_owned(),
        None => prim_str(obj, Tag(0x0070, 0x0080)),
    };
    let nframes = usize_at(obj, TAG_NUMBER_OF_FRAMES).unwrap_or(1).max(1);
    let geometry = pm_geometry(obj, nframes)
        .map_err(|e| warn!("[rt_bundle_worker] Parametric Map {}: {e}", item.sop_uid))
        .ok();
    let rows = usize_at(obj, TAG_ROWS);
    let cols = usize_at(obj, TAG_COLS);
    let extent_mm = geometry
        .as_ref()
        .zip(rows.zip(cols))
        .and_then(|(g, (rows, cols))| pm_extent_mm(g, rows, cols));
    let grid = rows.zip(cols).map(|(rows, cols)| DoseGrid {
        cols: cols as u32,
        rows: rows as u32,
        frames: nframes as u32,
        pixel_spacing_mm: geometry
            .as_ref()
            .map(|g| [g.pixel_spacing.0, g.pixel_spacing.1]),
        slice_step_mm: geometry.as_ref().and_then(|g| {
            let o = g.frame_offsets();
            (o.len() >= 2).then(|| (o[1] - o[0]).abs())
        }),
    });
    RtDoseInfo {
        sop_uid: item.sop_uid.clone(),
        study_uid: item.study_uid.clone(),
        series_uid: item.series_uid.clone(),
        sop_class_uid: item.sop_class_uid.clone(),
        dose_comment: String::new(),
        dose_type: prim_str(obj, TAG_DOSE_TYPE),
        dose_summation_type: String::new(),
        referenced_plan_uid: None,
        referenced_rtstruct_uid: None,
        referenced_beam_number: None,
        frame_of_reference_uid: prim_str(obj, TAG_FRAME_OF_REFERENCE),
        extent_mm,
        grid,
        dose_units: if rwvm(obj).is_some_and(|m| m.unit_is_gy) {
            "GY".to_owned()
        } else {
            String::new()
        },
        encoding: DoseEncoding::ParametricMap,
        content_label,
    }
}

/// Patient-space AABB of a Parametric Map's grid, padded by half a voxel, from
/// every frame's position.
fn pm_extent_mm(
    g: &crate::app::dose_worker::PmGeometry,
    rows: usize,
    cols: usize,
) -> Option<([f32; 3], [f32; 3])> {
    if rows == 0 || cols == 0 || g.positions.is_empty() {
        return None;
    }
    let (row_sp, col_sp) = g.pixel_spacing;
    let col = [g.iop[0], g.iop[1], g.iop[2]];
    let row = [g.iop[3], g.iop[4], g.iop[5]];
    let normal = [
        col[1] * row[2] - col[2] * row[1],
        col[2] * row[0] - col[0] * row[2],
        col[0] * row[1] - col[1] * row[0],
    ];
    let offsets = g.frame_offsets();
    let slice_sp = match offsets.as_slice() {
        [a, b, ..] => (b - a).abs().max(f32::EPSILON),
        _ => 1.0,
    };
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for p in &g.positions {
        for c in [-0.5, cols as f32 - 0.5] {
            for r in [-0.5, rows as f32 - 0.5] {
                for k in [-0.5 * slice_sp, 0.5 * slice_sp] {
                    for a in 0..3 {
                        let v = p[a] + col[a] * c * col_sp + row[a] * r * row_sp + normal[a] * k;
                        min[a] = min[a].min(v);
                        max[a] = max[a].max(v);
                    }
                }
            }
        }
    }
    (min.iter().chain(&max).all(|v| v.is_finite())).then_some((min, max))
}

/// Bundle-level metadata of a Key Object Selection (plan-73): its title and
/// date, and its own references (nested KOS are expanded at assembly, over the
/// KOS the sweep knows).
pub(in crate::app) fn kos_info(item: &InstanceRef, obj: &InMemDicomObject) -> KosInfo {
    let title = seq_items(obj, TAG_CONCEPT_NAME_CODE_SEQ)
        .and_then(<[_]>::first)
        .map(|c| prim_str(c, TAG_CODE_MEANING))
        .unwrap_or_default();
    KosInfo {
        sop_uid: item.sop_uid.clone(),
        study_uid: item.study_uid.clone(),
        series_uid: item.series_uid.clone(),
        sop_class_uid: item.sop_class_uid.clone(),
        title,
        series_description: prim_str(obj, TAG_SERIES_DESCRIPTION),
        content_date: prim_str(obj, TAG_CONTENT_DATE),
        content_time: prim_str(obj, TAG_CONTENT_TIME),
        instance_number: prim_str(obj, TAG_INSTANCE_NUMBER).parse().ok(),
        refs: crate::app::kos_refs::extract_references(obj, &item.sop_uid, None),
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// What a perfect archive answers to `template`: every requested key, with
    /// the object's value where it has one and empty where it has none, and
    /// every item of a requested sequence cut down to the item's keys — the
    /// dicom-gateway behaviour (plan-57, "Reference counterpart").
    pub(in crate::app::rt_bundle_worker) fn answer_through(
        template: &InMemDicomObject,
        obj: &InMemDicomObject,
    ) -> InMemDicomObject {
        let mut out = InMemDicomObject::new_empty();
        for want in template.iter() {
            let item_template = match want.value() {
                DicomValue::Sequence(s) => s.items().first(),
                _ => None,
            };
            let elem = match (obj.element(want.tag()).ok(), item_template) {
                (Some(got), Some(it)) => match got.value() {
                    DicomValue::Sequence(items) => DataElement::new(
                        want.tag(),
                        VR::SQ,
                        DicomValue::Sequence(DataSetSequence::from(
                            items
                                .items()
                                .iter()
                                .map(|i| answer_through(it, i))
                                .collect::<Vec<_>>(),
                        )),
                    ),
                    _ => got.clone(),
                },
                (Some(got), None) => got.clone(),
                (None, Some(_)) => DataElement::new(
                    want.tag(),
                    VR::SQ,
                    DicomValue::Sequence(DataSetSequence::from(Vec::<InMemDicomObject>::new())),
                ),
                (None, None) => DataElement::new(want.tag(), want.vr(), PrimitiveValue::Empty),
            };
            out.put(elem);
        }
        out
    }

    fn el(tag: Tag, vr: VR, v: &str) -> DataElement<InMemDicomObject> {
        DataElement::new(tag, vr, v)
    }

    fn sq(tag: Tag, items: Vec<InMemDicomObject>) -> DataElement<InMemDicomObject> {
        DataElement::new(
            tag,
            VR::SQ,
            DicomValue::Sequence(DataSetSequence::from(items)),
        )
    }

    fn obj(elems: Vec<DataElement<InMemDicomObject>>) -> InMemDicomObject {
        InMemDicomObject::from_element_iter(elems)
    }

    fn ref_item(uid: &str) -> InMemDicomObject {
        obj(vec![el(TAG_REF_SOP_INSTANCE_UID, VR::UI, uid)])
    }

    fn beam_ref(n: &str) -> InMemDicomObject {
        obj(vec![el(TAG_REF_BEAM_NUMBER, VR::IS, n)])
    }

    fn fraction_group(beams: &[&str]) -> InMemDicomObject {
        obj(vec![sq(
            TAG_REF_BEAM_SEQ,
            beams.iter().map(|b| beam_ref(b)).collect(),
        )])
    }

    fn item() -> InstanceRef {
        InstanceRef::new("ST", "SE", "SOP", "1.2.840.10008.5.1.4.1.1.481.5")
    }

    // -- full synthetic objects, with attributes the builders do not read --

    /// A plan with two fraction groups sharing beam 2, a setup beam (3) no
    /// group delivers, and a heavy Beam Sequence no query asks for.
    pub(in crate::app::rt_bundle_worker) fn full_plan() -> InMemDicomObject {
        obj(vec![
            el(Tag(0x0008, 0x0060), VR::CS, "RTPLAN"),
            el(TAG_RT_PLAN_LABEL, VR::SH, "Prostate"),
            el(TAG_RT_PLAN_NAME, VR::LO, "PROST_70/28"),
            el(TAG_RT_PLAN_DATE, VR::DA, "20240115"),
            el(TAG_RT_PLAN_TIME, VR::TM, "143022"),
            sq(
                TAG_FRACTION_GROUP_SEQ,
                vec![fraction_group(&["1", "2"]), fraction_group(&["2"])],
            ),
            sq(
                Tag(0x300A, 0x00B0),
                ["1", "2", "3"]
                    .iter()
                    .map(|n| obj(vec![el(Tag(0x300A, 0x00C0), VR::IS, n)]))
                    .collect(),
            ),
            sq(TAG_REF_STRUCT_SET_SEQ, vec![ref_item("SS1")]),
        ])
    }

    pub(in crate::app::rt_bundle_worker) fn full_struct(images: usize) -> InMemDicomObject {
        let contour_images: Vec<InMemDicomObject> = (0..images)
            .map(|i| {
                obj(vec![
                    el(TAG_REF_SOP_CLASS_UID, VR::UI, "1.2.840.10008.5.1.4.1.1.2"),
                    el(TAG_REF_SOP_INSTANCE_UID, VR::UI, &format!("CT{i}")),
                ])
            })
            .collect();
        let series = obj(vec![
            el(TAG_SERIES_INSTANCE_UID, VR::UI, "SE.CT"),
            sq(TAG_CONTOUR_IMAGE_SEQ, contour_images),
        ]);
        let study = obj(vec![
            el(TAG_REF_SOP_CLASS_UID, VR::UI, "1.2.840.10008.3.1.2.3.1"),
            el(TAG_REF_SOP_INSTANCE_UID, VR::UI, "ST.CT"),
            sq(TAG_RT_REF_SERIES_SEQ, vec![series]),
        ]);
        let rois: Vec<InMemDicomObject> = (1..=3)
            .map(|n| {
                obj(vec![
                    el(TAG_ROI_NUMBER, VR::IS, &n.to_string()),
                    el(Tag(0x3006, 0x0026), VR::LO, &format!("ROI {n}")),
                ])
            })
            .collect();
        obj(vec![
            el(TAG_STRUCT_SET_LABEL, VR::SH, "Organs"),
            el(TAG_STRUCT_SET_DATE, VR::DA, "20240110"),
            el(TAG_STRUCT_SET_TIME, VR::TM, "101500"),
            sq(
                TAG_REF_FRAME_OF_REF_SEQ,
                vec![obj(vec![
                    el(TAG_FRAME_OF_REFERENCE, VR::UI, "1.2.3.for"),
                    sq(TAG_RT_REF_STUDY_SEQ, vec![study]),
                ])],
            ),
            sq(TAG_STRUCT_SET_ROI_SEQ, rois),
        ])
    }

    pub(in crate::app::rt_bundle_worker) fn full_dose() -> InMemDicomObject {
        let plan_ref = obj(vec![
            el(
                TAG_REF_SOP_CLASS_UID,
                VR::UI,
                "1.2.840.10008.5.1.4.1.1.481.5",
            ),
            el(TAG_REF_SOP_INSTANCE_UID, VR::UI, "P1"),
            sq(
                TAG_REF_FRACTION_GROUP_SEQ,
                vec![obj(vec![sq(TAG_REF_BEAM_SEQ, vec![beam_ref("2")])])],
            ),
        ]);
        obj(vec![
            el(TAG_FRAME_OF_REFERENCE, VR::UI, "1.2.3.for"),
            el(TAG_IMAGE_POSITION, VR::DS, "100\\200\\300"),
            el(TAG_IMAGE_ORIENTATION, VR::DS, "1\\0\\0\\0\\1\\0"),
            el(TAG_NUMBER_OF_FRAMES, VR::IS, "5"),
            DataElement::new(TAG_ROWS, VR::US, PrimitiveValue::from(10_u16)),
            DataElement::new(TAG_COLS, VR::US, PrimitiveValue::from(20_u16)),
            el(TAG_PIXEL_SPACING, VR::DS, "2\\1"),
            el(TAG_DOSE_TYPE, VR::CS, "PHYSICAL"),
            el(TAG_DOSE_COMMENT, VR::LO, "Beam 2"),
            el(TAG_DOSE_SUMMATION_TYPE, VR::CS, "BEAM"),
            el(TAG_DOSE_UNITS, VR::CS, "GY"),
            el(TAG_GRID_FRAME_OFFSET_VEC, VR::DS, "0\\3\\6\\9\\12"),
            sq(TAG_REF_RT_PLAN_SEQ, vec![plan_ref]),
            sq(
                TAG_PLAN_OVERVIEW_SEQ,
                vec![obj(vec![sq(TAG_REF_STRUCT_SET_SEQ, vec![ref_item("SS1")])])],
            ),
        ])
    }

    /// Every tag the builders and the query template use, against the
    /// standard dictionary: a sequence tag that is really a number (as
    /// (300C,0022) once stood in for (300C,0020)) passes every synthetic
    /// test, and a real archive refuses the query for it.
    #[test]
    fn tags_match_the_standard_dictionary() {
        use dicom_dictionary_std::tags as std;
        for (ours, theirs) in [
            (TAG_FRACTION_GROUP_SEQ, std::FRACTION_GROUP_SEQUENCE),
            (
                TAG_REF_STRUCT_SET_SEQ,
                std::REFERENCED_STRUCTURE_SET_SEQUENCE,
            ),
            (TAG_REF_RT_PLAN_SEQ, std::REFERENCED_RT_PLAN_SEQUENCE),
            (
                TAG_REF_FRAME_OF_REF_SEQ,
                std::REFERENCED_FRAME_OF_REFERENCE_SEQUENCE,
            ),
            (TAG_RT_REF_STUDY_SEQ, std::RT_REFERENCED_STUDY_SEQUENCE),
            (TAG_RT_REF_SERIES_SEQ, std::RT_REFERENCED_SERIES_SEQUENCE),
            (TAG_CONTOUR_IMAGE_SEQ, std::CONTOUR_IMAGE_SEQUENCE),
            (TAG_STRUCT_SET_ROI_SEQ, std::STRUCTURE_SET_ROI_SEQUENCE),
            (TAG_ROI_NUMBER, std::ROI_NUMBER),
            (TAG_PLAN_OVERVIEW_SEQ, std::PLAN_OVERVIEW_SEQUENCE),
            (
                TAG_REF_FRACTION_GROUP_SEQ,
                std::REFERENCED_FRACTION_GROUP_SEQUENCE,
            ),
            (TAG_REF_BEAM_SEQ, std::REFERENCED_BEAM_SEQUENCE),
            (TAG_REF_BEAM_NUMBER, std::REFERENCED_BEAM_NUMBER),
            (TAG_GRID_FRAME_OFFSET_VEC, std::GRID_FRAME_OFFSET_VECTOR),
            (TAG_DOSE_UNITS, std::DOSE_UNITS),
        ] {
            assert_eq!(ours, theirs);
        }
    }

    // -- perfect and truncating SCPs --

    /// The template asks for every attribute the builders read: the infos
    /// built from a perfect archive's answer equal the ones built from the
    /// object itself. A builder reading an attribute the template forgot
    /// fails here.
    #[test]
    fn a_perfect_answer_builds_the_same_infos_as_the_object() {
        let plan = full_plan();
        let answer = answer_through(&query_keys(RtKind::Plan), &plan);
        assert!(query_answer_complete(RtKind::Plan, &answer));
        assert_eq!(plan_info(&item(), &answer), plan_info(&item(), &plan));
        assert!(
            answer.element(Tag(0x300A, 0x00B0)).is_err(),
            "beam sequence not asked for"
        );

        let ss = full_struct(5);
        let answer = answer_through(&query_keys(RtKind::Struct), &ss);
        assert!(query_answer_complete(RtKind::Struct, &answer));
        assert_eq!(rtstruct_info(&item(), &answer), rtstruct_info(&item(), &ss));
        assert_eq!(rtstruct_info(&item(), &answer).referenced_images.len(), 5);
        assert_eq!(rtstruct_info(&item(), &answer).num_rois, 3);

        let dose = full_dose();
        let answer = answer_through(&query_keys(RtKind::Dose), &dose);
        assert!(query_answer_complete(RtKind::Dose, &answer));
        assert_eq!(dose_info(&item(), &answer), dose_info(&item(), &dose));
    }

    /// Attributes the object lacks come back empty from a perfect archive, and
    /// that is complete: the builders read them as absent either way.
    #[test]
    fn absent_attributes_answered_empty_are_complete() {
        let bare = obj(vec![el(TAG_RT_PLAN_LABEL, VR::SH, "Only a label")]);
        let answer = answer_through(&query_keys(RtKind::Plan), &bare);
        assert!(query_answer_complete(RtKind::Plan, &answer));
        let info = plan_info(&item(), &answer);
        assert_eq!(info, plan_info(&item(), &bare));
        assert_eq!(info.num_tx_beams, None);
    }

    /// A zero-length primitive where a sequence was asked for is an answer
    /// ("none"); a non-empty one is not a sequence at all.
    #[test]
    fn an_empty_value_stands_for_an_empty_sequence() {
        let mut answer = answer_through(&query_keys(RtKind::Plan), &full_plan());
        answer.put(DataElement::new(
            TAG_FRACTION_GROUP_SEQ,
            VR::SQ,
            PrimitiveValue::Empty,
        ));
        assert!(query_answer_complete(RtKind::Plan, &answer));
        answer.put(el(TAG_FRACTION_GROUP_SEQ, VR::LO, "junk"));
        assert!(!query_answer_complete(RtKind::Plan, &answer));
    }

    /// An archive that drops a key, or the nested leaves of an item, gives an
    /// incomplete answer.
    #[test]
    fn a_truncating_answer_is_incomplete() {
        // A top-level key left out.
        let mut answer = answer_through(&query_keys(RtKind::Dose), &full_dose());
        answer.remove_element(TAG_FRAME_OF_REFERENCE);
        assert!(!query_answer_complete(RtKind::Dose, &answer));

        // The nested levels dropped: Contour Image items without their UIDs.
        let flattened = {
            let series = obj(vec![
                el(TAG_SERIES_INSTANCE_UID, VR::UI, "SE.CT"),
                sq(TAG_CONTOUR_IMAGE_SEQ, vec![obj(vec![]), obj(vec![])]),
            ]);
            let study = obj(vec![
                el(TAG_REF_SOP_INSTANCE_UID, VR::UI, "ST.CT"),
                sq(TAG_RT_REF_SERIES_SEQ, vec![series]),
            ]);
            let mut a = answer_through(&query_keys(RtKind::Struct), &full_struct(2));
            a.put(sq(
                TAG_REF_FRAME_OF_REF_SEQ,
                vec![obj(vec![sq(TAG_RT_REF_STUDY_SEQ, vec![study])])],
            ));
            a
        };
        assert!(!query_answer_complete(RtKind::Struct, &flattened));

        // A sequence returned as an item with nothing below it.
        let mut answer = answer_through(&query_keys(RtKind::Dose), &full_dose());
        answer.put(sq(TAG_REF_RT_PLAN_SEQ, vec![obj(vec![])]));
        assert!(!query_answer_complete(RtKind::Dose, &answer));
    }

    /// Cut down to its first item, a structure set's image list still looks
    /// complete — the per-instance check cannot see it, only the comparison
    /// against a real read (the per-archive verification) does.
    #[test]
    fn a_sequence_cut_to_its_first_item_passes_the_check_but_not_the_comparison() {
        let full = full_struct(4);
        let mut answer = answer_through(&query_keys(RtKind::Struct), &full_struct(1));
        // The archive's own item count, but only the first contour image.
        answer.put(full.element(TAG_STRUCT_SET_ROI_SEQ).unwrap().clone());
        assert!(query_answer_complete(RtKind::Struct, &answer));
        assert_ne!(
            rtstruct_info(&item(), &answer),
            rtstruct_info(&item(), &full)
        );
    }

    // -- plan beam count --

    /// Two fraction groups sharing a beam count it once; a setup beam no group
    /// delivers is not counted.
    #[test]
    fn tx_beams_are_distinct_across_fraction_groups() {
        assert_eq!(num_tx_beams(&full_plan()), Some(2));
    }

    #[test]
    fn no_fraction_group_sequence_leaves_the_count_unknown() {
        let plan = obj(vec![sq(Tag(0x300A, 0x00B0), vec![obj(vec![])])]);
        assert_eq!(num_tx_beams(&plan), None);
        // Groups that reference no beams (a brachy plan) say nothing either.
        let brachy = obj(vec![sq(TAG_FRACTION_GROUP_SEQ, vec![obj(vec![])])]);
        assert_eq!(num_tx_beams(&brachy), None);
    }

    // -- reference sequences --

    /// A Plan Overview Sequence item carrying a nested Referenced Structure Set
    /// Sequence yields its Referenced SOP Instance UID.
    #[test]
    fn plan_overview_yields_nested_rtstruct_uid() {
        let po_item = obj(vec![sq(
            TAG_REF_STRUCT_SET_SEQ,
            vec![ref_item("1.2.3.rtstruct")],
        )]);
        let root = obj(vec![sq(TAG_PLAN_OVERVIEW_SEQ, vec![po_item])]);
        assert_eq!(
            plan_overview_ref_rtstruct_uid(&root).as_deref(),
            Some("1.2.3.rtstruct")
        );
    }

    /// No Plan Overview Sequence (or no nested reference) yields `None`.
    #[test]
    fn plan_overview_absent_yields_none() {
        let root = obj(vec![el(TAG_DOSE_TYPE, VR::CS, "PHYSICAL")]);
        assert_eq!(plan_overview_ref_rtstruct_uid(&root), None);
    }

    /// Nested ReferencedFractionGroup → ReferencedBeam → Referenced Beam Number
    /// is found through all three sequence levels.
    #[test]
    fn referenced_beam_number_found_through_nesting() {
        assert_eq!(referenced_beam_number(&full_dose()), Some(2));
    }

    /// A plan reference without the fraction-group nesting yields `None`.
    #[test]
    fn referenced_beam_number_absent_yields_none() {
        let root = obj(vec![sq(TAG_REF_RT_PLAN_SEQ, vec![ref_item("1.2.3.plan")])]);
        assert_eq!(referenced_beam_number(&root), None);
    }

    // -- dose extent --

    fn geometry_object(ipp: &str, iop: Option<&str>) -> InMemDicomObject {
        geometry_object_with_offsets(ipp, iop, "0\\3\\6\\9\\12")
    }

    fn geometry_object_with_offsets(
        ipp: &str,
        iop: Option<&str>,
        offsets: &str,
    ) -> InMemDicomObject {
        let mut elems = vec![
            el(TAG_IMAGE_POSITION, VR::DS, ipp),
            DataElement::new(TAG_ROWS, VR::US, PrimitiveValue::from(10_u16)),
            DataElement::new(TAG_COLS, VR::US, PrimitiveValue::from(20_u16)),
            el(TAG_NUMBER_OF_FRAMES, VR::IS, "5"),
            el(TAG_PIXEL_SPACING, VR::DS, "2\\1"),
            el(TAG_GRID_FRAME_OFFSET_VEC, VR::DS, offsets),
        ];
        if let Some(iop) = iop {
            elems.push(el(TAG_IMAGE_ORIENTATION, VR::DS, iop));
        }
        obj(elems)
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

    /// The grid size comes from the same header as the extent.
    #[test]
    fn dose_info_keeps_grid_size_and_units() {
        let info = dose_info(&item(), &full_dose());
        let g = info.grid.expect("grid");
        assert_eq!((g.cols, g.rows, g.frames), (20, 10, 5));
        assert_eq!(g.pixel_spacing_mm, Some([2.0, 1.0]));
        assert_eq!(g.slice_step_mm, Some(3.0));
        assert_eq!(info.dose_units, "GY");
    }

    // -- Parametric Maps and Key Object Selections (plan-73) --

    #[test]
    fn a_dose_map_header_gives_a_parametric_map_dose() {
        use crate::app::dose_worker::pm_tests::{PmSpec, dose_pm};
        let pm = dose_pm(&PmSpec::default());
        let info = dose_pm_info(&item(), &pm);
        assert_eq!(info.encoding, DoseEncoding::ParametricMap);
        assert_eq!(info.content_label, "RTPLAN_DOSE");
        assert_eq!(info.dose_units, "GY");
        assert_eq!(info.dose_type, "PHYSICAL");
        assert_eq!(info.frame_of_reference_uid, "1.2.3.for");
        assert!(info.is_bundle_dose() && info.is_plan_family());
        let g = info.grid.expect("grid");
        assert_eq!((g.cols, g.rows, g.frames), (2, 1, 2));
        assert_eq!(g.pixel_spacing_mm, Some([2.0, 1.0]));
        assert_eq!(g.slice_step_mm, Some(2.0));
        // Two frames at z 0 and 2, 2 columns of 1 mm, 1 row of 2 mm, padded
        // by half a voxel.
        let (min, max) = info.extent_mm.expect("extent");
        assert_eq!(min, [-0.5, -1.0, -1.0]);
        assert_eq!(max, [1.5, 1.0, 3.0]);
    }

    #[test]
    fn cutouts_and_other_maps_are_kept_but_are_no_bundle_dose() {
        use crate::app::dose_worker::pm_tests::{PmSpec, dose_pm};
        let cutout = dose_pm_info(
            &item(),
            &dose_pm(&PmSpec {
                label: "DVH_DOSEVOLUME",
                ..Default::default()
            }),
        );
        assert!(cutout.is_dvh_cutout() && !cutout.is_bundle_dose());
        let adc = dose_pm_info(
            &item(),
            &dose_pm(&PmSpec {
                unit: "um2/s",
                ..Default::default()
            }),
        );
        assert!(!adc.is_bundle_dose());
    }

    #[test]
    fn a_kos_gives_its_title_date_and_own_references() {
        use crate::app::kos_refs::tests::evidence;
        let mut kos = evidence(
            "ST",
            "SE.PM",
            &[
                ("1.2.840.10008.5.1.4.1.1.30", "PM1"),
                ("1.2.840.10008.5.1.4.1.1.66.4", "SEG1"),
            ],
        );
        kos.put(sq(
            TAG_CONCEPT_NAME_CODE_SEQ,
            vec![obj(vec![el(TAG_CODE_MEANING, VR::LO, "Clinical Baseline")])],
        ));
        kos.put(el(TAG_SERIES_DESCRIPTION, VR::LO, "ClinicalBaselines"));
        kos.put(el(TAG_CONTENT_DATE, VR::DA, "20260512"));
        kos.put(el(TAG_CONTENT_TIME, VR::TM, "104812"));
        kos.put(el(TAG_INSTANCE_NUMBER, VR::IS, "3"));
        let info = kos_info(&item(), &kos);
        assert_eq!(info.title, "Clinical Baseline");
        assert_eq!(info.display_label(), "Clinical Baseline 2026-05-12 10:48");
        assert_eq!(info.instance_number, Some(3));
        let refs: Vec<&str> = info.refs.iter().map(|r| r.sop_uid.as_str()).collect();
        assert_eq!(refs, ["PM1", "SEG1"]);
        assert_eq!(info.refs[0].series_uid, "SE.PM");
    }

    /// Missing Image Position → extent unknown.
    #[test]
    fn dose_extent_missing_geometry_yields_none() {
        let obj = obj(vec![
            DataElement::new(TAG_ROWS, VR::US, PrimitiveValue::from(10_u16)),
            DataElement::new(TAG_COLS, VR::US, PrimitiveValue::from(20_u16)),
        ]);
        assert_eq!(dose_extent_mm(&obj), None);
    }
}
