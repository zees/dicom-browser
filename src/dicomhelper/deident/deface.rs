//! Pipeline step 7a — defacing (plan-57 §3).
//!
//! The geometry is a [`DefaceSpec`] in patient mm per frame of reference. This
//! module classifies an object (§3.2), resolves what the job does with it, and
//! masks an image's **stored** pixels through its own IPP / IOP /
//! PixelSpacing. RTSTRUCT and SEG clipping live in [`super::deface_rt`].
//!
//! Classification reads the object **as it arrived** (pipeline step 1): the
//! UID sweep remaps FrameOfReferenceUID long before step 7a runs, and the job is
//! keyed by the original UIDs.

use std::collections::HashMap;

use dicom_core::value::Value as DicomValue;
use dicom_core::{DataElement, PrimitiveValue, Tag, VR};
use dicom_object::DefaultDicomObject;
use dicom_object::mem::InMemDicomObject;
use dicom_pixeldata::PixelDecoder;

use crate::model::deface::{
    DefaceJob, DefaceSpec, FillPolicy, ForCoverage, ImagePlane, RowMasker, normalize, shapes_label,
};

use super::report::DefaceOutcome;

const TAG_SOP_CLASS_UID: Tag = Tag(0x0008, 0x0016);
const TAG_MODALITY: Tag = Tag(0x0008, 0x0060);
const TAG_SERIES_INSTANCE_UID: Tag = Tag(0x0020, 0x000E);
const TAG_IMAGE_POSITION: Tag = Tag(0x0020, 0x0032);
const TAG_IMAGE_ORIENTATION: Tag = Tag(0x0020, 0x0037);
const TAG_FRAME_OF_REFERENCE_UID: Tag = Tag(0x0020, 0x0052);
const TAG_SAMPLES_PER_PIXEL: Tag = Tag(0x0028, 0x0002);
const TAG_PLANAR_CONFIGURATION: Tag = Tag(0x0028, 0x0006);
const TAG_NUMBER_OF_FRAMES: Tag = Tag(0x0028, 0x0008);
const TAG_ROWS: Tag = Tag(0x0028, 0x0010);
const TAG_COLUMNS: Tag = Tag(0x0028, 0x0011);
const TAG_PIXEL_SPACING: Tag = Tag(0x0028, 0x0030);
const TAG_BITS_ALLOCATED: Tag = Tag(0x0028, 0x0100);
const TAG_PIXEL_PADDING_VALUE: Tag = Tag(0x0028, 0x0120);
const TAG_RECOGNIZABLE_VISUAL_FEATURES: Tag = Tag(0x0028, 0x0302);
const TAG_RESCALE_INTERCEPT: Tag = Tag(0x0028, 0x1052);
const TAG_RESCALE_SLOPE: Tag = Tag(0x0028, 0x1053);
const TAG_LOSSY_IMAGE_COMPRESSION: Tag = Tag(0x0028, 0x2110);
const TAG_SHARED_FG_SEQ: Tag = Tag(0x5200, 0x9229);
const TAG_PER_FRAME_FG_SEQ: Tag = Tag(0x5200, 0x9230);
const TAG_PIXEL_DATA: Tag = Tag(0x7FE0, 0x0010);
const TAG_STRUCTURE_SET_ROI_SEQ: Tag = Tag(0x3006, 0x0020);
const TAG_ROI_NUMBER: Tag = Tag(0x3006, 0x0022);
const TAG_REF_FRAME_OF_REFERENCE_UID: Tag = Tag(0x3006, 0x0024);

pub const SOP_RTSTRUCT: &str = "1.2.840.10008.5.1.4.1.1.481.3";
pub const SOP_RTDOSE: &str = "1.2.840.10008.5.1.4.1.1.481.2";
pub const SOP_SEG: &str = "1.2.840.10008.5.1.4.1.1.66.4";
pub const SOP_LABELMAP_SEG: &str = "1.2.840.10008.5.1.4.1.1.66.7";
pub const SOP_PARAMETRIC_MAP: &str = "1.2.840.10008.5.1.4.1.1.30";

/// `113102` — PS3.16 CID 7050.
pub const CODE_CLEAN_VISUAL: (&str, &str) = ("113102", "Clean Recognizable Visual Features Option");

