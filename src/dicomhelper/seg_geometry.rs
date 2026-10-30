//! Frame geometry of a Segmentation object, from its shared and per-frame
//! functional groups (Plane Position, Plane Orientation, Pixel Measures).
//!
//! Shared by the SEG loader (`app::seg_worker`) and the defacing clipper
//! (`deident::deface_rt`), so the viewer and the clipper read a SEG frame's
//! position the same way (plan-57 §4.3).

use dicom_core::Tag;
use dicom_core::value::Value as DicomValue;
use dicom_object::mem::InMemDicomObject;

use crate::model::deface::ImagePlane;

const TAG_SHARED_FG_SEQ: Tag = Tag(0x5200, 0x9229);
const TAG_PER_FRAME_FG_SEQ: Tag = Tag(0x5200, 0x9230);
const TAG_PLANE_POSITION_SEQ: Tag = Tag(0x0020, 0x9113);
const TAG_PLANE_ORIENTATION_SEQ: Tag = Tag(0x0020, 0x9116);
const TAG_PIXEL_MEASURES_SEQ: Tag = Tag(0x0028, 0x9110);
const TAG_IMAGE_POSITION: Tag = Tag(0x0020, 0x0032);
const TAG_IMAGE_ORIENTATION: Tag = Tag(0x0020, 0x0037);
const TAG_PIXEL_SPACING: Tag = Tag(0x0028, 0x0030);
const TAG_SPACING_BETWEEN_SLICES: Tag = Tag(0x0018, 0x0088);
const TAG_SLICE_THICKNESS: Tag = Tag(0x0018, 0x0050);
const TAG_ROWS: Tag = Tag(0x0028, 0x0010);
const TAG_COLUMNS: Tag = Tag(0x0028, 0x0011);
const TAG_NUMBER_OF_FRAMES: Tag = Tag(0x0028, 0x0008);

/// ImagePositionPatient of a functional-group item's Plane Position Sequence.
pub fn plane_position(item: &InMemDicomObject) -> Option<[f32; 3]> {
    let seq = seq_item0(item, TAG_PLANE_POSITION_SEQ)?;
    let v = numbers(seq, TAG_IMAGE_POSITION)?;
    Some([*v.first()? as f32, *v.get(1)? as f32, *v.get(2)? as f32])
}

/// ImageOrientationPatient of a functional-group item's Plane Orientation
/// Sequence.
pub fn plane_orientation(item: &InMemDicomObject) -> Option<[f32; 6]> {
    let seq = seq_item0(item, TAG_PLANE_ORIENTATION_SEQ)?;
    let v = numbers(seq, TAG_IMAGE_ORIENTATION)?;
    if v.len() < 6 {
        return None;
    }
    Some(std::array::from_fn(|i| v[i] as f32))
}

/// `(row_spacing, col_spacing, slice_spacing_hint)` of a functional-group
/// item's Pixel Measures Sequence.
pub fn pixel_measures(item: &InMemDicomObject) -> Option<(f32, f32, Option<f32>)> {
    let seq = seq_item0(item, TAG_PIXEL_MEASURES_SEQ)?;
    let v = numbers(seq, TAG_PIXEL_SPACING)?;
    // A magnitude: some scanners write a negative spacing.
    let slice = numbers(seq, TAG_SPACING_BETWEEN_SLICES)
        .or_else(|| numbers(seq, TAG_SLICE_THICKNESS))
        .and_then(|v| v.first().copied())
        .map(|v| v.abs() as f32);
    Some((*v.first()? as f32, *v.get(1)? as f32, slice))
}

/// The plane of every frame, in frame order: per-frame values where present,
/// the shared ones otherwise. `None` for a frame whose position, orientation
/// or spacing cannot be found.
pub fn frame_planes(obj: &InMemDicomObject) -> Vec<Option<ImagePlane>> {
    let rows = int(obj, TAG_ROWS).unwrap_or(0);
    let cols = int(obj, TAG_COLUMNS).unwrap_or(0);
    let nframes = int(obj, TAG_NUMBER_OF_FRAMES).unwrap_or(1).max(0) as usize;
    let shared = seq_item0(obj, TAG_SHARED_FG_SEQ);
    let per_frame = items(obj, TAG_PER_FRAME_FG_SEQ);

    let shared_iop = shared.and_then(plane_orientation);
    let shared_measures = shared.and_then(pixel_measures);
    let shared_ipp = shared.and_then(plane_position);

    (0..nframes)
        .map(|f| {
            let item = per_frame.get(f);
            let ipp = item.and_then(plane_position).or(shared_ipp)?;
            let iop = item.and_then(plane_orientation).or(shared_iop)?;
            let (row_sp, col_sp, _) = item.and_then(pixel_measures).or(shared_measures)?;
            let ipp: Vec<f64> = ipp.iter().map(|&v| v as f64).collect();
            let iop: Vec<f64> = iop.iter().map(|&v| v as f64).collect();
            crate::dicomhelper::deident::deface::plane_from(
                &ipp,
                &iop,
                &[row_sp as f64, col_sp as f64],
                rows,
                cols,
            )
        })
        .collect()
}

fn seq_item0(obj: &InMemDicomObject, tag: Tag) -> Option<&InMemDicomObject> {
    items(obj, tag).first()
}

fn items(obj: &InMemDicomObject, tag: Tag) -> &[InMemDicomObject] {
    match obj.get(tag).map(|e| e.value()) {
        Some(DicomValue::Sequence(seq)) => seq.items(),
        _ => &[],
    }
}

fn int(obj: &InMemDicomObject, tag: Tag) -> Option<i64> {
    obj.get(tag)?.to_int::<i64>().ok()
}

/// A multi-valued DS/FD/FL attribute as numbers.
fn numbers(obj: &InMemDicomObject, tag: Tag) -> Option<Vec<f64>> {
    let element = obj.get(tag)?;
    if let Ok(values) = element.to_multi_float64() {
        return Some(values);
    }
    element
        .to_str()
        .ok()?
        .split('\\')
        .map(|s| s.trim().parse().ok())
        .collect()
}
