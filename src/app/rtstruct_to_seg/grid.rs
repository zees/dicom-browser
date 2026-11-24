//! The image grid a converted SEG is written on (plan-75 §2.5): read from the
//! referenced images' headers, sorted along the slice normal, validated.

use dicom_core::Tag;
use dicom_object::InMemDicomObject;

use crate::model::RawFrame;

const TAG_SOP_CLASS_UID: Tag = Tag(0x0008, 0x0016);
const TAG_SOP_INSTANCE_UID: Tag = Tag(0x0008, 0x0018);
const TAG_SLICE_THICKNESS: Tag = Tag(0x0018, 0x0050);
const TAG_SERIES_INSTANCE_UID: Tag = Tag(0x0020, 0x000E);
const TAG_IMAGE_POSITION_PATIENT: Tag = Tag(0x0020, 0x0032);
const TAG_IMAGE_ORIENTATION_PATIENT: Tag = Tag(0x0020, 0x0037);
const TAG_FRAME_OF_REFERENCE_UID: Tag = Tag(0x0020, 0x0052);
const TAG_NUMBER_OF_FRAMES: Tag = Tag(0x0028, 0x0008);
const TAG_ROWS: Tag = Tag(0x0028, 0x0010);
const TAG_COLUMNS: Tag = Tag(0x0028, 0x0011);
const TAG_PIXEL_SPACING: Tag = Tag(0x0028, 0x0030);

/// Pixel spacing and orientation cosines must agree to this.
const GEOMETRY_TOL: f64 = 1e-4;
/// Two images closer than this along the normal are at the same position.
const SAME_POSITION_MM: f64 = 1e-3;

/// What the conversion needs from one image's header.
#[derive(Clone)]
pub(crate) struct ImageHeader {
    pub sop_class_uid: String,
    pub sop_instance_uid: String,
    pub series_uid: String,
    pub frame_of_reference_uid: String,
    pub rows: usize,
    pub cols: usize,
    pub frames: usize,
    pub pixel_spacing: Option<[f64; 2]>,
    pub iop: Option<[f64; 6]>,
    pub ipp: Option<[f64; 3]>,
    pub slice_thickness: Option<f64>,
    /// The header itself, for the patient and study attributes the SEG
    /// copies.
    pub object: InMemDicomObject,
}

fn prim_str(obj: &InMemDicomObject, tag: Tag) -> String {
    obj.element_opt(tag)
        .ok()
        .flatten()
        .and_then(|e| e.to_str().ok())
        .map(|s| s.trim().trim_end_matches('\0').to_owned())
        .unwrap_or_default()
}

fn floats(obj: &InMemDicomObject, tag: Tag) -> Vec<f64> {
    obj.element_opt(tag)
        .ok()
        .flatten()
        .and_then(|e| e.to_multi_float64().ok())
        .unwrap_or_default()
}

fn int_at(obj: &InMemDicomObject, tag: Tag) -> Option<i64> {
    obj.element_opt(tag)
        .ok()
        .flatten()
        .and_then(|e| e.to_int::<i64>().ok())
}

impl ImageHeader {
    pub fn from_object(obj: &InMemDicomObject) -> Self {
        let f = |tag, n: usize| Some(floats(obj, tag)).filter(|v| v.len() >= n);
        Self {
            sop_class_uid: prim_str(obj, TAG_SOP_CLASS_UID),
            sop_instance_uid: prim_str(obj, TAG_SOP_INSTANCE_UID),
            series_uid: prim_str(obj, TAG_SERIES_INSTANCE_UID),
            frame_of_reference_uid: prim_str(obj, TAG_FRAME_OF_REFERENCE_UID),
            rows: int_at(obj, TAG_ROWS).unwrap_or(0).max(0) as usize,
            cols: int_at(obj, TAG_COLUMNS).unwrap_or(0).max(0) as usize,
            frames: int_at(obj, TAG_NUMBER_OF_FRAMES).unwrap_or(1).max(1) as usize,
            pixel_spacing: f(TAG_PIXEL_SPACING, 2).map(|v| [v[0], v[1]]),
            iop: f(TAG_IMAGE_ORIENTATION_PATIENT, 6).map(|v| [v[0], v[1], v[2], v[3], v[4], v[5]]),
            ipp: f(TAG_IMAGE_POSITION_PATIENT, 3).map(|v| [v[0], v[1], v[2]]),
            slice_thickness: f(TAG_SLICE_THICKNESS, 1).map(|v| v[0]).filter(|t| *t > 0.0),
            object: obj.clone(),
        }
    }
}

