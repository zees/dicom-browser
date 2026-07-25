use log::warn;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, mpsc};

use dicom_core::{Tag, value::Value as DicomValue};
use dicom_object::{DefaultDicomObject, mem::InMemDicomObject};
use egui::Color32;

use crate::backend::DicomBackend;
use crate::model::{
    ContourGeometry, ContourSamplingMetadata, SamplingGeometry, SamplingGeometrySource,
    Structure3D, StructureGeometry, StructureSource,
};

use super::series_worker::decode_instance;
use super::types::TaskResult;

const TAG_STRUCTURE_SET_LABEL: Tag = Tag(0x3006, 0x0002);
const TAG_REF_FRAME_OF_REF_SEQ: Tag = Tag(0x3006, 0x0010);
const TAG_RT_REF_STUDY_SEQ: Tag = Tag(0x3006, 0x0012);
const TAG_RT_REF_SERIES_SEQ: Tag = Tag(0x3006, 0x0014);
const TAG_CONTOUR_IMAGE_SEQ: Tag = Tag(0x3006, 0x0016);
const TAG_SOURCE_PIXEL_PLANES_CHARACTERISTICS_SEQ: Tag = Tag(0x3006, 0x004A);
const TAG_STRUCTURE_SET_ROI_SEQ: Tag = Tag(0x3006, 0x0020);
const TAG_ROI_NUMBER: Tag = Tag(0x3006, 0x0022);
const TAG_ROI_NAME: Tag = Tag(0x3006, 0x0026);
const TAG_ROI_DISPLAY_COLOR: Tag = Tag(0x3006, 0x002A);
const TAG_ROI_CONTOUR_SEQ: Tag = Tag(0x3006, 0x0039);
const TAG_RT_ROI_OBSERVATIONS_SEQ: Tag = Tag(0x3006, 0x0080);
const TAG_CONTOUR_SEQ: Tag = Tag(0x3006, 0x0040);
const TAG_CONTOUR_DATA: Tag = Tag(0x3006, 0x0050);
const TAG_REF_ROI_NUMBER: Tag = Tag(0x3006, 0x0084);
const TAG_RT_ROI_INTERPRETED_TYPE: Tag = Tag(0x3006, 0x00A4);
const TAG_REF_SOP_CLASS_UID: Tag = Tag(0x0008, 0x1150);
const TAG_REF_SOP_INSTANCE_UID: Tag = Tag(0x0008, 0x1155);
const TAG_SOP_INSTANCE_UID: Tag = Tag(0x0008, 0x0018);
const TAG_SERIES_INSTANCE_UID: Tag = Tag(0x0020, 0x000E);
const TAG_IMAGE_ORIENTATION_PATIENT: Tag = Tag(0x0020, 0x0037);
const TAG_IMAGE_POSITION_PATIENT: Tag = Tag(0x0020, 0x0032);
const TAG_PIXEL_SPACING: Tag = Tag(0x0028, 0x0030);
const TAG_SPACING_BETWEEN_SLICES: Tag = Tag(0x0018, 0x0088);
const TAG_SLICE_THICKNESS: Tag = Tag(0x0018, 0x0050);

#[derive(Clone)]
pub(super) struct ReferencedImage {
    pub(super) sop_instance_uid: String,
    pub(super) sop_class_uid: String,
    pub(super) study_instance_uid: String,
    pub(super) series_instance_uid: String,
}

struct ParsedContour {
    ref_sop_instance_uid: String,
    sampling_geometry: Option<SamplingGeometry>,
    points_patient_mm: Vec<[f32; 3]>,
}

pub(super) struct ParsedStructure {
    name: String,
    interpreted_type: String,
    color: Color32,
    sampling_geometry: Option<SamplingGeometry>,
    contours: Vec<ParsedContour>,
}

