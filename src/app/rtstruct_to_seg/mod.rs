//! RT Structure Set → binary Segmentation (plan-75): one segment per
//! converted ROI, one frame per segment and occupied image slice, on the grid
//! of the image series the structure set references.
//!
//! [`convert`] is pure — no backend, no egui, no config — so the CLI
//! (`dicom_browser rt2seg`, `crate::cli`) and a later GUI action give the
//! same result. The RTSTRUCT is parsed again in patient mm and the grid
//! read from the image headers: never converted from a loaded MPR tab, whose
//! structures are in MPR-local mm and whose Z index is not a frame index.

pub(crate) mod codes;
pub(crate) mod grid;
pub(crate) mod raster;
pub(crate) mod report;
pub(crate) mod rle;

use std::collections::{HashMap, HashSet};

use dicom_core::{Tag, VR};
use dicom_object::{DefaultDicomObject, InMemDicomObject};
use rayon::prelude::*;

use super::phantom_export::seg::{
    DefinitionSource, SegContent, SegGeometry, SegSourceSlice, SegmentDescription, SegmentMask,
    write_binary_seg,
};
use super::phantom_export::{MANUFACTURER, SEGMENTATION_STORAGE, finish, put, strs, text};
use super::rtstruct_worker::parse_rtstruct_keeping_unreferenced;
use crate::dicomhelper::rt::structure_set::{
    ParsedRtStruct, parse_referenced_images, struct_detail,
};
use codes::{CodeMap, codes_for};
use dicom_dictionary_std::tags;
use grid::{ImageGrid, ImageHeader};
use raster::{ContourStats, RoiRaster, SourceContour, rasterize};
use report::{ConversionReport, RoiReport, RoiStatus};

pub(crate) const DEFAULT_SERIES_NUMBER: i64 = 900;
pub(crate) const RT_STRUCTURE_SET_STORAGE: &str = "1.2.840.10008.5.1.4.1.1.481.3";
const CONTENT_LABEL: &str = "RTSTRUCT_SEG";
const MODEL_NAME: &str = "DICOM Browser";

/// Patient, study and patient-study attributes the SEG copies from the
/// image series (else the RTSTRUCT); when absent in both, a Type 2
/// attribute (`true`) is written empty with the VR given.
const COPIED: &[(Tag, VR, bool)] = &[
    (tags::PATIENT_NAME, VR::PN, true),
    (tags::PATIENT_ID, VR::LO, true),
    (tags::ISSUER_OF_PATIENT_ID, VR::LO, false),
    (tags::PATIENT_BIRTH_DATE, VR::DA, true),
    (tags::PATIENT_SEX, VR::CS, true),
    (tags::QUALITY_CONTROL_SUBJECT, VR::CS, false),
    (tags::PATIENT_AGE, VR::AS, false),
    (tags::PATIENT_SIZE, VR::DS, false),
    (tags::PATIENT_WEIGHT, VR::DS, false),
    (tags::STUDY_INSTANCE_UID, VR::UI, true),
    (tags::STUDY_DATE, VR::DA, true),
    (tags::STUDY_TIME, VR::TM, true),
    (tags::REFERRING_PHYSICIAN_NAME, VR::PN, true),
    (tags::STUDY_ID, VR::SH, true),
    (tags::ACCESSION_NUMBER, VR::SH, true),
    (tags::STUDY_DESCRIPTION, VR::LO, false),
    (tags::SYNTHETIC_DATA, VR::CS, false),
];

/// How to convert.
pub(crate) struct Options {
    /// ROI names (case-insensitive) or numbers; empty = every convertible ROI.
    pub rois: Vec<String>,
    /// Contour-to-slice tolerance; `None` = half the slice spacing.
    pub tolerance_mm: Option<f64>,
    pub codes: Option<CodeMap>,
    pub series_number: i64,
    /// Convert although the images' Frame of Reference differs from the
    /// structure set's.
    pub ignore_for: bool,
    /// One SEG instance per converted ROI (one series), instead of one
    /// instance holding every segment.
    pub split: bool,
    pub now: chrono::NaiveDateTime,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            rois: Vec::new(),
            tolerance_mm: None,
            codes: None,
            series_number: DEFAULT_SERIES_NUMBER,
            ignore_for: false,
            split: false,
            now: chrono::Local::now().naive_local(),
        }
    }
}

