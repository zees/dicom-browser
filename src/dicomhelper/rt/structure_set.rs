//! RT Structure Set parsing: ROIs, contours, sampling geometry, referenced
//! images, the bundle tree's detail, and standalone structures for the
//! attribute editor's 3D preview.
//!
//! Moved out of `app/rtstruct_worker.rs` (plan-77 phase 4). The worker keeps
//! `materialize_structures`, which shifts patient mm into MPR-local mm — that
//! shift happens in exactly one place.

use crate::dicomhelper::read::prim_str;
use crate::model::phantom_structures::{SourceContour, SourceRoi, SourceStructureSet};
use crate::model::{
    ContourGeometricType, ContourGeometry, ContourSamplingMetadata, RoiSummary, RtImageRef,
    RtStructDetail, SamplingGeometry, SamplingGeometrySource, Structure3D, StructureGeometry,
    StructureSource,
};
use dicom_core::{Tag, value::Value as DicomValue};
use dicom_dictionary_std::tags;
use dicom_object::{DefaultDicomObject, mem::InMemDicomObject};
use egui::Color32;
use log::{debug, warn};
use std::collections::{HashMap, HashSet};

#[derive(Clone, PartialEq)]
pub(crate) struct ReferencedImage {
    pub(crate) sop_instance_uid: String,
    pub(crate) sop_class_uid: String,
    pub(crate) study_instance_uid: String,
    pub(crate) series_instance_uid: String,
}

impl From<ReferencedImage> for RtImageRef {
    fn from(r: ReferencedImage) -> Self {
        RtImageRef {
            study_uid: r.study_instance_uid,
            series_uid: r.series_instance_uid,
            sop_uid: r.sop_instance_uid,
            sop_class_uid: r.sop_class_uid,
        }
    }
}

impl From<&RtImageRef> for ReferencedImage {
    fn from(r: &RtImageRef) -> Self {
        ReferencedImage {
            sop_instance_uid: r.sop_uid.clone(),
            sop_class_uid: r.sop_class_uid.clone(),
            study_instance_uid: r.study_uid.clone(),
            series_instance_uid: r.series_uid.clone(),
        }
    }
}

pub(crate) struct ParsedContour {
    pub(crate) ref_sop_instance_uid: String,
    pub(crate) sampling_geometry: Option<SamplingGeometry>,
    pub(crate) geometric_type: ContourGeometricType,
    pub(crate) points_patient_mm: Vec<[f32; 3]>,
}

pub(crate) struct ParsedStructure {
    pub(crate) name: String,
    pub(crate) interpreted_type: String,
    /// Referenced ROI Number (3006,0084) of the ROI Contour item; `None` when
    /// absent or unparsable.
    pub(crate) roi_number: Option<i32>,
    pub(crate) color: Color32,
    pub(crate) sampling_geometry: Option<SamplingGeometry>,
    pub(crate) contours: Vec<ParsedContour>,
}

pub(crate) struct ParsedRtStruct {
    pub(crate) referenced_images: Vec<ReferencedImage>,
    pub(crate) structures: Vec<ParsedStructure>,
    pub(crate) ss_label: String,
    /// SOP Instance UID (0008,0018) of the RTSTRUCT object — the grouping key
    /// for structures originating from this structure set.
    pub(crate) sop_uid: String,
    /// Frame of Reference UID of the first Referenced Frame of Reference
    /// (3006,0010) item — the frame the contours are in. Empty when absent.
    pub(crate) frame_of_reference_uid: String,
}

pub(crate) fn parse_rtstruct(obj: &DefaultDicomObject) -> ParsedRtStruct {
    parse_rtstruct_with(obj, false)
}