/// Transfer syntaxes whose pixel data lost information when encoded. Decoding
/// does not undo that, so a native copy must still say it is lossy.
const LOSSY_TRANSFER_SYNTAXES: &[&str] = &[
    "1.2.840.10008.1.2.4.50",  // JPEG Baseline
    "1.2.840.10008.1.2.4.51",  // JPEG Extended
    "1.2.840.10008.1.2.4.81",  // JPEG-LS near-lossless
    "1.2.840.10008.1.2.4.91",  // JPEG 2000
    "1.2.840.10008.1.2.4.112", // JPEG XL
    "1.2.840.10008.1.2.4.203", // HTJ2K
];

// ---------------------------------------------------------------------------
// Classification (§3.2)
// ---------------------------------------------------------------------------

/// What an object is, as far as defacing is concerned. Shared by the engine
/// and the anonymize worker's header pass (§4.2), so the coverage table and
/// the run judge an object the same way. Reads no pixel data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObjectKind {
    /// No pixels and no geometry derived from images: RTDOSE, RTPLAN, REG, KOS,
    /// SR, PR, …
    NotApplicable,
    /// A single-frame, single-sample image with plane geometry.
    Image { for_uid: String },
    /// An image that cannot be masked, with the reason.
    Unmaskable { reason: String },
    /// Enhanced multi-frame (functional groups): refused (§1.2).
    Enhanced,
    /// RT Structure Set: the frames of reference its ROIs name.
    Rtstruct { roi_fors: Vec<String> },
    /// Segmentation in this frame of reference.
    Seg { for_uid: String },
}

pub fn classify(obj: &InMemDicomObject) -> ObjectKind {
    let sop_class = text(obj, TAG_SOP_CLASS_UID);
    match sop_class.as_str() {
        SOP_RTSTRUCT => {
            let mut roi_fors: Vec<String> = items(obj, TAG_STRUCTURE_SET_ROI_SEQ)
                .iter()
                .map(|item| text(item, TAG_REF_FRAME_OF_REFERENCE_UID))
                .collect();
            roi_fors.sort();
            roi_fors.dedup();
            return ObjectKind::Rtstruct { roi_fors };
        }
        SOP_SEG | SOP_LABELMAP_SEG => {
            return ObjectKind::Seg {
                for_uid: text(obj, TAG_FRAME_OF_REFERENCE_UID),
            };
        }
        SOP_RTDOSE => return ObjectKind::NotApplicable,
        // A dose distribution stored as a Parametric Map (Brainlab does) is
        // a dose like RTDOSE: no anatomy, left as it is so it stays aligned
        // with the images. A parametric map of any other modality (an ADC
        // map, say) is derived from anatomy and is judged as an image.
        SOP_PARAMETRIC_MAP if text(obj, TAG_MODALITY).eq_ignore_ascii_case("RT") => {
            return ObjectKind::NotApplicable;
        }
        _ => {}
    }
    // An image is anything with the Image Pixel module. Rows/Columns rather
    // than PixelData itself, so a header read that stopped before the pixels
    // classifies the object the same way as the engine.
    if obj.get(TAG_ROWS).is_none() || obj.get(TAG_COLUMNS).is_none() {
        return ObjectKind::NotApplicable;
    }
    if obj.get(TAG_SHARED_FG_SEQ).is_some() || obj.get(TAG_PER_FRAME_FG_SEQ).is_some() {
        return ObjectKind::Enhanced;
    }
    let samples = int(obj, TAG_SAMPLES_PER_PIXEL).unwrap_or(1);
    if samples != 1 {
        return ObjectKind::Unmaskable {
            reason: "colour image".to_owned(),
        };
    }
    if int(obj, TAG_NUMBER_OF_FRAMES).unwrap_or(1) > 1 {
        return ObjectKind::Unmaskable {
            reason: "multi-frame image without per-frame geometry".to_owned(),
        };
    }
    if image_plane(obj).is_none() {
        return ObjectKind::Unmaskable {
            reason: "no plane geometry".to_owned(),
        };
    }
    let for_uid = text(obj, TAG_FRAME_OF_REFERENCE_UID);
    if for_uid.is_empty() {
        return ObjectKind::Unmaskable {
            reason: "no frame of reference".to_owned(),
        };
    }
    ObjectKind::Image { for_uid }
}

