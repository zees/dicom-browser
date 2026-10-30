//! Dose stored as a Parametric Map (plan-73 §1).
//!
//! Some planning systems export the plan dose as a Parametric Map
//! (`1.2.840.10008.5.1.4.1.1.30`) instead of an RT Dose: an enhanced
//! multi-frame object with float pixels, its geometry in the functional groups
//! and a Real World Value Mapping in Gy. Nothing in it names a plan or an image
//! series; a Key Object Selection ties it to the rest of the treatment.
//!
//! [`dose_pm_role`] tells a dose map from any other parametric map, and a
//! plan dose from the small per-structure cutouts the vendor computes for its
//! own DVHs. [`decode_dose_pm_object`] turns one into the same [`DecodedDose`]
//! an RT Dose becomes, so everything downstream (overlay, selection, DVH,
//! isodose) takes it unchanged.

use std::sync::Arc;

use dicom_core::{Tag, value::Value as DicomValue};
use dicom_object::mem::InMemDicomObject;
use log::warn;

use crate::dicomhelper::seg_geometry;
use crate::model::{DecodedDose, ImageVolume};

use super::{cross3, dose_grid_from_pixels, frame_lattice, normalize3};

use crate::model::rt_bundle::PM_LABEL_DVH_CUTOUT as LABEL_DVH_CUTOUT;
pub(in crate::app) use crate::model::rt_bundle::SOP_PARAMETRIC_MAP;

const TAG_SOP_CLASS_UID: Tag = Tag(0x0008, 0x0016);
const TAG_ROWS: Tag = Tag(0x0028, 0x0010);
const TAG_COLS: Tag = Tag(0x0028, 0x0011);
const TAG_NUMBER_OF_FRAMES: Tag = Tag(0x0028, 0x0008);
const TAG_BITS_ALLOCATED: Tag = Tag(0x0028, 0x0100);
const TAG_PIXEL_REPRESENTATION: Tag = Tag(0x0028, 0x0103);
const TAG_DOSE_TYPE: Tag = Tag(0x3004, 0x0004);
const TAG_CONTENT_LABEL: Tag = Tag(0x0070, 0x0080);
const TAG_SHARED_FG_SEQ: Tag = Tag(0x5200, 0x9229);
const TAG_PER_FRAME_FG_SEQ: Tag = Tag(0x5200, 0x9230);
const TAG_RWVM_SEQ: Tag = Tag(0x0040, 0x9096);
const TAG_RWVM_SLOPE: Tag = Tag(0x0040, 0x9225);
const TAG_RWVM_INTERCEPT: Tag = Tag(0x0040, 0x9224);
const TAG_MEASUREMENT_UNITS_SEQ: Tag = Tag(0x0040, 0x08EA);
const TAG_CODE_VALUE: Tag = Tag(0x0008, 0x0100);
const TAG_FLOAT_PIXEL_DATA: Tag = Tag(0x7FE0, 0x0008);
const TAG_DOUBLE_PIXEL_DATA: Tag = Tag(0x7FE0, 0x0009);
const TAG_PIXEL_DATA: Tag = Tag(0x7FE0, 0x0010);

/// What a dose Parametric Map is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::app) enum DosePmRole {
    /// A real dose: the plan's (`RTPLAN_DOSE`), or another one such as an
    /// earlier treatment's (`LABEL`). `content_label` is the Content Label.
    Dose { content_label: String },
    /// A small high-resolution cutout around one structure, already resampled
    /// into that structure's frame of reference (`DVH_DOSEVOLUME`). Never a
    /// dose of the bundle.
    DvhCutout,
}