pub(crate) fn parse_rtstruct_with(
    obj: &DefaultDicomObject,
    keep_unreferenced: bool,
) -> ParsedRtStruct {
    let referenced_images = parse_referenced_images(obj);
    let sampling_geometry = parse_sampling_geometry(obj);
    let roi_name_map = parse_roi_name_map(obj);
    let roi_type_map = parse_roi_type_map(obj);
    let allow_unreferenced_contours =
        keep_unreferenced || sampling_geometry.is_some() || has_roi_level_source_pixel_planes(obj);
    let structures = parse_structures(
        obj,
        &roi_name_map,
        &roi_type_map,
        sampling_geometry,
        allow_unreferenced_contours,
    );
    let ss_label = obj
        .element_opt(tags::STRUCTURE_SET_LABEL)
        .ok()
        .flatten()
        .and_then(|e| e.to_str().ok())
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();

    let sop_uid = prim_str(obj, tags::SOP_INSTANCE_UID);
    let frame_of_reference_uid = sequence(obj, tags::REFERENCED_FRAME_OF_REFERENCE_SEQUENCE)
        .first()
        .map(|item| prim_str(item, tags::FRAME_OF_REFERENCE_UID))
        .unwrap_or_default();

    ParsedRtStruct {
        referenced_images,
        structures,
        ss_label,
        sop_uid,
        frame_of_reference_uid,
    }
}

/// Reconstruct `Structure3D`s from an RTSTRUCT object alone — no backend, no CT
/// volume, no origin shift (contours stay in absolute patient LPS). Used by the
/// attribute editor's ROI 3D preview, where only the RTSTRUCT file is loaded.
///
/// Unlike [`materialize_structures`], this never drops contours for missing
/// image references: when an ROI carries no embedded sampling geometry (classic
/// axial RTSTRUCTs that would derive it from the referenced CT), a default axial
/// geometry is synthesized from the contour points so the mesh pipeline can
/// still reconstruct a surface.
pub(crate) fn structures_from_rtstruct_standalone(obj: &DefaultDicomObject) -> Vec<Structure3D> {
    let parsed = parse_rtstruct(obj);
    let source = StructureSource {
        modality: "RTSTRUCT".to_owned(),
        label: parsed.ss_label.clone(),
        key: parsed.sop_uid.clone(),
    };

    let mut out = Vec::new();
    for st in parsed.structures {
        let mut contours: Vec<Vec<[f32; 3]>> = Vec::new();
        let mut contour_sampling: Vec<ContourSamplingMetadata> = Vec::new();
        for c in st.contours {
            if c.points_patient_mm.len() < 3 {
                continue;
            }
            contour_sampling.push(ContourSamplingMetadata {
                referenced_sop_instance_uid: (!c.ref_sop_instance_uid.is_empty())
                    .then(|| c.ref_sop_instance_uid.clone()),
                sampling_geometry: c.sampling_geometry.clone(),
                plane_offset_mm: None,
                geometric_type: c.geometric_type,
            });
            contours.push(c.points_patient_mm);
        }
        if contours.is_empty() {
            continue;
        }

        let sampling_geometry = st
            .sampling_geometry
            .clone()
            .or_else(|| synthesize_axial_sampling_geometry(&contours));

        out.push(Structure3D {
            name: st.name,
            interpreted_type: st.interpreted_type,
            roi_number: st.roi_number,
            color: st.color,
            visible: true,
            geometry: StructureGeometry::Contours(ContourGeometry {
                sampling_geometry,
                contours,
                contour_sampling,
            }),
            source: source.clone(),
        });
    }
    out
}

/// The structure set as a structure-based phantom's source (plan-90 §2.1):
/// every ROI with its contours in patient mm, whatever they reference. An
/// ROI without a Referenced ROI Number gets one past every real one, so it
/// still has a key.
pub(crate) fn phantom_source(obj: &DefaultDicomObject) -> SourceStructureSet {
    let parsed = parse_rtstruct_with(obj, true);
    let rois = parsed
        .structures
        .into_iter()
        .enumerate()
        .map(|(i, st)| {
            let roi_number = st.roi_number.unwrap_or_else(|| {
                debug!("RTSTRUCT: ROI without a number, given {}", 1_000_000 + i);
                1_000_000 + i as i32
            });
            let [r, g, b, _] = st.color.to_array();
            SourceRoi {
                roi_number,
                name: st.name,
                interpreted_type: st.interpreted_type,
                color: [r, g, b],
                contours: st
                    .contours
                    .into_iter()
                    .map(|c| SourceContour {
                        geometric_type: c.geometric_type,
                        points: c.points_patient_mm,
                    })
                    .collect(),
            }
        })
        .collect();
    SourceStructureSet {
        sop_instance_uid: parsed.sop_uid,
        label: parsed.ss_label,
        rois,
        image_positions: Vec::new(),
    }
}

