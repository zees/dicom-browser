//! Phantom → DICOM (plan-58 §7): a CT series, and the ROIs as a
//! Segmentation and an RT Structure Set referencing it; with targets, a
//! prescription-only RT Plan and its RT Dose (plan-61 §7.5).
//!
//! The CT looks like what a scanner writes (`ORIGINAL\PRIMARY\AXIAL`,
//! acquisition attributes, window presets) so software that expects acquired
//! data accepts it. Every instance is marked synthetic by `SyntheticData =
//! YES`, the `PHANTOM^…` patient name and the series descriptions; the
//! manufacturer is `IHERO`, never a brand.

pub(super) mod codes;
mod rtdose;
mod rtplan;
pub(super) mod rtstruct;
pub(super) mod seg;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use dicom_core::value::{DataSetSequence, Value as DicomValue};
use dicom_core::{DataElement, PrimitiveValue, Tag, VR};
use dicom_object::{DefaultDicomObject, FileMetaTableBuilder, InMemDicomObject};
use log::{info, warn};
use phantom::glam::DVec3;
use phantom::{CtRenderer, Grid, RenderError, Volume, render_labels};
use sha2::{Digest, Sha256};

use crate::backend::zip_writer::{ZipEntry, ZipResult, run_zip};
use crate::backend::{BackendError, DicomBackend};
use crate::backend::{StoreItem, StoreOutcome, StoreShardError};
use crate::config::StoreLayout;
use crate::dicomhelper::store_layout::{PathParts, relative_dirs};
use crate::dicomhelper::write::write_atomic;
use crate::model::phantom::{PhantomExportSettings, PhantomRecipe, StructureSetProfile};
use crate::ui::phantom_tab::{ExportDestination, ExportEvent, PhantomExportRequest};

pub(super) const CT_IMAGE_STORAGE: &str = "1.2.840.10008.5.1.4.1.1.2";
pub(crate) const SEGMENTATION_STORAGE: &str = "1.2.840.10008.5.1.4.1.1.66.4";
const RT_STRUCTURE_SET_STORAGE: &str = "1.2.840.10008.5.1.4.1.1.481.3";
const RT_PLAN_STORAGE: &str = "1.2.840.10008.5.1.4.1.1.481.5";
const RT_DOSE_STORAGE: &str = "1.2.840.10008.5.1.4.1.1.481.2";
pub(crate) const EXPLICIT_VR_LE: &str = "1.2.840.10008.1.2.1";

/// Folder layout of a folder or zip export: the one the filesystem store and
/// the zip export use, so all three look alike.
const OUTPUT_LAYOUT: StoreLayout = StoreLayout::PatientStudySeries;

/// Manufacturer written to every instance: not a brand (plan-58 §7.2).
pub(crate) const MANUFACTURER: &str = "IHERO";
const MODEL_NAME: &str = "Phantom";

/// Shares of the progress bar: rendering, then deriving SEG/RTSTRUCT, then
/// writing.
const RENDER_SHARE: f32 = 0.5;
const DERIVE_SHARE: f32 = 0.1;

/// Series numbers within the study.
const CT_SERIES_NUMBER: u32 = 1;
const SEG_SERIES_NUMBER: u32 = 2;
const RTSTRUCT_SERIES_NUMBER: u32 = 3;
const RTPLAN_SERIES_NUMBER: u32 = 4;
const RTDOSE_SERIES_NUMBER: u32 = 5;

const TAG_SPECIFIC_CHARACTER_SET: Tag = Tag(0x0008, 0x0005);
const TAG_IMAGE_TYPE: Tag = Tag(0x0008, 0x0008);
const TAG_INSTANCE_CREATION_DATE: Tag = Tag(0x0008, 0x0012);
const TAG_INSTANCE_CREATION_TIME: Tag = Tag(0x0008, 0x0013);
const TAG_SOP_CLASS_UID: Tag = Tag(0x0008, 0x0016);
const TAG_SOP_INSTANCE_UID: Tag = Tag(0x0008, 0x0018);
const TAG_SYNTHETIC_DATA: Tag = Tag(0x0008, 0x001C);
const TAG_STUDY_DATE: Tag = Tag(0x0008, 0x0020);
const TAG_SERIES_DATE: Tag = Tag(0x0008, 0x0021);
const TAG_ACQUISITION_DATE: Tag = Tag(0x0008, 0x0022);
const TAG_CONTENT_DATE: Tag = Tag(0x0008, 0x0023);
const TAG_STUDY_TIME: Tag = Tag(0x0008, 0x0030);
const TAG_SERIES_TIME: Tag = Tag(0x0008, 0x0031);
const TAG_ACQUISITION_TIME: Tag = Tag(0x0008, 0x0032);
const TAG_CONTENT_TIME: Tag = Tag(0x0008, 0x0033);
const TAG_ACCESSION_NUMBER: Tag = Tag(0x0008, 0x0050);
const TAG_MODALITY: Tag = Tag(0x0008, 0x0060);
const TAG_MANUFACTURER: Tag = Tag(0x0008, 0x0070);
const TAG_REFERRING_PHYSICIAN_NAME: Tag = Tag(0x0008, 0x0090);
const TAG_STUDY_DESCRIPTION: Tag = Tag(0x0008, 0x1030);
const TAG_SERIES_DESCRIPTION: Tag = Tag(0x0008, 0x103E);
const TAG_MANUFACTURER_MODEL_NAME: Tag = Tag(0x0008, 0x1090);
const TAG_PATIENT_NAME: Tag = Tag(0x0010, 0x0010);
const TAG_PATIENT_ID: Tag = Tag(0x0010, 0x0020);
const TAG_PATIENT_BIRTH_DATE: Tag = Tag(0x0010, 0x0030);
const TAG_PATIENT_SEX: Tag = Tag(0x0010, 0x0040);
const TAG_QUALITY_CONTROL_SUBJECT: Tag = Tag(0x0010, 0x0200);
const TAG_CONTENT_QUALIFICATION: Tag = Tag(0x0018, 0x9004);
const TAG_BODY_PART_EXAMINED: Tag = Tag(0x0018, 0x0015);
const TAG_SLICE_THICKNESS: Tag = Tag(0x0018, 0x0050);
const TAG_KVP: Tag = Tag(0x0018, 0x0060);
const TAG_SPACING_BETWEEN_SLICES: Tag = Tag(0x0018, 0x0088);
const TAG_DATA_COLLECTION_DIAMETER: Tag = Tag(0x0018, 0x0090);
const TAG_SOFTWARE_VERSIONS: Tag = Tag(0x0018, 0x1020);
const TAG_RECONSTRUCTION_DIAMETER: Tag = Tag(0x0018, 0x1100);
const TAG_GANTRY_DETECTOR_TILT: Tag = Tag(0x0018, 0x1120);
const TAG_TABLE_HEIGHT: Tag = Tag(0x0018, 0x1130);
const TAG_ROTATION_DIRECTION: Tag = Tag(0x0018, 0x1140);
const TAG_EXPOSURE_TIME: Tag = Tag(0x0018, 0x1150);
const TAG_XRAY_TUBE_CURRENT: Tag = Tag(0x0018, 0x1151);
const TAG_EXPOSURE: Tag = Tag(0x0018, 0x1152);
const TAG_CONVOLUTION_KERNEL: Tag = Tag(0x0018, 0x1210);
const TAG_PATIENT_POSITION: Tag = Tag(0x0018, 0x5100);
const TAG_STUDY_INSTANCE_UID: Tag = Tag(0x0020, 0x000D);
const TAG_SERIES_INSTANCE_UID: Tag = Tag(0x0020, 0x000E);
const TAG_STUDY_ID: Tag = Tag(0x0020, 0x0010);
const TAG_SERIES_NUMBER: Tag = Tag(0x0020, 0x0011);
const TAG_ACQUISITION_NUMBER: Tag = Tag(0x0020, 0x0012);
const TAG_INSTANCE_NUMBER: Tag = Tag(0x0020, 0x0013);
const TAG_IMAGE_POSITION_PATIENT: Tag = Tag(0x0020, 0x0032);
const TAG_IMAGE_ORIENTATION_PATIENT: Tag = Tag(0x0020, 0x0037);
const TAG_FRAME_OF_REFERENCE_UID: Tag = Tag(0x0020, 0x0052);
const TAG_POSITION_REFERENCE_INDICATOR: Tag = Tag(0x0020, 0x1040);
const TAG_SLICE_LOCATION: Tag = Tag(0x0020, 0x1041);
const TAG_IMAGE_COMMENTS: Tag = Tag(0x0020, 0x4000);
const TAG_SAMPLES_PER_PIXEL: Tag = Tag(0x0028, 0x0002);
const TAG_PHOTOMETRIC_INTERPRETATION: Tag = Tag(0x0028, 0x0004);
const TAG_ROWS: Tag = Tag(0x0028, 0x0010);
const TAG_COLUMNS: Tag = Tag(0x0028, 0x0011);
const TAG_PIXEL_SPACING: Tag = Tag(0x0028, 0x0030);
const TAG_BITS_ALLOCATED: Tag = Tag(0x0028, 0x0100);
const TAG_BITS_STORED: Tag = Tag(0x0028, 0x0101);
const TAG_HIGH_BIT: Tag = Tag(0x0028, 0x0102);
const TAG_PIXEL_REPRESENTATION: Tag = Tag(0x0028, 0x0103);
const TAG_WINDOW_CENTER: Tag = Tag(0x0028, 0x1050);
const TAG_WINDOW_WIDTH: Tag = Tag(0x0028, 0x1051);
const TAG_RESCALE_INTERCEPT: Tag = Tag(0x0028, 0x1052);
const TAG_RESCALE_SLOPE: Tag = Tag(0x0028, 0x1053);
const TAG_RESCALE_TYPE: Tag = Tag(0x0028, 0x1054);
const TAG_WINDOW_EXPLANATION: Tag = Tag(0x0028, 0x1055);
const TAG_PIXEL_DATA: Tag = Tag(0x7FE0, 0x0010);

const TAG_REFERENCED_SOP_CLASS_UID: Tag = Tag(0x0008, 0x1150);
const TAG_REFERENCED_SOP_INSTANCE_UID: Tag = Tag(0x0008, 0x1155);
const TAG_CODE_VALUE: Tag = Tag(0x0008, 0x0100);
const TAG_CODING_SCHEME_DESIGNATOR: Tag = Tag(0x0008, 0x0102);
const TAG_CODE_MEANING: Tag = Tag(0x0008, 0x0104);

/// The UIDs of one export: `2.25.` + the first 128 bits of
/// `sha256(key ‖ role ‖ index)`, the scheme `dicomhelper::deident::uids`
/// uses (plan-58 §7.4).
///
/// Two keys. Study and frame of reference take the *phantom* key (phantom +
/// patient ID), so every export of one phantom lands in the same study and
/// frame of reference. Series and instances take the *series* key (phantom
/// key + recipe + export grid + geometry + profile + the other export settings
/// that change the output + salt), so
/// each export adds new series. A salt of 0 makes them a function of the
/// recipe and settings alone.
pub(super) struct ExportUids {
    /// The series key.
    key: [u8; 32],
    pub study: String,
    pub series: String,
    pub frame_of_reference: String,
    pub seg_series: String,
    pub seg_sop: String,
    pub rtstruct_series: String,
    pub rtstruct_sop: String,
    pub rtplan_series: String,
    pub rtplan_sop: String,
    pub rtdose_series: String,
    pub rtdose_sop: String,
}

impl ExportUids {
    pub fn new(recipe: &PhantomRecipe, settings: &PhantomExportSettings, salt: u128) -> Self {
        let phantom: [u8; 32] = Sha256::new()
            .chain_update("phantom")
            .chain_update(recipe.phantom_fingerprint())
            .chain_update(settings.patient_id.as_bytes())
            .finalize()
            .into();
        let key: [u8; 32] = Sha256::new()
            .chain_update(phantom)
            .chain_update(recipe.fingerprint())
            .chain_update(serde_json::to_vec(&settings.export_grid).unwrap_or_default())
            .chain_update(serde_json::to_vec(&settings.rtstruct_profile).unwrap_or_default())
            .chain_update(settings.geometry_key())
            .chain_update([
                u8::from(settings.signed_pixels),
                u8::from(settings.flag_xor_holes),
            ])
            .chain_update(salt.to_be_bytes())
            .finalize()
            .into();
        Self {
            study: derive_uid(&phantom, "study", 0),
            frame_of_reference: derive_uid(&phantom, "for", 0),
            series: derive_uid(&key, "series", 0),
            seg_series: derive_uid(&key, "seg-series", 0),
            seg_sop: derive_uid(&key, "seg", 0),
            rtstruct_series: derive_uid(&key, "rtstruct-series", 0),
            rtstruct_sop: derive_uid(&key, "rtstruct", 0),
            rtplan_series: derive_uid(&key, "rtplan-series", 0),
            rtplan_sop: derive_uid(&key, "rtplan", 0),
            rtdose_series: derive_uid(&key, "rtdose-series", 0),
            rtdose_sop: derive_uid(&key, "rtdose", 0),
            key,
        }
    }

    /// Fresh series and instance UIDs for each export, unless the settings
    /// ask for deterministic ones.
    pub fn for_export(recipe: &PhantomRecipe, settings: &PhantomExportSettings) -> Self {
        let salt = if settings.deterministic_uids {
            0
        } else {
            u128::from_be_bytes(*uuid::Uuid::new_v4().as_bytes())
        };
        Self::new(recipe, settings, salt)
    }

    /// SOP Instance UID of CT slice `slice`.
    pub fn sop(&self, slice: usize) -> String {
        derive_uid(&self.key, "ct", slice as u64)
    }

    /// A UID for anything else the export needs, by role.
    pub fn other(&self, role: &str) -> String {
        derive_uid(&self.key, role, 0)
    }
}

fn derive_uid(key: &[u8; 32], role: &str, index: u64) -> String {
    let h = Sha256::new()
        .chain_update(key)
        .chain_update(role)
        .chain_update(index.to_be_bytes())
        .finalize();
    let mut n = [0u8; 16];
    n.copy_from_slice(&h[..16]);
    format!("2.25.{}", u128::from_be_bytes(n))
}

