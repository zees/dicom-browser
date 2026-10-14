//! Deformable Spatial Registration (…66.3) parsing per IHE-RO DRRO (plan-51).
//!
//! One parser for both consumers so they cannot drift: the REG viewer
//! (`reg_worker`) needs the full mapping, the Series Overview's registration
//! scan only which item is which ([`split_items`]).
//!
//! Side detection is by **grid presence first**: the Source item carries the
//! `DeformableRegistrationGridSequence`, the Registered item has none. The
//! frame of reference alone fails for single-series fields (distortion
//! correction, self-registration), where both items share one frame. Only
//! when no item has a grid do frames decide — the scan still links such an
//! object; the viewer rejects it.

use std::collections::HashMap;
use std::sync::Arc;

use dicom_core::{PrimitiveValue, Tag, value::Value as DicomValue};
use dicom_object::mem::InMemDicomObject;
use log::warn;

use crate::model::matrix4::{Mat4, identity4, invert_4x4, is_identity};
use crate::model::{DeformableInfo, DeformableMapping, DeformationField, DeformationGrid};

const TAG_REFERENCED_IMAGE_SEQ: Tag = Tag(0x0008, 0x1140);
const TAG_REFERENCED_SOP_INSTANCE_UID: Tag = Tag(0x0008, 0x1155);
const TAG_CODE_VALUE: Tag = Tag(0x0008, 0x0100);
const TAG_CODE_MEANING: Tag = Tag(0x0008, 0x0104);
const TAG_IMAGE_POSITION_PATIENT: Tag = Tag(0x0020, 0x0032);
const TAG_IMAGE_ORIENTATION_PATIENT: Tag = Tag(0x0020, 0x0037);
const TAG_FRAME_OF_REFERENCE_UID: Tag = Tag(0x0020, 0x0052);
const TAG_DEFORMABLE_REGISTRATION_SEQ: Tag = Tag(0x0064, 0x0002);
const TAG_SOURCE_FRAME_OF_REFERENCE_UID: Tag = Tag(0x0064, 0x0003);
const TAG_DEFORMABLE_REGISTRATION_GRID_SEQ: Tag = Tag(0x0064, 0x0005);
const TAG_GRID_DIMENSIONS: Tag = Tag(0x0064, 0x0007);
const TAG_GRID_RESOLUTION: Tag = Tag(0x0064, 0x0008);
const TAG_VECTOR_GRID_DATA: Tag = Tag(0x0064, 0x0009);
const TAG_PRE_DEFORMATION_MATRIX_REG_SEQ: Tag = Tag(0x0064, 0x000F);
const TAG_POST_DEFORMATION_MATRIX_REG_SEQ: Tag = Tag(0x0064, 0x0010);
const TAG_CONTENT_LABEL: Tag = Tag(0x0070, 0x0080);
const TAG_CONTENT_DESCRIPTION: Tag = Tag(0x0070, 0x0081);
const TAG_REGISTRATION_TYPE_CODE_SEQ: Tag = Tag(0x0070, 0x030D);
const TAG_MATRIX_TYPE: Tag = Tag(0x0070, 0x030C);
const TAG_FOR_TRANSFORMATION_MATRIX: Tag = Tag(0x3006, 0x00C6);

/// Frame of Reference Identity (DCM 125021): the Registered item's type.
const CODE_FOR_IDENTITY: &str = "125021";

/// The two items of a Deformable Registration Sequence.
pub(in crate::app) struct DeformableItems<'a> {
    /// `None` when the object carries only the Source item.
    pub registered: Option<&'a InMemDicomObject>,
    pub source: &'a InMemDicomObject,
    pub warnings: Vec<String>,
}