/// One written SEG instance.
pub(crate) struct SegInstance {
    pub object: DefaultDicomObject,
    pub sop_instance_uid: String,
    /// Instance Number, 1-based.
    pub number: usize,
    /// The ROI names of its segments, in segment order.
    pub rois: Vec<String>,
}

pub(crate) struct Conversion {
    /// One instance, or with [`Options::split`] one per converted ROI.
    pub instances: Vec<SegInstance>,
    pub report: ConversionReport,
}

/// The images of the series `rtstruct` references, and how many of
/// `headers` are not of it. The series is the one the structure set names
/// (the most referenced, if several), else the series of the images it
/// references by SOP Instance UID, else — when it references nothing — the
/// only series offered.
pub(crate) fn select_series(
    rtstruct: &DefaultDicomObject,
    headers: Vec<ImageHeader>,
) -> Result<(Vec<ImageHeader>, usize), String> {
    // Only the references: a full parse here would log its warnings twice.
    let referenced_images = parse_referenced_images(rtstruct);
    let offered: HashSet<&str> = headers.iter().map(|h| h.series_uid.as_str()).collect();

    // Per referenced series, its referenced images; a series named without
    // a Contour Image Sequence counts too.
    let mut by_series: HashMap<String, usize> = referenced_series(rtstruct)
        .into_iter()
        .map(|s| (s, 0))
        .collect();
    for r in &referenced_images {
        if !r.series_instance_uid.is_empty() {
            *by_series.entry(r.series_instance_uid.clone()).or_default() += 1;
        }
    }
    let references_nothing = by_series.is_empty() && referenced_images.is_empty();
    let mut named: Vec<(String, usize)> = by_series
        .into_iter()
        .filter(|(s, _)| offered.contains(s.as_str()))
        .collect();
    named.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let series = if let Some((s, _)) = named.into_iter().next() {
        s
    } else {
        let sops: HashSet<&str> = referenced_images
            .iter()
            .map(|r| r.sop_instance_uid.as_str())
            .collect();
        if let Some(h) = headers
            .iter()
            .find(|h| sops.contains(h.sop_instance_uid.as_str()))
        {
            h.series_uid.clone()
        } else if references_nothing && offered.len() == 1 {
            headers[0].series_uid.clone()
        } else if references_nothing {
            return Err(format!(
                "the RTSTRUCT references no images and {} series were given: pass only the images of one series",
                offered.len()
            ));
        } else {
            return Err(format!(
                "none of the {} images belongs to the series the RTSTRUCT references",
                headers.len()
            ));
        }
    };
    let total = headers.len();
    let images: Vec<ImageHeader> = headers
        .into_iter()
        .filter(|h| h.series_uid == series && h.rows > 0 && h.cols > 0)
        .collect();
    let ignored = total - images.len();
    Ok((images, ignored))
}

/// The items of sequence `tag`, or none.
fn items(o: &InMemDicomObject, tag: Tag) -> &[InMemDicomObject] {
    o.element_opt(tag)
        .ok()
        .flatten()
        .and_then(|e| e.items())
        .unwrap_or_default()
}

/// The Series Instance UIDs of the RT Referenced Series Sequence.
fn referenced_series(rtstruct: &InMemDicomObject) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for f in items(rtstruct, tags::REFERENCED_FRAME_OF_REFERENCE_SEQUENCE) {
        for st in items(f, tags::RT_REFERENCED_STUDY_SEQUENCE) {
            for se in items(st, tags::RT_REFERENCED_SERIES_SEQUENCE) {
                let uid = se
                    .element_opt(tags::SERIES_INSTANCE_UID)
                    .ok()
                    .flatten()
                    .and_then(|e| e.to_str().ok())
                    .map(|s| s.trim().trim_end_matches('\0').to_owned())
                    .unwrap_or_default();
                if !uid.is_empty() && !out.contains(&uid) {
                    out.push(uid);
                }
            }
        }
    }
    out
}

