//! Defacing of geometry derived from images (plan-57 §4.3): RTSTRUCT contours
//! and SEG frames are cut with the same predicate and the same spec as the
//! images of their frame of reference. An External contour or a skin segment
//! reconstructs the face in 3-D without a single image pixel, so this is not
//! optional once defacing is on.

use std::collections::HashMap;

use dicom_core::value::{DataSetSequence, Value as DicomValue};
use dicom_core::{DataElement, PrimitiveValue, Tag, VR};
use dicom_object::DefaultDicomObject;
use dicom_object::mem::InMemDicomObject;
use i_overlay::core::fill_rule::FillRule;
use i_overlay::core::overlay_rule::OverlayRule;
use i_overlay::float::single::SingleFloatOverlay;

use crate::model::deface::{
    DefaceSpec, block_half_planes, clip_convex, cross, cut_half_plane, dot, masks, normalize, sub,
};

use super::deface::{SampleFormat, int, items, text, write_native};

const TAG_STRUCTURE_SET_ROI_SEQ: Tag = Tag(0x3006, 0x0020);
const TAG_ROI_NUMBER: Tag = Tag(0x3006, 0x0022);
const TAG_ROI_VOLUME: Tag = Tag(0x3006, 0x002C);
const TAG_ROI_CONTOUR_SEQ: Tag = Tag(0x3006, 0x0039);
const TAG_CONTOUR_SEQ: Tag = Tag(0x3006, 0x0040);
const TAG_CONTOUR_GEOMETRIC_TYPE: Tag = Tag(0x3006, 0x0042);
const TAG_NUMBER_OF_CONTOUR_POINTS: Tag = Tag(0x3006, 0x0046);
const TAG_CONTOUR_NUMBER: Tag = Tag(0x3006, 0x0048);
const TAG_ATTACHED_CONTOURS: Tag = Tag(0x3006, 0x0049);
const TAG_CONTOUR_DATA: Tag = Tag(0x3006, 0x0050);
const TAG_REFERENCED_ROI_NUMBER: Tag = Tag(0x3006, 0x0084);

const TAG_ROWS: Tag = Tag(0x0028, 0x0010);
const TAG_COLUMNS: Tag = Tag(0x0028, 0x0011);
const TAG_NUMBER_OF_FRAMES: Tag = Tag(0x0028, 0x0008);
const TAG_BITS_ALLOCATED: Tag = Tag(0x0028, 0x0100);
const TAG_BITS_STORED: Tag = Tag(0x0028, 0x0101);
const TAG_HIGH_BIT: Tag = Tag(0x0028, 0x0102);
const TAG_PIXEL_DATA: Tag = Tag(0x7FE0, 0x0010);

/// Segments shorter than this (as a fraction of a segment) do not count as
/// cut: touching the region in a point removes nothing.
const EPS_T: f64 = 1e-9;

// ---------------------------------------------------------------------------
// RTSTRUCT
// ---------------------------------------------------------------------------

/// Clip every ROI's contours with its frame's spec. `rois` maps ROI number to
/// the spec, or `None` for an ROI in a frame written unmasked (left alone).
/// Returns `(contours cut, contours removed)`.
pub(super) fn clip_rtstruct(
    obj: &mut DefaultDicomObject,
    rois: &HashMap<i64, Option<(DefaceSpec, bool)>>,
) -> Result<(usize, usize), String> {
    let mut cut = 0usize;
    let mut removed = 0usize;
    let mut clipped_rois: Vec<i64> = Vec::new();

    // Contours of an ROI the structure set does not define have no frame of
    // reference to be cut in. Leaving them unclipped under a defacing claim
    // is not an option, so the object fails.
    for roi in items(obj, TAG_ROI_CONTOUR_SEQ) {
        let number = int(roi, TAG_REFERENCED_ROI_NUMBER);
        if !number.is_some_and(|n| rois.contains_key(&n)) && !items(roi, TAG_CONTOUR_SEQ).is_empty()
        {
            return Err(format!(
                "ROI contour {} references an ROI the structure set does not define",
                number.map_or("(no number)".to_owned(), |n| n.to_string())
            ));
        }
    }

    if obj.get(TAG_ROI_CONTOUR_SEQ).is_some() {
        obj.update_value(TAG_ROI_CONTOUR_SEQ, |value| {
            let Some(roi_items) = value.items_mut() else {
                return;
            };
            for roi in roi_items.iter_mut() {
                let Some(number) = int(roi, TAG_REFERENCED_ROI_NUMBER) else {
                    continue;
                };
                // `None`: an ROI in a frame written unmasked, left alone.
                let Some(Some((spec, _))) = rois.get(&number) else {
                    continue;
                };
                let (c, r) = clip_roi(roi, spec);
                if c + r > 0 {
                    clipped_rois.push(number);
                }
                cut += c;
                removed += r;
            }
        });
    }

    // A clipped ROI's volume is stale.
    if !clipped_rois.is_empty() && obj.get(TAG_STRUCTURE_SET_ROI_SEQ).is_some() {
        obj.update_value(TAG_STRUCTURE_SET_ROI_SEQ, |value| {
            if let Some(roi_items) = value.items_mut() {
                for item in roi_items.iter_mut() {
                    if int(item, TAG_ROI_NUMBER).is_some_and(|n| clipped_rois.contains(&n)) {
                        item.remove_element(TAG_ROI_VOLUME);
                    }
                }
            }
        });
    }
    Ok((cut, removed))
}

