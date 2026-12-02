//! Frame geometry of a multi-frame object (a Segmentation, an enhanced or
//! multi-frame image), from its shared and per-frame functional groups (Plane
//! Position, Plane Orientation, Pixel Measures).
//!
//! Shared by the SEG loader (`app::seg_worker`) and the defacing clipper
//! (`deident::deface_rt`), so the viewer and the clipper read a SEG frame's
//! position the same way (plan-57 §4.3), and by the series decoder
//! (`app::series_worker`) for multi-frame images.

use dicom_core::Tag;
use dicom_core::value::Value as DicomValue;
use dicom_object::mem::InMemDicomObject;

use crate::model::deface::ImagePlane;
use dicom_dictionary_std::tags;

/// ImagePositionPatient of a functional-group item's Plane Position Sequence.
pub fn plane_position(item: &InMemDicomObject) -> Option<[f32; 3]> {
    let seq = seq_item0(item, tags::PLANE_POSITION_SEQUENCE)?;
    let v = numbers(seq, tags::IMAGE_POSITION_PATIENT)?;
    Some([*v.first()? as f32, *v.get(1)? as f32, *v.get(2)? as f32])
}

/// ImageOrientationPatient of a functional-group item's Plane Orientation
/// Sequence.
pub fn plane_orientation(item: &InMemDicomObject) -> Option<[f32; 6]> {
    let seq = seq_item0(item, tags::PLANE_ORIENTATION_SEQUENCE)?;
    let v = numbers(seq, tags::IMAGE_ORIENTATION_PATIENT)?;
    if v.len() < 6 {
        return None;
    }
    Some(std::array::from_fn(|i| v[i] as f32))
}

/// `(row_spacing, col_spacing, slice_spacing_hint)` of a functional-group
/// item's Pixel Measures Sequence.
pub fn pixel_measures(item: &InMemDicomObject) -> Option<(f32, f32, Option<f32>)> {
    let seq = seq_item0(item, tags::PIXEL_MEASURES_SEQUENCE)?;
    let v = numbers(seq, tags::PIXEL_SPACING)?;
    // A magnitude: some scanners write a negative spacing.
    let slice = numbers(seq, tags::SPACING_BETWEEN_SLICES)
        .or_else(|| numbers(seq, tags::SLICE_THICKNESS))
        .and_then(|v| v.first().copied())
        .map(|v| v.abs() as f32);
    Some((*v.first()? as f32, *v.get(1)? as f32, slice))
}

/// One frame's position, orientation and `(row, col)` pixel spacing from the
/// functional groups — each `None` where neither the frame's group nor the
/// shared one states it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrameGeometry {
    pub ipp: Option<[f32; 3]>,
    pub iop: Option<[f32; 6]>,
    pub pixel_spacing: Option<(f32, f32)>,
}

/// [`FrameGeometry`] of each of `nframes` frames of a multi-frame object
/// (enhanced CT/MR, multi-frame secondary capture, …): per-frame values where
/// present, the shared ones otherwise. All `None` for an object without
/// functional groups, so a caller can fall back to the top-level attributes
/// field by field.
pub fn functional_group_frames(obj: &InMemDicomObject, nframes: usize) -> Vec<FrameGeometry> {
    let shared = seq_item0(obj, tags::SHARED_FUNCTIONAL_GROUPS_SEQUENCE);
    let per_frame = items(obj, tags::PER_FRAME_FUNCTIONAL_GROUPS_SEQUENCE);
    if shared.is_none() && per_frame.is_empty() {
        return vec![FrameGeometry::default(); nframes];
    }
    let shared_ipp = shared.and_then(plane_position);
    let shared_iop = shared.and_then(plane_orientation);
    let shared_spacing = shared.and_then(pixel_measures).map(|(r, c, _)| (r, c));
    (0..nframes)
        .map(|f| {
            let item = per_frame.get(f);
            FrameGeometry {
                ipp: item.and_then(plane_position).or(shared_ipp),
                iop: item.and_then(plane_orientation).or(shared_iop),
                pixel_spacing: item
                    .and_then(pixel_measures)
                    .map(|(r, c, _)| (r, c))
                    .or(shared_spacing),
            }
        })
        .collect()
}

/// The plane of every frame, in frame order: per-frame values where present,
/// the shared ones otherwise. `None` for a frame whose position, orientation
/// or spacing cannot be found.
pub fn frame_planes(obj: &InMemDicomObject) -> Vec<Option<ImagePlane>> {
    let rows = int(obj, tags::ROWS).unwrap_or(0);
    let cols = int(obj, tags::COLUMNS).unwrap_or(0);
    let nframes = int(obj, tags::NUMBER_OF_FRAMES).unwrap_or(1).max(0) as usize;
    let shared = seq_item0(obj, tags::SHARED_FUNCTIONAL_GROUPS_SEQUENCE);
    let per_frame = items(obj, tags::PER_FRAME_FUNCTIONAL_GROUPS_SEQUENCE);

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

#[cfg(test)]
mod tests {
    use super::*;
    use dicom_core::value::DataSetSequence;
    use dicom_core::{DataElement, VR};

    fn seq(tag: Tag, items: Vec<InMemDicomObject>) -> DataElement<InMemDicomObject> {
        DataElement::new(
            tag,
            VR::SQ,
            DicomValue::Sequence(DataSetSequence::from(items)),
        )
    }

    fn ds(tag: Tag, value: &str) -> DataElement<InMemDicomObject> {
        DataElement::new(tag, VR::DS, dicom_core::PrimitiveValue::from(value))
    }

    fn one(tag: Tag, inner: DataElement<InMemDicomObject>) -> DataElement<InMemDicomObject> {
        seq(tag, vec![InMemDicomObject::from_element_iter([inner])])
    }

    /// The layout of a multi-frame secondary capture: orientation and spacing
    /// shared, a position per frame.
    #[test]
    fn per_frame_positions_with_shared_orientation_and_spacing() {
        let shared = InMemDicomObject::from_element_iter([
            one(
                tags::PLANE_ORIENTATION_SEQUENCE,
                ds(tags::IMAGE_ORIENTATION_PATIENT, "1\\0\\0\\0\\1\\0"),
            ),
            one(
                tags::PIXEL_MEASURES_SEQUENCE,
                ds(tags::PIXEL_SPACING, "0.25\\0.5"),
            ),
        ]);
        let frame = |z: &str| {
            InMemDicomObject::from_element_iter([one(
                tags::PLANE_POSITION_SEQUENCE,
                ds(tags::IMAGE_POSITION_PATIENT, &format!("1\\2\\{z}")),
            )])
        };
        let obj = InMemDicomObject::from_element_iter([
            seq(tags::SHARED_FUNCTIONAL_GROUPS_SEQUENCE, vec![shared]),
            seq(
                tags::PER_FRAME_FUNCTIONAL_GROUPS_SEQUENCE,
                vec![frame("10"), frame("9")],
            ),
        ]);

        let g = functional_group_frames(&obj, 2);
        assert_eq!(g.len(), 2);
        assert_eq!(g[0].ipp, Some([1.0, 2.0, 10.0]));
        assert_eq!(g[1].ipp, Some([1.0, 2.0, 9.0]));
        assert_eq!(g[1].iop, Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]));
        assert_eq!(g[1].pixel_spacing, Some((0.25, 0.5)));
    }

    #[test]
    fn an_object_without_functional_groups_states_nothing() {
        let g = functional_group_frames(&InMemDicomObject::new_empty(), 3);
        assert_eq!(g, vec![FrameGeometry::default(); 3]);
    }
}