/// Synthesize an axial `SamplingGeometry` from a stack of contours: identity
/// (axial) orientation, image position at the first contour point, unit pixel
/// spacing, and slice spacing from the median gap between distinct contour z
/// values. Mirrors the geometry the mesh unit tests feed `build_structure_mesh`.
fn synthesize_axial_sampling_geometry(contours: &[Vec<[f32; 3]>]) -> Option<SamplingGeometry> {
    let first_point = *contours.iter().find_map(|c| c.first())?;

    let mut zs: Vec<f32> = contours
        .iter()
        .filter_map(|c| c.first().map(|p| p[2]))
        .collect();
    zs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mut gaps: Vec<f32> = zs
        .windows(2)
        .map(|w| (w[1] - w[0]).abs())
        .filter(|g| *g > 1e-3)
        .collect();
    gaps.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let slice_spacing = gaps.get(gaps.len() / 2).copied().unwrap_or(1.0).max(0.1);

    Some(SamplingGeometry {
        source: SamplingGeometrySource::SourcePixelPlanes,
        image_orientation: Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
        image_position: Some(first_point),
        pixel_spacing: Some((1.0, 1.0)),
        slice_spacing: Some(slice_spacing),
    })
}

fn parse_sampling_geometry(obj: &DefaultDicomObject) -> Option<SamplingGeometry> {
    // Global fallback: only read top-level SPPC from the RTSTRUCT root item.
    // ROI-level SPPC is parsed per structure and should not be collapsed into
    // a single global value.
    parse_sampling_geometry_from_item(obj)
}

fn parse_sampling_geometry_from_item(item_with_seq: &InMemDicomObject) -> Option<SamplingGeometry> {
    let elem = item_with_seq
        .element(tags::SOURCE_PIXEL_PLANES_CHARACTERISTICS_SEQUENCE)
        .ok()?;
    let DicomValue::Sequence(seq) = elem.value() else {
        return None;
    };
    let item = seq.items().first()?;

    let image_orientation = item
        .element(tags::IMAGE_ORIENTATION_PATIENT)
        .ok()
        .and_then(|e| e.strings().ok())
        .and_then(|v| {
            Some([
                v.first()?.trim().parse::<f32>().ok()?,
                v.get(1)?.trim().parse::<f32>().ok()?,
                v.get(2)?.trim().parse::<f32>().ok()?,
                v.get(3)?.trim().parse::<f32>().ok()?,
                v.get(4)?.trim().parse::<f32>().ok()?,
                v.get(5)?.trim().parse::<f32>().ok()?,
            ])
        });

    let image_position = item
        .element(tags::IMAGE_POSITION_PATIENT)
        .ok()
        .and_then(|e| e.strings().ok())
        .and_then(|v| {
            Some([
                v.first()?.trim().parse::<f32>().ok()?,
                v.get(1)?.trim().parse::<f32>().ok()?,
                v.get(2)?.trim().parse::<f32>().ok()?,
            ])
        });

    let pixel_spacing = item
        .element(tags::PIXEL_SPACING)
        .ok()
        .and_then(|e| e.strings().ok())
        .and_then(|v| {
            Some((
                v.first()?.trim().parse::<f32>().ok()?,
                v.get(1)?.trim().parse::<f32>().ok()?,
            ))
        });

    // A magnitude: some scanners write a negative spacing.
    let slice_spacing = item
        .element(tags::SPACING_BETWEEN_SLICES)
        .ok()
        .and_then(|e| e.to_float32().ok())
        .map(f32::abs)
        .filter(|v| v.is_finite() && *v > 0.0)
        .or_else(|| {
            item.element(tags::SLICE_THICKNESS)
                .ok()
                .and_then(|e| e.to_float32().ok())
        });

    Some(SamplingGeometry {
        source: SamplingGeometrySource::SourcePixelPlanes,
        image_orientation,
        image_position,
        pixel_spacing,
        slice_spacing,
    })
}