/// Tell the Registered item from the Source item (module docs).
pub(in crate::app) fn split_items<'a>(
    obj: &'a InMemDicomObject,
    own_frame: &str,
) -> Result<DeformableItems<'a>, String> {
    let items = sequence_items(obj, TAG_DEFORMABLE_REGISTRATION_SEQ);
    let mut warnings = Vec::new();
    if items.len() != 2 {
        warnings.push(format!(
            "Deformable Registration Sequence has {} item(s); DRRO requires exactly two",
            items.len()
        ));
    }
    let has_grid = |it: &InMemDicomObject| {
        !sequence_items(it, TAG_DEFORMABLE_REGISTRATION_GRID_SEQ).is_empty()
    };
    let in_own_frame = |it: &InMemDicomObject| {
        !own_frame.is_empty() && prim_str(it, TAG_SOURCE_FRAME_OF_REFERENCE_UID) == own_frame
    };

    let (sources, others): (Vec<&InMemDicomObject>, Vec<&InMemDicomObject>) =
        if items.iter().any(has_grid) {
            items.iter().partition(|it| has_grid(it))
        } else {
            items.iter().partition(|it| !in_own_frame(it))
        };
    let source = match sources.as_slice() {
        [s] => *s,
        _ => {
            return Err(format!(
                "{} source item(s) in the Deformable Registration Sequence; only a \
                 two-sided registration is supported",
                sources.len()
            ));
        }
    };
    // With extra items, prefer the one in the REG's own frame.
    let registered = others
        .iter()
        .find(|it| in_own_frame(it))
        .or(others.first())
        .copied();
    match registered {
        None => warnings.push("No Registered item in the Deformable Registration Sequence".into()),
        Some(r) if !own_frame.is_empty() && !in_own_frame(r) => warnings.push(format!(
            "Registered item's Source Frame of Reference UID is {}, not the registration's \
             own frame {own_frame}",
            prim_str(r, TAG_SOURCE_FRAME_OF_REFERENCE_UID)
        )),
        Some(_) => {}
    }
    Ok(DeformableItems {
        registered,
        source,
        warnings,
    })
}

/// One side of a parsed deformable registration.
#[derive(Debug, Clone, Default)]
pub(in crate::app) struct DeformableSide {
    /// Referenced image SOP Instance UIDs; may be empty (DRRO allows it).
    pub sop_uids: Vec<String>,
}

#[derive(Debug)]
pub(in crate::app) struct ParsedDeformable {
    pub registered: DeformableSide,
    pub source: DeformableSide,
    pub mapping: DeformableMapping,
    pub info: DeformableInfo,
}