/// One image of the grid.
pub(crate) struct GridSlice {
    pub ipp: [f64; 3],
    /// `ipp · normal`, mm.
    pub position: f64,
    pub sop_class_uid: String,
    pub sop_instance_uid: String,
}

/// A validated single-frame image series: one frame size, pixel spacing and
/// orientation, slices sorted by increasing position along the normal.
pub(crate) struct ImageGrid {
    pub rows: usize,
    pub cols: usize,
    /// Row spacing (between rows), column spacing (between columns), mm.
    pub pixel_spacing: [f64; 2],
    pub iop: [f64; 6],
    /// Direction of increasing column index (IOP's first triplet).
    pub row_dir: [f64; 3],
    /// Direction of increasing row index (IOP's second triplet).
    pub col_dir: [f64; 3],
    /// `row_dir × col_dir`.
    pub normal: [f64; 3],
    pub slices: Vec<GridSlice>,
    pub series_uid: String,
    pub frame_of_reference_uid: String,
    pub slice_thickness: Option<f64>,
    /// The step between neighbouring slices when every step is the same.
    pub uniform_spacing: Option<f64>,
    /// The median step, or the slice thickness (else 1 mm) for one slice:
    /// what the default tolerance is half of.
    pub nominal_spacing: f64,
    /// The header of the first image: patient and study attributes.
    pub source: InMemDicomObject,
}

pub(crate) fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

pub(crate) fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

pub(crate) fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

pub(crate) fn normalize(a: [f64; 3]) -> Option<[f64; 3]> {
    let n = dot(a, a).sqrt();
    (n > 1e-9).then(|| [a[0] / n, a[1] / n, a[2] / n])
}

fn close(a: &[f64], b: &[f64]) -> bool {
    a.iter().zip(b).all(|(x, y)| (x - y).abs() <= GEOMETRY_TOL)
}

impl ImageGrid {
    /// Validate `headers` (one series' images) and sort them into a grid.
    pub fn from_headers(headers: &[ImageHeader]) -> Result<Self, String> {
        let first = headers
            .first()
            .ok_or("no images of the referenced series")?;
        if let Some(h) = headers.iter().find(|h| h.frames > 1) {
            return Err(format!(
                "image {} has {} frames: multi-frame images are not supported",
                h.sop_instance_uid, h.frames
            ));
        }
        if headers.iter().any(|h| h.series_uid != first.series_uid) {
            return Err("the images belong to more than one series".to_owned());
        }
        let missing =
            |what: &str, h: &ImageHeader| format!("image {} has no {what}", h.sop_instance_uid);
        for h in headers {
            if h.rows == 0 || h.cols == 0 {
                return Err(missing("Rows/Columns", h));
            }
            if h.pixel_spacing.is_none() {
                return Err(missing("Pixel Spacing", h));
            }
            if h.iop.is_none() {
                return Err(missing("Image Orientation (Patient)", h));
            }
            if h.ipp.is_none() {
                return Err(missing("Image Position (Patient)", h));
            }
        }
        let iop = first.iop.unwrap_or_default();
        let spacing = first.pixel_spacing.unwrap_or_default();
        if headers
            .iter()
            .any(|h| h.rows != first.rows || h.cols != first.cols)
        {
            return Err("the images differ in Rows/Columns".to_owned());
        }
        if headers
            .iter()
            .any(|h| !close(&h.pixel_spacing.unwrap_or_default(), &spacing))
        {
            return Err("the images differ in Pixel Spacing".to_owned());
        }
        if headers
            .iter()
            .any(|h| !close(&h.iop.unwrap_or_default(), &iop))
        {
            if is_radial(headers) {
                return Err(
                    "the series is radial (images rotated about a common axis): it has no slice stack"
                        .to_owned(),
                );
            }
            return Err("the images differ in Image Orientation (Patient)".to_owned());
        }
        if headers
            .iter()
            .any(|h| h.frame_of_reference_uid != first.frame_of_reference_uid)
        {
            return Err("the images differ in Frame of Reference".to_owned());
        }
        if spacing.iter().any(|s| *s <= 0.0) {
            return Err("Pixel Spacing is not positive".to_owned());
        }

        let row_dir = normalize([iop[0], iop[1], iop[2]]).ok_or("degenerate IOP")?;
        let col_dir = normalize([iop[3], iop[4], iop[5]]).ok_or("degenerate IOP")?;
        let normal = normalize(cross(row_dir, col_dir)).ok_or("degenerate IOP")?;

        let mut slices: Vec<GridSlice> = headers
            .iter()
            .map(|h| {
                let ipp = h.ipp.unwrap_or_default();
                GridSlice {
                    ipp,
                    position: dot(ipp, normal),
                    sop_class_uid: h.sop_class_uid.clone(),
                    sop_instance_uid: h.sop_instance_uid.clone(),
                }
            })
            .collect();
        slices.sort_by(|a, b| a.position.total_cmp(&b.position));
        let steps: Vec<f64> = slices
            .windows(2)
            .map(|w| w[1].position - w[0].position)
            .collect();
        if let Some(i) = steps.iter().position(|s| *s < SAME_POSITION_MM) {
            return Err(format!(
                "images {} and {} lie at the same position",
                slices[i].sop_instance_uid,
                slices[i + 1].sop_instance_uid
            ));
        }
        let uniform_spacing = steps
            .first()
            .copied()
            .filter(|s0| steps.iter().all(|s| (s - s0).abs() <= 1e-3 * s0.max(1.0)));
        let nominal_spacing = if steps.is_empty() {
            first.slice_thickness.unwrap_or(1.0)
        } else {
            let mut sorted = steps.clone();
            sorted.sort_by(f64::total_cmp);
            sorted[sorted.len() / 2]
        };

        Ok(Self {
            rows: first.rows,
            cols: first.cols,
            pixel_spacing: spacing,
            iop,
            row_dir,
            col_dir,
            normal,
            slices,
            series_uid: first.series_uid.clone(),
            frame_of_reference_uid: first.frame_of_reference_uid.clone(),
            slice_thickness: first.slice_thickness,
            uniform_spacing,
            nominal_spacing,
            source: first.object.clone(),
        })
    }