fn has_roi_level_source_pixel_planes(obj: &DefaultDicomObject) -> bool {
    let Ok(roi_contour_elem) = obj.element(tags::ROI_CONTOUR_SEQUENCE) else {
        return false;
    };
    let DicomValue::Sequence(roi_contour_seq) = roi_contour_elem.value() else {
        return false;
    };

    roi_contour_seq.items().iter().any(|roi_item| {
        roi_item
            .element(tags::SOURCE_PIXEL_PLANES_CHARACTERISTICS_SEQUENCE)
            .ok()
            .is_some()
    })
}

/// The images the structure set references, in sequence order, each once. Also
/// what the RT Bundles scan caches as `RtStructInfo::referenced_images`, so the
/// two lists compare equal for the same object.
pub(crate) fn parse_referenced_images(obj: &InMemDicomObject) -> Vec<ReferencedImage> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    let Ok(fof_elem) = obj.element(tags::REFERENCED_FRAME_OF_REFERENCE_SEQUENCE) else {
        return out;
    };
    let DicomValue::Sequence(fof_seq) = fof_elem.value() else {
        return out;
    };

    for fof_item in fof_seq.items() {
        let Ok(study_elem) = fof_item.element(tags::RT_REFERENCED_STUDY_SEQUENCE) else {
            continue;
        };
        let DicomValue::Sequence(study_seq) = study_elem.value() else {
            continue;
        };

        for study_item in study_seq.items() {
            let study_instance_uid = prim_str(study_item, tags::REFERENCED_SOP_INSTANCE_UID);

            let Ok(series_elem) = study_item.element(tags::RT_REFERENCED_SERIES_SEQUENCE) else {
                continue;
            };
            let DicomValue::Sequence(series_seq) = series_elem.value() else {
                continue;
            };

            for series_item in series_seq.items() {
                let series_instance_uid = prim_str(series_item, tags::SERIES_INSTANCE_UID);

                let Ok(contour_img_elem) = series_item.element(tags::CONTOUR_IMAGE_SEQUENCE) else {
                    continue;
                };
                let DicomValue::Sequence(contour_img_seq) = contour_img_elem.value() else {
                    continue;
                };

                for img_item in contour_img_seq.items() {
                    let sop_instance_uid = prim_str(img_item, tags::REFERENCED_SOP_INSTANCE_UID);
                    if sop_instance_uid.is_empty() || !seen.insert(sop_instance_uid.clone()) {
                        continue;
                    }
                    let sop_class_uid = prim_str(img_item, tags::REFERENCED_SOP_CLASS_UID);
                    out.push(ReferencedImage {
                        sop_instance_uid,
                        sop_class_uid,
                        study_instance_uid: study_instance_uid.clone(),
                        series_instance_uid: series_instance_uid.clone(),
                    });
                }
            }
        }
    }

    out
}

/// What the RT bundle tree shows inside a structure set (plan-72): every ROI
/// of the Structure Set ROI Sequence, in its order, with its interpreted type
/// (RT ROI Observations) and display colour (ROI Contour Sequence).
///
/// The types sort after the contours, so this needs a read through
/// (3006,0080) — `TAG_STOP_RTSTRUCT` in the bundle sweep, or the whole object.
/// An ROI the other sequences do not mention keeps an empty type and no colour.
pub(crate) fn struct_detail(obj: &InMemDicomObject) -> RtStructDetail {
    let types = parse_roi_type_map(obj);
    let colors: HashMap<i32, [u8; 3]> = sequence(obj, tags::ROI_CONTOUR_SEQUENCE)
        .iter()
        .filter_map(|item| {
            let n = prim_str(item, tags::REFERENCED_ROI_NUMBER)
                .parse::<i32>()
                .ok()?;
            let c = parse_roi_color(item)?;
            Some((n, [c.r(), c.g(), c.b()]))
        })
        .collect();
    let rois = sequence(obj, tags::STRUCTURE_SET_ROI_SEQUENCE)
        .iter()
        .filter_map(|item| {
            let number = prim_str(item, tags::ROI_NUMBER).parse::<i32>().ok()?;
            Some(RoiSummary {
                number,
                name: prim_str(item, tags::ROI_NAME),
                interpreted_type: types.get(&number).cloned().unwrap_or_default(),
                color: colors.get(&number).copied(),
                generation_algorithm: prim_str(item, tags::ROI_GENERATION_ALGORITHM),
            })
        })
        .collect();
    RtStructDetail { rois }
}