pub(super) struct ParsedRtStruct {
    pub(super) referenced_images: Vec<ReferencedImage>,
    pub(super) structures: Vec<ParsedStructure>,
    pub(super) ss_label: String,
    /// SOP Instance UID (0008,0018) of the RTSTRUCT object — the grouping key
    /// for structures originating from this structure set.
    pub(super) sop_uid: String,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn load_rtstruct_into_mpr(
    backend: Arc<dyn DicomBackend>,
    rtstruct_study_uid: String,
    rtstruct_series_uid: String,
    rtstruct_sop_uid: String,
    rtstruct_sop_class_uid: String,
    tab_idx: usize,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
) {
    let rt_obj = match backend.get_instance_object(
        &rtstruct_study_uid,
        &rtstruct_series_uid,
        &rtstruct_sop_uid,
        &rtstruct_sop_class_uid,
    ) {
        Ok(o) => o,
        Err(e) => {
            let _ = tx.send(TaskResult::SeriesViewerError {
                tab_idx,
                error: format!("Could not retrieve RT Structure Set: {e}"),
            });
            ctx.request_repaint();
            return;
        }
    };

    let parsed = parse_rtstruct(&rt_obj);
    if parsed.referenced_images.is_empty() {
        let _ = tx.send(TaskResult::SeriesViewerError {
            tab_idx,
            error: "RT Structure Set has no referenced images.".to_owned(),
        });
        ctx.request_repaint();
        return;
    }

    let Some(decoded) = decode_reference_images(
        &backend,
        &parsed.referenced_images,
        &rtstruct_study_uid,
        tab_idx,
        &tx,
        &ctx,
    ) else {
        return;
    };

    let source = StructureSource {
        modality: "RTSTRUCT".to_owned(),
        label: parsed.ss_label.clone(),
        key: rtstruct_sop_uid.clone(),
    };
    let structures = materialize_structures(
        parsed.structures,
        &decoded.ref_image_geometry,
        decoded.origin_mm,
        &source,
    );

    let _ = tx.send(TaskResult::Structures3DReady {
        tab_idx,
        structures,
        label: parsed.ss_label,
    });
    let _ = tx.send(TaskResult::SeriesViewerTotal {
        tab_idx,
        total: decoded.total_frames,
    });
    let _ = tx.send(TaskResult::SeriesViewerDone { tab_idx });
    ctx.request_repaint();
}

/// Per-SOP sampling geometry plus the derived volume origin, produced by
/// [`decode_reference_images`].
pub(super) struct DecodedRefImages {
    pub ref_image_geometry: HashMap<String, SamplingGeometry>,
    pub origin_mm: [f32; 3],
    pub total_frames: usize,
    /// FrameOfReferenceUID (0020,0052) of the decoded images, if present. Used to
    /// place other image sets relative to this one in a registration graph.
    pub frame_of_reference_uid: Option<String>,
}

/// Retrieve and decode a set of referenced image instances, streaming their
/// frames to the given MPR tab (via `SeriesViewerFrame` and the accompanying
/// WL / spacing / IOP / modality / native-ref / progress messages) and
/// collecting the per-SOP [`SamplingGeometry`] and the volume origin.
///
/// Shared by the RTSTRUCT viewer and the KOS composite viewer. Sends a
/// `SeriesViewerError` and returns `None` on a fatal error (a missing referenced
/// series UID, a retrieval/decoding failure, or no decodable frames at all).
pub(super) fn decode_reference_images(
    backend: &Arc<dyn DicomBackend>,
    referenced_images: &[ReferencedImage],
    fallback_study_uid: &str,
    tab_idx: usize,
    tx: &mpsc::Sender<TaskResult>,
    ctx: &egui::Context,
) -> Option<DecodedRefImages> {
    let total_instances = referenced_images.len();
    let mut total_frames = 0usize;
    let mut retrieved = 0usize;
    let mut wl_sent = false;
    let mut spacing_sent = false;
    let mut iop_sent = false;
    let mut modality_sent = false;
    let mut native_ref_sent = false;
    let mut iop_for_origin: Option<[f32; 6]> = None;
    let mut ref_image_positions: HashMap<String, [f32; 3]> = HashMap::new();
    let mut ref_image_geometry: HashMap<String, SamplingGeometry> = HashMap::new();
    let mut frame_of_reference_uid: Option<String> = None;

    #[allow(clippy::explicit_counter_loop)]
    for (fallback_order, img_ref) in referenced_images.iter().enumerate() {
        let study_uid = if img_ref.study_instance_uid.is_empty() {
            fallback_study_uid
        } else {
            img_ref.study_instance_uid.as_str()
        };

        if img_ref.series_instance_uid.is_empty() {
            let _ = tx.send(TaskResult::SeriesViewerError {
                tab_idx,
                error: format!(
                    "Missing referenced SeriesInstanceUID for SOP {}",
                    img_ref.sop_instance_uid
                ),
            });
            ctx.request_repaint();
            return None;
        }

        let img_obj = match backend.get_instance_object(
            study_uid,
            &img_ref.series_instance_uid,
            &img_ref.sop_instance_uid,
            &img_ref.sop_class_uid,
        ) {
            Ok(o) => o,
            Err(e) => {
                let _ = tx.send(TaskResult::SeriesViewerError {
                    tab_idx,
                    error: format!(
                        "Could not retrieve referenced image {}: {e}",
                        img_ref.sop_instance_uid
                    ),
                });
                ctx.request_repaint();
                return None;
            }
        };

        if frame_of_reference_uid.is_none() {
            frame_of_reference_uid = img_obj
                .element_opt(Tag(0x0020, 0x0052))
                .ok()
                .flatten()
                .and_then(|e| e.to_str().ok().map(|s| s.trim().to_owned()))
                .filter(|s| !s.is_empty());
        }

        let decoded = match decode_instance(img_obj) {
            Ok(d) => d,
            Err(e) => {
                let _ = tx.send(TaskResult::SeriesViewerError {
                    tab_idx,
                    error: format!(
                        "Could not decode referenced image {}: {e}",
                        img_ref.sop_instance_uid
                    ),
                });
                ctx.request_repaint();
                return None;
            }
        };

        if !wl_sent && let Some((wc, ww)) = decoded.window {
            let _ = tx.send(TaskResult::SeriesViewerWl { tab_idx, wc, ww });
            wl_sent = true;
        }
        if !spacing_sent && let Some(spacing_mm) = decoded.spacing_mm {
            let _ = tx.send(TaskResult::SeriesViewerSpacing {
                tab_idx,
                spacing_mm,
            });
            spacing_sent = true;
        }
        if !iop_sent && let Some(iop) = decoded.iop {
            let _ = tx.send(TaskResult::SeriesViewerIop { tab_idx, iop });
            iop_for_origin = Some(iop);
            iop_sent = true;
        }
        if !modality_sent && let Some(m) = decoded.modality.clone() {
            let _ = tx.send(TaskResult::SeriesViewerModality {
                tab_idx,
                modality: m,
            });
            modality_sent = true;
        }

        if !native_ref_sent && !img_ref.sop_instance_uid.is_empty() {
            let _ = tx.send(TaskResult::SeriesViewerNativeRef {
                tab_idx,
                study_uid: study_uid.to_owned(),
                series_uid: img_ref.series_instance_uid.clone(),
                sop_uid: img_ref.sop_instance_uid.clone(),
                sop_class_uid: img_ref.sop_class_uid.clone(),
                modality: decoded.modality.clone().unwrap_or_default(),
            });
            native_ref_sent = true;
        }

        if let Some(pos) = first_gray_image_position(&decoded.frames) {
            ref_image_positions.insert(img_ref.sop_instance_uid.clone(), pos);
        }

        ref_image_geometry.insert(
            img_ref.sop_instance_uid.clone(),
            SamplingGeometry {
                source: SamplingGeometrySource::ReferencedImage,
                image_orientation: decoded.iop,
                image_position: first_gray_image_position(&decoded.frames),
                pixel_spacing: decoded.spacing_mm.map(|(_, row, col)| (row, col)),
                slice_spacing: decoded.spacing_mm.map(|(slice, _, _)| slice),
            },
        );

        let instance_order = if decoded.instance_number > 0 {
            decoded.instance_number as usize
        } else {
            fallback_order
        };

        let frame_sop_uid = img_ref.sop_instance_uid.clone();
        for (frame_in_instance, frame) in decoded.frames.into_iter().enumerate() {
            total_frames += 1;
            let _ = tx.send(TaskResult::SeriesViewerFrame {
                tab_idx,
                instance_order,
                frame_in_instance,
                frame,
                sop_uid: frame_sop_uid.clone(),
            });
        }

        retrieved += 1;
        let _ = tx.send(TaskResult::SeriesViewerRetrieveProgress {
            tab_idx,
            retrieved,
            total: total_instances,
        });
        ctx.request_repaint();
    }

    if total_frames == 0 {
        let _ = tx.send(TaskResult::SeriesViewerError {
            tab_idx,
            error: "Referenced image set contains no decodable frames.".to_owned(),
        });
        ctx.request_repaint();
        return None;
    }

    let origin_mm = choose_origin_mm(referenced_images, &ref_image_positions, iop_for_origin)
        .unwrap_or([0.0, 0.0, 0.0]);

    Some(DecodedRefImages {
        ref_image_geometry,
        origin_mm,
        total_frames,
        frame_of_reference_uid,
    })
}

pub(super) fn parse_rtstruct(obj: &DefaultDicomObject) -> ParsedRtStruct {
    let referenced_images = parse_referenced_images(obj);
    let sampling_geometry = parse_sampling_geometry(obj);
    let roi_name_map = parse_roi_name_map(obj);
    let roi_type_map = parse_roi_type_map(obj);
    let allow_unreferenced_contours =
        sampling_geometry.is_some() || has_roi_level_source_pixel_planes(obj);
    let structures = parse_structures(
        obj,
        &roi_name_map,
        &roi_type_map,
        sampling_geometry,
        allow_unreferenced_contours,
    );
    let ss_label = obj
        .element_opt(TAG_STRUCTURE_SET_LABEL)
        .ok()
        .flatten()
        .and_then(|e| e.to_str().ok())
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();

    let sop_uid = prim_str(obj, TAG_SOP_INSTANCE_UID);

    ParsedRtStruct {
        referenced_images,
        structures,
        ss_label,
        sop_uid,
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
        .element(TAG_SOURCE_PIXEL_PLANES_CHARACTERISTICS_SEQ)
        .ok()?;
    let DicomValue::Sequence(seq) = elem.value() else {
        return None;
    };
    let item = seq.items().first()?;

    let image_orientation = item
        .element(TAG_IMAGE_ORIENTATION_PATIENT)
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
        .element(TAG_IMAGE_POSITION_PATIENT)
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
        .element(TAG_PIXEL_SPACING)
        .ok()
        .and_then(|e| e.strings().ok())
        .and_then(|v| {
            Some((
                v.first()?.trim().parse::<f32>().ok()?,
                v.get(1)?.trim().parse::<f32>().ok()?,
            ))
        });

    let slice_spacing = item
        .element(TAG_SPACING_BETWEEN_SLICES)
        .ok()
        .and_then(|e| e.to_float32().ok())
        .or_else(|| {
            item.element(TAG_SLICE_THICKNESS)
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
    let Ok(roi_contour_elem) = obj.element(TAG_ROI_CONTOUR_SEQ) else {
        return false;
    };
    let DicomValue::Sequence(roi_contour_seq) = roi_contour_elem.value() else {
        return false;
    };

    roi_contour_seq.items().iter().any(|roi_item| {
        roi_item
            .element(TAG_SOURCE_PIXEL_PLANES_CHARACTERISTICS_SEQ)
            .ok()
            .is_some()
    })
}

fn parse_referenced_images(obj: &DefaultDicomObject) -> Vec<ReferencedImage> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    let Ok(fof_elem) = obj.element(TAG_REF_FRAME_OF_REF_SEQ) else {
        return out;
    };
    let DicomValue::Sequence(fof_seq) = fof_elem.value() else {
        return out;
    };

    for fof_item in fof_seq.items() {
        let Ok(study_elem) = fof_item.element(TAG_RT_REF_STUDY_SEQ) else {
            continue;
        };
        let DicomValue::Sequence(study_seq) = study_elem.value() else {
            continue;
        };

        for study_item in study_seq.items() {
            let study_instance_uid = prim_str(study_item, TAG_REF_SOP_INSTANCE_UID);

            let Ok(series_elem) = study_item.element(TAG_RT_REF_SERIES_SEQ) else {
                continue;
            };
            let DicomValue::Sequence(series_seq) = series_elem.value() else {
                continue;
            };

            for series_item in series_seq.items() {
                let series_instance_uid = prim_str(series_item, TAG_SERIES_INSTANCE_UID);

                let Ok(contour_img_elem) = series_item.element(TAG_CONTOUR_IMAGE_SEQ) else {
                    continue;
                };
                let DicomValue::Sequence(contour_img_seq) = contour_img_elem.value() else {
                    continue;
                };

                for img_item in contour_img_seq.items() {
                    let sop_instance_uid = prim_str(img_item, TAG_REF_SOP_INSTANCE_UID);
                    if sop_instance_uid.is_empty() || !seen.insert(sop_instance_uid.clone()) {
                        continue;
                    }
                    let sop_class_uid = prim_str(img_item, TAG_REF_SOP_CLASS_UID);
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

fn parse_roi_name_map(obj: &DefaultDicomObject) -> HashMap<i32, String> {
    let mut map = HashMap::new();

    let Ok(roi_elem) = obj.element(TAG_STRUCTURE_SET_ROI_SEQ) else {
        return map;
    };
    let DicomValue::Sequence(roi_seq) = roi_elem.value() else {
        return map;
    };

    for roi_item in roi_seq.items() {
        let roi_number = prim_str(roi_item, TAG_ROI_NUMBER).parse::<i32>().ok();
        let roi_name = prim_str(roi_item, TAG_ROI_NAME);
        if let Some(n) = roi_number {
            map.insert(n, roi_name);
        }
    }

    map
}

fn parse_roi_type_map(obj: &DefaultDicomObject) -> HashMap<i32, String> {
    let mut map = HashMap::new();

    let Ok(obs_elem) = obj.element(TAG_RT_ROI_OBSERVATIONS_SEQ) else {
        return map;
    };
    let DicomValue::Sequence(obs_seq) = obs_elem.value() else {
        return map;
    };

    for obs_item in obs_seq.items() {
        let roi_number = prim_str(obs_item, TAG_REF_ROI_NUMBER).parse::<i32>().ok();
        let roi_type = prim_str(obs_item, TAG_RT_ROI_INTERPRETED_TYPE);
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

    let Ok(roi_contour_elem) = obj.element(TAG_ROI_CONTOUR_SEQ) else {
        return out;
    };
    let DicomValue::Sequence(roi_contour_seq) = roi_contour_elem.value() else {
        return out;
    };

    for roi_item in roi_contour_seq.items() {
        let roi_number = prim_str(roi_item, TAG_REF_ROI_NUMBER)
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

        let Ok(contour_elem) = roi_item.element(TAG_CONTOUR_SEQ) else {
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
                .element(TAG_SOURCE_PIXEL_PLANES_CHARACTERISTICS_SEQ)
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

            contours.push(ParsedContour {
                ref_sop_instance_uid,
                sampling_geometry: contour_sampling_geometry,
                points_patient_mm,
            });
        }

        if !contours.is_empty() {
            out.push(ParsedStructure {
                name,
                interpreted_type,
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
    let Ok(img_elem) = contour_item.element(TAG_CONTOUR_IMAGE_SEQ) else {
        return String::new();
    };
    let DicomValue::Sequence(img_seq) = img_elem.value() else {
        return String::new();
    };
    let Some(first_item) = img_seq.items().first() else {
        return String::new();
    };
    prim_str(first_item, TAG_REF_SOP_INSTANCE_UID)
}

fn parse_contour_points(contour_item: &InMemDicomObject) -> Vec<[f32; 3]> {
    let mut out = Vec::new();
    let Ok(elem) = contour_item.element(TAG_CONTOUR_DATA) else {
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
    let elem = roi_item.element(TAG_ROI_DISPLAY_COLOR).ok()?;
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

fn prim_str(item: &InMemDicomObject, tag: Tag) -> String {
    item.element(tag)
        .ok()
        .and_then(|e| match e.value() {
            DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
            _ => None,
        })
        .unwrap_or_default()
}

fn first_gray_image_position(frames: &[crate::model::RawFrame]) -> Option<[f32; 3]> {
    for frame in frames {
        if let crate::model::RawFrame::Gray {
            image_position: Some(pos),
            ..
        } = frame
        {
            return Some(*pos);
        }
    }
    None
}

fn choose_origin_mm(
    refs: &[ReferencedImage],
    image_positions: &HashMap<String, [f32; 3]>,
    iop: Option<[f32; 6]>,
) -> Option<[f32; 3]> {
    let first_in_order = refs
        .iter()
        .find_map(|r| image_positions.get(&r.sop_instance_uid).copied());

    let Some(normal) = iop.map(slice_normal_from_iop) else {
        return first_in_order;
    };

    image_positions
        .values()
        .copied()
        .min_by(|a, b| {
            let ta = a[0] * normal[0] + a[1] * normal[1] + a[2] * normal[2];
            let tb = b[0] * normal[0] + b[1] * normal[1] + b[2] * normal[2];
            ta.partial_cmp(&tb).unwrap_or(std::cmp::Ordering::Equal)
        })
        .or(first_in_order)
}

fn slice_normal_from_iop(iop: [f32; 6]) -> [f32; 3] {
    let r = [iop[0], iop[1], iop[2]];
    let c = [iop[3], iop[4], iop[5]];
    [
        r[1] * c[2] - r[2] * c[1],
        r[2] * c[0] - r[0] * c[2],
        r[0] * c[1] - r[1] * c[0],
    ]
}

pub(super) fn materialize_structures(
    parsed: Vec<ParsedStructure>,
    image_geometry_by_sop: &HashMap<String, SamplingGeometry>,
    origin_mm: [f32; 3],
    source: &StructureSource,
) -> Vec<Structure3D> {
    let mut out = Vec::new();

    for structure in parsed {
        let mut sampling_geometry = structure
            .sampling_geometry
            .clone()
            .map(|geometry| shift_sampling_geometry(geometry, origin_mm));
        if sampling_geometry.is_none() {
            sampling_geometry = structure
                .contours
                .iter()
                .filter_map(|contour| {
                    image_geometry_by_sop
                        .get(&contour.ref_sop_instance_uid)
                        .cloned()
                })
                .next()
                .map(|geometry| shift_sampling_geometry(geometry, origin_mm));
        }
        let has_sampling_geometry = sampling_geometry.is_some();
        let structure_label = if structure.interpreted_type.is_empty() {
            structure.name.clone()
        } else {
            format!("{} [{}]", structure.name, structure.interpreted_type)
        };
        let mut contours_local = Vec::new();
        let mut contour_sampling = Vec::new();
        let mut skipped_unresolved_ref = 0usize;
        for contour in structure.contours {
            // For BRTO-II we require a per-contour image reference and only keep
            // contours whose referenced image was actually loaded. HDSS allows
            // missing/unresolved per-contour references when Source Pixel Planes
            // are present (geometry comes from source planes, not image refs).
            if !has_sampling_geometry
                && contour.sampling_geometry.is_none()
                && !contour.ref_sop_instance_uid.is_empty()
                && !image_geometry_by_sop.contains_key(&contour.ref_sop_instance_uid)
            {
                skipped_unresolved_ref += 1;
                continue;
            }

            let contour_geometry = contour
                .sampling_geometry
                .clone()
                .map(|geometry| shift_sampling_geometry(geometry, origin_mm));

            let pts: Vec<[f32; 3]> = contour
                .points_patient_mm
                .into_iter()
                .map(|p| {
                    [
                        p[0] - origin_mm[0],
                        p[1] - origin_mm[1],
                        p[2] - origin_mm[2],
                    ]
                })
                .collect();

            if !pts.is_empty() {
                let plane_offset_mm = contour_geometry
                    .as_ref()
                    .or(sampling_geometry.as_ref())
                    .and_then(|geometry| compute_plane_offset_mm(&pts, geometry));
                contours_local.push(pts);
                contour_sampling.push(ContourSamplingMetadata {
                    referenced_sop_instance_uid: if contour.ref_sop_instance_uid.is_empty() {
                        None
                    } else {
                        Some(contour.ref_sop_instance_uid)
                    },
                    sampling_geometry: contour_geometry,
                    plane_offset_mm,
                });
            }
        }

        if !contours_local.is_empty() {
            out.push(Structure3D {
                name: structure.name,
                interpreted_type: structure.interpreted_type,
                color: structure.color,
                visible: true,
                geometry: StructureGeometry::Contours(ContourGeometry {
                    sampling_geometry,
                    contours: contours_local,
                    contour_sampling,
                }),
                source: source.clone(),
            });
        } else {
            warn!(
                "RTSTRUCT: dropping {structure_label}: all contours were filtered out (unresolved_ref={skipped_unresolved_ref}, has_sampling_geometry={has_sampling_geometry})"
            );
        }
    }

    out
}

fn shift_sampling_geometry(
    mut geometry: SamplingGeometry,
    origin_mm: [f32; 3],
) -> SamplingGeometry {
    if let Some(pos) = geometry.image_position.as_mut() {
        pos[0] -= origin_mm[0];
        pos[1] -= origin_mm[1];
        pos[2] -= origin_mm[2];
    }
    geometry
}

fn compute_plane_offset_mm(points: &[[f32; 3]], geometry: &SamplingGeometry) -> Option<f32> {
    let ipp = geometry.image_position?;
    let iop = geometry.image_orientation?;
    if points.is_empty() {
        return None;
    }

    let normal = slice_normal_from_iop(iop);
    let normal_len = (normal[0] * normal[0] + normal[1] * normal[1] + normal[2] * normal[2]).sqrt();
    if normal_len <= f32::EPSILON {
        return None;
    }
    let unit_normal = [
        normal[0] / normal_len,
        normal[1] / normal_len,
        normal[2] / normal_len,
    ];

    let sum = points.iter().fold(0.0f32, |acc, point| {
        acc + ((point[0] - ipp[0]) * unit_normal[0]
            + (point[1] - ipp[1]) * unit_normal[1]
            + (point[2] - ipp[2]) * unit_normal[2])
    });
    Some(sum / points.len() as f32)
}