/// Parse a Deformable Spatial Registration into its sides and its
/// Registered → Source mapping. Conformance problems that still allow display
/// end up in `info.warnings`; the `Err`s are the ones that do not.
pub(in crate::app) fn parse_deformable(obj: &InMemDicomObject) -> Result<ParsedDeformable, String> {
    let own_frame = prim_str(obj, TAG_FRAME_OF_REFERENCE_UID);
    let items = split_items(obj, &own_frame)?;
    let mut warnings = items.warnings;

    let grid_items = sequence_items(items.source, TAG_DEFORMABLE_REGISTRATION_GRID_SEQ);
    let Some(grid_item) = grid_items.first() else {
        return Err("No item of the Deformable Registration Sequence carries a \
                    deformation grid"
            .to_owned());
    };
    if grid_items.len() > 1 {
        warnings.push(format!(
            "Deformable Registration Grid Sequence has {} items; the first is used",
            grid_items.len()
        ));
    }
    let grid = parse_grid(grid_item)?;
    let vectors = read_vectors(grid_item, grid.n_points())?;
    let field = DeformationField::new(grid, vectors)?;

    let pre = match sequence_items(items.source, TAG_PRE_DEFORMATION_MATRIX_REG_SEQ).first() {
        None => identity4(),
        Some(it) => {
            let m = read_matrix(it, "Pre-deformation")?;
            if invert_4x4(&m).is_none() {
                return Err("Pre-deformation matrix is singular".to_owned());
            }
            m
        }
    };
    let post = match sequence_items(items.source, TAG_POST_DEFORMATION_MATRIX_REG_SEQ).first() {
        Some(it) => {
            let m = read_matrix(it, "Post-deformation")?;
            if is_identity(&m) {
                None
            } else {
                warnings.push(
                    "Post-deformation matrix is not the identity (DRRO requires it); \
                     it is applied after the deformation"
                        .to_owned(),
                );
                Some(m)
            }
        }
        None => None,
    };

    let source_codes = codes(items.source);
    if source_codes.is_empty() {
        warnings.push("Source item has no Registration Type Code".to_owned());
    }
    match items.registered {
        Some(r) if !codes(r).iter().any(|(v, _)| v == CODE_FOR_IDENTITY) => warnings.push(
            "Registered item's Registration Type Code is not 125021 (Frame of Reference Identity)"
                .to_owned(),
        ),
        Some(r)
            if sequence_items(r, TAG_PRE_DEFORMATION_MATRIX_REG_SEQ)
                .first()
                .and_then(|it| read_matrix(it, "").ok())
                .is_some_and(|m| !is_identity(&m)) =>
        {
            warnings.push("Registered item has a non-identity pre-deformation matrix".to_owned());
        }
        _ => {}
    }
    let label = prim_str(obj, TAG_CONTENT_LABEL);
    let description = prim_str(obj, TAG_CONTENT_DESCRIPTION);
    if description.is_empty() {
        warnings.push("Content Description is empty".to_owned());
    }
    for w in &warnings {
        warn!("[deformable_reg] {w}");
    }

    let side = |it: Option<&InMemDicomObject>| DeformableSide {
        sop_uids: it
            .map(|it| sequence_items(it, TAG_REFERENCED_IMAGE_SEQ))
            .unwrap_or_default()
            .iter()
            .map(|r| prim_str(r, TAG_REFERENCED_SOP_INSTANCE_UID))
            .filter(|s| !s.is_empty())
            .collect(),
    };
    let registered = side(items.registered);
    let source = side(Some(items.source));

    let field = Arc::new(field);
    let info = DeformableInfo {
        label,
        description,
        registration_type: source_codes
            .iter()
            .map(|(v, m)| {
                if m.is_empty() {
                    v.clone()
                } else {
                    format!("{m} ({v})")
                }
            })
            .collect::<Vec<_>>()
            .join(", "),
        pre,
        post_applied: post.is_some(),
        grid: field.grid.clone(),
        stats: field.stats(),
        warnings,
    };
    Ok(ParsedDeformable {
        registered,
        source,
        mapping: DeformableMapping { pre, post, field },
        info,
    })
}

/// The referenced series outside `other`, sorted — the stand-in for a side
/// whose item references no images (DRRO allows that). `None` when `other`
/// is empty: then nothing tells the sides apart.
pub(in crate::app) fn series_outside(
    sop_to_series: &HashMap<String, String>,
    other: &[String],
) -> Option<Vec<String>> {
    if other.is_empty() {
        return None;
    }
    let mut out: Vec<String> = Vec::new();
    for s in sop_to_series.values() {
        if !other.contains(s) && !out.contains(s) {
            out.push(s.clone());
        }
    }
    out.sort();
    Some(out)
}

fn parse_grid(item: &InMemDicomObject) -> Result<DeformationGrid, String> {
    let floats = |tag: Tag, name: &str, n: usize| -> Result<Vec<f32>, String> {
        let v =
            numbers(item, tag).ok_or_else(|| format!("Deformation grid has no readable {name}"))?;
        if v.len() < n || v.iter().take(n).any(|x| !x.is_finite()) {
            return Err(format!("Deformation grid {name} needs {n} finite values"));
        }
        Ok(v.into_iter().map(|x| x as f32).collect())
    };
    let ipp = floats(TAG_IMAGE_POSITION_PATIENT, "Image Position (Patient)", 3)?;
    let iop = floats(
        TAG_IMAGE_ORIENTATION_PATIENT,
        "Image Orientation (Patient)",
        6,
    )?;
    let res = floats(TAG_GRID_RESOLUTION, "Grid Resolution", 3)?;
    let dims = numbers(item, TAG_GRID_DIMENSIONS)
        .filter(|d| d.len() >= 3 && d.iter().take(3).all(|x| x.is_finite() && *x >= 0.0))
        .ok_or("Deformation grid has no readable Grid Dimensions")?;
    let dims = [dims[0] as usize, dims[1] as usize, dims[2] as usize];
    DeformationGrid::new(
        [ipp[0], ipp[1], ipp[2]],
        [iop[0], iop[1], iop[2], iop[3], iop[4], iop[5]],
        dims,
        [res[0], res[1], res[2]],
    )
    .ok_or_else(|| {
        format!("Deformation grid geometry is degenerate (dimensions {dims:?}, resolution {res:?})")
    })
}