/// A DS value: the shortest decimal that round-trips, cut to the 16
/// characters the VR allows.
pub(crate) fn ds(v: f64) -> String {
    let v = if v == 0.0 { 0.0 } else { v }; // no "-0"
    let s = format!("{v}");
    if s.len() <= 16 {
        return s;
    }
    (0..=10)
        .rev()
        .map(|d| format!("{v:.d$}"))
        .find(|s| s.len() <= 16)
        .unwrap_or_else(|| format!("{v:.0}"))
}

/// A grid's slice thickness, e.g. "5 mm", for series descriptions.
fn grid_label(g: &Grid) -> String {
    format!("{} mm", ds(g.slab_thickness_mm))
}

pub(crate) fn text(v: &str) -> PrimitiveValue {
    PrimitiveValue::from(v.to_owned())
}

pub(crate) fn strs(values: impl IntoIterator<Item = String>) -> PrimitiveValue {
    PrimitiveValue::Strs(values.into_iter().collect())
}

pub(crate) fn put(obj: &mut InMemDicomObject, tag: Tag, vr: VR, value: PrimitiveValue) {
    obj.put(DataElement::new(tag, vr, value));
}

pub(crate) fn put_seq(obj: &mut InMemDicomObject, tag: Tag, items: Vec<InMemDicomObject>) {
    obj.put(DataElement::new(
        tag,
        VR::SQ,
        DicomValue::Sequence(DataSetSequence::from(items)),
    ));
}

/// A code sequence item: value, scheme, meaning.
pub(crate) fn code(value: &str, scheme: &str, meaning: &str) -> InMemDicomObject {
    let mut item = InMemDicomObject::new_empty();
    put(&mut item, TAG_CODE_VALUE, VR::SH, text(value));
    put(
        &mut item,
        TAG_CODING_SCHEME_DESIGNATOR,
        VR::SH,
        text(scheme),
    );
    put(&mut item, TAG_CODE_MEANING, VR::LO, text(meaning));
    item
}

/// A Referenced SOP Class / Instance UID pair.
pub(crate) fn sop_ref(class: &str, instance: &str) -> InMemDicomObject {
    let mut item = InMemDicomObject::new_empty();
    put(&mut item, TAG_REFERENCED_SOP_CLASS_UID, VR::UI, text(class));
    put(
        &mut item,
        TAG_REFERENCED_SOP_INSTANCE_UID,
        VR::UI,
        text(instance),
    );
    item
}

/// Wrap a data set in its file meta group.
pub(crate) fn finish(obj: InMemDicomObject, sop_class: &str, sop_uid: &str) -> DefaultDicomObject {
    let meta = FileMetaTableBuilder::new()
        .media_storage_sop_class_uid(sop_class)
        .media_storage_sop_instance_uid(sop_uid)
        .transfer_syntax(EXPLICIT_VR_LE)
        .build()
        .expect("complete file meta");
    obj.with_exact_meta(meta)
}

/// What every instance of one export shares: patient, study, dates,
/// equipment, UIDs.
pub(super) struct Header<'a> {
    settings: &'a PhantomExportSettings,
    pub uids: ExportUids,
    seed: u64,
    /// The recipe's name, if it has one.
    name: Option<String>,
    /// The name, or "Phantom seed N".
    title: String,
    fingerprint: String,
    /// "anatomy v6": the model of the phantom's kind that built it.
    model_version: String,
    /// "Phantom head CT", "Geometric phantom": the study without a name.
    study_kind: &'static str,
    /// A QA phantom: QualityControlSubject and ContentQualification.
    qc_subject: bool,
    /// Shapes coded as phantom parts, not anatomy.
    geometric: bool,
    date: String,
    time: String,
}

impl<'a> Header<'a> {
    pub fn new(
        recipe: &PhantomRecipe,
        settings: &'a PhantomExportSettings,
        uids: ExportUids,
        now: chrono::NaiveDateTime,
    ) -> Self {
        Self {
            settings,
            uids,
            seed: recipe.seed(),
            name: recipe.dicom_name(),
            title: recipe.title(),
            fingerprint: recipe.fingerprint(),
            model_version: recipe.model_version(),
            study_kind: recipe.study_kind(),
            qc_subject: recipe.is_qc_subject(),
            geometric: recipe.geometric_part().is_some(),
            date: now.format("%Y%m%d").to_string(),
            time: now.format("%H%M%S").to_string(),
        }
    }

    /// The phantom's name, or what it is ("Phantom head CT").
    pub fn study_description(&self) -> &str {
        self.name.as_deref().unwrap_or(self.study_kind)
    }

    /// Whether the ROIs are a geometric phantom's parts (coded as phantom,
    /// not as anatomy).
    pub fn geometric(&self) -> bool {
        self.geometric
    }

    /// A series description: the phantom's title with `suffix` (modality,
    /// profile, grid; plan-58 §7.4), in the 64 characters of an LO value.
    /// A long title is cut, not the suffix: the suffix tells the series of
    /// one study apart.
    pub fn series_description(&self, suffix: &str) -> String {
        let room = crate::model::phantom::MAX_NAME_CHARS.saturating_sub(suffix.chars().count());
        let title: String = self.title.chars().take(room).collect();
        format!("{}{suffix}", title.trim_end())
    }

    /// Store-layout folder names for one series of this study.
    pub fn dirs(&self, modality: &str, series_description: &str, series_uid: &str) -> Vec<String> {
        relative_dirs(
            OUTPUT_LAYOUT,
            &PathParts {
                patient_id: &self.settings.patient_id,
                patient_name: &self.settings.patient_name,
                study_date: &self.date,
                study_description: self.study_description(),
                study_uid: &self.uids.study,
                modality,
                series_description,
                series_uid,
            },
        )
    }

    /// SOP common, patient, general study, general series and equipment
    /// attributes of one instance.
    pub fn base(
        &self,
        sop_class: &str,
        sop_uid: &str,
        modality: &str,
        series_uid: &str,
        series_number: u32,
        series_description: &str,
    ) -> InMemDicomObject {
        let mut obj = InMemDicomObject::new_empty();
        let o = &mut obj;
        put(o, TAG_SPECIFIC_CHARACTER_SET, VR::CS, text("ISO_IR 192"));
        put(o, TAG_INSTANCE_CREATION_DATE, VR::DA, text(&self.date));
        put(o, TAG_INSTANCE_CREATION_TIME, VR::TM, text(&self.time));
        put(o, TAG_SOP_CLASS_UID, VR::UI, text(sop_class));
        put(o, TAG_SOP_INSTANCE_UID, VR::UI, text(sop_uid));
        put(o, TAG_SYNTHETIC_DATA, VR::CS, text("YES"));
        for tag in [TAG_STUDY_DATE, TAG_SERIES_DATE, TAG_CONTENT_DATE] {
            put(o, tag, VR::DA, text(&self.date));
        }
        for tag in [TAG_STUDY_TIME, TAG_SERIES_TIME, TAG_CONTENT_TIME] {
            put(o, tag, VR::TM, text(&self.time));
        }
        put(o, TAG_ACCESSION_NUMBER, VR::SH, text(""));
        put(o, TAG_MODALITY, VR::CS, text(modality));
        put(o, TAG_MANUFACTURER, VR::LO, text(MANUFACTURER));
        put(o, TAG_REFERRING_PHYSICIAN_NAME, VR::PN, text(""));
        put(
            o,
            TAG_STUDY_DESCRIPTION,
            VR::LO,
            text(self.study_description()),
        );
        put(o, TAG_SERIES_DESCRIPTION, VR::LO, text(series_description));
        put(o, TAG_MANUFACTURER_MODEL_NAME, VR::LO, text(MODEL_NAME));
        put(
            o,
            TAG_PATIENT_NAME,
            VR::PN,
            text(&self.settings.patient_name),
        );
        put(o, TAG_PATIENT_ID, VR::LO, text(&self.settings.patient_id));
        put(o, TAG_PATIENT_BIRTH_DATE, VR::DA, text(""));
        put(o, TAG_PATIENT_SEX, VR::CS, text(&self.settings.patient_sex));
        if self.qc_subject {
            put(o, TAG_QUALITY_CONTROL_SUBJECT, VR::CS, text("YES"));
            put(o, TAG_CONTENT_QUALIFICATION, VR::CS, text("RESEARCH"));
        }
        put(
            o,
            TAG_SOFTWARE_VERSIONS,
            VR::LO,
            strs([
                format!("dicom-browser {}", env!("CARGO_PKG_VERSION")),
                self.model_version.clone(),
            ]),
        );
        put(o, TAG_STUDY_INSTANCE_UID, VR::UI, text(&self.uids.study));
        put(o, TAG_SERIES_INSTANCE_UID, VR::UI, text(series_uid));
        put(o, TAG_STUDY_ID, VR::SH, text("1"));
        put(
            o,
            TAG_SERIES_NUMBER,
            VR::IS,
            text(&series_number.to_string()),
        );
        put(
            o,
            TAG_IMAGE_COMMENTS,
            VR::LT,
            text(&match (&self.name, self.geometric) {
                (Some(name), true) => format!(
                    "Synthetic geometric phantom \"{name}\", recipe {}",
                    self.fingerprint
                ),
                (None, true) => format!("Synthetic geometric phantom, recipe {}", self.fingerprint),
                (Some(name), false) => format!(
                    "Synthetic phantom \"{name}\", seed {}, recipe {}",
                    self.seed, self.fingerprint
                ),
                (None, false) => format!(
                    "Synthetic phantom, seed {}, recipe {}",
                    self.seed, self.fingerprint
                ),
            }),
        );
        obj
    }

    /// Frame of Reference module.
    pub fn put_frame_of_reference(&self, obj: &mut InMemDicomObject) {
        put(
            obj,
            TAG_FRAME_OF_REFERENCE_UID,
            VR::UI,
            text(&self.uids.frame_of_reference),
        );
        put(obj, TAG_POSITION_REFERENCE_INDICATOR, VR::LO, text(""));
    }

    /// Whether ROIs with holes get `CLOSEDPLANAR_XOR` contours.
    pub fn flag_xor_holes(&self) -> bool {
        self.settings.flag_xor_holes
    }

    pub fn date_time(&self) -> (&str, &str) {
        (&self.date, &self.time)
    }
}

/// One rendered phantom as a CT series; [`CtSeries::slice`] builds each
/// instance.
pub(super) struct CtSeries<'a> {
    hu: &'a Volume<i16>,
    header: &'a Header<'a>,
    signed: bool,
    kernel: &'static str,
    windows: Vec<(f64, f64, &'static str)>,
    body_part: Option<&'static str>,
}

impl<'a> CtSeries<'a> {
    pub fn new(hu: &'a Volume<i16>, header: &'a Header<'a>, recipe: &PhantomRecipe) -> Self {
        Self {
            hu,
            header,
            signed: header.settings.signed_pixels,
            kernel: recipe.ct.kernel.name(),
            windows: recipe.window_presets(),
            body_part: recipe.body_part(),
        }
    }

    pub fn len(&self) -> usize {
        self.hu.grid.nz()
    }

    pub fn grid(&self) -> &Grid {
        &self.hu.grid
    }

    /// The slice thickness and geometry, e.g. "5 mm tilt 15°": names the
    /// export grid in the series descriptions of this export.
    pub fn grid_label(&self) -> String {
        format!(
            "{}{}",
            grid_label(&self.hu.grid),
            self.header.settings.geometry_label()
        )
    }

    pub fn series_description(&self) -> String {
        self.header
            .series_description(&format!(" CT {}", self.grid_label()))
    }

    pub fn dirs(&self) -> Vec<String> {
        self.header
            .dirs("CT", &self.series_description(), &self.header.uids.series)
    }