/// Clip one `ROIContourSequence` item. Returns `(cut, removed)`.
fn clip_roi(roi: &mut InMemDicomObject, spec: &DefaceSpec) -> (usize, usize) {
    let contours: Vec<InMemDicomObject> = items(roi, TAG_CONTOUR_SEQ).to_vec();
    if contours.is_empty() {
        return (0, 0);
    }
    let mut next_number = contours
        .iter()
        .filter_map(|c| int(c, TAG_CONTOUR_NUMBER))
        .max()
        .unwrap_or(0)
        + 1;

    let mut out: Vec<InMemDicomObject> = Vec::with_capacity(contours.len());
    let (mut cut, mut removed) = (0, 0);
    for item in contours {
        let points = contour_points(&item);
        let kind = text(&item, TAG_CONTOUR_GEOMETRIC_TYPE).to_uppercase();
        let pieces = match kind.as_str() {
            "POINT" => {
                if points.iter().any(|p| masks(spec, *p)) {
                    Some(Vec::new())
                } else {
                    None
                }
            }
            "OPEN_PLANAR" | "OPEN_NONPLANAR" => clip_polyline(&points, spec),
            // CLOSED_PLANAR, and an unlabelled contour, which readers treat
            // as closed.
            _ => clip_closed(&points, spec),
        };
        let Some(pieces) = pieces else {
            // Wholly in the kept region: untouched, byte for byte.
            out.push(item);
            continue;
        };
        if pieces.is_empty() {
            removed += 1;
            continue;
        }
        cut += 1;
        for (i, piece) in pieces.into_iter().enumerate() {
            let mut new_item = item.clone();
            new_item.remove_element(TAG_ATTACHED_CONTOURS);
            if i > 0 {
                new_item.put(DataElement::new(
                    TAG_CONTOUR_NUMBER,
                    VR::IS,
                    PrimitiveValue::from(next_number.to_string()),
                ));
                next_number += 1;
            }
            set_points(&mut new_item, &piece);
            out.push(new_item);
        }
    }

    if out.is_empty() {
        // The ROI keeps its definition; only its contours are gone (Type 3).
        roi.remove_element(TAG_CONTOUR_SEQ);
    } else {
        roi.put(DataElement::new(
            TAG_CONTOUR_SEQ,
            VR::SQ,
            DicomValue::Sequence(DataSetSequence::from(out)),
        ));
    }
    (cut, removed)
}

fn contour_points(item: &InMemDicomObject) -> Vec<[f64; 3]> {
    let values: Vec<f64> = match item.get(TAG_CONTOUR_DATA) {
        Some(e) => e.to_multi_float64().unwrap_or_default(),
        None => Vec::new(),
    };
    values.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect()
}

fn set_points(item: &mut InMemDicomObject, points: &[[f64; 3]]) {
    let values: Vec<String> = points.iter().flatten().map(|v| format_ds(*v)).collect();
    item.put(DataElement::new(
        TAG_CONTOUR_DATA,
        VR::DS,
        PrimitiveValue::Strs(values.into()),
    ));
    item.put(DataElement::new(
        TAG_NUMBER_OF_CONTOUR_POINTS,
        VR::IS,
        PrimitiveValue::from(points.len().to_string()),
    ));
}

/// A DS value within its 16 characters: four decimals is a tenth of a micron.
fn format_ds(v: f64) -> String {
    let mut s = format!("{v:.4}");
    if s.contains('.') {
        s = s.trim_end_matches('0').trim_end_matches('.').to_owned();
    }
    if s == "-0" {
        s = "0".to_owned();
    }
    if s.len() > 16 {
        s = format!("{v:.6e}");
    }
    s
}

// ── Closed contours ─────────────────────────────────────────────────────────