// ---------------------------------------------------------------------------
// Preparation (step 1) and execution (step 7a)
// ---------------------------------------------------------------------------

/// What step 7a will do to one object, decided from the original at step 1.
#[derive(Debug, Clone)]
pub(super) enum Prepared {
    NotApplicable,
    Fail(String),
    Unmasked(String),
    Image {
        spec: DefaceSpec,
        registered: bool,
    },
    Rtstruct {
        /// ROI number → the spec of its frame; `None` for an ROI in a frame
        /// the operator chose to write unmasked.
        rois: HashMap<i64, Option<(DefaceSpec, bool)>>,
    },
    Seg {
        spec: DefaceSpec,
        registered: bool,
    },
}

/// What a defaced object may claim (§3.6).
pub(super) struct Claim {
    pub shapes: &'static str,
    pub registered: bool,
    /// The IOD has the General Image module, so `(0028,0302)` applies.
    pub image_module: bool,
}

impl Claim {
    /// The `(0012,0063)` component.
    pub fn method_text(&self) -> String {
        let mut text = format!("Defaced: {}", self.shapes);
        if self.registered {
            // (0012,0063) is LO: each component must fit in 64 characters.
            text.push_str(" (via spatial registration)");
        }
        text
    }
}

/// Decide, from the original object, what the job does with it.
pub(super) fn prepare(job: &DefaceJob, obj: &DefaultDicomObject) -> Prepared {
    let coverage = |for_uid: &str| -> Result<Option<(DefaceSpec, bool)>, String> {
        match job.get(for_uid) {
            None => Err(format!(
                "frame of reference …{} is not covered by the defacing job",
                tail(for_uid)
            )),
            Some(ForCoverage::WriteUnmasked | ForCoverage::NoFace { .. }) => Ok(None),
            Some(c) => Ok(c.spec().map(|s| (s.clone(), c.is_registered()))),
        }
    };
    // Why a frame is written unmasked, as the run report groups it.
    let unmasked_reason = |for_uid: &str| -> String {
        match job.get(for_uid) {
            Some(ForCoverage::NoFace { confirmed: true }) => {
                "no face, confirmed by the operator".to_owned()
            }
            Some(ForCoverage::NoFace { confirmed: false }) => {
                "no face (Body Part Examined)".to_owned()
            }
            _ => "frame of reference written unmasked".to_owned(),
        }
    };
    match classify(obj) {
        ObjectKind::NotApplicable => Prepared::NotApplicable,
        ObjectKind::Enhanced => {
            Prepared::Fail("enhanced multi-frame is not supported for defacing".to_owned())
        }
        ObjectKind::Unmaskable { reason } => {
            let series = text(obj, TAG_SERIES_INSTANCE_UID);
            if job.unmasked_series.contains(&series) {
                Prepared::Unmasked(reason)
            } else {
                Prepared::Fail(format!(
                    "cannot be masked ({reason}); leave it out or write it unmasked"
                ))
            }
        }
        ObjectKind::Image { for_uid } => match coverage(&for_uid) {
            Err(e) => Prepared::Fail(e),
            Ok(None) => Prepared::Unmasked(unmasked_reason(&for_uid)),
            Ok(Some((spec, registered))) => Prepared::Image { spec, registered },
        },
        ObjectKind::Seg { for_uid } => match coverage(&for_uid) {
            Err(e) => Prepared::Fail(e),
            Ok(None) => Prepared::Unmasked(unmasked_reason(&for_uid)),
            Ok(Some((spec, registered))) => Prepared::Seg { spec, registered },
        },
        ObjectKind::Rtstruct { .. } => {
            let mut rois = HashMap::new();
            for item in items(obj, TAG_STRUCTURE_SET_ROI_SEQ) {
                let Some(number) = int(item, TAG_ROI_NUMBER) else {
                    continue;
                };
                match coverage(&text(item, TAG_REF_FRAME_OF_REFERENCE_UID)) {
                    Err(e) => return Prepared::Fail(format!("ROI {number}: {e}")),
                    Ok(entry) => {
                        rois.insert(number, entry);
                    }
                }
            }
            Prepared::Rtstruct { rois }
        }
    }
}