/// `VectorGridData` straight into `[f32; 3]` triplets — one copy, no `f64`
/// intermediates (image-resolution fields run to hundreds of MB). A length
/// other than `3 · n_points` is an error; it also catches encrypted or
/// placeholder data.
fn read_vectors(item: &InMemDicomObject, n_points: usize) -> Result<Vec<[f32; 3]>, String> {
    let pv = prim(item, TAG_VECTOR_GRID_DATA).ok_or("Deformation grid has no Vector Grid Data")?;
    let want = 3 * n_points;
    let mismatch = |have: usize| {
        format!(
            "Vector Grid Data holds {have} values, the grid needs {want} \
             (3 × {n_points} points)"
        )
    };
    match pv {
        PrimitiveValue::F32(v) => {
            if v.len() != want {
                return Err(mismatch(v.len()));
            }
            Ok(v.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect())
        }
        PrimitiveValue::F64(v) => {
            if v.len() != want {
                return Err(mismatch(v.len()));
            }
            Ok(v.chunks_exact(3)
                .map(|c| [c[0] as f32, c[1] as f32, c[2] as f32])
                .collect())
        }
        // Undecoded bytes (e.g. read as UN): OF is little-endian float32.
        PrimitiveValue::U8(b) => {
            if b.len() != want * 4 {
                return Err(mismatch(b.len() / 4));
            }
            let f = |c: &[u8]| f32::from_le_bytes([c[0], c[1], c[2], c[3]]);
            Ok(b.chunks_exact(12)
                .map(|c| [f(&c[0..4]), f(&c[4..8]), f(&c[8..12])])
                .collect())
        }
        _ => Err("Vector Grid Data is not float data".to_owned()),
    }
}

/// A `RIGID` 4×4 from a pre/post-deformation matrix registration item; the
/// matrix sits directly in the item.
fn read_matrix(item: &InMemDicomObject, what: &str) -> Result<Mat4, String> {
    let ty = prim_str(item, TAG_MATRIX_TYPE);
    if !ty.is_empty() && ty != "RIGID" {
        return Err(format!(
            "{what} matrix type {ty} is not supported (only RIGID)"
        ));
    }
    let vals = numbers(item, TAG_FOR_TRANSFORMATION_MATRIX)
        .filter(|v| v.len() >= 16 && v.iter().take(16).all(|x| x.is_finite()))
        .ok_or_else(|| format!("{what} matrix has no 16 readable values"))?;
    Ok(std::array::from_fn(|i| {
        std::array::from_fn(|j| vals[i * 4 + j] as f32)
    }))
}

/// `(code value, code meaning)` of an item's Registration Type Code Sequence.
fn codes(item: &InMemDicomObject) -> Vec<(String, String)> {
    sequence_items(item, TAG_REGISTRATION_TYPE_CODE_SEQ)
        .iter()
        .map(|c| (prim_str(c, TAG_CODE_VALUE), prim_str(c, TAG_CODE_MEANING)))
        .filter(|(v, _)| !v.is_empty())
        .collect()
}

fn sequence_items(item: &InMemDicomObject, tag: Tag) -> &[InMemDicomObject] {
    match item.element(tag).map(|e| e.value()) {
        Ok(DicomValue::Sequence(seq)) => seq.items(),
        _ => &[],
    }
}

fn prim(item: &InMemDicomObject, tag: Tag) -> Option<&PrimitiveValue> {
    match item.element(tag).ok()?.value() {
        DicomValue::Primitive(pv) => Some(pv),
        _ => None,
    }
}