/// `None` when the contour is untouched; otherwise the surviving polygons
/// (possibly none). Each result polygon — outer boundary or hole — is its own
/// contour, which is what the XOR convention of plan-48 reads.
fn clip_closed(points: &[[f64; 3]], spec: &DefaceSpec) -> Option<Vec<Vec<[f64; 3]>>> {
    // No area to cut (too few points, or collinear): a degenerate contour that
    // reaches into the region goes as a whole.
    let degenerate = || points.iter().any(|p| masks(spec, *p)).then(Vec::new);
    if points.len() < 3 {
        return degenerate();
    }
    let Some(frame) = PlaneFrame::of(points) else {
        return degenerate();
    };
    let subject: Vec<[f64; 2]> = points.iter().map(|p| frame.to_2d(*p)).collect();
    let (min, max) = bounds(&subject);
    // The clip shapes only need to cover the contour; a generous margin keeps
    // their artificial edges well outside it.
    let margin = (max[0] - min[0]).max(max[1] - min[1]).max(1.0);
    let window = [
        [min[0] - margin, min[1] - margin],
        [max[0] + margin, max[1] + margin],
    ];

    let mut region: Vec<Vec<[f64; 2]>> = Vec::new();
    if let Some(half) = cut_half_plane(spec.plane.as_ref(), frame.origin, frame.u, frame.v) {
        let poly = clip_convex(rect(window), &[half]);
        if poly.len() >= 3 {
            region.push(ccw(poly));
        }
    }
    if let Some(block) = &spec.block {
        let faces = block_half_planes(block, frame.origin, frame.u, frame.v);
        let poly = clip_convex(rect(window), &faces);
        if poly.len() >= 3 {
            region.push(ccw(poly));
        }
    }
    if region.is_empty() {
        return None;
    }

    let touched = subject.overlay_as::<i64>(&region, OverlayRule::Intersect, FillRule::NonZero);
    if area_of(&touched) <= 1e-9 {
        return None;
    }
    let kept = subject.overlay_as::<i64>(&region, OverlayRule::Difference, FillRule::NonZero);
    Some(
        kept.into_iter()
            .flatten()
            .filter(|c| c.len() >= 3)
            .map(|c| c.into_iter().map(|p| frame.to_3d(p)).collect())
            .collect(),
    )
}

/// An orthonormal frame in the contour's plane (Newell normal).
struct PlaneFrame {
    origin: [f64; 3],
    u: [f64; 3],
    v: [f64; 3],
}

impl PlaneFrame {
    fn of(points: &[[f64; 3]]) -> Option<Self> {
        let n = points.len();
        let mut normal = [0.0; 3];
        let mut centroid = [0.0; 3];
        for i in 0..n {
            let (p, q) = (points[i], points[(i + 1) % n]);
            normal[0] += (p[1] - q[1]) * (p[2] + q[2]);
            normal[1] += (p[2] - q[2]) * (p[0] + q[0]);
            normal[2] += (p[0] - q[0]) * (p[1] + q[1]);
            for k in 0..3 {
                centroid[k] += p[k] / n as f64;
            }
        }
        let normal = normalize(normal);
        if normal == [0.0; 3] {
            return None;
        }
        // Any in-plane direction will do; pick the axis least aligned with
        // the normal so the cross product is well conditioned.
        let seed = if normal[0].abs() < 0.9 {
            [1.0, 0.0, 0.0]
        } else {
            [0.0, 1.0, 0.0]
        };
        let v = normalize(cross(normal, seed));
        let u = cross(v, normal);
        Some(Self {
            origin: centroid,
            u,
            v,
        })
    }

    fn to_2d(&self, p: [f64; 3]) -> [f64; 2] {
        let d = sub(p, self.origin);
        [dot(d, self.u), dot(d, self.v)]
    }

    fn to_3d(&self, p: [f64; 2]) -> [f64; 3] {
        std::array::from_fn(|i| self.origin[i] + p[0] * self.u[i] + p[1] * self.v[i])
    }
}

fn bounds(points: &[[f64; 2]]) -> ([f64; 2], [f64; 2]) {
    let mut min = [f64::INFINITY; 2];
    let mut max = [f64::NEG_INFINITY; 2];
    for p in points {
        for k in 0..2 {
            min[k] = min[k].min(p[k]);
            max[k] = max[k].max(p[k]);
        }
    }
    (min, max)
}

fn rect(w: [[f64; 2]; 2]) -> Vec<[f64; 2]> {
    vec![
        [w[0][0], w[0][1]],
        [w[1][0], w[0][1]],
        [w[1][0], w[1][1]],
        [w[0][0], w[1][1]],
    ]
}