/// Run step 7a. Returns the outcome and, when the object was defaced, what it
/// may claim.
pub(super) fn execute(
    prepared: &Prepared,
    obj: &mut DefaultDicomObject,
) -> (DefaceOutcome, Option<Claim>) {
    match prepared {
        Prepared::NotApplicable => (DefaceOutcome::NotApplicable, None),
        Prepared::Fail(reason) => (DefaceOutcome::Failed(reason.clone()), None),
        Prepared::Unmasked(reason) => (DefaceOutcome::WrittenUnmasked(reason.clone()), None),
        Prepared::Image { spec, registered } => match mask_image(obj, spec) {
            Ok(pixels) => (
                DefaceOutcome::Masked { pixels },
                Some(Claim {
                    shapes: spec.shapes_label(),
                    registered: *registered,
                    image_module: true,
                }),
            ),
            Err(e) => (DefaceOutcome::Failed(e), None),
        },
        Prepared::Seg { spec, registered } => match super::deface_rt::clip_seg(obj, spec) {
            Ok((frames, voxels)) => (
                DefaceOutcome::SegClipped { frames, voxels },
                Some(Claim {
                    shapes: spec.shapes_label(),
                    registered: *registered,
                    image_module: true,
                }),
            ),
            Err(e) => (DefaceOutcome::Failed(e), None),
        },
        Prepared::Rtstruct { rois } => match super::deface_rt::clip_rtstruct(obj, rois) {
            Ok((cut, removed)) => {
                let specs: Vec<&(DefaceSpec, bool)> = rois.values().flatten().collect();
                let all_covered = rois.values().all(Option::is_some);
                let outcome = DefaceOutcome::Clipped {
                    contours_cut: cut,
                    contours_removed: removed,
                };
                // A structure set with an ROI in a frame written unmasked was
                // not cleaned as a whole, so it claims nothing.
                let claim = (all_covered && !specs.is_empty()).then(|| Claim {
                    shapes: shapes_label(
                        specs.iter().any(|(s, _)| s.plane.is_some()),
                        specs.iter().any(|(s, _)| s.block.is_some()),
                    ),
                    registered: specs.iter().any(|(_, r)| *r),
                    image_module: false,
                });
                (outcome, claim)
            }
            Err(e) => (DefaceOutcome::Failed(e), None),
        },
    }
}

/// `(0028,0302) RecognizableVisualFeatures = NO`, for an object with the
/// General Image module that was defaced.
pub(super) fn stamp_visual_features(obj: &mut DefaultDicomObject) {
    obj.put(DataElement::new(
        TAG_RECOGNIZABLE_VISUAL_FEATURES,
        VR::CS,
        PrimitiveValue::from("NO"),
    ));
}

// ---------------------------------------------------------------------------
// Image masking (§3.3–3.5)
// ---------------------------------------------------------------------------

/// The plane geometry of a single-frame image, from its own attributes.
pub fn image_plane(obj: &InMemDicomObject) -> Option<ImagePlane> {
    let ipp = floats(obj, TAG_IMAGE_POSITION)?;
    let iop = floats(obj, TAG_IMAGE_ORIENTATION)?;
    let spacing = floats(obj, TAG_PIXEL_SPACING)?;
    let rows = int(obj, TAG_ROWS)?;
    let cols = int(obj, TAG_COLUMNS)?;
    plane_from(&ipp, &iop, &spacing, rows, cols)
}

/// An [`ImagePlane`] from raw IPP / IOP / PixelSpacing values, or `None` when
/// they do not describe a plane.
pub fn plane_from(
    ipp: &[f64],
    iop: &[f64],
    spacing: &[f64],
    rows: i64,
    cols: i64,
) -> Option<ImagePlane> {
    if ipp.len() < 3 || iop.len() < 6 || spacing.len() < 2 || rows <= 0 || cols <= 0 {
        return None;
    }
    let row_dir = normalize([iop[0], iop[1], iop[2]]);
    let col_dir = normalize([iop[3], iop[4], iop[5]]);
    if row_dir == [0.0; 3] || col_dir == [0.0; 3] {
        return None;
    }
    if !(spacing[0] > 0.0 && spacing[1] > 0.0) {
        return None;
    }
    Some(ImagePlane {
        origin: [ipp[0], ipp[1], ipp[2]],
        row_dir,
        col_dir,
        spacing: (spacing[0], spacing[1]),
        rows: rows as usize,
        cols: cols as usize,
    })
}