    /// The instance for slice `k` (0 = most inferior).
    pub fn slice(&self, k: usize) -> DefaultDicomObject {
        let g = &self.hu.grid;
        let uids = &self.header.uids;
        let sop_uid = uids.sop(k);
        let ipp = g.voxel_to_world(DVec3::new(0.0, 0.0, k as f64));
        let (row, col, normal) = (g.direction.x_axis, g.direction.y_axis, g.direction.z_axis);
        let signed = self.signed;
        let pixels: Vec<u16> = self
            .hu
            .slice_z(k)
            .iter()
            .map(|&h| {
                if signed {
                    h as u16 // two's complement bit pattern
                } else {
                    (h as i32 + 1024).clamp(0, 4095) as u16
                }
            })
            .collect();

        let mut obj = self.header.base(
            CT_IMAGE_STORAGE,
            &sop_uid,
            "CT",
            &uids.series,
            CT_SERIES_NUMBER,
            &self.series_description(),
        );
        let o = &mut obj;
        self.header.put_frame_of_reference(o);
        let (date, time) = self.header.date_time();
        put(o, TAG_ACQUISITION_DATE, VR::DA, text(date));
        put(o, TAG_ACQUISITION_TIME, VR::TM, text(time));
        put(
            o,
            TAG_IMAGE_TYPE,
            VR::CS,
            strs(["ORIGINAL", "PRIMARY", "AXIAL"].map(String::from)),
        );
        if let Some(part) = self.body_part {
            put(o, TAG_BODY_PART_EXAMINED, VR::CS, text(part));
        }
        put(
            o,
            TAG_SLICE_THICKNESS,
            VR::DS,
            text(&ds(g.slab_thickness_mm)),
        );
        put(o, TAG_KVP, VR::DS, text("120"));
        put(
            o,
            TAG_SPACING_BETWEEN_SLICES,
            VR::DS,
            text(&ds(g.spacing[2])),
        );
        put(o, TAG_DATA_COLLECTION_DIAMETER, VR::DS, text("500"));
        put(
            o,
            TAG_RECONSTRUCTION_DIAMETER,
            VR::DS,
            text(&ds(g.nx() as f64 * g.spacing[0])),
        );
        // Only a sheared stack had its gantry tilted. An orthogonal one
        // (axial or tilted) writes 0: a tilt there would make readers that
        // correct for it shear a stack that is not sheared (§7.4).
        put(
            o,
            TAG_GANTRY_DETECTOR_TILT,
            VR::DS,
            text(&ds(self.header.settings.gantry_tilt())),
        );
        put(o, TAG_TABLE_HEIGHT, VR::DS, text("150"));
        put(o, TAG_ROTATION_DIRECTION, VR::CS, text("CW"));
        put(o, TAG_EXPOSURE_TIME, VR::IS, text("1000"));
        put(o, TAG_XRAY_TUBE_CURRENT, VR::IS, text("300"));
        put(o, TAG_EXPOSURE, VR::IS, text("300"));
        put(o, TAG_CONVOLUTION_KERNEL, VR::SH, text(self.kernel));
        put(o, TAG_PATIENT_POSITION, VR::CS, text("HFS"));
        put(o, TAG_ACQUISITION_NUMBER, VR::IS, text("1"));
        put(o, TAG_INSTANCE_NUMBER, VR::IS, text(&(k + 1).to_string()));

        // Image plane.
        put(
            o,
            TAG_IMAGE_POSITION_PATIENT,
            VR::DS,
            strs(ipp.to_array().map(ds)),
        );
        put(
            o,
            TAG_IMAGE_ORIENTATION_PATIENT,
            VR::DS,
            strs([row.x, row.y, row.z, col.x, col.y, col.z].map(ds)),
        );
        put(o, TAG_SLICE_LOCATION, VR::DS, text(&ds(ipp.dot(normal))));

        // Image pixel and CT image.
        put(o, TAG_SAMPLES_PER_PIXEL, VR::US, PrimitiveValue::from(1u16));
        put(
            o,
            TAG_PHOTOMETRIC_INTERPRETATION,
            VR::CS,
            text("MONOCHROME2"),
        );
        put(o, TAG_ROWS, VR::US, PrimitiveValue::from(g.ny() as u16));
        put(o, TAG_COLUMNS, VR::US, PrimitiveValue::from(g.nx() as u16));
        put(
            o,
            TAG_PIXEL_SPACING,
            VR::DS,
            strs([ds(g.spacing[1]), ds(g.spacing[0])]),
        );
        let (bits_stored, intercept) = if signed {
            (16u16, "0")
        } else {
            (12u16, "-1024")
        };
        put(o, TAG_BITS_ALLOCATED, VR::US, PrimitiveValue::from(16u16));
        put(
            o,
            TAG_BITS_STORED,
            VR::US,
            PrimitiveValue::from(bits_stored),
        );
        put(
            o,
            TAG_HIGH_BIT,
            VR::US,
            PrimitiveValue::from(bits_stored - 1),
        );
        put(
            o,
            TAG_PIXEL_REPRESENTATION,
            VR::US,
            PrimitiveValue::from(u16::from(signed)),
        );
        put(
            o,
            TAG_WINDOW_CENTER,
            VR::DS,
            strs(self.windows.iter().map(|w| ds(w.0))),
        );
        put(
            o,
            TAG_WINDOW_WIDTH,
            VR::DS,
            strs(self.windows.iter().map(|w| ds(w.1))),
        );
        put(o, TAG_RESCALE_INTERCEPT, VR::DS, text(intercept));
        put(o, TAG_RESCALE_SLOPE, VR::DS, text("1"));
        put(o, TAG_RESCALE_TYPE, VR::LO, text("HU"));
        put(
            o,
            TAG_WINDOW_EXPLANATION,
            VR::LO,
            strs(self.windows.iter().map(|w| w.2.to_owned())),
        );
        put(
            o,
            TAG_PIXEL_DATA,
            VR::OW,
            PrimitiveValue::U16(pixels.into()),
        );
        finish(obj, CT_IMAGE_STORAGE, &sop_uid)
    }
}

/// One non-CT object of an export (the SEG, the RT Structure Set, the RT
/// Plan or the RT Dose).
pub(super) struct Extra {
    pub dirs: Vec<String>,
    pub file_name: String,
    pub sop_class: &'static str,
    pub object: DefaultDicomObject,
}

/// Everything one export writes: the CT slices, built one at a time, then
/// the extra objects.
pub(super) struct ExportSet<'a> {
    pub ct: CtSeries<'a>,
    pub extras: Vec<Extra>,
}

impl ExportSet<'_> {
    pub fn len(&self) -> usize {
        self.ct.len() + self.extras.len()
    }

    /// Folder names, file name and object of item `n`.
    fn item(&self, n: usize, ct_dirs: &[String]) -> (Vec<String>, String, DefaultDicomObject) {
        if n < self.ct.len() {
            (ct_dirs.to_vec(), slice_file_name(n), self.ct.slice(n))
        } else {
            let e = &self.extras[n - self.ct.len()];
            (e.dirs.clone(), e.file_name.clone(), e.object.clone())
        }
    }
}

fn slice_file_name(k: usize) -> String {
    format!("CT_{:04}.dcm", k + 1)
}

/// Render the request's recipe and write it to its destination, reporting
/// to the phantom tab. `connection` is the active connection and its address,
/// for [`ExportDestination::ActiveConnection`].
pub(super) fn run_export(
    req: PhantomExportRequest,
    connection: Option<(Arc<dyn DicomBackend>, String)>,
    ctx: egui::Context,
) {
    let PhantomExportRequest {
        recipe,
        settings,
        destination,
        reply,
        cancel,
    } = req;
    let report = |event: ExportEvent| {
        let _ = reply.send(event);
        ctx.request_repaint();
    };
    let progress = |label: &str, fraction: f32| {
        report(ExportEvent::Progress {
            label: label.to_owned(),
            fraction,
        })
    };

    progress("Rendering", 0.0);
    let phantom = recipe.build();
    let (internal, grid) = recipe.grids(&settings, &phantom.bounds());
    let on_render = |f: f32| {
        if cancel.load(Ordering::Relaxed) {
            return std::ops::ControlFlow::Break(());
        }
        progress("Rendering", f * RENDER_SHARE);
        std::ops::ControlFlow::Continue(())
    };
    let out = match CtRenderer::new(recipe.ct.clone()).render(&phantom, &grid, Some(&on_render)) {
        Ok(out) => out,
        Err(RenderError::Cancelled) => return,
        Err(e) => {
            report(ExportEvent::Failed(format!("Rendering failed: {e}")));
            return;
        }
    };

    let header = Header::new(
        &recipe,
        &settings,
        ExportUids::for_export(&recipe, &settings),
        chrono::Local::now().naive_local(),
    );
    let ct = CtSeries::new(&out.hu, &header, &recipe);
    let mut extras = Vec::new();
    let hdss = settings.include_rtstruct && settings.rtstruct_profile == StructureSetProfile::Hdss;
    // The plan references the structure set, and prescribes to targets.
    let rt_dose = settings.include_rt_dose
        && settings.include_rtstruct
        && !rtplan::targets(phantom.structures()).is_empty();
    if settings.include_rt_dose && !rt_dose {
        warn!("[PHANTOM] no RT Plan/Dose: no RT Structure Set or no target");
    }
    // HDSS contours and the dose follow the internal labels, rendered here
    // without HU.
    let internal_masks = if hdss || rt_dose {
        let on_labels = |f: f32| {
            if cancel.load(Ordering::Relaxed) {
                return std::ops::ControlFlow::Break(());
            }
            progress("Internal labels", RENDER_SHARE + f * DERIVE_SHARE);
            std::ops::ControlFlow::Continue(())
        };
        match render_labels(&phantom, &internal, Some(&on_labels)) {
            Ok(labels) => phantom.roi_masks(&labels),
            Err(RenderError::Cancelled) => return,
            Err(e) => {
                report(ExportEvent::Failed(format!("Internal labels failed: {e}")));
                return;
            }
        }
    } else {
        Vec::new()
    };
    if settings.include_seg || settings.include_rtstruct {
        progress("Deriving structures", RENDER_SHARE + DERIVE_SHARE);
        // The SEG and BRTO contours follow the CT.
        let export_masks = (settings.include_seg || !hdss).then(|| phantom.roi_masks(&out.labels));
        if settings.include_seg
            && let Some(masks) = &export_masks
        {
            extras.push(seg::build(&header, &ct, masks, &out.structures));
        }
        if settings.include_rtstruct {
            let built = if hdss {
                rtstruct::build(
                    &header,
                    &ct,
                    &rtstruct::Planes::Internal(&internal),
                    &internal_masks,
                    &phantom,
                )
            } else {
                let masks = export_masks.as_deref().unwrap_or_default();
                rtstruct::build(&header, &ct, &rtstruct::Planes::Ct, masks, &phantom)
            };
            match built {
                Ok(extra) => extras.push(extra),
                Err(e) => {
                    report(ExportEvent::Failed(format!("RT Structure Set: {e}")));
                    return;
                }
            }
        }
    }
    if rt_dose {
        let name = grid_label(&internal);
        extras.push(rtplan::build(&header, phantom.structures(), &name));
        let pixels = rtdose::dose_pixels(phantom.structures(), &internal_masks, &internal);
        extras.push(rtdose::build(&header, &internal, pixels, &name));
    }
    let set = ExportSet { ct, extras };
    let written_from = RENDER_SHARE + DERIVE_SHARE;
    let on_write = |done: usize| {
        let f = written_from + (1.0 - written_from) * done as f32 / set.len() as f32;
        progress("Writing", f);
    };
    let result = match &destination {
        ExportDestination::Folder(root) => write_files(&set, root, &cancel, on_write)
            .map(|files| (files.len(), 0, root.display().to_string())),
        ExportDestination::Zip(path) => {
            write_zip(&set, path, &cancel, on_write).map(|n| (n, 0, path.display().to_string()))
        }
        ExportDestination::ActiveConnection => match &connection {
            Some((be, address)) => store_set(&set, be.as_ref(), &cancel, on_write)
                .map(|(ok, failed)| (ok, failed, address.clone())),
            None => Err("no browser tab is connected".to_owned()),
        },
    };
    match result {
        Ok((written, failed, location)) => {
            info!(
                "[PHANTOM] exported seed {} as study {} ({written} written, {failed} failed) to {location}",
                recipe.seed(),
                header.uids.study
            );
            report(ExportEvent::Done {
                written,
                failed,
                location,
            });
        }
        Err(e) if cancel.load(Ordering::Relaxed) => info!("[PHANTOM] export cancelled: {e}"),
        Err(e) => {
            warn!("[PHANTOM] export failed: {e}");
            report(ExportEvent::Failed(e));
        }
    }
}

/// Write every object under `root` in the store layout. Returns the files
/// written, CT slices first.
fn write_files(
    set: &ExportSet,
    root: &Path,
    cancel: &AtomicBool,
    on_write: impl Fn(usize),
) -> Result<Vec<PathBuf>, String> {
    let ct_dirs = set.ct.dirs();
    let mut written = Vec::with_capacity(set.len());
    for n in 0..set.len() {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".to_owned());
        }
        let (dirs, file_name, object) = set.item(n, &ct_dirs);
        let dir = dirs.iter().fold(root.to_path_buf(), |p, d| p.join(d));
        std::fs::create_dir_all(&dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
        let path = dir.join(file_name);
        write_atomic(&object, &path)?;
        written.push(path);
        on_write(n + 1);
    }
    Ok(written)
}

/// Stage the files in a temp folder in the store layout, then zip them.
fn write_zip(
    set: &ExportSet,
    dest: &Path,
    cancel: &AtomicBool,
    on_write: impl Fn(usize),
) -> Result<usize, String> {
    let stage =
        std::env::temp_dir().join(format!("dicom-browser-phantom-{}", uuid::Uuid::new_v4()));
    let result = write_files(set, &stage, cancel, on_write).and_then(|files| {
        let entries: Vec<ZipEntry> = files
            .iter()
            .map(|path| ZipEntry {
                archive_path: path
                    .strip_prefix(&stage)
                    .unwrap_or(path)
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/"),
                source: path.clone(),
            })
            .collect();
        let n = entries.len();
        let (tx, rx) = std::sync::mpsc::channel();
        run_zip(entries, dest.to_owned(), tx, || {});
        // `run_zip` is synchronous: every message is waiting.
        while let Ok(msg) = rx.try_recv() {
            if let ZipResult::Error(e) = msg {
                return Err(format!("writing {}: {e}", dest.display()));
            }
        }
        Ok(n)
    });
    let _ = std::fs::remove_dir_all(&stage);
    result
}