/// The items of a sequence, or none.
pub(crate) fn sequence(obj: &InMemDicomObject, tag: Tag) -> &[InMemDicomObject] {
    match obj.element(tag).map(|e| e.value()) {
        Ok(DicomValue::Sequence(seq)) => seq.items(),
        _ => &[],
    }
}

fn parse_roi_name_map(obj: &InMemDicomObject) -> HashMap<i32, String> {
    let mut map = HashMap::new();

    let Ok(roi_elem) = obj.element(tags::STRUCTURE_SET_ROI_SEQUENCE) else {
        return map;
    };
    let DicomValue::Sequence(roi_seq) = roi_elem.value() else {
        return map;
    };

    for roi_item in roi_seq.items() {
        let roi_number = prim_str(roi_item, tags::ROI_NUMBER).parse::<i32>().ok();
        let roi_name = prim_str(roi_item, tags::ROI_NAME);
        if let Some(n) = roi_number {
            map.insert(n, roi_name);
        }
    }

    map
}

fn parse_roi_type_map(obj: &InMemDicomObject) -> HashMap<i32, String> {
    let mut map = HashMap::new();

    let Ok(obs_elem) = obj.element(tags::RTROI_OBSERVATIONS_SEQUENCE) else {
        return map;
    };
    let DicomValue::Sequence(obs_seq) = obs_elem.value() else {
        return map;
    };

    for obs_item in obs_seq.items() {
        let roi_number = prim_str(obs_item, tags::REFERENCED_ROI_NUMBER)
            .parse::<i32>()
            .ok();
        let roi_type = prim_str(obs_item, tags::RTROI_INTERPRETED_TYPE);
        if let Some(n) = roi_number {
            map.insert(n, roi_type);
        }
    }

    map
}