fn signed_area(poly: &[[f64; 2]]) -> f64 {
    let n = poly.len();
    (0..n)
        .map(|i| {
            let (p, q) = (poly[i], poly[(i + 1) % n]);
            p[0] * q[1] - q[0] * p[1]
        })
        .sum::<f64>()
        / 2.0
}

/// Counter-clockwise, so two overlapping clip shapes add up under NonZero
/// rather than cancelling.
fn ccw(mut poly: Vec<[f64; 2]>) -> Vec<[f64; 2]> {
    if signed_area(&poly) < 0.0 {
        poly.reverse();
    }
    poly
}

/// Area of an overlay result (outer boundaries minus holes).
fn area_of(shapes: &[Vec<Vec<[f64; 2]>>]) -> f64 {
    shapes
        .iter()
        .map(|shape| {
            shape
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    let a = signed_area(c).abs();
                    if i == 0 { a } else { -a }
                })
                .sum::<f64>()
        })
        .sum()
}

// ── Open contours ───────────────────────────────────────────────────────────

/// `None` when untouched; otherwise the surviving runs.
fn clip_polyline(points: &[[f64; 3]], spec: &DefaceSpec) -> Option<Vec<Vec<[f64; 3]>>> {
    if points.len() < 2 {
        return points.iter().any(|p| masks(spec, *p)).then(Vec::new);
    }
    let lerp = |a: [f64; 3], b: [f64; 3], t: f64| -> [f64; 3] {
        std::array::from_fn(|i| a[i] + t * (b[i] - a[i]))
    };
    let mut runs: Vec<Vec<[f64; 3]>> = Vec::new();
    let mut current: Vec<[f64; 3]> = Vec::new();
    let mut touched = false;

    for w in points.windows(2) {
        let (p0, p1) = (w[0], w[1]);
        let kept = kept_intervals(p0, p1, spec);
        if kept.len() != 1 || kept[0] != (0.0, 1.0) {
            touched = true;
        }
        if kept.is_empty() {
            if current.len() >= 2 {
                runs.push(std::mem::take(&mut current));
            }
            current.clear();
            continue;
        }
        for (i, &(t0, t1)) in kept.iter().enumerate() {
            let start = lerp(p0, p1, t0);
            let end = lerp(p0, p1, t1);
            let continues = i == 0 && t0 <= EPS_T && !current.is_empty();
            if !continues {
                if current.len() >= 2 {
                    runs.push(std::mem::take(&mut current));
                }
                current = vec![start];
            }
            current.push(end);
            // A run that stops short of the segment's end cannot continue.
            if t1 < 1.0 - EPS_T {
                if current.len() >= 2 {
                    runs.push(std::mem::take(&mut current));
                }
                current.clear();
            }
        }
    }
    if current.len() >= 2 {
        runs.push(current);
    }
    touched.then_some(runs)
}

/// The parts of segment `p0 → p1` (as `t` intervals of `[0, 1]`) that survive.
fn kept_intervals(p0: [f64; 3], p1: [f64; 3], spec: &DefaceSpec) -> Vec<(f64, f64)> {
    let dir = sub(p1, p0);
    let mut removed: Vec<(f64, f64)> = Vec::new();
    if let Some(plane) = &spec.plane {
        // d(t) = d0 + t·dd > 0 is removed.
        let d0 = dot(plane.normal, sub(p0, plane.point));
        let dd = dot(plane.normal, dir);
        if dd.abs() < 1e-12 {
            if d0 > 0.0 {
                removed.push((0.0, 1.0));
            }
        } else {
            let t = -d0 / dd;
            if dd > 0.0 {
                removed.push((t.max(0.0), 1.0));
            } else {
                removed.push((0.0, t.min(1.0)));
            }
        }
    }
    if let Some(block) = &spec.block {
        let (mut lo, mut hi) = (0.0f64, 1.0f64);
        for k in 0..3 {
            let s0 = dot(block.axes[k], sub(p0, block.center));
            let ds = dot(block.axes[k], dir);
            let h = block.half[k];
            if ds.abs() < 1e-12 {
                if s0.abs() > h {
                    hi = lo - 1.0;
                }
            } else {
                let (a, b) = ((-h - s0) / ds, (h - s0) / ds);
                lo = lo.max(a.min(b));
                hi = hi.min(a.max(b));
            }
        }
        removed.push((lo, hi));
    }
    let mut removed: Vec<(f64, f64)> = removed.into_iter().filter(|(a, b)| b - a > EPS_T).collect();
    removed.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut kept = Vec::new();
    let mut at = 0.0f64;
    for (a, b) in removed {
        if a - at > EPS_T {
            kept.push((at, a));
        }
        at = at.max(b);
    }
    if 1.0 - at > EPS_T {
        kept.push((at, 1.0));
    }
    kept
}