/// Store every object into `backend`: the CT in shards of the backend's
/// preferred size (one association per shard on DIMSE), then each extra
/// object on its own (a shard holds one SOP class). Returns
/// `(stored, failed)`.
fn store_set(
    set: &ExportSet,
    backend: &dyn DicomBackend,
    cancel: &AtomicBool,
    on_write: impl Fn(usize),
) -> Result<(usize, usize), String> {
    let chunk = backend.store_chunk_size().max(1);
    let n_ct = set.ct.len();
    // (first item, end, SOP class) per shard.
    let mut shards: Vec<(usize, usize, &str)> = (0..n_ct)
        .step_by(chunk)
        .map(|start| (start, (start + chunk).min(n_ct), CT_IMAGE_STORAGE))
        .collect();
    for (i, e) in set.extras.iter().enumerate() {
        shards.push((n_ct + i, n_ct + i + 1, e.sop_class));
    }

    let ct_dirs = Vec::new();
    let (mut stored, mut failed) = (0usize, 0usize);
    let mut first_error: Option<String> = None;
    for (start, end, sop_class) in shards {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".to_owned());
        }
        let mut items = (start..end).map(|n| StoreItem {
            number: (n + 1).to_string(),
            object: Ok(set.item(n, &ct_dirs).2),
        });
        let mut reported = 0usize;
        let result = backend.store_shard(
            sop_class,
            &[EXPLICIT_VR_LE.to_owned()],
            &mut items,
            &mut |o: StoreOutcome| {
                reported += 1;
                match o.error {
                    None => stored += 1,
                    Some(e) => {
                        failed += 1;
                        first_error.get_or_insert(e);
                    }
                }
                on_write(start + reported);
            },
        );
        if let Err(e) = result {
            let e = match e {
                StoreShardError::Retryable(e) | StoreShardError::Fatal(BackendError(e)) => e,
            };
            failed += end - start - reported;
            first_error.get_or_insert(e);
        }
    }
    if stored == 0 && failed > 0 {
        return Err(first_error.unwrap_or_else(|| "store failed".to_owned()));
    }
    Ok((stored, failed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::filesystem::FilesystemBackend;
    use crate::backend::watch::WatchableRoot;
    use crate::config::FileSystemConfig;
    use crate::model::SliceOrigin;
    use phantom::glam::DMat3;
    use phantom::{CtOutput, CtParams, Grid, Phantom, PhantomParams, roi_masks};

    fn render(grid_of: impl Fn(&Phantom) -> Grid) -> (PhantomRecipe, CtOutput) {
        let recipe = PhantomRecipe::from_seed(3);
        let phantom = recipe.build();
        let out = CtRenderer::new(CtParams::default())
            .render(&phantom, &grid_of(&phantom), None)
            .unwrap();
        (recipe, out)
    }

    fn coarse(a: &Phantom) -> Grid {
        Grid::iso(&a.bounds(), 4.0)
    }

    fn settings() -> PhantomExportSettings {
        PhantomExportSettings {
            deterministic_uids: true,
            ..PhantomExportSettings::for_seed(3)
        }
    }

    fn now() -> chrono::NaiveDateTime {
        chrono::NaiveDate::from_ymd_opt(2026, 10, 15)
            .unwrap()
            .and_hms_opt(9, 30, 0)
            .unwrap()
    }

    /// Store every slice except `skip` into a fresh folder connection, index
    /// it, and load the series back the way the viewer does.
    fn round_trip(
        out: &CtOutput,
        recipe: &PhantomRecipe,
        settings: &PhantomExportSettings,
        skip: Option<usize>,
    ) -> crate::model::ImageVolume {
        let dir = std::env::temp_dir().join(format!("dcmb-phantom-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let be = FilesystemBackend::new(
            FileSystemConfig {
                name: None,
                address: dir.to_string_lossy().into_owned(),
                query_on_connect: true,
                default_query: None,
                send_only: false,
                store_layout: StoreLayout::PatientStudySeries,
                watch: crate::config::WatchMode::default(),
            },
            dir.join("cache.db"),
        );
        let header = Header::new(
            recipe,
            settings,
            ExportUids::for_export(recipe, settings),
            now(),
        );
        let series = CtSeries::new(&out.hu, &header, recipe);
        for k in (0..series.len()).filter(|k| Some(*k) != skip) {
            be.store_instance_object(&series.slice(k)).unwrap();
        }
        be.sync_paths(std::slice::from_ref(&dir)).unwrap();
        let be: Arc<dyn DicomBackend> = Arc::new(be);
        let (_, volume, window) = super::super::seg_worker::load_series_volume(
            &be,
            &header.uids.study,
            &header.uids.series,
        )
        .expect("series loads");
        let (c, w, _) = recipe.window_presets()[0];
        assert_eq!(window, Some((c, w)));
        let _ = std::fs::remove_dir_all(&dir);
        volume
    }

    fn assert_same_geometry(v: &crate::model::ImageVolume, g: &Grid) {
        let o = g.origin.as_vec3().to_array();
        for i in 0..3 {
            assert!(
                (v.origin[i] - o[i]).abs() < 1e-3,
                "origin {:?} vs {o:?}",
                v.origin
            );
        }
        let (dz, dy, dx) = v.geometry.uniform_spacing().expect("uniform stack");
        assert!((dz as f64 - g.spacing[2]).abs() < 1e-4, "dz {dz}");
        assert!((dy as f64 - g.spacing[1]).abs() < 1e-4, "dy {dy}");
        assert!((dx as f64 - g.spacing[0]).abs() < 1e-4, "dx {dx}");
        let iop = v.iop.unwrap();
        let d = g.direction;
        let want = [
            d.x_axis.x, d.x_axis.y, d.x_axis.z, d.y_axis.x, d.y_axis.y, d.y_axis.z,
        ];
        for i in 0..6 {
            assert!((iop[i] as f64 - want[i]).abs() < 1e-5, "iop {iop:?}");
        }
    }

    #[test]
    fn exported_series_loads_back_identically() {
        for signed in [false, true] {
            let (recipe, out) = render(coarse);
            let settings = PhantomExportSettings {
                signed_pixels: signed,
                ..settings()
            };
            let v = round_trip(&out, &recipe, &settings, None);
            let g = &out.hu.grid;
            assert_eq!(v.data.dim(), (g.nz(), g.ny(), g.nx()));
            assert_same_geometry(&v, g);
            assert!(v.slice_source.is_none(), "complete stack");
            for k in 0..g.nz() {
                for j in 0..g.ny() {
                    for i in 0..g.nx() {
                        assert_eq!(
                            v.data[[k, j, i]],
                            out.hu.get(i, j, k) as f32,
                            "signed {signed}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_missing_slice_leaves_a_gap_not_a_shift() {
        let (recipe, out) = render(coarse);
        let g = &out.hu.grid;
        let gap = g.nz() / 2;
        let v = round_trip(&out, &recipe, &settings(), Some(gap));
        assert_eq!(v.data.dim().0, g.nz(), "the lattice keeps the gap");
        let source = v.slice_source.as_ref().expect("gap recorded");
        assert!(!matches!(source[gap], SliceOrigin::Instance(_)));
        // Every slice that was exported is where it belongs.
        for k in (0..g.nz()).filter(|k| *k != gap) {
            assert_eq!(v.data[[k, 7, 9]], out.hu.get(9, 7, k) as f32, "slice {k}");
        }
    }

    #[test]
    fn an_oblique_series_keeps_its_geometry() {
        let (recipe, out) = render(|a| {
            let b = a.bounds();
            let c = (b.min + b.max).as_dvec3() / 2.0;
            let rot = DMat3::from_rotation_x(0.25);
            let dims = [48u32, 56, 40];
            let spacing = [4.0, 4.0, 5.0];
            let half = phantom::glam::DVec3::new(
                (dims[0] - 1) as f64 * spacing[0],
                (dims[1] - 1) as f64 * spacing[1],
                (dims[2] - 1) as f64 * spacing[2],
            ) / 2.0;
            Grid {
                dims,
                spacing,
                origin: c - rot * half,
                direction: rot,
                slab_thickness_mm: 5.0,
                shear: [0.0; 2],
            }
        });
        let v = round_trip(&out, &recipe, &settings(), None);
        assert_same_geometry(&v, &out.hu.grid);
        assert_eq!(v.data[[20, 30, 24]], out.hu.get(24, 30, 20) as f32);
    }

    #[test]
    fn headers_are_scanner_like_and_marked_synthetic() {
        let (recipe, out) = render(coarse);
        let settings = settings();
        let header = Header::new(
            &recipe,
            &settings,
            ExportUids::for_export(&recipe, &settings),
            now(),
        );
        let obj = CtSeries::new(&out.hu, &header, &recipe).slice(0);
        let text = |tag: Tag| {
            obj.element(tag)
                .unwrap()
                .to_str()
                .unwrap()
                .trim()
                .to_owned()
        };
        assert_eq!(text(TAG_SYNTHETIC_DATA), "YES");
        assert_eq!(text(TAG_IMAGE_TYPE), "ORIGINAL\\PRIMARY\\AXIAL");
        assert_eq!(text(TAG_MANUFACTURER), "IHERO");
        assert_eq!(text(TAG_PATIENT_NAME), "PHANTOM^SEED_3");
        assert_eq!(text(TAG_PATIENT_ID), "PH-3");
        assert_eq!(text(TAG_CONVOLUTION_KERNEL), "STANDARD");
        assert_eq!(text(TAG_PATIENT_POSITION), "HFS");
        assert_eq!(text(TAG_RESCALE_INTERCEPT), "-1024");
        assert_eq!(text(TAG_STUDY_DATE), "20261015");
        assert!(text(TAG_SOP_INSTANCE_UID).starts_with("2.25."));
        assert!(text(TAG_SOP_INSTANCE_UID).len() <= 64);
    }

    /// A name goes into the study and series descriptions and the image
    /// comments; it changes no UID. Without one the texts are the seed's.
    #[test]
    fn the_recipe_name_describes_the_export() {
        let (recipe, out) = render(coarse);
        let settings = settings();
        let named = PhantomRecipe {
            name: "Mets test".to_owned(),
            ..recipe.clone()
        };
        let texts = |recipe: &PhantomRecipe| {
            let (header, masks) = derived(&out, recipe, &settings);
            let ct = CtSeries::new(&out.hu, &header, recipe);
            let slice = ct.slice(0);
            let seg = seg::build(&header, &ct, &masks, &out.structures).object;
            let rts = rtstruct::build(&header, &ct, &rtstruct::Planes::Ct, &masks, &recipe.build())
                .unwrap()
                .object;
            let text = |obj: &DefaultDicomObject, tag: Tag| {
                obj.element(tag)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .trim()
                    .to_owned()
            };
            (
                text(&slice, TAG_STUDY_DESCRIPTION),
                text(&slice, TAG_SERIES_DESCRIPTION),
                text(&seg, TAG_SERIES_DESCRIPTION),
                text(&rts, TAG_SERIES_DESCRIPTION),
                text(&slice, TAG_IMAGE_COMMENTS),
                text(&slice, TAG_SOP_INSTANCE_UID),
            )
        };
        let a = texts(&recipe);
        assert_eq!(a.0, "Phantom head CT");
        assert_eq!(a.1, "Phantom seed 3 CT 4 mm");
        assert_eq!(a.2, "Phantom seed 3 SEG 4 mm");
        assert_eq!(a.3, "Phantom seed 3 RTSS BRTO 4 mm");
        let b = texts(&named);
        assert_eq!(b.0, "Mets test");
        assert_eq!(b.1, "Mets test CT 4 mm");
        assert_eq!(b.2, "Mets test SEG 4 mm");
        assert_eq!(b.3, "Mets test RTSS BRTO 4 mm");
        // A long name gives way to the suffix.
        let long = PhantomRecipe {
            name: "x".repeat(70),
            ..recipe.clone()
        };
        let c = texts(&long);
        assert_eq!(c.3.chars().count(), crate::model::phantom::MAX_NAME_CHARS);
        assert!(c.3.ends_with("x RTSS BRTO 4 mm"), "{}", c.3);
        assert!(
            b.4.starts_with("Synthetic phantom \"Mets test\", seed 3"),
            "{}",
            b.4
        );
        assert_eq!(a.5, b.5, "renaming keeps the deterministic UIDs");
    }

    /// Header, CT series and ROI masks of a 4 mm render.
    fn derived<'a>(
        out: &CtOutput,
        recipe: &PhantomRecipe,
        settings: &'a PhantomExportSettings,
    ) -> (Header<'a>, Vec<phantom::RoiMask>) {
        let header = Header::new(
            recipe,
            settings,
            ExportUids::for_export(recipe, settings),
            now(),
        );
        (header, roi_masks(&out.labels, &out.structures))
    }

    /// Through a file and back, as an archive would hand it over.
    fn reread(obj: &DefaultDicomObject) -> DefaultDicomObject {
        let path = std::env::temp_dir().join(format!("dcmb-phantom-{}.dcm", uuid::Uuid::new_v4()));
        obj.write_to_file(&path).unwrap();
        let back = dicom_object::open_file(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        back
    }

    fn mask_at(m: &phantom::RoiMask, i: i64, j: i64, k: i64) -> bool {
        let (i, j, k) = (
            i - m.min[0] as i64,
            j - m.min[1] as i64,
            k - m.min[2] as i64,
        );
        let [w, h, d] = m.dims.map(|v| v as i64);
        (0..w).contains(&i)
            && (0..h).contains(&j)
            && (0..d).contains(&k)
            && m.occupancy[((k * h + j) * w + i) as usize]
    }

    /// Back to pixel coordinates of `g`, per plane: every voxel in and around
    /// the mask lies inside the structure's contours on its plane (even-odd)
    /// exactly when it is in the ROI.
    fn assert_contours_match(
        s: &crate::model::structures::Structure3D,
        m: &phantom::RoiMask,
        g: &Grid,
    ) {
        use phantom::contour::{Loop, inside};

        let cg = s.contour_geometry().expect("contours");
        let mut per_slice: std::collections::BTreeMap<i64, Vec<Loop>> = Default::default();
        for c in &cg.contours {
            let pts: Vec<DVec3> = c
                .iter()
                .map(|p| g.world_to_voxel(DVec3::new(p[0] as f64, p[1] as f64, p[2] as f64)))
                .collect();
            let k = pts[0].z.round() as i64;
            assert!(pts.iter().all(|p| (p.z - k as f64).abs() < 1e-3), "planar");
            per_slice
                .entry(k)
                .or_default()
                .push(pts.iter().map(|p| [p.x, p.y]).collect());
        }
        for k in m.min[2] as i64..(m.min[2] + m.dims[2]) as i64 {
            let loops = per_slice.get(&k).map(Vec::as_slice).unwrap_or(&[]);
            for j in m.min[1] as i64 - 1..=(m.min[1] + m.dims[1]) as i64 {
                for i in m.min[0] as i64 - 1..=(m.min[0] + m.dims[0]) as i64 {
                    assert_eq!(
                        inside(loops, i as f64, j as f64),
                        mask_at(m, i, j, k),
                        "{} voxel {i},{j},{k}",
                        s.name
                    );
                }
            }
        }
    }

    #[test]
    fn seg_round_trips_through_the_viewer_parser() {
        use crate::model::structures::{StructureGeometry, StructureSource};

        let (recipe, out) = render(coarse);
        let settings = settings();
        let (header, masks) = derived(&out, &recipe, &settings);
        let ct = CtSeries::new(&out.hu, &header, &recipe);
        let seg = reread(&seg::build(&header, &ct, &masks, &out.structures).object);

        let parsed = super::super::seg_worker::parse_seg_instance(&seg).unwrap();
        assert_eq!(parsed.source_series_uids[0].series_uid, header.uids.series);
        let segments = super::super::seg_worker::materialize_segments(
            parsed.segments,
            [0.0; 3],
            &StructureSource::default(),
        );
        assert_eq!(segments.len(), masks.len());
        let g = &out.hu.grid;
        for (s, m) in segments.iter().zip(&masks) {
            let info = &out.structures[m.id as usize - 1];
            assert_eq!(s.name, info.name);
            let [r, gr, b] = info.color;
            let c = s.color;
            for (x, y) in [(c.r(), r), (c.g(), gr), (c.b(), b)] {
                assert!(
                    x.abs_diff(y) <= 2,
                    "{}: colour {c:?} vs {:?}",
                    s.name,
                    info.color
                );
            }
            let StructureGeometry::VoxelMask(sm) = &s.geometry else {
                panic!("voxel mask expected")
            };
            let (dz, dy, dx) = sm.spacing;
            let (nz, ny, nx) = sm.dims;
            let mut n = 0;
            for z in 0..nz {
                for y in 0..ny {
                    for x in 0..nx {
                        if !sm.at(z, y, x) {
                            continue;
                        }
                        n += 1;
                        let p = DVec3::new(
                            (sm.origin_mm[0] + x as f32 * dx) as f64,
                            (sm.origin_mm[1] + y as f32 * dy) as f64,
                            (sm.origin_mm[2] + z as f32 * dz) as f64,
                        );
                        let v = g.world_to_voxel(p).round();
                        assert!(
                            mask_at(m, v.x as i64, v.y as i64, v.z as i64),
                            "{}: voxel {v} not in the ROI",
                            s.name
                        );
                    }
                }
            }
            assert_eq!(n, m.voxel_count(), "{}", s.name);
        }
    }

    /// SHA-256 of `obj` as written to a file.
    fn file_hash(obj: &DefaultDicomObject) -> String {
        let path = std::env::temp_dir().join(format!("dcmb-phantom-{}.dcm", uuid::Uuid::new_v4()));
        obj.write_to_file(&path).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        hex::encode(Sha256::digest(&bytes))
    }

    /// Plan-75 §3.3: the SEG writer is shared with the RTSTRUCT → SEG
    /// conversion; the phantom's SEG stays byte for byte what it was before
    /// the split (fixed recipe, deterministic UIDs, fixed date).
    #[test]
    fn phantom_seg_is_unchanged_by_the_writer_split() {
        let (recipe, out) = render(coarse);
        let settings = settings();
        let (header, masks) = derived(&out, &recipe, &settings);
        let ct = CtSeries::new(&out.hu, &header, &recipe);
        let mut seg = seg::build(&header, &ct, &masks, &out.structures).object;
        pin_software_version(&mut seg);
        assert_eq!(file_hash(&seg), GOLDEN_SEG_SHA256);
    }

    /// Software Versions (0018,1020) names the crate version, which changes
    /// with every release; the golden hash was taken at 26.11.0. Pinning it
    /// keeps the test about the writer, not the version number.
    fn pin_software_version(obj: &mut DefaultDicomObject) {
        let mut versions: Vec<String> = obj
            .element(TAG_SOFTWARE_VERSIONS)
            .expect("the SEG names its software versions")
            .to_multi_str()
            .expect("LO values")
            .to_vec();
        assert!(versions[0].starts_with("dicom-browser "), "{versions:?}");
        versions[0] = "dicom-browser 26.11.0".to_owned();
        put(obj, TAG_SOFTWARE_VERSIONS, VR::LO, strs(versions));
    }

    const GOLDEN_SEG_SHA256: &str =
        "08cfe3e5341d80bca96a53fe345bd9d6cd4e1f2739d9a8656550330e5446a9c3";

    #[test]
    fn rtstruct_round_trips_through_the_viewer_parser() {
        use crate::model::structures::ContourGeometricType;

        let (recipe, out) = render(coarse);
        let settings = settings();
        let (header, masks) = derived(&out, &recipe, &settings);
        let ct = CtSeries::new(&out.hu, &header, &recipe);
        let rts = reread(
            &rtstruct::build(&header, &ct, &rtstruct::Planes::Ct, &masks, &recipe.build())
                .unwrap()
                .object,
        );

        let structures = super::super::rtstruct_worker::structures_from_rtstruct_standalone(&rts);
        assert_eq!(structures.len(), masks.len());
        let g = &out.hu.grid;
        for (s, m) in structures.iter().zip(&masks) {
            let info = &out.structures[m.id as usize - 1];
            assert_eq!(s.name, info.name);
            assert_eq!(s.roi_number, Some(info.id as i32));
            let [r, gr, b] = info.color;
            assert_eq!(s.color, egui::Color32::from_rgb(r, gr, b));
            assert_eq!(
                s.interpreted_type,
                crate::model::phantom::interpreted_type(info)
            );

            let cg = s.contour_geometry().expect("contours");
            assert_contours_match(s, m, g);

            // Default: plain CLOSED_PLANAR everywhere, holes included.
            assert!(
                cg.contour_sampling
                    .iter()
                    .all(|c| c.geometric_type == ContourGeometricType::ClosedPlanar),
                "{}: unflagged by default",
                s.name
            );
        }
    }

    /// Every RT ROI Observation names its ROI in codes: a category, an
    /// identification code, and a laterality modifier on paired structures.
    #[test]
    fn rtstruct_rois_carry_their_codes() {
        let (recipe, out) = render(coarse);
        let settings = settings();
        let (header, masks) = derived(&out, &recipe, &settings);
        let ct = CtSeries::new(&out.hu, &header, &recipe);
        let rts = reread(
            &rtstruct::build(&header, &ct, &rtstruct::Planes::Ct, &masks, &recipe.build())
                .unwrap()
                .object,
        );

        let one = |item: &InMemDicomObject, tag: Tag| {
            let items = item.element(tag).unwrap().items().unwrap();
            assert_eq!(items.len(), 1, "{tag}");
            items[0].clone()
        };
        let value = |item: &InMemDicomObject, tag: Tag| {
            item.element(tag)
                .unwrap()
                .to_str()
                .unwrap()
                .trim()
                .to_owned()
        };
        let mut seen = std::collections::HashMap::new();
        let observations = rts.element(Tag(0x3006, 0x0080)).unwrap().items().unwrap();
        assert_eq!(observations.len(), masks.len());
        for o in observations {
            let roi: u16 = value(o, Tag(0x3006, 0x0084)).parse().unwrap();
            let key = out.structures[roi as usize - 1].key.clone();
            let category = one(o, Tag(0x0062, 0x0003));
            let id = one(o, Tag(0x3006, 0x0086));
            let side = id
                .element(Tag(0x0062, 0x0011))
                .ok()
                .map(|_| value(&one(&id, Tag(0x0062, 0x0011)), TAG_CODE_VALUE));
            seen.insert(
                key,
                (
                    value(&category, TAG_CODE_VALUE),
                    value(&id, TAG_CODING_SCHEME_DESIGNATOR),
                    value(&id, TAG_CODE_VALUE),
                    side,
                ),
            );
        }
        let s = |v: &str| v.to_owned();
        assert_eq!(seen["external"], (s("130047"), s("DCM"), s("130067"), None));
        assert_eq!(
            seen["brainstem"],
            (s("123037004"), s("SCT"), s("15926001"), None)
        );
        assert_eq!(
            seen["eye_l"],
            (s("123037004"), s("SCT"), s("81745001"), Some(s("7771000")))
        );
        assert_eq!(
            seen["eye_r"],
            (s("123037004"), s("SCT"), s("81745001"), Some(s("24028007")))
        );
    }

    /// Metastases export as targets (plan-60 §5.3): `GTVn` ROIs typed GTV,
    /// coded as RT Target / GTV with that therapeutic role in the RT
    /// Structure Set and as a secondary neoplasm in the SEG; the oedema is
    /// an organ-typed ROI coded as oedema.
    #[test]
    fn lesions_export_as_targets() {
        use phantom::anatomy::{Metastases, Metastasis, MetastasisMode};

        let mut recipe = PhantomRecipe::from_seed(3);
        recipe.cranial_mut().unwrap().metastases = Metastases {
            mode: MetastasisMode::Defined,
            defined: vec![
                Metastasis {
                    center_mm: [30.0, -30.0, 30.0],
                    diameter_mm: 22.0,
                    hemorrhagic: false,
                    edema_mm: Some(10.0),
                },
                Metastasis {
                    center_mm: [-35.0, 20.0, 35.0],
                    diameter_mm: 14.0,
                    hemorrhagic: true,
                    edema_mm: Some(8.0),
                },
            ],
            ..Metastases::default()
        };
        let anatomy = recipe.build();
        assert!(anatomy.warnings().is_empty(), "{:?}", anatomy.warnings());
        let out = CtRenderer::new(CtParams::default())
            .render(&anatomy, &Grid::iso(&anatomy.bounds(), 2.0), None)
            .unwrap();
        let settings = settings();
        let (header, masks) = derived(&out, &recipe, &settings);
        let ct = CtSeries::new(&out.hu, &header, &recipe);
        let value = |item: &InMemDicomObject, tag: Tag| {
            item.element(tag)
                .unwrap()
                .to_str()
                .unwrap()
                .trim()
                .to_owned()
        };
        let code_of = |item: &InMemDicomObject, tag: Tag| {
            let items = item.element(tag).unwrap().items().unwrap();
            assert_eq!(items.len(), 1, "{tag}");
            (
                value(&items[0], TAG_CODING_SCHEME_DESIGNATOR),
                value(&items[0], TAG_CODE_VALUE),
            )
        };
        let c = |scheme: &str, v: &str| (scheme.to_owned(), v.to_owned());

        // RT Structure Set.
        let rts = reread(
            &rtstruct::build(&header, &ct, &rtstruct::Planes::Ct, &masks, &anatomy)
                .unwrap()
                .object,
        );
        let structures = super::super::rtstruct_worker::structures_from_rtstruct_standalone(&rts);
        for name in ["GTV1", "GTV2"] {
            let s = structures.iter().find(|s| s.name == name).expect(name);
            assert_eq!(s.interpreted_type, "GTV", "{name}");
        }
        let edema = structures.iter().find(|s| s.name == "Edema").unwrap();
        assert_eq!(edema.interpreted_type, "ORGAN");
        let observations = rts.element(Tag(0x3006, 0x0080)).unwrap().items().unwrap();
        let mut targets = 0;
        for o in observations {
            let roi: u16 = value(o, Tag(0x3006, 0x0084)).parse().unwrap();
            let info = &out.structures[roi as usize - 1];
            if info.target {
                targets += 1;
                assert_eq!(value(o, Tag(0x3006, 0x00A4)), "GTV");
                // A plan prescribes 1 Gy to each (plan-61 §7.5).
                assert_eq!(crate::model::phantom::target_dose_gy(info), Some(1.0));
                assert_eq!(code_of(o, Tag(0x0062, 0x0003)), c("DCM", "130041"));
                assert_eq!(code_of(o, Tag(0x3006, 0x0086)), c("SCT", "228791009"));
                assert_eq!(code_of(o, Tag(0x3010, 0x0064)), c("DCM", "130041"));
                assert_eq!(code_of(o, Tag(0x3010, 0x0065)), c("SCT", "228791009"));
            } else {
                assert!(o.element(Tag(0x3010, 0x0064)).is_err(), "{}", info.key);
                assert_eq!(crate::model::phantom::target_dose_gy(info), None);
                if info.key == "edema" {
                    assert_eq!(value(o, Tag(0x3006, 0x00A4)), "ORGAN");
                    assert_eq!(code_of(o, Tag(0x0062, 0x0003)), c("SCT", "49755003"));
                    assert_eq!(code_of(o, Tag(0x3006, 0x0086)), c("SCT", "79654002"));
                }
            }
        }
        assert_eq!(targets, 2);

        // SEG.
        let seg = reread(&seg::build(&header, &ct, &masks, &out.structures).object);
        let segments = seg.element(Tag(0x0062, 0x0002)).unwrap().items().unwrap();
        let by_label = |label: &str| {
            segments
                .iter()
                .find(|s| value(s, Tag(0x0062, 0x0005)) == label)
                .unwrap_or_else(|| panic!("no segment {label}"))
        };
        for label in ["GTV1", "GTV2"] {
            let s = by_label(label);
            assert_eq!(code_of(s, Tag(0x0062, 0x0003)), c("SCT", "49755003"));
            assert_eq!(code_of(s, Tag(0x0062, 0x000F)), c("SCT", "14799000"));
        }
        let s = by_label("Edema");
        assert_eq!(code_of(s, Tag(0x0062, 0x000F)), c("SCT", "79654002"));
    }

    /// How long deriving SEG and RTSTRUCT takes on a full-size head CT.
    /// `cargo test --release -- --ignored head_ct_structures_timing --nocapture`
    #[test]
    #[ignore]
    fn head_ct_structures_timing() {
        let t = std::time::Instant::now();
        use crate::model::phantom::{ExportGrid, GridPreset};
        let (recipe, out) = render(|a| {
            let b = a.bounds();
            let layout = PhantomRecipe::default().grid_layout();
            ExportGrid::Ct0625.grid(&GridPreset::Preview.grid(&b, layout), &b, layout, None)
        });
        println!("render {:.2} s", t.elapsed().as_secs_f64());
        let settings = settings();
        let t = std::time::Instant::now();
        let (header, masks) = derived(&out, &recipe, &settings);
        let ct = CtSeries::new(&out.hu, &header, &recipe);
        let t_masks = t.elapsed();
        let seg = seg::build(&header, &ct, &masks, &out.structures);
        let t_seg = t.elapsed();
        let rts =
            rtstruct::build(&header, &ct, &rtstruct::Planes::Ct, &masks, &recipe.build()).unwrap();
        let t_rts = t.elapsed();
        let size = |o: &DefaultDicomObject| {
            let mut v = Vec::new();
            o.write_all(&mut v).unwrap();
            v.len() as f64 / 1e6
        };
        println!(
            "grid {:?}: masks {:.2} s, SEG {:.2} s ({:.1} MB), RTSTRUCT {:.2} s ({:.1} MB)",
            out.hu.grid.dims,
            t_masks.as_secs_f64(),
            (t_seg - t_masks).as_secs_f64(),
            size(&seg.object),
            (t_rts - t_seg).as_secs_f64(),
            size(&rts.object),
        );
    }

    /// Plan-58 §7.4: the RT Structure Set names the CT series it was
    /// contoured on in its Source Series Information Sequence.
    #[test]
    fn rtstruct_source_series_matches_the_ct() {
        let (recipe, out) = render(coarse);
        let settings = settings();
        let (header, masks) = derived(&out, &recipe, &settings);
        let ct = CtSeries::new(&out.hu, &header, &recipe);
        let slice = ct.slice(0);
        let rts = reread(
            &rtstruct::build(&header, &ct, &rtstruct::Planes::Ct, &masks, &recipe.build())
                .unwrap()
                .object,
        );
        let items = rts.element(Tag(0x3006, 0x004C)).unwrap().items().unwrap();
        assert_eq!(items.len(), 1);
        for tag in [
            TAG_MODALITY,
            TAG_SERIES_DATE,
            TAG_SERIES_TIME,
            TAG_SERIES_DESCRIPTION,
            TAG_SERIES_NUMBER,
            TAG_SERIES_INSTANCE_UID,
        ] {
            let of = |obj: &InMemDicomObject| {
                obj.element(tag)
                    .unwrap_or_else(|_| panic!("{tag} missing"))
                    .to_str()
                    .unwrap()
                    .trim()
                    .to_owned()
            };
            let v = of(&items[0]);
            assert!(!v.is_empty(), "{tag}");
            assert_eq!(v, of(&slice), "{tag}");
        }
    }

    /// Plan-58 §7.4 (HDSS): a coarse CT (10 mm slices) carries contours on
    /// the 2 mm internal planes, five per CT slice. They are traced from
    /// `render_labels`, described by ROI-level Source Pixel Planes, and carry
    /// no image references; every CT slice centre is a contour plane.
    #[test]
    fn hdss_contours_lie_on_the_internal_planes() {
        let recipe = PhantomRecipe::from_seed(3);
        let anatomy = recipe.build();
        let bounds = anatomy.bounds();
        let internal = Grid::iso(&bounds, 2.0);
        let mut ct_grid = Grid::iso(&bounds, 4.0);
        ct_grid.origin.z = internal.origin.z;
        ct_grid.spacing[2] = 10.0;
        ct_grid.slab_thickness_mm = 10.0;
        let height = (internal.nz() - 1) as f64 * internal.spacing[2];
        ct_grid.dims[2] = (height / 10.0).ceil() as u32 + 1;
        let out = CtRenderer::new(CtParams::default())
            .render(&anatomy, &ct_grid, None)
            .unwrap();
        let settings = settings();
        let (header, _) = derived(&out, &recipe, &settings);
        let ct = CtSeries::new(&out.hu, &header, &recipe);
        let labels = phantom::render_labels(&anatomy, &internal, None).unwrap();
        let masks = roi_masks(&labels, &out.structures);
        let rts = reread(
            &rtstruct::build(
                &header,
                &ct,
                &rtstruct::Planes::Internal(&internal),
                &masks,
                &anatomy,
            )
            .unwrap()
            .object,
        );

        // Encoding: SPPC per ROI, no image reference on any contour, every
        // CT image still referenced at the top, Source Series Information.
        let sppc_tag = Tag(0x3006, 0x004A);
        let roi_contours = rts.element(Tag(0x3006, 0x0039)).unwrap().items().unwrap();
        let num = |item: &InMemDicomObject, tag: Tag| -> Vec<f64> {
            let v = item.element(tag).unwrap().to_str().unwrap();
            v.split('\\').map(|s| s.trim().parse().unwrap()).collect()
        };
        for item in roi_contours {
            let sppc = item.element(sppc_tag).unwrap().items().unwrap();
            assert_eq!(sppc.len(), 1);
            let p = &sppc[0];
            assert_eq!(num(p, TAG_PIXEL_SPACING), [2.0, 2.0]);
            assert_eq!(num(p, TAG_SPACING_BETWEEN_SLICES), [2.0]);
            assert_eq!(
                num(p, TAG_IMAGE_ORIENTATION_PATIENT),
                [1.0, 0.0, 0.0, 0.0, 1.0, 0.0]
            );
            let ipp = num(p, TAG_IMAGE_POSITION_PATIENT);
            assert!((DVec3::from_slice(&ipp) - internal.origin).length() < 1e-6);
            assert_eq!(num(p, Tag(0x0028, 0x0008)), [internal.nz() as f64]);
            assert_eq!(num(p, TAG_ROWS), [internal.ny() as f64]);
            assert_eq!(num(p, TAG_COLUMNS), [internal.nx() as f64]);
            if let Ok(contours) = item.element(Tag(0x3006, 0x0040)) {
                for c in contours.items().unwrap() {
                    assert!(c.element(Tag(0x3006, 0x0016)).is_err(), "image reference");
                }
            }
        }
        let parsed = super::super::rtstruct_worker::parse_rtstruct(&rts);
        assert_eq!(parsed.referenced_images.len(), ct.len());
        assert!(rts.element(Tag(0x3006, 0x004C)).is_ok());
        assert!(
            rts.element(TAG_SERIES_DESCRIPTION)
                .unwrap()
                .to_str()
                .unwrap()
                .ends_with("RTSS HDSS 2 mm")
        );

        // Geometry: through the viewer's parser, on the internal grid.
        let structures = super::super::rtstruct_worker::structures_from_rtstruct_standalone(&rts);
        assert_eq!(structures.len(), masks.len());
        for (s, m) in structures.iter().zip(&masks) {
            assert_eq!(s.name, out.structures[m.id as usize - 1].name);
            assert_contours_match(s, m, &internal);
        }

        // Five contour planes per CT slice, and each CT slice centre is one.
        let external = structures.iter().find(|s| s.name == "External").unwrap();
        let planes: std::collections::BTreeSet<i64> = external
            .contour_geometry()
            .unwrap()
            .contours
            .iter()
            .map(|c| {
                internal
                    .world_to_voxel(DVec3::new(0.0, 0.0, c[0][2] as f64))
                    .z
                    .round() as i64
            })
            .collect();
        let ct_body_slices: Vec<usize> = (0..ct.len())
            .filter(|k| out.labels.slice_z(*k).iter().any(|l| *l != 0))
            .collect();
        assert!(
            planes.len() >= 5 * (ct_body_slices.len() - 1),
            "{} planes",
            planes.len()
        );
        for k in ct_body_slices {
            let z = ct_grid.voxel_to_world(DVec3::new(0.0, 0.0, k as f64)).z;
            let plane = internal.world_to_voxel(DVec3::new(0.0, 0.0, z)).z;
            assert!((plane - plane.round()).abs() < 1e-6);
            assert!(planes.contains(&(plane.round() as i64)), "CT slice {k}");
        }
    }

    /// An ROI with no voxel on the contour grid keeps its Structure Set ROI
    /// and observation items (ROI numbers match across exports), and its ROI
    /// Contour item has no Contour Sequence.
    #[test]
    fn an_empty_roi_keeps_its_items() {
        let (recipe, out) = render(coarse);
        let settings = settings();
        let (header, mut masks) = derived(&out, &recipe, &settings);
        let brain = out.structures.iter().find(|s| s.key == "brain").unwrap();
        masks.retain(|m| m.id != brain.id);
        let ct = CtSeries::new(&out.hu, &header, &recipe);
        let rts = reread(
            &rtstruct::build(&header, &ct, &rtstruct::Planes::Ct, &masks, &recipe.build())
                .unwrap()
                .object,
        );
        let rois = out.structures.iter().filter(|s| s.roi).count();
        let number = |item: &InMemDicomObject, tag: Tag| -> u16 {
            item.element(tag)
                .unwrap()
                .to_str()
                .unwrap()
                .trim()
                .parse()
                .unwrap()
        };
        let ss_rois = rts.element(Tag(0x3006, 0x0020)).unwrap().items().unwrap();
        assert_eq!(ss_rois.len(), rois);
        assert!(
            ss_rois
                .iter()
                .any(|i| number(i, Tag(0x3006, 0x0022)) == brain.id)
        );
        let observations = rts.element(Tag(0x3006, 0x0080)).unwrap().items().unwrap();
        assert_eq!(observations.len(), rois);
        let roi_contours = rts.element(Tag(0x3006, 0x0039)).unwrap().items().unwrap();
        assert_eq!(roi_contours.len(), rois);
        for item in roi_contours {
            let has_contours = item.element(Tag(0x3006, 0x0040)).is_ok();
            assert_eq!(has_contours, number(item, Tag(0x3006, 0x0084)) != brain.id);
        }
    }

    /// Plan-58 P9 step 9.5: a tilted export. The CT round-trips with its
    /// oblique IOP, the BRTO contours lie in the oblique image planes, and
    /// the HDSS contour planes stay axial (the internal grid's).
    #[test]
    fn a_tilted_export_round_trips() {
        use crate::model::phantom::{ExportGeometry, ExportGrid};

        let recipe = PhantomRecipe::from_seed(3);
        let anatomy = recipe.build();
        let bounds = anatomy.bounds();
        let internal = Grid::iso(&bounds, 4.0);
        let settings = PhantomExportSettings {
            geometry: ExportGeometry::Tilted,
            tilt_deg: [15.0, -5.0, 10.0],
            ..settings()
        };
        let grid = ExportGrid::Internal.grid(
            &internal,
            &bounds,
            recipe.grid_layout(),
            settings.turn().as_ref(),
        );
        assert!(!grid.is_axis_aligned());
        let out = CtRenderer::new(CtParams::default())
            .render(&anatomy, &grid, None)
            .unwrap();

        // CT: oblique geometry within rounding, no gantry tilt claimed.
        let v = round_trip(&out, &recipe, &settings, None);
        assert_same_geometry(&v, &grid);
        assert_eq!(v.data[[12, 30, 24]], out.hu.get(24, 30, 12) as f32);
        let (header, masks) = derived(&out, &recipe, &settings);
        let ct = CtSeries::new(&out.hu, &header, &recipe);
        let slice = ct.slice(0);
        let text = |obj: &InMemDicomObject, tag: Tag| {
            obj.element(tag)
                .unwrap()
                .to_str()
                .unwrap()
                .trim()
                .to_owned()
        };
        assert_eq!(text(&slice, TAG_GANTRY_DETECTOR_TILT), "0");
        assert!(
            text(&slice, TAG_SERIES_DESCRIPTION).ends_with("CT 4 mm tilt 15°/-5°/10°"),
            "{}",
            text(&slice, TAG_SERIES_DESCRIPTION)
        );

        // BRTO: contours in the oblique image planes, per voxel.
        let rts = reread(
            &rtstruct::build(&header, &ct, &rtstruct::Planes::Ct, &masks, &anatomy)
                .unwrap()
                .object,
        );
        assert!(text(&rts, TAG_SERIES_DESCRIPTION).ends_with("RTSS BRTO 4 mm tilt 15°/-5°/10°"));
        let structures = super::super::rtstruct_worker::structures_from_rtstruct_standalone(&rts);
        assert_eq!(structures.len(), masks.len());
        for (s, m) in structures.iter().zip(&masks) {
            assert_contours_match(s, m, &grid);
        }

        // HDSS: axial planes of the internal grid, crossing the images.
        let labels = phantom::render_labels(&anatomy, &internal, None).unwrap();
        let internal_masks = roi_masks(&labels, &out.structures);
        let rts = reread(
            &rtstruct::build(
                &header,
                &ct,
                &rtstruct::Planes::Internal(&internal),
                &internal_masks,
                &anatomy,
            )
            .unwrap()
            .object,
        );
        assert!(text(&rts, TAG_SERIES_DESCRIPTION).ends_with("RTSS HDSS 4 mm"));
        let roi_contours = rts.element(Tag(0x3006, 0x0039)).unwrap().items().unwrap();
        let sppc = roi_contours[0]
            .element(Tag(0x3006, 0x004A))
            .unwrap()
            .items()
            .unwrap();
        assert_eq!(
            text(&sppc[0], TAG_IMAGE_ORIENTATION_PATIENT),
            "1\\0\\0\\0\\1\\0"
        );
        let structures = super::super::rtstruct_worker::structures_from_rtstruct_standalone(&rts);
        for (s, m) in structures.iter().zip(&internal_masks) {
            assert_contours_match(s, m, &internal);
        }
    }

    /// Plan-58 P9 step 9.6: a sheared (gantry-tilted) export, checked per
    /// instance, not through `ImageVolume`: the viewer stacks slices along
    /// the plane normal and cannot hold a sheared stack yet (§7.4). IPPs
    /// step along S–I, IOP is tilted, `GantryDetectorTilt` is the tilt, and
    /// the BRTO contours lie in the tilted image planes.
    #[test]
    fn a_sheared_export_keeps_its_geometry_per_instance() {
        use crate::model::phantom::{ExportGeometry, ExportGrid};

        let recipe = PhantomRecipe::from_seed(3);
        let anatomy = recipe.build();
        let bounds = anatomy.bounds();
        let internal = Grid::iso(&bounds, 4.0);
        let settings = PhantomExportSettings {
            geometry: ExportGeometry::Sheared,
            gantry_tilt_deg: 20.0,
            ..settings()
        };
        let grid = ExportGrid::Internal.grid(
            &internal,
            &bounds,
            recipe.grid_layout(),
            settings.turn().as_ref(),
        );
        assert!(grid.is_sheared());
        let out = CtRenderer::new(CtParams::default())
            .render(&anatomy, &grid, None)
            .unwrap();
        let (header, masks) = derived(&out, &recipe, &settings);
        let ct = CtSeries::new(&out.hu, &header, &recipe);

        let tilt = 20f64.to_radians();
        let num = |obj: &InMemDicomObject, tag: Tag| -> Vec<f64> {
            let v = obj.element(tag).unwrap().to_str().unwrap();
            v.split('\\').map(|s| s.trim().parse().unwrap()).collect()
        };
        let mut previous: Option<DVec3> = None;
        for k in 0..ct.len() {
            let slice = reread(&ct.slice(k));
            let ipp = DVec3::from_slice(&num(&slice, TAG_IMAGE_POSITION_PATIENT));
            let want = grid.voxel_to_world(DVec3::new(0.0, 0.0, k as f64));
            assert!((ipp - want).length() < 1e-3, "slice {k}: {ipp} vs {want}");
            if let Some(p) = previous {
                // The table feed: along S–I only.
                assert!(
                    (ipp - p).abs_diff_eq(DVec3::new(0.0, 0.0, 4.0), 1e-3),
                    "{}",
                    ipp - p
                );
            }
            previous = Some(ipp);
            let iop = num(&slice, TAG_IMAGE_ORIENTATION_PATIENT);
            let want = [1.0, 0.0, 0.0, 0.0, tilt.cos(), tilt.sin()];
            assert!(
                iop.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-6),
                "{iop:?}"
            );
            assert_eq!(num(&slice, TAG_GANTRY_DETECTOR_TILT), [20.0]);
            assert_eq!(num(&slice, TAG_SLICE_THICKNESS), [4.0]);
            let between = num(&slice, TAG_SPACING_BETWEEN_SLICES)[0];
            assert!((between - 4.0 * tilt.cos()).abs() < 1e-6);
            let location = num(&slice, TAG_SLICE_LOCATION)[0];
            assert!((location - ipp.dot(grid.direction.z_axis)).abs() < 1e-3);
            if k == 7 {
                let v = slice.element(TAG_PIXEL_DATA).unwrap().to_bytes().unwrap();
                let (i, j) = (30usize, 24usize);
                let at = 2 * (j * grid.nx() + i);
                let raw = u16::from_le_bytes([v[at], v[at + 1]]) as i32 - 1024;
                assert_eq!(raw, out.hu.get(i, j, k) as i32);
            }
        }
        let description = ct.series_description();
        assert!(
            description.ends_with("CT 4 mm gantry tilt 20°"),
            "{description}"
        );

        // BRTO: contours per voxel in the tilted, sheared image planes.
        let rts = reread(
            &rtstruct::build(&header, &ct, &rtstruct::Planes::Ct, &masks, &anatomy)
                .unwrap()
                .object,
        );
        let structures = super::super::rtstruct_worker::structures_from_rtstruct_standalone(&rts);
        assert_eq!(structures.len(), masks.len());
        for (s, m) in structures.iter().zip(&masks) {
            assert_contours_match(s, m, &grid);
        }
    }

    /// Plan-61 G4: a geometric phantom exports through the same pipeline.
    /// The *Overlaps* template at 4 mm: the CT loads back with the
    /// materials' window, the QA markers are set, every part is coded as a
    /// phantom, and SEG and BRTO carry the whole own-shape ROIs, the sphere
    /// that the cuboid half covers included.
    #[test]
    fn a_geometric_export_round_trips() {
        use crate::model::structures::{StructureGeometry, StructureSource};

        // On its own internal grid, centred on the body (plan-61 X1).
        let recipe = PhantomRecipe {
            grid: crate::model::phantom::GridPreset::Custom {
                xy_mm: 4.0,
                z_mm: 4.0,
            },
            ..PhantomRecipe::geometric(phantom::Template::Overlaps.phantom())
        };
        let phantom = recipe.build();
        let grid = recipe.internal_grid(&phantom.bounds());
        assert!(
            grid.voxel_to_world(DVec3::from_array(grid.dims.map(|n| (n - 1) as f64 / 2.0)))
                .length()
                < 1e-9
        );
        let out = CtRenderer::new(recipe.ct.clone())
            .render(&phantom, &grid, None)
            .unwrap();
        let settings = PhantomExportSettings {
            deterministic_uids: true,
            ..PhantomExportSettings::for_recipe(&recipe)
        };
        let v = round_trip(&out, &recipe, &settings, None);
        assert_same_geometry(&v, &out.hu.grid);
        assert_eq!(v.data[[10, 12, 14]], out.hu.get(14, 12, 10) as f32);

        let header = Header::new(
            &recipe,
            &settings,
            ExportUids::for_export(&recipe, &settings),
            now(),
        );
        let ct = CtSeries::new(&out.hu, &header, &recipe);
        let slice = ct.slice(0);
        let text = |obj: &InMemDicomObject, tag: Tag| {
            obj.element(tag)
                .map(|e| e.to_str().unwrap().trim().to_owned())
                .unwrap_or_default()
        };
        assert_eq!(text(&slice, TAG_QUALITY_CONTROL_SUBJECT), "YES");
        assert_eq!(text(&slice, TAG_CONTENT_QUALIFICATION), "RESEARCH");
        assert_eq!(text(&slice, TAG_SYNTHETIC_DATA), "YES");
        assert_eq!(text(&slice, TAG_PATIENT_NAME), "PHANTOM^GEOMETRIC");
        assert_eq!(text(&slice, TAG_PATIENT_SEX), "O");
        assert!(slice.element(TAG_BODY_PART_EXAMINED).is_err());
        assert_eq!(text(&slice, TAG_CONVOLUTION_KERNEL), "NONE");
        assert_eq!(text(&slice, TAG_WINDOW_EXPLANATION), "PHANTOM");
        assert_eq!(text(&slice, TAG_STUDY_DESCRIPTION), "Geometric phantom");
        assert!(text(&slice, TAG_SERIES_DESCRIPTION).starts_with("Geometric phantom CT 4 mm"));
        assert!(text(&slice, TAG_SOFTWARE_VERSIONS).contains("geometry v1"));

        let masks = phantom.roi_masks(&out.labels);
        assert_eq!(masks.len(), 5);
        let sphere = &masks[1];
        let sphere_labels = out.labels.data.iter().filter(|l| **l == sphere.id).count();
        assert!(sphere.voxel_count() > sphere_labels + sphere_labels / 2);

        // SEG: whole masks, physical object / phantom.
        let seg = reread(&seg::build(&header, &ct, &masks, &out.structures).object);
        let segments = seg.element(Tag(0x0062, 0x0002)).unwrap().items().unwrap();
        assert_eq!(segments.len(), 5);
        for s in segments {
            let code = |tag: Tag| {
                let item = &s.element(tag).unwrap().items().unwrap()[0];
                text(item, TAG_CODE_VALUE)
            };
            assert_eq!(code(Tag(0x0062, 0x0003)), "260787004");
            assert_eq!(code(Tag(0x0062, 0x000F)), "706342009");
        }
        let parsed = super::super::seg_worker::parse_seg_instance(&seg).unwrap();
        let segments = super::super::seg_worker::materialize_segments(
            parsed.segments,
            [0.0; 3],
            &StructureSource::default(),
        );
        for (s, m) in segments.iter().zip(&masks) {
            let StructureGeometry::VoxelMask(sm) = &s.geometry else {
                panic!("voxel mask expected")
            };
            assert_eq!(sm.occupancy.iter().filter(|v| **v).count(), m.voxel_count());
        }

        // BRTO: per voxel, body EXTERNAL, inserts with their 1 Gy PTV.
        let rts = reread(
            &rtstruct::build(&header, &ct, &rtstruct::Planes::Ct, &masks, &phantom)
                .unwrap()
                .object,
        );
        assert_eq!(text(&rts, TAG_QUALITY_CONTROL_SUBJECT), "YES");
        let source = &rts.element(Tag(0x3006, 0x004C)).unwrap().items().unwrap()[0];
        for tag in [TAG_SERIES_INSTANCE_UID, TAG_SERIES_DESCRIPTION] {
            assert_eq!(text(source, tag), text(&slice, tag));
        }
        let structures = super::super::rtstruct_worker::structures_from_rtstruct_standalone(&rts);
        assert_eq!(structures.len(), 5);
        for (s, m) in structures.iter().zip(&masks) {
            assert_contours_match(s, m, &out.hu.grid);
            let want = if m.id == 1 { "EXTERNAL" } else { "PTV" };
            assert_eq!(s.interpreted_type, want, "{}", s.name);
        }
        assert_eq!(structures[0].name, "External");
        assert_eq!(structures[1].name, "Sphere");

        // A head carries no QA markers.
        let (cranial, out) = render(coarse);
        let head_settings = self::settings();
        let header = Header::new(
            &cranial,
            &head_settings,
            ExportUids::for_export(&cranial, &head_settings),
            now(),
        );
        let slice = CtSeries::new(&out.hu, &header, &cranial).slice(0);
        assert!(slice.element(TAG_QUALITY_CONTROL_SUBJECT).is_err());
        assert_eq!(text(&slice, TAG_BODY_PART_EXAMINED), "HEAD");
        assert_eq!(text(&slice, TAG_WINDOW_CENTER), "40\\400");
    }

    /// Plan-61 X5 (§7.5; virtual-ct's `test_rtdose_export`): the *Overlaps*
    /// template with a dose per shape. Shapes with a dose are PTVs and the
    /// plan prescribes each its dose; the plan has no beams and still
    /// parses; the dose holds, at every voxel centre, the dose of the last
    /// target there (0 for a shape without dose); its frames lie on the CT
    /// slice centres; plan, structure set and dose form one RT bundle.
    #[test]
    fn rt_plan_and_dose_round_trip() {
        use crate::backend::InstanceRef;
        use crate::model::phantom::{ExportGrid, GridPreset};
        use phantom::glam::Vec3;

        let mut g = phantom::Template::Overlaps.phantom();
        g.shapes[0].dose_gy = 2.0; // sphere
        g.shapes[1].dose_gy = 0.5; // the cuboid, half over the sphere
        g.shapes[2].dose_gy = 0.0; // the cylinder: no target
        let recipe = PhantomRecipe {
            grid: GridPreset::Custom {
                xy_mm: 4.0,
                z_mm: 4.0,
            },
            ..PhantomRecipe::geometric(g)
        };
        let phantom = recipe.build();
        let internal = recipe.internal_grid(&phantom.bounds());
        let out = CtRenderer::new(recipe.ct.clone())
            .render(&phantom, &internal, None)
            .unwrap();
        let settings = PhantomExportSettings {
            deterministic_uids: true,
            include_rt_dose: true,
            ..PhantomExportSettings::for_recipe(&recipe)
        };
        let header = Header::new(
            &recipe,
            &settings,
            ExportUids::for_export(&recipe, &settings),
            now(),
        );
        let ct = CtSeries::new(&out.hu, &header, &recipe);
        let masks = phantom.roi_masks(&out.labels);
        let structures = phantom.structures();
        let rts = reread(
            &rtstruct::build(&header, &ct, &rtstruct::Planes::Ct, &masks, &phantom)
                .unwrap()
                .object,
        );
        let plan = reread(&rtplan::build(&header, structures, "4 mm").object);
        let pixels = rtdose::dose_pixels(structures, &masks, &internal);
        let dose = reread(&rtdose::build(&header, &internal, pixels, "4 mm").object);

        // ROI types: body EXTERNAL, shapes with a dose PTV, the rest ORGAN.
        let rois = super::super::rtstruct_worker::structures_from_rtstruct_standalone(&rts);
        let types: Vec<(&str, &str)> = rois
            .iter()
            .map(|s| (s.name.as_str(), s.interpreted_type.as_str()))
            .collect();
        assert_eq!(
            types,
            [
                ("External", "EXTERNAL"),
                ("Sphere", "PTV"),
                ("Cuboid", "PTV"),
                ("Cylinder", "ORGAN"),
                ("Torus", "PTV"),
            ]
        );

        // The plan: no beams, one Dose Reference per PTV with its dose.
        let parsed = super::super::rtplan_worker::parse_rtplan(&plan).expect("a plan");
        assert!(parsed.beams.is_empty());
        let overview =
            super::super::rtplan_worker::parse_dose_reference_overview(&plan).expect("references");
        assert_eq!(overview.plan_label, rtplan::PLAN_LABEL);
        let refs: Vec<(i32, Option<i32>, Option<f32>)> = overview
            .references
            .iter()
            .map(|r| {
                assert_eq!(r.structure_type, "VOLUME");
                assert_eq!(r.ref_type, "TARGET");
                assert_eq!(r.dose_value_purpose, "QA");
                assert_eq!(r.dose_value_interpretation, "ACTUAL");
                (
                    r.number,
                    r.referenced_roi_number,
                    r.target_prescription_dose,
                )
            })
            .collect();
        assert_eq!(
            refs,
            [
                (1, Some(2), Some(2.0)),
                (2, Some(3), Some(0.5)),
                (3, Some(5), Some(1.0))
            ]
        );
        for r in &overview.references {
            let roi = rois
                .iter()
                .find(|s| s.roi_number == r.referenced_roi_number)
                .unwrap();
            assert_eq!(roi.interpreted_type, "PTV");
            assert_eq!(roi.name, r.description);
        }

        // The dose through the viewer's decoder: the internal grid, and at
        // every voxel centre the last target's dose there.
        let (decoded, comment) = super::super::dose_worker::decode_dose_object(&dose).unwrap();
        assert!(comment.ends_with("RTDOSE 4 mm"), "{comment}");
        let v = &decoded.volume;
        assert_eq!(v.data.dim(), (internal.nz(), internal.ny(), internal.nx()));
        assert_same_geometry(v, &internal);
        assert!((decoded.max_gy - 2.0).abs() < 1e-6);
        let targets = [(2u16, 2.0f32), (3, 0.5), (5, 1.0)];
        let contains: Vec<_> = targets
            .iter()
            .map(|(id, gy)| (phantom.roi_contains(*id).unwrap(), *gy))
            .collect();
        for k in 0..internal.nz() {
            for j in 0..internal.ny() {
                for i in 0..internal.nx() {
                    let p = internal.center_f32(i as f32, j as f32, k as f32);
                    let want = contains
                        .iter()
                        .rev()
                        .find(|(inside, _)| inside(p))
                        .map_or(0.0, |(_, gy)| *gy);
                    let got = v.data[[k, j, i]];
                    assert!(
                        (got - want).abs() < 1e-4,
                        "voxel {i},{j},{k}: {got} vs {want}"
                    );
                }
            }
        }
        let at = |x: f32| {
            let p = internal
                .world_to_voxel(Vec3::new(x, 0.0, 0.0).as_dvec3())
                .round();
            v.data[[p.z as usize, p.y as usize, p.x as usize]]
        };
        assert_eq!(at(-50.0), 2.0, "the sphere alone");
        assert_eq!(at(-30.0), 0.5, "sphere and cuboid: the later one");
        assert_eq!(at(-10.0), 0.5, "the cuboid alone");
        assert_eq!(at(45.0), 0.0, "the cylinder has no dose");
        assert_eq!(at(65.0), 1.0, "the torus");
        assert_eq!(at(90.0), 0.0, "the body has none");

        // Frames on the CT slice centres: a 12 mm export of the 4 mm grid.
        let ct_grid = recipe
            .grids(
                &PhantomExportSettings {
                    export_grid: ExportGrid::Custom {
                        pixel_mm: 1.0,
                        slice_mm: 12.0,
                        length_mm: 150.0,
                    },
                    ..settings.clone()
                },
                &phantom.bounds(),
            )
            .1;
        let dz = v.geometry.uniform_step_mm().expect("uniform stack") as f64;
        let z0 = v.origin[2] as f64;
        for k in 0..ct_grid.nz() {
            let z = ct_grid.voxel_to_world(DVec3::new(0.0, 0.0, k as f64)).z;
            let frame = (z - z0) / dz;
            assert!((frame - frame.round()).abs() < 1e-3, "CT slice {k} at {z}");
            assert!((0.0..internal.nz() as f64).contains(&frame.round()));
        }

        // One RT bundle: plan → structure set, dose → plan.
        let uids = &header.uids;
        let at_ref = |series: &str, sop: &str, class: &str| {
            InstanceRef::new(&uids.study, series, sop, class)
        };
        let plan_info = super::super::rt_bundle_worker::plan_info(
            &at_ref(&uids.rtplan_series, &uids.rtplan_sop, RT_PLAN_STORAGE),
            &plan,
        );
        assert_eq!(plan_info.num_tx_beams, None);
        let rts_info = super::super::rt_bundle_worker::rtstruct_info(
            &at_ref(
                &uids.rtstruct_series,
                &uids.rtstruct_sop,
                RT_STRUCTURE_SET_STORAGE,
            ),
            &rts,
        );
        let dose_info = super::super::rt_bundle_worker::dose_info(
            &at_ref(&uids.rtdose_series, &uids.rtdose_sop, RT_DOSE_STORAGE),
            &dose,
        );
        assert_eq!(dose_info.frame_of_reference_uid, uids.frame_of_reference);
        assert!(dose_info.is_plan_family());
        let bundles = crate::model::rt_bundle::assemble_bundles(
            &[plan_info],
            &[(uids.rtstruct_sop.clone(), rts_info)]
                .into_iter()
                .collect(),
            &[dose_info],
            std::slice::from_ref(&uids.rtstruct_sop),
            &[],
        );
        assert_eq!(bundles.len(), 1);
        let b = &bundles[0];
        assert!(b.is_complete());
        assert_eq!(b.structure_set.as_ref().unwrap().sop_uid, uids.rtstruct_sop);
        assert_eq!(b.doses[0].sop_uid, uids.rtdose_sop);
    }

    /// `run_export` writes the plan and the dose when asked and there is a
    /// target, and leaves them out for a head without metastases.
    #[test]
    fn plan_and_dose_are_written_only_with_targets() {
        use crate::model::phantom::GridPreset;

        let modalities = |recipe: PhantomRecipe| {
            let settings = PhantomExportSettings {
                deterministic_uids: true,
                include_rt_dose: true,
                ..PhantomExportSettings::for_recipe(&recipe)
            };
            let dir = std::env::temp_dir().join(format!("dcmb-phantom-{}", uuid::Uuid::new_v4()));
            let (tx, rx) = std::sync::mpsc::channel();
            run_export(
                PhantomExportRequest {
                    recipe,
                    settings,
                    destination: ExportDestination::Folder(dir.clone()),
                    reply: tx,
                    cancel: Arc::new(AtomicBool::new(false)),
                },
                None,
                egui::Context::default(),
            );
            if let Some(ExportEvent::Failed(e)) = rx.try_iter().last() {
                panic!("{e}");
            }
            let mut found: Vec<String> = walk(&dir)
                .iter()
                .map(|f| {
                    let obj = dicom_object::open_file(f).unwrap();
                    obj.element(TAG_MODALITY)
                        .unwrap()
                        .to_str()
                        .unwrap()
                        .trim()
                        .to_owned()
                })
                .filter(|m| m != "CT")
                .collect();
            found.sort();
            let _ = std::fs::remove_dir_all(&dir);
            found
        };
        let geometric = PhantomRecipe {
            grid: GridPreset::Custom {
                xy_mm: 4.0,
                z_mm: 4.0,
            },
            ..PhantomRecipe::geometric(phantom::Template::Overlaps.phantom())
        };
        assert!(geometric.has_targets());
        assert_eq!(modalities(geometric), ["RTDOSE", "RTPLAN", "RTSTRUCT"]);
        let head = PhantomRecipe {
            grid: GridPreset::Custom {
                xy_mm: 6.0,
                z_mm: 6.0,
            },
            ..PhantomRecipe::from_seed(3)
        };
        assert!(!head.has_targets());
        assert_eq!(modalities(head), ["RTSTRUCT"]);
    }

    #[test]
    fn xor_flag_is_opt_in_and_only_for_rois_with_holes() {
        use crate::model::structures::ContourGeometricType;

        let (recipe, out) = render(coarse);
        let settings = PhantomExportSettings {
            flag_xor_holes: true,
            ..settings()
        };
        let (header, masks) = derived(&out, &recipe, &settings);
        let ct = CtSeries::new(&out.hu, &header, &recipe);
        let rts = reread(
            &rtstruct::build(&header, &ct, &rtstruct::Planes::Ct, &masks, &recipe.build())
                .unwrap()
                .object,
        );
        let structures = super::super::rtstruct_worker::structures_from_rtstruct_standalone(&rts);
        let all_of = |name: &str, kind: ContourGeometricType| {
            let s = structures.iter().find(|s| s.name == name).unwrap();
            let cg = s.contour_geometry().unwrap();
            !cg.contour_sampling.is_empty()
                && cg.contour_sampling.iter().all(|c| c.geometric_type == kind)
        };
        // The skull is a ring on axial slices: all its contours are flagged.
        assert!(all_of("Skull", ContourGeometricType::ClosedPlanarXor));
        // A lens has no hole: never flagged.
        assert!(all_of("Lens_L", ContourGeometricType::ClosedPlanar));
    }

    #[test]
    fn uids_are_fresh_per_export_unless_deterministic() {
        let recipe = PhantomRecipe::from_seed(3);
        let det = settings();
        let a = ExportUids::for_export(&recipe, &det);
        let b = ExportUids::for_export(&recipe, &det);
        assert_eq!(a.series, b.series);
        assert_eq!(a.sop(4), b.sop(4));
        assert_ne!(a.sop(4), a.sop(5));
        assert_ne!(a.study, a.series);

        let fresh = PhantomExportSettings {
            deterministic_uids: false,
            ..det.clone()
        };
        let c = ExportUids::for_export(&recipe, &fresh);
        let d = ExportUids::for_export(&recipe, &fresh);
        assert_ne!(c.series, d.series);
        // Another recipe never shares deterministic UIDs either.
        let other = PhantomRecipe {
            kind: crate::model::phantom::PhantomKind::Cranial(PhantomParams::from_seed(4)),
            ..recipe
        };
        assert_ne!(ExportUids::for_export(&other, &det).series, a.series);
    }

    /// Plan-58 §7.4: every export of one phantom joins one study and frame of
    /// reference; each adds its own series.
    #[test]
    fn exports_of_one_phantom_share_study_and_frame_of_reference() {
        use crate::model::phantom::{ExportGrid, GridPreset};

        let recipe = PhantomRecipe::from_seed(3);
        let det = settings();
        let a = ExportUids::for_export(&recipe, &det);
        let same_phantom = |b: &ExportUids| {
            assert_eq!(b.study, a.study);
            assert_eq!(b.frame_of_reference, a.frame_of_reference);
            for (x, y) in [
                (&b.series, &a.series),
                (&b.seg_series, &a.seg_series),
                (&b.seg_sop, &a.seg_sop),
                (&b.rtstruct_series, &a.rtstruct_series),
                (&b.rtstruct_sop, &a.rtstruct_sop),
                (&b.rtplan_series, &a.rtplan_series),
                (&b.rtplan_sop, &a.rtplan_sop),
                (&b.rtdose_series, &a.rtdose_series),
                (&b.rtdose_sop, &a.rtdose_sop),
            ] {
                assert_ne!(x, y);
            }
            assert_ne!(b.sop(0), a.sop(0));
            assert_ne!(b.other("seg-dimensions"), a.other("seg-dimensions"));
        };

        // Another grid, other CT settings, other export settings, a fresh salt.
        let quick = PhantomRecipe {
            grid: GridPreset::Quick,
            ..recipe.clone()
        };
        same_phantom(&ExportUids::for_export(&quick, &det));
        let mut noisy = recipe.clone();
        noisy.ct.noise_sigma_hu += 1.0;
        same_phantom(&ExportUids::for_export(&noisy, &det));
        for changed in [
            PhantomExportSettings {
                export_grid: ExportGrid::Ct5,
                ..det.clone()
            },
            PhantomExportSettings {
                rtstruct_profile: crate::model::phantom::StructureSetProfile::Hdss,
                ..det.clone()
            },
            PhantomExportSettings {
                geometry: crate::model::phantom::ExportGeometry::Tilted,
                ..det.clone()
            },
            PhantomExportSettings {
                geometry: crate::model::phantom::ExportGeometry::Sheared,
                ..det.clone()
            },
            PhantomExportSettings {
                signed_pixels: !det.signed_pixels,
                ..det.clone()
            },
            PhantomExportSettings {
                flag_xor_holes: !det.flag_xor_holes,
                ..det.clone()
            },
            PhantomExportSettings {
                deterministic_uids: false,
                ..det.clone()
            },
        ] {
            same_phantom(&ExportUids::for_export(&recipe, &changed));
        }
        // Angles that are not used (axial) change nothing.
        let unused_tilt = PhantomExportSettings {
            tilt_deg: [30.0, 0.0, 0.0],
            ..det.clone()
        };
        assert_eq!(
            ExportUids::for_export(&recipe, &unused_tilt).series,
            a.series
        );
        // A name is a label: the same UIDs throughout.
        let named = PhantomRecipe {
            name: "Fixture".into(),
            ..recipe.clone()
        };
        assert_eq!(ExportUids::for_export(&named, &det).series, a.series);

        // Another head or another patient is another study.
        let other_head = PhantomRecipe::from_seed(4);
        let b = ExportUids::for_export(&other_head, &det);
        assert_ne!(b.study, a.study);
        assert_ne!(b.frame_of_reference, a.frame_of_reference);
        let other_patient = PhantomExportSettings {
            patient_id: "PH-other".into(),
            ..det.clone()
        };
        let b = ExportUids::for_export(&recipe, &other_patient);
        assert_ne!(b.study, a.study);
        assert_ne!(b.frame_of_reference, a.frame_of_reference);

        // The same for a geometric phantom (plan-61 X1), whose window is
        // not part of it.
        let geometric = PhantomRecipe::geometric(phantom::Template::Overlaps.phantom());
        let det = PhantomExportSettings {
            deterministic_uids: true,
            ..PhantomExportSettings::for_recipe(&geometric)
        };
        let a = ExportUids::for_export(&geometric, &det);
        let mut windowed = geometric.clone();
        windowed.geometric_mut().unwrap().window = Some([0.0, 500.0]);
        for (r, export_grid) in [
            (&geometric, ExportGrid::Ct5),
            (
                &geometric,
                ExportGrid::Custom {
                    pixel_mm: 0.5,
                    slice_mm: 2.0,
                    length_mm: 150.0,
                },
            ),
            (&windowed, ExportGrid::Internal),
        ] {
            let b = ExportUids::for_export(
                r,
                &PhantomExportSettings {
                    export_grid,
                    ..det.clone()
                },
            );
            assert_eq!(b.study, a.study);
            assert_eq!(b.frame_of_reference, a.frame_of_reference);
            assert_ne!(b.series, a.series);
        }
        let b = ExportUids::for_export(&PhantomRecipe::geometric(Default::default()), &det);
        assert_ne!(b.study, a.study);
    }

    /// Plan-58 P9 step 9.2: the export renders on the export grid, not the
    /// recipe's (internal) one.
    #[test]
    fn export_uses_the_export_grid() {
        use crate::model::phantom::ExportGrid;

        let recipe = PhantomRecipe::from_seed(3);
        let anatomy = recipe.build();
        let internal = recipe.internal_grid(&anatomy.bounds());
        let g = |export_grid| {
            let s = PhantomExportSettings {
                export_grid,
                ..settings()
            };
            recipe.grids(&s, &anatomy.bounds()).1
        };
        assert_eq!(g(ExportGrid::Internal), internal);
        let thick = g(ExportGrid::Ct5);
        assert_eq!(thick.dims[..2], [512, 512]);
        assert_eq!(thick.spacing[2], 5.0);
        assert_eq!(thick.origin.z, internal.origin.z);
    }

    /// The same end to end: a 5 mm export of a 1 mm phantom written to a
    /// folder has 512² slices 5 mm thick, each centred on a plane of the
    /// internal grid. Slow in a debug build (~75 s):
    /// `cargo test -- --ignored export_renders_on_the_export_grid`
    #[test]
    #[ignore]
    fn export_renders_on_the_export_grid() {
        use crate::model::phantom::{ExportGrid, GridPreset};

        let recipe = PhantomRecipe::from_seed(3);
        assert_eq!(recipe.grid, GridPreset::Preview);
        let settings = PhantomExportSettings {
            export_grid: ExportGrid::Ct5,
            include_seg: false,
            include_rtstruct: false,
            ..settings()
        };
        let dir = std::env::temp_dir().join(format!("dcmb-phantom-{}", uuid::Uuid::new_v4()));
        let (tx, rx) = std::sync::mpsc::channel();
        run_export(
            PhantomExportRequest {
                recipe: recipe.clone(),
                settings,
                destination: ExportDestination::Folder(dir.clone()),
                reply: tx,
                cancel: Arc::new(AtomicBool::new(false)),
            },
            None,
            egui::Context::default(),
        );
        let written = rx.try_iter().find_map(|e| match e {
            ExportEvent::Done { written, .. } => Some(written),
            ExportEvent::Failed(e) => panic!("{e}"),
            ExportEvent::Progress { .. } => None,
        });

        let bounds = recipe.build().bounds();
        let internal = recipe.internal_grid(&bounds);
        let files: Vec<PathBuf> = walk(&dir);
        assert_eq!(Some(files.len()), written);
        let mut zs = Vec::new();
        for f in &files {
            let obj = dicom_object::open_file(f).unwrap();
            let num = |tag: Tag| -> Vec<f64> {
                let v = obj.element(tag).unwrap().to_str().unwrap();
                v.split('\\').map(|s| s.trim().parse().unwrap()).collect()
            };
            assert_eq!(num(TAG_ROWS), [512.0]);
            assert_eq!(num(TAG_SLICE_THICKNESS), [5.0]);
            assert_eq!(num(TAG_SPACING_BETWEEN_SLICES), [5.0]);
            let z = num(TAG_IMAGE_POSITION_PATIENT)[2];
            let plane = (z - internal.origin.z) / internal.spacing[2];
            assert!((plane - plane.round()).abs() < 1e-3, "z {z} off the planes");
            zs.push(z);
        }
        zs.sort_by(f64::total_cmp);
        assert!((zs[0] - internal.origin.z).abs() < 1e-3);
        assert!(zs.windows(2).all(|w| (w[1] - w[0] - 5.0).abs() < 1e-3));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn walk(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                out.extend(walk(&p));
            } else {
                out.push(p);
            }
        }
        out
    }

    #[test]
    fn ds_fits_sixteen_characters() {
        assert_eq!(ds(0.48828125), "0.48828125");
        assert_eq!(ds(-0.0), "0");
        assert_eq!(ds(-125.0), "-125");
        let long = ds(-123.456_789_012_345_67);
        assert!(long.len() <= 16, "{long}");
        assert!(long.starts_with("-123.4567"), "{long}");
    }
}