fn parse_structures(
    obj: &DefaultDicomObject,
    roi_name_map: &HashMap<i32, String>,
    roi_type_map: &HashMap<i32, String>,
    fallback_sampling_geometry: Option<SamplingGeometry>,
    allow_unreferenced_contours: bool,
) -> Vec<ParsedStructure> {
    let mut out = Vec::new();

    let Ok(roi_contour_elem) = obj.element(tags::ROI_CONTOUR_SEQUENCE) else {
        return out;
    };
    let DicomValue::Sequence(roi_contour_seq) = roi_contour_elem.value() else {
        return out;
    };

    for roi_item in roi_contour_seq.items() {
        let roi_number = prim_str(roi_item, tags::REFERENCED_ROI_NUMBER)
            .parse::<i32>()
            .unwrap_or(-1);
        let name = roi_name_map
            .get(&roi_number)
            .cloned()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if roi_number >= 0 {
                    format!("ROI {roi_number}")
                } else {
                    "ROI".to_owned()
                }
            });
        let interpreted_type = roi_type_map.get(&roi_number).cloned().unwrap_or_default();

        let roi_label = if interpreted_type.is_empty() {
            format!("{} (ROI #{roi_number})", name)
        } else {
            format!("{} [{}] (ROI #{roi_number})", name, interpreted_type)
        };

        let color = parse_roi_color(roi_item).unwrap_or(Color32::from_rgb(255, 220, 0));
        let roi_sampling_geometry = parse_sampling_geometry_from_item(roi_item)
            .or_else(|| fallback_sampling_geometry.clone());

        let Ok(contour_elem) = roi_item.element(tags::CONTOUR_SEQUENCE) else {
            warn!("RTSTRUCT: skipping {roi_label}: missing ContourSequence (3006,0040)");
            continue;
        };
        let DicomValue::Sequence(contour_seq) = contour_elem.value() else {
            warn!("RTSTRUCT: skipping {roi_label}: ContourSequence is not a sequence");
            continue;
        };

        let mut contours = Vec::new();
        let mut skipped_missing_ref = 0usize;
        let mut skipped_too_short = 0usize;
        let allow_missing_ref_for_roi = allow_unreferenced_contours
            || roi_item
                .element(tags::SOURCE_PIXEL_PLANES_CHARACTERISTICS_SEQUENCE)
                .ok()
                .is_some();
        for contour_item in contour_seq.items() {
            let contour_sampling_geometry = parse_sampling_geometry_from_item(contour_item);
            let ref_sop_instance_uid = parse_contour_ref_sop(contour_item);
            if ref_sop_instance_uid.is_empty()
                && !allow_missing_ref_for_roi
                && contour_sampling_geometry.is_none()
            {
                skipped_missing_ref += 1;
                continue;
            }

            let points_patient_mm = parse_contour_points(contour_item);
            if points_patient_mm.len() < 2 {
                skipped_too_short += 1;
                continue;
            }

            let geometric_type = parse_contour_geometric_type(contour_item, &roi_label);
            contours.push(ParsedContour {
                ref_sop_instance_uid,
                sampling_geometry: contour_sampling_geometry,
                geometric_type,
                points_patient_mm,
            });
        }

        // PS3.3 C.8.8.6: if any contour of an ROI is CLOSEDPLANAR_XOR, all must
        // be. Closed contours are XOR-combined either way, so a mix changes
        // nothing downstream — it is only reported.
        let has_xor = contours
            .iter()
            .any(|c| c.geometric_type == ContourGeometricType::ClosedPlanarXor);
        if has_xor
            && contours
                .iter()
                .any(|c| c.geometric_type != ContourGeometricType::ClosedPlanarXor)
        {
            warn!(
                "RTSTRUCT: {roi_label} mixes CLOSEDPLANAR_XOR with other Contour Geometric                  Types; closed contours are XOR-combined regardless"
            );
        }

        if !contours.is_empty() {
            out.push(ParsedStructure {
                name,
                interpreted_type,
                roi_number: (roi_number >= 0).then_some(roi_number),
                color,
                sampling_geometry: roi_sampling_geometry,
                contours,
            });
        } else {
            let total = contour_seq.items().len();
            warn!(
                "RTSTRUCT: dropping {roi_label}: no usable contours (total={total}, missing_ref={skipped_missing_ref}, too_short={skipped_too_short})"
            );
        }
    }

    out
}

fn parse_contour_ref_sop(contour_item: &InMemDicomObject) -> String {
    let Ok(img_elem) = contour_item.element(tags::CONTOUR_IMAGE_SEQUENCE) else {
        return String::new();
    };
    let DicomValue::Sequence(img_seq) = img_elem.value() else {
        return String::new();
    };
    let Some(first_item) = img_seq.items().first() else {
        return String::new();
    };
    prim_str(first_item, tags::REFERENCED_SOP_INSTANCE_UID)
}

/// Contour Geometric Type (3006,0042), leniently: missing or unknown values
/// count as `CLOSED_PLANAR`.
fn parse_contour_geometric_type(
    contour_item: &InMemDicomObject,
    roi_label: &str,
) -> ContourGeometricType {
    let value = prim_str(contour_item, tags::CONTOUR_GEOMETRIC_TYPE);
    if value.is_empty() {
        return ContourGeometricType::ClosedPlanar;
    }
    ContourGeometricType::from_dicom(&value).unwrap_or_else(|| {
        debug!(
            "RTSTRUCT: {roi_label}: unknown Contour Geometric Type '{value}', treated as CLOSED_PLANAR"
        );
        ContourGeometricType::ClosedPlanar
    })
}