/// Contour items per Referenced ROI Number, as the file has them (the
/// parser leaves out single-point contours).
fn raw_contour_counts(rtstruct: &InMemDicomObject) -> HashMap<i32, usize> {
    let mut out = HashMap::new();
    for r in items(rtstruct, tags::ROI_CONTOUR_SEQUENCE) {
        if let Some(n) = r
            .element_opt(tags::REFERENCED_ROI_NUMBER)
            .ok()
            .flatten()
            .and_then(|e| e.to_int::<i32>().ok())
        {
            *out.entry(n).or_default() += items(r, tags::CONTOUR_SEQUENCE).len();
        }
    }
    out
}

/// One ROI of the structure set, with its contours.
struct Roi {
    number: Option<i32>,
    name: String,
    interpreted_type: String,
    color: [u8; 3],
    contours: Vec<SourceContour>,
    /// Contour items in the file; more than `contours` when some had a
    /// single point.
    raw_contours: usize,
}

/// Every ROI: the Structure Set ROI Sequence in its order (with or without
/// contours), then ROI Contour items whose ROI it does not list.
fn rois_of(rtstruct: &DefaultDicomObject, parsed: ParsedRtStruct) -> Vec<Roi> {
    let detail = struct_detail(rtstruct);
    let raw = raw_contour_counts(rtstruct);
    let raw_count = |n: Option<i32>, parsed: usize| {
        n.and_then(|n| raw.get(&n).copied())
            .unwrap_or(0)
            .max(parsed)
    };
    let mut contours: Vec<Option<_>> = parsed.structures.into_iter().map(Some).collect();
    let mut take = |number: i32| {
        contours
            .iter_mut()
            .find(|s| s.as_ref().is_some_and(|s| s.roi_number == Some(number)))
            .and_then(Option::take)
    };
    let source = |s: crate::dicomhelper::rt::structure_set::ParsedStructure| {
        s.contours
            .into_iter()
            .map(|c| SourceContour {
                kind: c.geometric_type,
                ref_sop: c.ref_sop_instance_uid,
                points: c
                    .points_patient_mm
                    .iter()
                    .map(|p| p.map(f64::from))
                    .collect(),
            })
            .collect::<Vec<_>>()
    };
    let mut out: Vec<Roi> = Vec::new();
    for r in detail.rois {
        let parsed = take(r.number);
        let color = r
            .color
            .or_else(|| {
                parsed
                    .as_ref()
                    .map(|p| [p.color.r(), p.color.g(), p.color.b()])
            })
            .unwrap_or([255, 220, 0]);
        let contours = parsed.map(source).unwrap_or_default();
        out.push(Roi {
            number: Some(r.number),
            name: if r.name.trim().is_empty() {
                format!("ROI {}", r.number)
            } else {
                r.name
            },
            interpreted_type: r.interpreted_type,
            color,
            raw_contours: raw_count(Some(r.number), contours.len()),
            contours,
        });
    }
    for s in contours.into_iter().flatten() {
        let (number, name, interpreted_type) =
            (s.roi_number, s.name.clone(), s.interpreted_type.clone());
        let color = [s.color.r(), s.color.g(), s.color.b()];
        let contours = source(s);
        out.push(Roi {
            number,
            name,
            interpreted_type,
            color,
            raw_contours: raw_count(number, contours.len()),
            contours,
        });
    }
    out
}

/// Whether `selector` (a name, case-insensitive, or a number) names `roi`.
fn selects(selector: &str, roi: &Roi) -> bool {
    let s = selector.trim();
    roi.name.trim().to_lowercase() == s.to_lowercase()
        || (roi.number.is_some() && s.parse::<i32>().ok() == roi.number)
}

fn new_uid() -> String {
    format!(
        "2.25.{}",
        u128::from_be_bytes(*uuid::Uuid::new_v4().as_bytes())
    )
}