    /// A patient point in pixel coordinates `(column, row)` of slice `k`
    /// (pixel centres at integers).
    pub fn to_pixel(&self, k: usize, p: [f64; 3]) -> [f64; 2] {
        let d = sub(p, self.slices[k].ipp);
        [
            dot(d, self.row_dir) / self.pixel_spacing[1],
            dot(d, self.col_dir) / self.pixel_spacing[0],
        ]
    }

    /// Index of the slice whose position is nearest to `position`.
    pub fn nearest_slice(&self, position: f64) -> usize {
        let i = self
            .slices
            .partition_point(|s| s.position < position)
            .min(self.slices.len() - 1);
        if i > 0
            && (position - self.slices[i - 1].position).abs()
                <= (self.slices[i].position - position).abs()
        {
            i - 1
        } else {
            i
        }
    }
}

/// Whether the headers form a radial series ([`crate::model::detect_radial`]).
fn is_radial(headers: &[ImageHeader]) -> bool {
    let frames: Vec<RawFrame> = headers
        .iter()
        .map(|h| RawFrame::Gray {
            bytes: Vec::new(),
            rows: h.rows as u32,
            cols: h.cols as u32,
            bits_allocated: 16,
            pixel_repr: 0,
            rescale_slope: 1.0,
            rescale_intercept: 0.0,
            invert: false,
            image_position: h.ipp.map(|p| p.map(|v| v as f32)),
            image_orientation: h.iop.map(|p| p.map(|v| v as f32)),
            pixel_spacing_mm: h.pixel_spacing.map(|p| (p[0] as f32, p[1] as f32)),
        })
        .collect();
    crate::model::detect_radial(&frames).is_some()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use dicom_core::{DataElement, PrimitiveValue, VR};

    /// The header of one CT image, for tests.
    pub(crate) fn header(
        sop: &str,
        series: &str,
        ipp: [f64; 3],
        iop: [f64; 6],
        spacing: [f64; 2],
        size: (usize, usize),
    ) -> InMemDicomObject {
        let mut o = InMemDicomObject::new_empty();
        let mut put = |tag: Tag, vr: VR, v: PrimitiveValue| o.put(DataElement::new(tag, vr, v));
        let ds = |v: &[f64]| PrimitiveValue::Strs(v.iter().map(|x| format!("{x}")).collect());
        put(
            TAG_SOP_CLASS_UID,
            VR::UI,
            "1.2.840.10008.5.1.4.1.1.2".into(),
        );
        put(TAG_SOP_INSTANCE_UID, VR::UI, sop.into());
        put(Tag(0x0020, 0x000D), VR::UI, "1.2.3".into());
        put(TAG_SERIES_INSTANCE_UID, VR::UI, series.into());
        put(TAG_FRAME_OF_REFERENCE_UID, VR::UI, "1.2.3.9".into());
        put(TAG_ROWS, VR::US, PrimitiveValue::from(size.0 as u16));
        put(TAG_COLUMNS, VR::US, PrimitiveValue::from(size.1 as u16));
        put(TAG_PIXEL_SPACING, VR::DS, ds(&spacing));
        put(TAG_IMAGE_ORIENTATION_PATIENT, VR::DS, ds(&iop));
        put(TAG_IMAGE_POSITION_PATIENT, VR::DS, ds(&ipp));
        o
    }

    pub(crate) const AXIAL: [f64; 6] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];

    /// An axial stack of `n` slices, 1 mm pixels, `dz` apart, `size` square.
    pub(crate) fn axial_stack(n: usize, dz: f64, size: usize) -> Vec<ImageHeader> {
        (0..n)
            .map(|k| {
                ImageHeader::from_object(&header(
                    &format!("1.2.3.{}", k + 100),
                    "1.2.3.4",
                    [0.0, 0.0, k as f64 * dz],
                    AXIAL,
                    [1.0, 1.0],
                    (size, size),
                ))
            })
            .collect()
    }

    #[test]
    fn a_stack_sorts_along_its_normal() {
        let mut h = axial_stack(5, 2.5, 8);
        h.reverse();
        let g = ImageGrid::from_headers(&h).unwrap();
        assert!(g.slices.windows(2).all(|w| w[0].position < w[1].position));
        assert_eq!(g.uniform_spacing, Some(2.5));
        assert_eq!(g.nominal_spacing, 2.5);
        assert_eq!(g.nearest_slice(3.0), 1);
        assert_eq!(g.nearest_slice(-9.0), 0);
        assert_eq!(g.nearest_slice(99.0), 4);
        assert_eq!(g.to_pixel(2, [3.0, 4.0, 5.0]), [3.0, 4.0]);
    }

    #[test]
    fn mixed_geometry_is_refused() {
        let mut h = axial_stack(3, 2.0, 8);
        h[1].pixel_spacing = Some([0.5, 0.5]);
        assert!(
            ImageGrid::from_headers(&h)
                .err()
                .unwrap()
                .contains("Pixel Spacing")
        );

        let mut h = axial_stack(3, 2.0, 8);
        h[2].iop = Some([1.0, 0.0, 0.0, 0.0, 0.0, -1.0]);
        assert!(
            ImageGrid::from_headers(&h)
                .err()
                .unwrap()
                .contains("Orientation")
        );

        let mut h = axial_stack(3, 2.0, 8);
        h[0].rows = 16;
        assert!(ImageGrid::from_headers(&h).err().unwrap().contains("Rows"));

        let mut h = axial_stack(3, 2.0, 8);
        h[1].frame_of_reference_uid = "9.9".to_owned();
        assert!(
            ImageGrid::from_headers(&h)
                .err()
                .unwrap()
                .contains("Frame of Reference")
        );

        let mut h = axial_stack(3, 2.0, 8);
        h[1].ipp = h[0].ipp;
        assert!(
            ImageGrid::from_headers(&h)
                .err()
                .unwrap()
                .contains("same position")
        );
    }

    #[test]
    fn a_radial_series_is_named_as_such() {
        // Twelve planes about the patient's S–I axis, 15° apart.
        let h: Vec<ImageHeader> = (0..12)
            .map(|k| {
                let a = (k as f64 * 15.0).to_radians();
                ImageHeader::from_object(&header(
                    &format!("1.2.3.{k}"),
                    "1.2.3.4",
                    [0.0, 0.0, 0.0],
                    [a.cos(), a.sin(), 0.0, 0.0, 0.0, -1.0],
                    [1.0, 1.0],
                    (8, 8),
                ))
            })
            .collect();
        assert!(
            ImageGrid::from_headers(&h)
                .err()
                .unwrap()
                .contains("radial")
        );
    }

    #[test]
    fn a_missing_slice_keeps_the_others_and_flags_non_uniform_steps() {
        let mut h = axial_stack(6, 2.0, 8);
        h.remove(3);
        let g = ImageGrid::from_headers(&h).unwrap();
        assert_eq!(g.slices.len(), 5);
        assert_eq!(g.uniform_spacing, None);
        assert_eq!(g.nominal_spacing, 2.0);
    }
}