/// Numbers of a multi-valued element: binary values as they are, text
/// (DS/IS, or one backslash-joined string) split and parsed. Unparsable
/// entries become NaN so positions are kept and callers reject them.
fn numbers(item: &InMemDicomObject, tag: Tag) -> Option<Vec<f64>> {
    let pv = prim(item, tag)?;
    let v: Vec<f64> = match pv {
        PrimitiveValue::F32(v) => v.iter().map(|&x| x as f64).collect(),
        PrimitiveValue::F64(v) => v.to_vec(),
        PrimitiveValue::U32(v) => v.iter().map(|&x| x as f64).collect(),
        PrimitiveValue::U16(v) => v.iter().map(|&x| x as f64).collect(),
        PrimitiveValue::I32(v) => v.iter().map(|&x| x as f64).collect(),
        _ => pv
            .to_str()
            .split('\\')
            .map(|s| s.trim().parse::<f64>().unwrap_or(f64::NAN))
            .collect(),
    };
    (!v.is_empty()).then_some(v)
}

fn prim_str(item: &InMemDicomObject, tag: Tag) -> String {
    prim(item, tag)
        .map(|pv| pv.to_str().trim().to_owned())
        .unwrap_or_default()
}

#[cfg(test)]
pub(in crate::app) mod tests {
    use super::*;
    use dicom_core::value::{C, DataSetSequence};
    use dicom_core::{DataElement, VR};

    const IDENTITY: &str = "1\\0\\0\\0\\0\\1\\0\\0\\0\\0\\1\\0\\0\\0\\0\\1";

    fn put_str(obj: &mut InMemDicomObject, tag: Tag, vr: VR, v: &str) {
        obj.put(DataElement::new(tag, vr, PrimitiveValue::from(v)));
    }

    fn put_seq(obj: &mut InMemDicomObject, tag: Tag, items: Vec<InMemDicomObject>) {
        obj.put(DataElement::new(
            tag,
            VR::SQ,
            DicomValue::Sequence(DataSetSequence::from(items)),
        ));
    }

    fn code(value: &str) -> InMemDicomObject {
        let mut c = InMemDicomObject::new_empty();
        put_str(&mut c, TAG_CODE_VALUE, VR::SH, value);
        put_str(&mut c, Tag(0x0008, 0x0102), VR::SH, "DCM");
        put_str(&mut c, TAG_CODE_MEANING, VR::LO, "meaning");
        c
    }

    fn matrix_item(m: &str) -> InMemDicomObject {
        let mut it = InMemDicomObject::new_empty();
        put_str(&mut it, TAG_MATRIX_TYPE, VR::CS, "RIGID");
        put_str(&mut it, TAG_FOR_TRANSFORMATION_MATRIX, VR::DS, m);
        it
    }

    /// A 2×2×2 axial grid at the origin, 10 mm spacing, `n_values` floats.
    fn grid_item(n_values: usize, value: f32) -> InMemDicomObject {
        let mut g = InMemDicomObject::new_empty();
        put_str(&mut g, TAG_IMAGE_POSITION_PATIENT, VR::DS, "0\\0\\0");
        put_str(
            &mut g,
            TAG_IMAGE_ORIENTATION_PATIENT,
            VR::DS,
            "1\\0\\0\\0\\1\\0",
        );
        g.put(DataElement::new(
            TAG_GRID_DIMENSIONS,
            VR::UL,
            PrimitiveValue::U32(C::from_slice(&[2, 2, 2])),
        ));
        g.put(DataElement::new(
            TAG_GRID_RESOLUTION,
            VR::FD,
            PrimitiveValue::F64(C::from_slice(&[10.0, 10.0, 10.0])),
        ));
        let data: Vec<f32> = (0..n_values)
            .map(|i| if i % 3 == 0 { value } else { 0.0 })
            .collect();
        g.put(DataElement::new(
            TAG_VECTOR_GRID_DATA,
            VR::OF,
            PrimitiveValue::F32(C::from_vec(data)),
        ));
        g
    }

    pub(in crate::app) fn registered_item(frame: &str, sops: &[&str]) -> InMemDicomObject {
        let mut it = InMemDicomObject::new_empty();
        put_str(&mut it, TAG_SOURCE_FRAME_OF_REFERENCE_UID, VR::UI, frame);
        put_seq(
            &mut it,
            TAG_REGISTRATION_TYPE_CODE_SEQ,
            vec![code(CODE_FOR_IDENTITY)],
        );
        put_refs(&mut it, sops);
        it
    }