/// Why a selected ROI produced no pixel.
fn skip_reason(stats: &ContourStats) -> String {
    if stats.total == 0 {
        return "no contours".to_owned();
    }
    let closed = stats.total - stats.open - stats.point;
    if closed == 0 {
        return "no closed contour (points or open contours only)".to_owned();
    }
    if stats.used == 0 {
        return "no closed contour lies on an image within the tolerance".to_owned();
    }
    "its contours fill no pixel (thinner than a pixel)".to_owned()
}

fn cut(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// Convert `rtstruct` onto `grid`. `images_ignored` only goes into the
/// report. Fails — nothing to write — on a Frame of Reference mismatch
/// (unless ignored), an unknown ROI selector, or when no ROI converts.
pub(crate) fn convert(
    rtstruct: &DefaultDicomObject,
    grid: &ImageGrid,
    images_ignored: usize,
    options: &Options,
) -> Result<Conversion, String> {
    let parsed = parse_rtstruct_keeping_unreferenced(rtstruct);
    let rtstruct_sop = parsed.sop_uid.clone();
    let ss_label = parsed.ss_label.clone();
    let rtstruct_for = parsed.frame_of_reference_uid.clone();
    let for_mismatch = !rtstruct_for.is_empty()
        && !grid.frame_of_reference_uid.is_empty()
        && rtstruct_for != grid.frame_of_reference_uid;
    if for_mismatch && !options.ignore_for {
        return Err(format!(
            "the RTSTRUCT's Frame of Reference {rtstruct_for} is not the images' {} (use --ignore-for to convert anyway)",
            grid.frame_of_reference_uid
        ));
    }
    let tolerance = options.tolerance_mm.unwrap_or(grid.nominal_spacing / 2.0);
    if !(tolerance.is_finite() && tolerance >= 0.0) {
        return Err(format!("invalid tolerance {tolerance}"));
    }

    let rois = rois_of(rtstruct, parsed);
    for s in &options.rois {
        if !rois.iter().any(|r| selects(s, r)) {
            return Err(format!("the RTSTRUCT has no ROI \"{s}\""));
        }
    }
    let selected = |r: &Roi| options.rois.is_empty() || options.rois.iter().any(|s| selects(s, r));

    let sop_index: HashMap<&str, usize> = grid
        .slices
        .iter()
        .enumerate()
        .map(|(k, s)| (s.sop_instance_uid.as_str(), k))
        .collect();
    let rasters: Vec<Option<(Option<RoiRaster>, ContourStats)>> = rois
        .par_iter()
        .map(|r| selected(r).then(|| rasterize(grid, &r.contours, tolerance, &sop_index)))
        .collect();

    let mut reports = Vec::new();
    let mut descriptions: Vec<SegmentDescription> = Vec::new();
    let mut segments: Vec<RoiRaster> = Vec::new();
    // Per segment, its ROI's entry in `reports`.
    let mut segment_reports: Vec<usize> = Vec::new();
    for (roi, raster) in rois.iter().zip(rasters) {
        let mut report = RoiReport {
            number: roi.number,
            name: roi.name.clone(),
            interpreted_type: roi.interpreted_type.clone(),
            status: RoiStatus::NotSelected,
            reason: None,
            segment_number: None,
            seg_sop_instance_uid: None,
            frames: 0,
            pixels: 0,
            contours: ContourStats {
                total: roi.raw_contours,
                ..Default::default()
            },
            code_source: None,
        };
        if let Some((raster, mut stats)) = raster {
            // Single-point contours the parser left out.
            let unparsed = roi.raw_contours - roi.contours.len();
            stats.total += unparsed;
            stats.point += unparsed;
            match raster {
                Some(raster) => {
                    let (codes, source) =
                        codes_for(&roi.name, &roi.interpreted_type, options.codes.as_ref());
                    report.status = RoiStatus::Converted;
                    report.segment_number = Some(if options.split {
                        1
                    } else {
                        segments.len() as u16 + 1
                    });
                    segment_reports.push(reports.len());
                    report.frames = raster.frames;
                    report.pixels = raster.pixels;
                    report.code_source = Some(source);
                    descriptions.push(SegmentDescription {
                        label: cut(&roi.name, 64),
                        color: roi.color,
                        algorithm_type: "MANUAL",
                        algorithm_name: None,
                        codes,
                        // The ROI the segment came from. Referenced ROI
                        // Number is required for an RTSTRUCT source, so an
                        // ROI without a number gets no item.
                        definition_source: roi.number.map(|n| DefinitionSource {
                            sop_class_uid: RT_STRUCTURE_SET_STORAGE.to_owned(),
                            sop_instance_uid: rtstruct_sop.clone(),
                            roi_number: Some(n.into()),
                        }),
                    });
                    segments.push(raster);
                }
                None => {
                    report.status = RoiStatus::Skipped;
                    report.reason = Some(skip_reason(&stats));
                }
            }
            report.contours = stats;
        }
        reports.push(report);
    }
    if segments.is_empty() {
        return Err("no ROI converted: none of the selected ROIs sets a pixel".to_owned());
    }
    if segments.len() > u16::MAX as usize {
        return Err("more segments than a SEG can number".to_owned());
    }

    let series_uid = new_uid();
    let date = options.now.format("%Y%m%d").to_string();
    let time = options.now.format("%H%M%S").to_string();
    let mut obj = InMemDicomObject::new_empty();
    let o = &mut obj;
    put(o, tags::SPECIFIC_CHARACTER_SET, VR::CS, text("ISO_IR 192"));
    put(o, tags::SOP_CLASS_UID, VR::UI, text(SEGMENTATION_STORAGE));
    put(o, tags::INSTANCE_CREATION_DATE, VR::DA, text(&date));
    put(o, tags::INSTANCE_CREATION_TIME, VR::TM, text(&time));
    for &(tag, vr, type2) in COPIED {
        let from = |src: &InMemDicomObject| src.element_opt(tag).ok().flatten().cloned();
        match from(&grid.source).or_else(|| from(rtstruct)) {
            Some(e) => {
                o.put(e);
            }
            None if type2 => put(o, tag, vr, text("")),
            None => {}
        }
    }
    for tag in [tags::SERIES_DATE, tags::CONTENT_DATE] {
        put(o, tag, VR::DA, text(&date));
    }
    for tag in [tags::SERIES_TIME, tags::CONTENT_TIME] {
        put(o, tag, VR::TM, text(&time));
    }
    put(o, tags::MODALITY, VR::CS, text("SEG"));
    put(o, tags::SERIES_INSTANCE_UID, VR::UI, text(&series_uid));
    put(
        o,
        tags::SERIES_NUMBER,
        VR::IS,
        text(&options.series_number.to_string()),
    );
    let label = if ss_label.is_empty() {
        "RTSTRUCT".to_owned()
    } else {
        ss_label.clone()
    };
    put(
        o,
        tags::SERIES_DESCRIPTION,
        VR::LO,
        text(&cut(&format!("SEG from {label}"), 64)),
    );
    put(
        o,
        tags::FRAME_OF_REFERENCE_UID,
        VR::UI,
        text(&grid.frame_of_reference_uid),
    );
    match grid
        .source
        .element_opt(tags::POSITION_REFERENCE_INDICATOR)
        .ok()
        .flatten()
    {
        Some(e) => {
            o.put(e.clone());
        }
        None => put(o, tags::POSITION_REFERENCE_INDICATOR, VR::LO, text("")),
    }
    put(o, tags::MANUFACTURER, VR::LO, text(MANUFACTURER));
    put(o, tags::MANUFACTURER_MODEL_NAME, VR::LO, text(MODEL_NAME));
    put(o, tags::DEVICE_SERIAL_NUMBER, VR::LO, text("0"));
    put(
        o,
        tags::SOFTWARE_VERSIONS,
        VR::LO,
        strs([format!("dicom-browser {}", env!("CARGO_PKG_VERSION"))]),
    );
    let mut comments = format!(
        "Converted from RT Structure Set {rtstruct_sop} ({label}): contour-to-slice tolerance {tolerance} mm, pixel centres inside the even-odd union of each slice's closed contours."
    );
    if for_mismatch {
        comments.push_str(&format!(
            " Frame of Reference mismatch ignored: the RTSTRUCT's was {rtstruct_for}."
        ));
    }
    put(o, tags::IMAGE_COMMENTS, VR::LT, text(&comments));
    let description = {
        let full = format!("RTSTRUCT {rtstruct_sop}, tol {tolerance} mm");
        if full.chars().count() <= 64 {
            full
        } else {
            format!("From RTSTRUCT, tolerance {tolerance} mm")
        }
    };
    let description = if for_mismatch {
        cut(&format!("{description}, FoR ignored"), 64)
    } else {
        description
    };

    let geometry = SegGeometry {
        rows: grid.rows,
        cols: grid.cols,
        pixel_spacing: grid.pixel_spacing,
        slice_thickness: grid.slice_thickness,
        spacing_between_slices: grid.uniform_spacing,
        iop: grid.iop,
        slices: grid
            .slices
            .iter()
            .map(|s| SegSourceSlice {
                ipp: s.ipp,
                sop_class_uid: s.sop_class_uid.clone(),
                sop_instance_uid: s.sop_instance_uid.clone(),
            })
            .collect(),
        source_series_uid: grid.series_uid.clone(),
    };
    let frames = segments.iter().map(|r| r.frames).sum();
    let n_segments = segments.len();
    let content = SegContent {
        label: CONTENT_LABEL,
        description: &description,
        creator: "",
    };
    // Segment indices per instance: all in one, or one each.
    let groups: Vec<Vec<usize>> = if options.split {
        (0..n_segments).map(|i| vec![i]).collect()
    } else {
        vec![(0..n_segments).collect()]
    };
    let mut descriptions: Vec<Option<SegmentDescription>> =
        descriptions.into_iter().map(Some).collect();
    let mut instances = Vec::with_capacity(groups.len());
    for (n, group) in groups.into_iter().enumerate() {
        let sop_uid = new_uid();
        let views: Vec<(SegmentDescription, SegmentMask)> = group
            .iter()
            .filter_map(|&i| {
                let r = &segments[i];
                Some((
                    descriptions[i].take()?,
                    SegmentMask {
                        min: r.min,
                        dims: r.dims,
                        occupancy: &r.occupancy,
                    },
                ))
            })
            .collect();
        let mut obj = obj.clone();
        put(&mut obj, tags::SOP_INSTANCE_UID, VR::UI, text(&sop_uid));
        write_binary_seg(&mut obj, &geometry, &content, &views, &new_uid());
        put(
            &mut obj,
            tags::INSTANCE_NUMBER,
            VR::IS,
            text(&(n + 1).to_string()),
        );
        for &i in &group {
            reports[segment_reports[i]].seg_sop_instance_uid = Some(sop_uid.clone());
        }
        instances.push(SegInstance {
            object: finish(obj, SEGMENTATION_STORAGE, &sop_uid),
            number: n + 1,
            rois: group
                .iter()
                .map(|&i| reports[segment_reports[i]].name.clone())
                .collect(),
            sop_instance_uid: sop_uid,
        });
    }

    Ok(Conversion {
        report: ConversionReport {
            rtstruct_sop_instance_uid: rtstruct_sop,
            structure_set_label: ss_label,
            image_series_instance_uid: grid.series_uid.clone(),
            images_used: grid.slices.len(),
            images_ignored,
            tolerance_mm: tolerance,
            frame_of_reference_ignored: for_mismatch,
            seg_series_instance_uid: series_uid,
            seg_sop_instance_uids: instances
                .iter()
                .map(|i| i.sop_instance_uid.clone())
                .collect(),
            segments: n_segments,
            frames,
            rois: reports,
        },
        instances,
    })
}

#[cfg(test)]
pub(crate) mod tests;