/// Whether `obj` is a dose Parametric Map, and which kind: SOP class
/// Parametric Map, a Real World Value Mapping (shared, else the first frame's)
/// in Gy, and a Dose Type. Modality is not tested. Reads nothing past the
/// functional groups, so a header-only object is enough.
pub(in crate::app) fn dose_pm_role(obj: &InMemDicomObject) -> Option<DosePmRole> {
    if prim_str(obj, TAG_SOP_CLASS_UID) != SOP_PARAMETRIC_MAP {
        return None;
    }
    if prim_str(obj, TAG_DOSE_TYPE).is_empty() {
        return None;
    }
    if !rwvm(obj).is_some_and(|m| m.unit_is_gy) {
        return None;
    }
    let content_label = prim_str(obj, TAG_CONTENT_LABEL);
    Some(if content_label == LABEL_DVH_CUTOUT {
        DosePmRole::DvhCutout
    } else {
        DosePmRole::Dose { content_label }
    })
}

/// A Real World Value Mapping: `real = stored × slope + intercept`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::app) struct Rwvm {
    pub slope: f64,
    pub intercept: f64,
    pub unit_is_gy: bool,
}

/// The mapping in the shared functional groups, else in the first frame's.
pub(in crate::app) fn rwvm(obj: &InMemDicomObject) -> Option<Rwvm> {
    let from_group = |group: &InMemDicomObject| -> Option<Rwvm> {
        let item = items(group, TAG_RWVM_SEQ).first()?;
        let unit = items(item, TAG_MEASUREMENT_UNITS_SEQ)
            .first()
            .map(|u| prim_str(u, TAG_CODE_VALUE))
            .unwrap_or_default();
        Some(Rwvm {
            slope: float(item, TAG_RWVM_SLOPE).unwrap_or(1.0),
            intercept: float(item, TAG_RWVM_INTERCEPT).unwrap_or(0.0),
            unit_is_gy: unit.eq_ignore_ascii_case("Gy"),
        })
    };
    items(obj, TAG_SHARED_FG_SEQ)
        .first()
        .and_then(from_group)
        .or_else(|| {
            items(obj, TAG_PER_FRAME_FG_SEQ)
                .first()
                .and_then(from_group)
        })
}

/// The grid geometry of an enhanced multi-frame object, from its functional
/// groups: orientation, in-plane spacing and every frame's position.
pub(in crate::app) struct PmGeometry {
    pub iop: [f32; 6],
    /// (row spacing, column spacing), mm.
    pub pixel_spacing: (f32, f32),
    /// ImagePositionPatient per frame, in stored frame order.
    pub positions: Vec<[f32; 3]>,
}