/// How samples are stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SampleFormat {
    pub bits_allocated: u16,
    pub bits_stored: u16,
    pub high_bit: u16,
    pub signed: bool,
}

impl SampleFormat {
    /// The representable stored range.
    pub fn range(self) -> (i64, i64) {
        let bs = self.bits_stored.clamp(1, 32) as u32;
        if self.signed {
            (-(1i64 << (bs - 1)), (1i64 << (bs - 1)) - 1)
        } else {
            (0, (1i64 << bs) - 1)
        }
    }

    /// `value` as the word that goes into the pixel data.
    ///
    /// Unsigned: the value sits in `BitsStored` bits ending at `HighBit`, and
    /// every bit above `HighBit` is cleared — which also clears a legacy
    /// overlay plane sharing the word. Signed: the two's-complement value is
    /// sign-extended through the whole word, because that is what readers
    /// that take a 16-bit word as `i16` (this browser among them) expect; a
    /// negative fill with the high bits cleared would read as a large
    /// positive value there.
    pub fn encode(self, value: i64) -> u64 {
        let alloc = self.bits_allocated.clamp(1, 32) as u32;
        let alloc_mask = if alloc >= 64 {
            u64::MAX
        } else {
            (1u64 << alloc) - 1
        };
        let bs = (self.bits_stored.clamp(1, 32) as u32).min(alloc);
        let hb = (self.high_bit as u32).clamp(bs - 1, alloc - 1);
        let shift = hb + 1 - bs;
        let mut word = ((value as u64) & ((1u64 << bs) - 1)) << shift;
        if self.signed && value < 0 {
            word |= !((1u64 << (hb + 1)) - 1);
        }
        word & alloc_mask
    }
}

/// The stored value removed pixels get (§3.5).
pub(super) fn resolve_fill(
    policy: FillPolicy,
    modality: &str,
    slope: f64,
    intercept: f64,
    padding: Option<i64>,
    format: SampleFormat,
) -> i64 {
    let (lo, hi) = format.range();
    let from_modality = |v: f64| -> i64 {
        let slope = if slope.abs() < 1e-12 { 1.0 } else { slope };
        ((v - intercept) / slope)
            .round()
            .clamp(lo as f64, hi as f64) as i64
    };
    match policy {
        FillPolicy::Value(v) => from_modality(v),
        FillPolicy::Air if modality.eq_ignore_ascii_case("CT") => from_modality(-1000.0),
        FillPolicy::Air => match padding {
            Some(p) => p.clamp(lo, hi),
            // No signal: 0 counts for PET/NM, 0 for MR. For unsigned data
            // without an intercept this is the smallest stored value; for
            // signed PET it is still "no activity", where the smallest stored
            // value would be strongly negative activity.
            None => from_modality(0.0),
        },
    }
}