fn parse_contour_points(contour_item: &InMemDicomObject) -> Vec<[f32; 3]> {
    let mut out = Vec::new();
    let Ok(elem) = contour_item.element(tags::CONTOUR_DATA) else {
        return out;
    };

    let values: Vec<f32> = elem
        .strings()
        .ok()
        .map(|parts| {
            parts
                .iter()
                .filter_map(|s| s.trim().parse::<f32>().ok())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    for chunk in values.chunks_exact(3) {
        out.push([chunk[0], chunk[1], chunk[2]]);
    }

    out
}

fn parse_roi_color(roi_item: &InMemDicomObject) -> Option<Color32> {
    let elem = roi_item.element(tags::ROI_DISPLAY_COLOR).ok()?;
    let vals: Vec<u8> = elem
        .strings()
        .ok()?
        .iter()
        .filter_map(|s| s.trim().parse::<i32>().ok())
        .map(|v| v.clamp(0, 255) as u8)
        .collect();

    if vals.len() >= 3 {
        Some(Color32::from_rgb(vals[0], vals[1], vals[2]))
    } else {
        None
    }
}

#[cfg(test)]
mod phantom_source_tests {
    use std::sync::Arc;

    use phantom::{Grid, render_labels, roi_masks};

    use super::phantom_source;
    use crate::app::rtstruct_to_seg::tests::{coarse, phantom_export};
    use crate::model::phantom::{PhantomExportSettings, PhantomRecipe};
    use crate::model::phantom_structures::{ResolvedStructureSet, StructurePhantom};

    /// Plan-90 S3: the cranial phantom's own RT Structure Set (4 mm, contours
    /// on the CT planes) read back as a structure-based phantom gives every
    /// ROI's mask again, voxel for voxel, on the same grid: each contour
    /// holds exactly its mask's pixel centres (plan-58 §7.3), and each slab
    /// is its plane's even-odd region.
    #[test]
    fn a_phantom_structure_set_rebuilds_its_masks() {
        let settings = PhantomExportSettings {
            deterministic_uids: true,
            ..PhantomExportSettings::for_seed(3)
        };
        let export = phantom_export(&settings, coarse);
        let src = phantom_source(&export.rtstruct);
        let resolved = Arc::new(ResolvedStructureSet::resolve(&src).unwrap());
        assert!(resolved.warnings.is_empty(), "{:?}", resolved.warnings);
        assert_eq!(resolved.contours.frame.n, phantom::glam::DVec3::Z);
        assert!(resolved.contours.planes.len() <= export.ct.len());

        let mut structures = StructurePhantom::from_source(resolved);
        // The External is compared too: whole.
        structures.deface.enabled = false;
        let recipe = PhantomRecipe::structures(structures);
        let rebuilt = recipe.try_build().unwrap();
        let cranial = PhantomRecipe::from_seed(3).build();
        let grid: Grid = coarse(&recipe, &cranial);

        let source_labels = render_labels(&cranial, &grid, None).unwrap();
        let source_masks = roi_masks(&source_labels, cranial.structures());
        let labels = render_labels(&rebuilt, &grid, None).unwrap();
        let masks = rebuilt.roi_masks(&labels);
        let by_name = |p: &phantom::Phantom, id: u16| p.tree().info(id).unwrap().name.clone();
        let mut compared = 0;
        for m in &source_masks {
            let name = by_name(&cranial, m.id);
            let Some(r) = masks.iter().find(|r| by_name(&rebuilt, r.id) == name) else {
                panic!("{name}: not rebuilt");
            };
            assert_eq!(
                (r.min, r.dims, &r.occupancy),
                (m.min, m.dims, &m.occupancy),
                "{name}: {} voxels rebuilt, {} in the source",
                r.voxel_count(),
                m.voxel_count()
            );
            compared += 1;
        }
        assert!(compared > 20, "only {compared} ROIs");
    }
}