    pub(in crate::app) fn source_item(
        frame: &str,
        sops: &[&str],
        shift_x: f32,
    ) -> InMemDicomObject {
        let mut it = InMemDicomObject::new_empty();
        put_str(&mut it, TAG_SOURCE_FRAME_OF_REFERENCE_UID, VR::UI, frame);
        put_seq(
            &mut it,
            TAG_REGISTRATION_TYPE_CODE_SEQ,
            vec![code("125024")],
        );
        put_seq(
            &mut it,
            TAG_DEFORMABLE_REGISTRATION_GRID_SEQ,
            vec![grid_item(24, shift_x)],
        );
        put_refs(&mut it, sops);
        it
    }

    fn put_refs(it: &mut InMemDicomObject, sops: &[&str]) {
        if sops.is_empty() {
            return;
        }
        let refs = sops
            .iter()
            .map(|s| {
                let mut r = InMemDicomObject::new_empty();
                put_str(&mut r, TAG_REFERENCED_SOP_INSTANCE_UID, VR::UI, s);
                r
            })
            .collect();
        put_seq(it, TAG_REFERENCED_IMAGE_SEQ, refs);
    }

    pub(in crate::app) fn drro(own_frame: &str, items: Vec<InMemDicomObject>) -> InMemDicomObject {
        let mut obj = InMemDicomObject::new_empty();
        put_str(&mut obj, TAG_FRAME_OF_REFERENCE_UID, VR::UI, own_frame);
        put_str(&mut obj, TAG_CONTENT_LABEL, VR::CS, "DIR");
        put_str(
            &mut obj,
            TAG_CONTENT_DESCRIPTION,
            VR::LO,
            "CBCT to planning CT",
        );
        put_seq(&mut obj, TAG_DEFORMABLE_REGISTRATION_SEQ, items);
        obj
    }

    #[test]
    fn conformant_object_parses_without_warnings() {
        let obj = drro(
            "FOR-CT",
            vec![
                registered_item("FOR-CT", &["ct1"]),
                source_item("FOR-CB", &["cb1"], 10.0),
            ],
        );
        let p = parse_deformable(&obj).unwrap();
        assert!(p.info.warnings.is_empty(), "{:?}", p.info.warnings);
        assert_eq!(p.registered.sop_uids, vec!["ct1"]);
        assert_eq!(p.source.sop_uids, vec!["cb1"]);
        let s = p.mapping.map([5.0, 5.0, 5.0]).unwrap();
        assert!((s[0] - 15.0).abs() < 1e-4);
        assert_eq!(p.info.stats.max_mm, 10.0);
        assert_eq!(p.info.registration_type, "meaning (125024)");
    }

    #[test]
    fn sides_by_grid_presence_when_both_items_share_one_frame() {
        // Source listed first, both items in the REG's own frame.
        let obj = drro(
            "FOR-CT",
            vec![
                source_item("FOR-CT", &["ct1"], 1.0),
                registered_item("FOR-CT", &["ct1"]),
            ],
        );
        let items = split_items(&obj, "FOR-CT").unwrap();
        assert!(!sequence_items(items.source, TAG_DEFORMABLE_REGISTRATION_GRID_SEQ).is_empty());
        assert!(items.registered.is_some());
        assert!(parse_deformable(&obj).is_ok());
    }

    #[test]
    fn two_source_items_are_an_error() {
        let obj = drro(
            "FOR-CT",
            vec![
                source_item("FOR-A", &[], 1.0),
                source_item("FOR-B", &[], 1.0),
            ],
        );
        let err = parse_deformable(&obj).unwrap_err();
        assert!(err.contains("2 source item"), "{err}");
    }

    #[test]
    fn vector_length_mismatch_is_an_error() {
        let mut src = source_item("FOR-CB", &[], 0.0);
        put_seq(
            &mut src,
            TAG_DEFORMABLE_REGISTRATION_GRID_SEQ,
            vec![grid_item(23, 0.0)],
        );
        let obj = drro("FOR-CT", vec![registered_item("FOR-CT", &[]), src]);
        let err = parse_deformable(&obj).unwrap_err();
        assert!(err.contains("23 values"), "{err}");
    }