/// Read [`PmGeometry`]: shared Plane Orientation / Pixel Measures with the
/// first frame's as fallback, per-frame Plane Position (shared as a last
/// resort for a single frame). `Err` when a frame has no position.
pub(in crate::app) fn pm_geometry(
    obj: &InMemDicomObject,
    nframes: usize,
) -> Result<PmGeometry, String> {
    let shared = items(obj, TAG_SHARED_FG_SEQ).first();
    let per_frame = items(obj, TAG_PER_FRAME_FG_SEQ);
    let first = per_frame.first();
    let iop = shared
        .and_then(seg_geometry::plane_orientation)
        .or_else(|| first.and_then(seg_geometry::plane_orientation))
        .unwrap_or_else(|| {
            warn!("[dose_worker] Parametric Map without Plane Orientation; assuming axial");
            [1.0, 0.0, 0.0, 0.0, 1.0, 0.0]
        });
    let (row_sp, col_sp, _) = shared
        .and_then(seg_geometry::pixel_measures)
        .or_else(|| first.and_then(seg_geometry::pixel_measures))
        .unwrap_or_else(|| {
            warn!("[dose_worker] Parametric Map without Pixel Measures; assuming 1 mm");
            (1.0, 1.0, None)
        });
    let shared_ipp = shared.and_then(seg_geometry::plane_position);
    let positions = (0..nframes)
        .map(|f| {
            per_frame
                .get(f)
                .and_then(seg_geometry::plane_position)
                .or(if nframes == 1 { shared_ipp } else { None })
                .ok_or_else(|| format!("frame {} has no Plane Position", f + 1))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(PmGeometry {
        iop,
        pixel_spacing: (row_sp, col_sp),
        positions,
    })
}

impl PmGeometry {
    /// Each frame's offset from frame 0 along the grid normal, mm — what an
    /// RT Dose's Grid Frame Offset Vector holds.
    pub fn frame_offsets(&self) -> Vec<f32> {
        let normal = self.normal();
        let p0 = self.positions.first().copied().unwrap_or_default();
        self.positions
            .iter()
            .map(|p| (0..3).map(|i| (p[i] - p0[i]) * normal[i]).sum())
            .collect()
    }

    fn normal(&self) -> [f32; 3] {
        let iop = self.iop;
        normalize3(cross3([iop[0], iop[1], iop[2]], [iop[3], iop[4], iop[5]]))
    }
}

/// Where a dose map's volume will start (patient mm): the lowest frame along
/// the grid normal — the origin [`decode_dose_pm_object`] gives it — from the
/// header alone. `None` when a frame has no position.
pub(in crate::app) fn pm_volume_origin(obj: &InMemDicomObject) -> Option<[f32; 3]> {
    let nframes = int(obj, TAG_NUMBER_OF_FRAMES).unwrap_or(1).max(1) as usize;
    let geometry = pm_geometry(obj, nframes).ok()?;
    let lattice = frame_lattice(&geometry.frame_offsets(), nframes);
    let normal = geometry.normal();
    let p0 = geometry.positions[0];
    Some(std::array::from_fn(|i| p0[i] + lattice.first * normal[i]))
}

/// Decode a dose Parametric Map into a `DecodedDose` grid. Returns
/// `(decoded, content_label)`.
///
/// The frames are laid out by their positions along the grid normal, through
/// the same lattice as an RT Dose's offsets — so a stack stored descending or
/// shuffled comes out ascending, with the origin at the lowest plane.
pub(in crate::app) fn decode_dose_pm_object(
    obj: &InMemDicomObject,
) -> Result<(DecodedDose, String), String> {
    let rows = int(obj, TAG_ROWS).ok_or("Missing Rows tag")? as usize;
    let cols = int(obj, TAG_COLS).ok_or("Missing Columns tag")? as usize;
    let nframes = int(obj, TAG_NUMBER_OF_FRAMES).unwrap_or(1).max(1) as usize;
    if rows == 0 || cols == 0 {
        return Err("degenerate frame size".to_owned());
    }
    let geometry = pm_geometry(obj, nframes)?;
    let iop = geometry.iop;
    let (row_sp, col_sp) = geometry.pixel_spacing;
    let lattice = frame_lattice(&geometry.frame_offsets(), nframes);
    let normal = geometry.normal();
    let p0 = geometry.positions[0];
    let origin: [f32; 3] = std::array::from_fn(|i| p0[i] + lattice.first * normal[i]);

    let mapping = rwvm(obj).unwrap_or(Rwvm {
        slope: 1.0,
        intercept: 0.0,
        unit_is_gy: false,
    });
    let data = pm_pixels(obj, [nframes, rows, cols])?;
    let mut data = lattice.resample(data);
    if mapping.slope != 1.0 || mapping.intercept != 0.0 {
        let (slope, intercept) = (mapping.slope as f32, mapping.intercept as f32);
        data.mapv_inplace(|v| v * slope + intercept);
    }
    let max_gy = data.iter().fold(0.0_f32, |m, &v| if v > m { v } else { m });

    let volume = ImageVolume {
        data,
        spacing: (lattice.step, row_sp, col_sp),
        origin,
        iop: Some(iop),
        // Self-identifies as dose, like an RT Dose grid: the 3D pane, isodose
        // and DVH all key on it.
        modality: Some("RTDOSE".to_owned()),
        slice_source: None,
        mr: None,
    };
    Ok((
        DecodedDose {
            volume: Arc::new(volume),
            iop,
            max_gy,
        },
        prim_str(obj, TAG_CONTENT_LABEL),
    ))
}

/// The stored samples as a `[frames, rows, columns]` grid: Float Pixel Data
/// (7FE0,0008), Double Float Pixel Data (7FE0,0009), or integer Pixel Data
/// (7FE0,0010). Not yet mapped to real-world values.
fn pm_pixels(obj: &InMemDicomObject, dims: [usize; 3]) -> Result<ndarray::Array3<f32>, String> {
    let element = |tag| obj.element_opt(tag).ok().flatten();
    let n = dims.iter().product::<usize>();
    // `to_bytes` borrows float values in native byte order, and hands back
    // values held as raw bytes (also native order) as they are.
    let floats = |bytes: &[u8], width: usize| -> Result<Vec<f32>, String> {
        if bytes.len() < n * width {
            return Err(format!(
                "Pixel data too short: got {} bytes, need {}",
                bytes.len(),
                n * width
            ));
        }
        Ok(match width {
            4 => bytes[..n * 4]
                .chunks_exact(4)
                .map(|b| f32::from_ne_bytes([b[0], b[1], b[2], b[3]]))
                .collect(),
            _ => bytes[..n * 8]
                .chunks_exact(8)
                .map(|b| f64::from_ne_bytes(b.try_into().unwrap_or([0; 8])) as f32)
                .collect(),
        })
    };
    let values = if let Some(e) = element(TAG_FLOAT_PIXEL_DATA) {
        let bytes = e
            .to_bytes()
            .map_err(|e| format!("Could not read Float Pixel Data: {e}"))?;
        floats(&bytes, 4)?
    } else if let Some(e) = element(TAG_DOUBLE_PIXEL_DATA) {
        let bytes = e
            .to_bytes()
            .map_err(|e| format!("Could not read Double Float Pixel Data: {e}"))?;
        floats(&bytes, 8)?
    } else if let Some(e) = element(TAG_PIXEL_DATA) {
        if e.value().fragments().is_some() {
            return Err("compressed Parametric Map pixel data is not supported".to_owned());
        }
        let bytes = e
            .to_bytes()
            .map_err(|e| format!("Could not read pixel data: {e}"))?;
        let bits = int(obj, TAG_BITS_ALLOCATED).unwrap_or(16) as u16;
        let signed = int(obj, TAG_PIXEL_REPRESENTATION) == Some(1);
        return dose_grid_from_pixels(&bytes, dims, bits, signed, 1.0).map(|(grid, _)| grid);
    } else {
        return Err("Parametric Map has no pixel data".to_owned());
    };
    ndarray::Array3::from_shape_vec(dims, values).map_err(|e| format!("dose grid shape: {e}"))
}

// ── Small DICOM accessors ───────────────────────────────────────────────────

fn items(obj: &InMemDicomObject, tag: Tag) -> &[InMemDicomObject] {
    match obj.get(tag).map(|e| e.value()) {
        Some(DicomValue::Sequence(seq)) => seq.items(),
        _ => &[],
    }
}

fn prim_str(obj: &InMemDicomObject, tag: Tag) -> String {
    obj.get(tag)
        .and_then(|e| e.to_str().ok())
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

fn int(obj: &InMemDicomObject, tag: Tag) -> Option<i64> {
    obj.get(tag)?.to_int::<i64>().ok()
}

fn float(obj: &InMemDicomObject, tag: Tag) -> Option<f64> {
    obj.get(tag)?.to_float64().ok()
}

#[cfg(test)]
pub(in crate::app) mod tests {
    use super::*;
    use dicom_core::value::DataSetSequence;
    use dicom_core::{DataElement, PrimitiveValue, VR};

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

    fn ds(tag: Tag, v: &str) -> DataElement<InMemDicomObject> {
        DataElement::new(tag, VR::DS, v)
    }

    /// What a synthetic dose PM is made of.
    pub(in crate::app) struct PmSpec {
        pub label: &'static str,
        pub unit: &'static str,
        pub dose_type: &'static str,
        pub iop: [f32; 6],
        /// Frame positions, in stored order.
        pub positions: Vec<[f32; 3]>,
        pub rows: u16,
        pub cols: u16,
        pub slope: f64,
        pub pixels: Pixels,
        pub frame_of_reference: &'static str,
    }

    pub(in crate::app) enum Pixels {
        F32(Vec<f32>),
        F64(Vec<f64>),
        U16(Vec<u16>),
    }

    impl Default for PmSpec {
        fn default() -> Self {
            Self {
                label: crate::model::rt_bundle::PM_LABEL_PLAN_DOSE,
                unit: "Gy",
                dose_type: "PHYSICAL",
                iop: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
                positions: vec![[0.0, 0.0, 0.0], [0.0, 0.0, 2.0]],
                rows: 1,
                cols: 2,
                slope: 1.0,
                pixels: Pixels::F32(vec![1.0, 2.0, 3.0, 4.0]),
                frame_of_reference: "1.2.3.for",
            }
        }
    }

    pub(in crate::app) fn dose_pm(spec: &PmSpec) -> InMemDicomObject {
        let fmt = |v: &[f32]| {
            v.iter()
                .map(|x| x.to_string())
                .collect::<Vec<_>>()
                .join("\\")
        };
        let units = obj(vec![
            DataElement::new(TAG_CODE_VALUE, VR::SH, spec.unit),
            DataElement::new(Tag(0x0008, 0x0102), VR::SH, "UCUM"),
        ]);
        let rwvm = obj(vec![
            DataElement::new(TAG_RWVM_SLOPE, VR::FD, PrimitiveValue::from(spec.slope)),
            DataElement::new(TAG_RWVM_INTERCEPT, VR::FD, PrimitiveValue::from(0.0_f64)),
            sq(TAG_MEASUREMENT_UNITS_SEQ, vec![units]),
        ]);
        let shared = obj(vec![
            sq(
                Tag(0x0028, 0x9110),
                vec![obj(vec![ds(Tag(0x0028, 0x0030), "2\\1")])],
            ),
            sq(
                Tag(0x0020, 0x9116),
                vec![obj(vec![ds(Tag(0x0020, 0x0037), &fmt(&spec.iop))])],
            ),
            sq(TAG_RWVM_SEQ, vec![rwvm]),
        ]);
        let per_frame: Vec<InMemDicomObject> = spec
            .positions
            .iter()
            .map(|p| {
                obj(vec![sq(
                    Tag(0x0020, 0x9113),
                    vec![obj(vec![ds(Tag(0x0020, 0x0032), &fmt(p))])],
                )])
            })
            .collect();
        let pixels = match &spec.pixels {
            Pixels::F32(v) => DataElement::new(
                TAG_FLOAT_PIXEL_DATA,
                VR::OF,
                PrimitiveValue::F32(v.iter().copied().collect()),
            ),
            Pixels::F64(v) => DataElement::new(
                TAG_DOUBLE_PIXEL_DATA,
                VR::OD,
                PrimitiveValue::F64(v.iter().copied().collect()),
            ),
            Pixels::U16(v) => DataElement::new(
                TAG_PIXEL_DATA,
                VR::OW,
                PrimitiveValue::U16(v.iter().copied().collect()),
            ),
        };
        let bits: u16 = match spec.pixels {
            Pixels::F32(_) => 32,
            Pixels::F64(_) => 64,
            Pixels::U16(_) => 16,
        };
        obj(vec![
            DataElement::new(TAG_SOP_CLASS_UID, VR::UI, SOP_PARAMETRIC_MAP),
            DataElement::new(Tag(0x0008, 0x0060), VR::CS, "RT"),
            DataElement::new(Tag(0x0020, 0x0052), VR::UI, spec.frame_of_reference),
            DataElement::new(
                TAG_NUMBER_OF_FRAMES,
                VR::IS,
                spec.positions.len().to_string(),
            ),
            DataElement::new(TAG_ROWS, VR::US, PrimitiveValue::from(spec.rows)),
            DataElement::new(TAG_COLS, VR::US, PrimitiveValue::from(spec.cols)),
            DataElement::new(TAG_BITS_ALLOCATED, VR::US, PrimitiveValue::from(bits)),
            DataElement::new(TAG_DOSE_TYPE, VR::CS, spec.dose_type),
            DataElement::new(TAG_CONTENT_LABEL, VR::CS, spec.label),
            sq(TAG_SHARED_FG_SEQ, vec![shared]),
            sq(TAG_PER_FRAME_FG_SEQ, per_frame),
            pixels,
        ])
    }

    fn values(d: &DecodedDose) -> Vec<f32> {
        d.volume.data.iter().copied().collect()
    }

    #[test]
    fn plan_and_label_doses_are_doses_and_cutouts_are_not() {
        let role = |label| {
            dose_pm_role(&dose_pm(&PmSpec {
                label,
                ..Default::default()
            }))
        };
        assert_eq!(
            role("RTPLAN_DOSE"),
            Some(DosePmRole::Dose {
                content_label: "RTPLAN_DOSE".to_owned()
            })
        );
        assert_eq!(
            role("LABEL"),
            Some(DosePmRole::Dose {
                content_label: "LABEL".to_owned()
            })
        );
        assert_eq!(role("DVH_DOSEVOLUME"), Some(DosePmRole::DvhCutout));
    }

    #[test]
    fn a_map_not_in_gy_or_without_dose_type_or_class_is_no_dose() {
        let not_gy = dose_pm(&PmSpec {
            unit: "mm2/s",
            ..Default::default()
        });
        assert_eq!(dose_pm_role(&not_gy), None);
        let no_type = dose_pm(&PmSpec {
            dose_type: "",
            ..Default::default()
        });
        assert_eq!(dose_pm_role(&no_type), None);
        let mut other_class = dose_pm(&PmSpec::default());
        other_class.put(DataElement::new(
            TAG_SOP_CLASS_UID,
            VR::UI,
            "1.2.840.10008.5.1.4.1.1.2",
        ));
        assert_eq!(dose_pm_role(&other_class), None);
    }

    #[test]
    fn float_pixels_decode_with_geometry() {
        let (d, label) = decode_dose_pm_object(&dose_pm(&PmSpec::default())).unwrap();
        assert_eq!(label, "RTPLAN_DOSE");
        assert_eq!(d.volume.data.dim(), (2, 1, 2));
        assert_eq!(values(&d), [1.0, 2.0, 3.0, 4.0]);
        assert_eq!(d.volume.spacing, (2.0, 2.0, 1.0));
        assert_eq!(d.volume.origin, [0.0, 0.0, 0.0]);
        assert_eq!(d.max_gy, 4.0);
        assert_eq!(d.volume.modality.as_deref(), Some("RTDOSE"));
    }

    #[test]
    fn double_float_pixels_decode() {
        let spec = PmSpec {
            pixels: Pixels::F64(vec![0.5, 1.5, 2.5, 3.5]),
            ..Default::default()
        };
        let (d, _) = decode_dose_pm_object(&dose_pm(&spec)).unwrap();
        assert_eq!(values(&d), [0.5, 1.5, 2.5, 3.5]);
    }

    #[test]
    fn integer_pixels_go_through_the_rwvm_slope() {
        let spec = PmSpec {
            pixels: Pixels::U16(vec![10, 20, 30, 40]),
            slope: 0.1,
            ..Default::default()
        };
        let (d, _) = decode_dose_pm_object(&dose_pm(&spec)).unwrap();
        let v = values(&d);
        assert!(
            (v[0] - 1.0).abs() < 1e-5 && (v[3] - 4.0).abs() < 1e-5,
            "{v:?}"
        );
        assert!((d.max_gy - 4.0).abs() < 1e-5);
    }

    /// IOP `[-1,0,0, 0,1,0]` has normal −z: frames stored with ascending z
    /// descend along the normal. The volume must start at the lowest plane
    /// along the normal — the highest z — and keep each frame's values.
    #[test]
    fn frames_descending_along_the_normal_are_reordered_not_mirrored() {
        let spec = PmSpec {
            iop: [-1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
            positions: vec![[0.0, 0.0, 0.0], [0.0, 0.0, 2.0], [0.0, 0.0, 4.0]],
            pixels: Pixels::F32(vec![1.0, 1.0, 2.0, 2.0, 3.0, 3.0]),
            ..Default::default()
        };
        let (d, _) = decode_dose_pm_object(&dose_pm(&spec)).unwrap();
        // Normal −z: slice 0 is the frame at z = 4, which held 3.
        assert_eq!(d.volume.origin, [0.0, 0.0, 4.0]);
        assert_eq!(values(&d), [3.0, 3.0, 2.0, 2.0, 1.0, 1.0]);
        assert_eq!(d.volume.spacing.0, 2.0);
    }

    /// IOP `[-1,0,0, 0,-1,0]` has normal +z: ascending z frames stay put.
    #[test]
    fn frames_ascending_along_the_normal_stay_as_stored() {
        let spec = PmSpec {
            iop: [-1.0, 0.0, 0.0, 0.0, -1.0, 0.0],
            positions: vec![[5.0, 6.0, -2.0], [5.0, 6.0, 0.0], [5.0, 6.0, 2.0]],
            pixels: Pixels::F32(vec![1.0, 1.0, 2.0, 2.0, 3.0, 3.0]),
            ..Default::default()
        };
        let (d, _) = decode_dose_pm_object(&dose_pm(&spec)).unwrap();
        assert_eq!(d.volume.origin, [5.0, 6.0, -2.0]);
        assert_eq!(values(&d), [1.0, 1.0, 2.0, 2.0, 3.0, 3.0]);
        assert_eq!(d.iop, [-1.0, 0.0, 0.0, 0.0, -1.0, 0.0]);
    }

    /// The header alone gives the origin the decoded volume will have.
    #[test]
    fn the_header_gives_the_volume_origin() {
        let spec = PmSpec {
            iop: [-1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
            positions: vec![[0.0, 0.0, 0.0], [0.0, 0.0, 2.0], [0.0, 0.0, 4.0]],
            pixels: Pixels::F32(vec![0.0; 6]),
            ..Default::default()
        };
        let obj = dose_pm(&spec);
        let (d, _) = decode_dose_pm_object(&obj).unwrap();
        assert_eq!(pm_volume_origin(&obj), Some(d.volume.origin));
    }

    #[test]
    fn shuffled_frames_are_sorted_by_position() {
        let spec = PmSpec {
            positions: vec![[0.0, 0.0, 2.0], [0.0, 0.0, 0.0], [0.0, 0.0, 4.0]],
            pixels: Pixels::F32(vec![2.0, 2.0, 1.0, 1.0, 3.0, 3.0]),
            ..Default::default()
        };
        let (d, _) = decode_dose_pm_object(&dose_pm(&spec)).unwrap();
        assert_eq!(d.volume.origin, [0.0, 0.0, 0.0]);
        assert_eq!(values(&d), [1.0, 1.0, 2.0, 2.0, 3.0, 3.0]);
    }

    /// Opt-in real file: `PM_DOSE_TEST_FILE` names a dose Parametric Map.
    #[test]
    fn real_dose_pm_decodes() {
        let Ok(path) = std::env::var("PM_DOSE_TEST_FILE") else {
            return;
        };
        let file = dicom_object::open_file(&path).expect("open PM_DOSE_TEST_FILE");
        assert!(dose_pm_role(&file).is_some(), "not a dose PM");
        let (d, label) = decode_dose_pm_object(&file).expect("decode");
        let (nz, ny, nx) = d.volume.data.dim();
        eprintln!("{label}: {nx}×{ny}×{nz}, max {} Gy", d.max_gy);
        assert!(nz * ny * nx > 0);
        assert!(d.max_gy.is_finite() && d.max_gy > 0.0);
    }
}