// ---------------------------------------------------------------------------
// SEG
// ---------------------------------------------------------------------------

/// Clip a Segmentation frame by frame. `BINARY` bits are cleared by absolute
/// bit index (frames need not start on a byte boundary); `FRACTIONAL` and
/// `LABELMAP` samples are set to 0. Frames left empty are kept. Returns
/// `(frames touched, voxels cleared)`.
pub(super) fn clip_seg(
    obj: &mut DefaultDicomObject,
    spec: &DefaceSpec,
) -> Result<(usize, usize), String> {
    let rows = int(obj, TAG_ROWS).ok_or("missing Rows")? as usize;
    let cols = int(obj, TAG_COLUMNS).ok_or("missing Columns")? as usize;
    let nframes = int(obj, TAG_NUMBER_OF_FRAMES).unwrap_or(1).max(0) as usize;
    let bits = int(obj, TAG_BITS_ALLOCATED).unwrap_or(1) as u16;
    let planes = crate::dicomhelper::seg_geometry::frame_planes(obj);
    if let Some(f) = planes.iter().position(Option::is_none) {
        return Err(format!(
            "SEG frame {} has no plane position, orientation or spacing",
            f + 1
        ));
    }

    let mut data = seg_pixel_bytes(obj, bits)?;
    let frame_len = rows * cols;
    let needed = if bits == 1 {
        (nframes * frame_len).div_ceil(8)
    } else {
        nframes * frame_len * (bits as usize / 8)
    };
    if data.len() < needed {
        return Err("SEG pixel data is shorter than its frames".to_owned());
    }

    let (mut frames, mut voxels) = (0usize, 0usize);
    for (f, plane) in planes.iter().enumerate() {
        let plane = plane.expect("checked above");
        let mut cleared = 0usize;
        crate::model::deface::RowMasker::new(spec, &plane).for_each_masked(&plane, |r, c| {
            let p = f * frame_len + r * cols + c;
            match bits {
                1 => {
                    let (byte, bit) = (p >> 3, p & 7);
                    if data[byte] & (1 << bit) != 0 {
                        data[byte] &= !(1 << bit);
                        cleared += 1;
                    }
                }
                8 => {
                    if data[p] != 0 {
                        data[p] = 0;
                        cleared += 1;
                    }
                }
                _ => {
                    let at = p * 2;
                    if data[at] != 0 || data[at + 1] != 0 {
                        data[at] = 0;
                        data[at + 1] = 0;
                        cleared += 1;
                    }
                }
            }
        });
        if cleared > 0 {
            frames += 1;
            voxels += cleared;
        }
    }

    let bits_stored = int(obj, TAG_BITS_STORED).unwrap_or(bits as i64) as u16;
    let high_bit = int(obj, TAG_HIGH_BIT).unwrap_or(bits_stored as i64 - 1) as u16;
    write_native(
        obj,
        data,
        SampleFormat {
            bits_allocated: bits,
            bits_stored,
            high_bit,
            signed: false,
        },
    )?;
    Ok((frames, voxels))
}

/// The SEG's pixel data as little-endian bytes, decoding an encapsulated one.
fn seg_pixel_bytes(obj: &DefaultDicomObject, bits: u16) -> Result<Vec<u8>, String> {
    if !matches!(bits, 1 | 8 | 16) {
        return Err(format!("SEG with BitsAllocated {bits} is not supported"));
    }
    let element = obj.get(TAG_PIXEL_DATA).ok_or("missing PixelData")?;
    match element.value() {
        DicomValue::Primitive(PrimitiveValue::U16(words)) => {
            Ok(words.iter().flat_map(|w| w.to_le_bytes()).collect())
        }
        DicomValue::Primitive(p) => Ok(p.to_bytes().into_owned()),
        DicomValue::PixelSequence(_) => {
            if bits == 1 {
                return Err("encapsulated BINARY SEG is not supported".to_owned());
            }
            use dicom_pixeldata::PixelDecoder;
            let decoded = obj
                .decode_pixel_data()
                .map_err(|e| format!("decoding SEG pixel data: {e}"))?;
            Ok(decoded.data().to_vec())
        }
        DicomValue::Sequence(_) => Err("PixelData is a sequence".to_owned()),
    }
}

#[cfg(test)]
mod tests;