/// Mask one image in place. Returns the number of pixels removed.
///
/// The pixel data is decoded (whatever the transfer syntax), masked on its
/// stored values and written back **native**, Explicit VR Little Endian
/// (§3.4). An image with nothing to remove still goes through this path.
pub(super) fn mask_image(obj: &mut DefaultDicomObject, spec: &DefaceSpec) -> Result<usize, String> {
    let geom = image_plane(obj).ok_or("no plane geometry")?;
    if obj.get(TAG_PIXEL_DATA).is_none() {
        return Err("no integer pixel data to mask".to_owned());
    }
    let source_ts = obj
        .meta()
        .transfer_syntax()
        .trim_end_matches('\0')
        .to_owned();

    let decoded = obj
        .decode_pixel_data()
        .map_err(|e| format!("decoding pixel data: {e}"))?;
    if decoded.samples_per_pixel() != 1 {
        return Err("not a single-sample image".to_owned());
    }
    if decoded.number_of_frames() != 1 {
        return Err("not a single-frame image".to_owned());
    }
    if decoded.rows() as usize != geom.rows || decoded.columns() as usize != geom.cols {
        return Err("decoded size does not match Rows/Columns".to_owned());
    }
    let bits_allocated = decoded.bits_allocated();
    if !matches!(bits_allocated, 8 | 16 | 32) {
        return Err(format!("BitsAllocated {bits_allocated} is not supported"));
    }
    let format = SampleFormat {
        bits_allocated,
        bits_stored: decoded.bits_stored(),
        high_bit: decoded.high_bit(),
        signed: decoded.pixel_representation() == dicom_pixeldata::PixelRepresentation::Signed,
    };
    let mut data = decoded.data().to_vec();
    drop(decoded);

    let bytes = (bits_allocated / 8) as usize;
    if data.len() < geom.rows * geom.cols * bytes {
        return Err("pixel data is shorter than Rows × Columns".to_owned());
    }

    let fill = resolve_fill(
        spec.fill,
        &text(obj, TAG_MODALITY),
        float(obj, TAG_RESCALE_SLOPE).unwrap_or(1.0),
        float(obj, TAG_RESCALE_INTERCEPT).unwrap_or(0.0),
        int(obj, TAG_PIXEL_PADDING_VALUE),
        format,
    );
    let word = format.encode(fill).to_le_bytes();

    let mut pixels = 0usize;
    RowMasker::new(spec, &geom).for_each_masked(&geom, |r, c| {
        let at = (r * geom.cols + c) * bytes;
        data[at..at + bytes].copy_from_slice(&word[..bytes]);
        pixels += 1;
    });

    write_native(obj, data, format)?;
    if LOSSY_TRANSFER_SYNTAXES.contains(&source_ts.as_str())
        && text(obj, TAG_LOSSY_IMAGE_COMPRESSION).is_empty()
    {
        obj.put(DataElement::new(
            TAG_LOSSY_IMAGE_COMPRESSION,
            VR::CS,
            PrimitiveValue::from("01"),
        ));
    }
    Ok(pixels)
}

/// Replace the pixel data with native samples and make the file meta say so.
pub(super) fn write_native(
    obj: &mut DefaultDicomObject,
    data: Vec<u8>,
    format: SampleFormat,
) -> Result<(), String> {
    let element = if format.bits_allocated <= 8 {
        DataElement::new(TAG_PIXEL_DATA, VR::OB, PrimitiveValue::U8(data.into()))
    } else {
        if !data.len().is_multiple_of(2) {
            return Err("odd-length 16-bit pixel data".to_owned());
        }
        let words: Vec<u16> = data
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        DataElement::new(TAG_PIXEL_DATA, VR::OW, PrimitiveValue::U16(words.into()))
    };
    obj.put(element);
    obj.put(DataElement::new(
        TAG_BITS_ALLOCATED,
        VR::US,
        PrimitiveValue::from(format.bits_allocated),
    ));
    obj.remove_element(TAG_PLANAR_CONFIGURATION);
    let meta = obj.meta_mut();
    meta.set_transfer_syntax(&dicom_transfer_syntax_registry::entries::EXPLICIT_VR_LITTLE_ENDIAN);
    meta.update_information_group_length();
    Ok(())
}

// ---------------------------------------------------------------------------
// Accessors
// ---------------------------------------------------------------------------

pub(super) fn text(obj: &InMemDicomObject, tag: Tag) -> String {
    obj.get(tag)
        .and_then(|e| e.to_str().ok())
        .map(|s| s.trim_end_matches(['\0', ' ']).trim().to_owned())
        .unwrap_or_default()
}

pub(super) fn int(obj: &InMemDicomObject, tag: Tag) -> Option<i64> {
    obj.get(tag)?.to_int::<i64>().ok()
}

pub(super) fn float(obj: &InMemDicomObject, tag: Tag) -> Option<f64> {
    obj.get(tag)?.to_float64().ok()
}

pub(super) fn floats(obj: &InMemDicomObject, tag: Tag) -> Option<Vec<f64>> {
    let element = obj.get(tag)?;
    if let Ok(values) = element.to_multi_float64() {
        return Some(values);
    }
    let text = element.to_str().ok()?;
    text.split('\\').map(|s| s.trim().parse().ok()).collect()
}

pub(super) fn items(obj: &InMemDicomObject, tag: Tag) -> &[InMemDicomObject] {
    match obj.get(tag).map(|e| e.value()) {
        Some(DicomValue::Sequence(seq)) => seq.items(),
        _ => &[],
    }
}

/// The last two components of a UID, for messages.
fn tail(uid: &str) -> String {
    crate::model::deface::short_for_uid(uid)
        .trim_start_matches('…')
        .to_owned()
}

#[cfg(test)]
pub(crate) mod tests;