    #[test]
    fn non_identity_post_matrix_is_applied_with_a_warning() {
        let mut src = source_item("FOR-CB", &[], 0.0);
        put_seq(
            &mut src,
            TAG_POST_DEFORMATION_MATRIX_REG_SEQ,
            vec![matrix_item(
                "1\\0\\0\\0\\0\\1\\0\\7\\0\\0\\1\\0\\0\\0\\0\\1",
            )],
        );
        let obj = drro("FOR-CT", vec![registered_item("FOR-CT", &[]), src]);
        let p = parse_deformable(&obj).unwrap();
        assert!(p.info.post_applied);
        assert!(
            p.info
                .warnings
                .iter()
                .any(|w| w.contains("Post-deformation"))
        );
        assert!((p.mapping.map([1.0, 1.0, 1.0]).unwrap()[1] - 8.0).abs() < 1e-4);
    }

    #[test]
    fn pre_matrix_is_read_and_non_rigid_is_rejected() {
        let mut src = source_item("FOR-CB", &[], 0.0);
        put_seq(
            &mut src,
            TAG_PRE_DEFORMATION_MATRIX_REG_SEQ,
            vec![matrix_item(
                "1\\0\\0\\4\\0\\1\\0\\0\\0\\0\\1\\0\\0\\0\\0\\1",
            )],
        );
        let obj = drro("FOR-CT", vec![registered_item("FOR-CT", &[]), src.clone()]);
        let p = parse_deformable(&obj).unwrap();
        assert_eq!(p.info.pre[0][3], 4.0);
        assert!((p.mapping.map([1.0, 1.0, 1.0]).unwrap()[0] - 5.0).abs() < 1e-4);

        let mut affine = matrix_item(IDENTITY);
        put_str(&mut affine, TAG_MATRIX_TYPE, VR::CS, "AFFINE");
        put_seq(&mut src, TAG_PRE_DEFORMATION_MATRIX_REG_SEQ, vec![affine]);
        let obj = drro("FOR-CT", vec![registered_item("FOR-CT", &[]), src]);
        assert!(parse_deformable(&obj).unwrap_err().contains("AFFINE"));
    }

    #[test]
    fn missing_identity_code_is_only_a_warning() {
        let mut reg = registered_item("FOR-CT", &[]);
        put_seq(&mut reg, TAG_REGISTRATION_TYPE_CODE_SEQ, vec![]);
        let obj = drro("FOR-CT", vec![reg, source_item("FOR-CB", &[], 0.0)]);
        let p = parse_deformable(&obj).unwrap();
        assert!(p.info.warnings.iter().any(|w| w.contains("125021")));
    }

    #[test]
    fn no_grid_anywhere_is_an_error_for_the_viewer() {
        let mut src = source_item("FOR-CB", &[], 0.0);
        put_seq(&mut src, TAG_DEFORMABLE_REGISTRATION_GRID_SEQ, vec![]);
        let obj = drro("FOR-CT", vec![registered_item("FOR-CT", &[]), src]);
        // The scan still tells the sides apart by frame...
        assert!(split_items(&obj, "FOR-CT").is_ok());
        // ...but nothing can be displayed.
        assert!(parse_deformable(&obj).unwrap_err().contains("grid"));
    }

    /// Opt-in: `DRRO_TEST_FILE=<path to a …66.3 REG>`. No-op when unset.
    #[test]
    fn real_drro_file_parses() {
        let Ok(path) = std::env::var("DRRO_TEST_FILE") else {
            return;
        };
        let obj = dicom_object::open_file(&path).expect("open DRRO_TEST_FILE");
        let p = parse_deformable(&obj).expect("parse");
        let s = p.info.stats;
        assert!(s.max_mm.is_finite() && s.mean_mm.is_finite());
        eprintln!(
            "grid {:?} res {:?}; |Δ| max {:.2} mean {:.2} mm, {} NaN; warnings {:?}",
            p.info.grid.dims, p.info.grid.res, s.max_mm, s.mean_mm, s.nan_count, p.info.warnings
        );
    }
}
