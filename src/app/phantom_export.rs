//! Phantom → DICOM CT series (plan-58 §7).
//!
//! The series looks like what a CT scanner writes (`ORIGINAL\PRIMARY\AXIAL`,
//! acquisition attributes, window presets) so software that expects acquired
//! data accepts it. It is marked synthetic by `SyntheticData = YES`, the
//! `PHANTOM^…` patient name and the series description; the manufacturer is
//! `IHERO`, never a brand.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use dicom_core::{DataElement, PrimitiveValue, Tag, VR};
use dicom_object::{DefaultDicomObject, FileMetaTableBuilder, InMemDicomObject};
use log::{info, warn};
use phantom::glam::DVec3;
use phantom::{Anatomy, CtRenderer, RenderError, Volume};
use sha2::{Digest, Sha256};

use crate::backend::zip_writer::{ZipEntry, ZipResult, run_zip};
use crate::backend::{BackendError, DicomBackend};
use crate::backend::{StoreItem, StoreOutcome, StoreShardError};
use crate::config::StoreLayout;
use crate::dicomhelper::store_layout::{PathParts, relative_dirs};
use crate::dicomhelper::write::write_atomic;
use crate::model::phantom::{PhantomExportSettings, PhantomRecipe};
use crate::ui::phantom_tab::{ExportDestination, ExportEvent, PhantomExportRequest};

pub(super) const CT_IMAGE_STORAGE: &str = "1.2.840.10008.5.1.4.1.1.2";
const EXPLICIT_VR_LE: &str = "1.2.840.10008.1.2.1";

/// Folder layout of a folder or zip export: the one the filesystem store and
/// the zip export use, so all three look alike.
const OUTPUT_LAYOUT: StoreLayout = StoreLayout::PatientStudySeries;

/// Manufacturer written to every instance: not a brand (plan-58 §7.2).
const MANUFACTURER: &str = "IHERO";
const MODEL_NAME: &str = "Phantom";

/// Share of the progress bar taken by rendering; writing takes the rest.
const RENDER_SHARE: f32 = 0.6;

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

/// The UIDs of one export, derived from the recipe and a salt:
/// `2.25.` + the first 128 bits of `sha256(recipe ‖ salt ‖ role ‖ index)`,
/// the scheme `dicomhelper::deident::uids` uses. A salt of 0 makes them a
/// function of the recipe alone.
pub(super) struct ExportUids {
    key: [u8; 32],
    pub study: String,
    pub series: String,
    pub frame_of_reference: String,
}

impl ExportUids {
    pub fn new(recipe: &PhantomRecipe, salt: u128) -> Self {
        let key: [u8; 32] = Sha256::new()
            .chain_update(recipe.fingerprint())
            .chain_update(salt.to_be_bytes())
            .finalize()
            .into();
        Self {
            study: derive_uid(&key, "study", 0),
            series: derive_uid(&key, "series", 0),
            frame_of_reference: derive_uid(&key, "for", 0),
            key,
        }
    }

    /// Fresh UIDs for each export, unless the settings ask for deterministic
    /// ones.
    pub fn for_export(recipe: &PhantomRecipe, settings: &PhantomExportSettings) -> Self {
        let salt = if settings.deterministic_uids {
            0
        } else {
            u128::from_be_bytes(*uuid::Uuid::new_v4().as_bytes())
        };
        Self::new(recipe, salt)
    }

    pub fn sop(&self, slice: usize) -> String {
        derive_uid(&self.key, "ct", slice as u64)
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
fn ds(v: f64) -> String {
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

fn strs(values: impl IntoIterator<Item = String>) -> PrimitiveValue {
    PrimitiveValue::Strs(values.into_iter().collect())
}

/// One rendered phantom as a CT series: everything the instances share,
/// built once, and [`CtSeries::slice`] to build each instance.
pub(super) struct CtSeries<'a> {
    hu: &'a Volume<i16>,
    settings: &'a PhantomExportSettings,
    pub uids: ExportUids,
    seed: u64,
    fingerprint: String,
    anatomy_version: u32,
    kernel: &'static str,
    date: String,
    time: String,
}

impl<'a> CtSeries<'a> {
    pub fn new(
        hu: &'a Volume<i16>,
        recipe: &PhantomRecipe,
        settings: &'a PhantomExportSettings,
        uids: ExportUids,
        now: chrono::NaiveDateTime,
    ) -> Self {
        Self {
            hu,
            settings,
            uids,
            seed: recipe.seed(),
            fingerprint: recipe.fingerprint(),
            anatomy_version: recipe.anatomy.version,
            kernel: recipe.ct.kernel.name(),
            date: now.format("%Y%m%d").to_string(),
            time: now.format("%H%M%S").to_string(),
        }
    }

    pub fn len(&self) -> usize {
        self.hu.grid.nz()
    }

    pub fn series_description(&self) -> String {
        format!("Phantom seed {}", self.seed)
    }

    pub fn study_description(&self) -> &'static str {
        "Phantom head CT"
    }

    /// Store-layout folder names for this series.
    pub fn relative_dirs(&self) -> Vec<String> {
        relative_dirs(
            OUTPUT_LAYOUT,
            &PathParts {
                patient_id: &self.settings.patient_id,
                patient_name: &self.settings.patient_name,
                study_date: &self.date,
                study_description: self.study_description(),
                study_uid: &self.uids.study,
                modality: "CT",
                series_description: &self.series_description(),
                series_uid: &self.uids.series,
            },
        )
    }

    /// The instance for slice `k` (0 = most inferior).
    pub fn slice(&self, k: usize) -> DefaultDicomObject {
        let g = &self.hu.grid;
        let sop_uid = self.uids.sop(k);
        let ipp = g.voxel_to_world(DVec3::new(0.0, 0.0, k as f64));
        let (row, col, normal) = (g.direction.x_axis, g.direction.y_axis, g.direction.z_axis);
        let tilt = normal.y.atan2(normal.z).to_degrees();
        let signed = self.settings.signed_pixels;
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

        let mut obj = InMemDicomObject::new_empty();
        let mut put = |tag: Tag, vr: VR, value: PrimitiveValue| {
            obj.put(DataElement::new(tag, vr, value));
        };
        let s = |v: &str| PrimitiveValue::from(v.to_owned());

        // SOP common, patient, study, series, frame of reference, equipment.
        put(TAG_SPECIFIC_CHARACTER_SET, VR::CS, s("ISO_IR 192"));
        put(
            TAG_IMAGE_TYPE,
            VR::CS,
            strs(["ORIGINAL", "PRIMARY", "AXIAL"].map(String::from)),
        );
        put(TAG_INSTANCE_CREATION_DATE, VR::DA, s(&self.date));
        put(TAG_INSTANCE_CREATION_TIME, VR::TM, s(&self.time));
        put(TAG_SOP_CLASS_UID, VR::UI, s(CT_IMAGE_STORAGE));
        put(TAG_SOP_INSTANCE_UID, VR::UI, s(&sop_uid));
        put(TAG_SYNTHETIC_DATA, VR::CS, s("YES"));
        for tag in [
            TAG_STUDY_DATE,
            TAG_SERIES_DATE,
            TAG_ACQUISITION_DATE,
            TAG_CONTENT_DATE,
        ] {
            put(tag, VR::DA, s(&self.date));
        }
        for tag in [
            TAG_STUDY_TIME,
            TAG_SERIES_TIME,
            TAG_ACQUISITION_TIME,
            TAG_CONTENT_TIME,
        ] {
            put(tag, VR::TM, s(&self.time));
        }
        put(TAG_ACCESSION_NUMBER, VR::SH, s(""));
        put(TAG_MODALITY, VR::CS, s("CT"));
        put(TAG_MANUFACTURER, VR::LO, s(MANUFACTURER));
        put(TAG_REFERRING_PHYSICIAN_NAME, VR::PN, s(""));
        put(TAG_STUDY_DESCRIPTION, VR::LO, s(self.study_description()));
        put(
            TAG_SERIES_DESCRIPTION,
            VR::LO,
            s(&self.series_description()),
        );
        put(TAG_MANUFACTURER_MODEL_NAME, VR::LO, s(MODEL_NAME));
        put(TAG_PATIENT_NAME, VR::PN, s(&self.settings.patient_name));
        put(TAG_PATIENT_ID, VR::LO, s(&self.settings.patient_id));
        put(TAG_PATIENT_BIRTH_DATE, VR::DA, s(""));
        put(TAG_PATIENT_SEX, VR::CS, s(""));
        put(TAG_BODY_PART_EXAMINED, VR::CS, s("HEAD"));
        put(TAG_SLICE_THICKNESS, VR::DS, s(&ds(g.slab_thickness_mm)));
        put(TAG_KVP, VR::DS, s("120"));
        put(TAG_SPACING_BETWEEN_SLICES, VR::DS, s(&ds(g.spacing[2])));
        put(TAG_DATA_COLLECTION_DIAMETER, VR::DS, s("500"));
        put(
            TAG_SOFTWARE_VERSIONS,
            VR::LO,
            strs([
                format!("dicom-browser {}", env!("CARGO_PKG_VERSION")),
                format!("anatomy v{}", self.anatomy_version),
            ]),
        );
        put(
            TAG_RECONSTRUCTION_DIAMETER,
            VR::DS,
            s(&ds(g.nx() as f64 * g.spacing[0])),
        );
        put(TAG_GANTRY_DETECTOR_TILT, VR::DS, s(&ds(tilt)));
        put(TAG_TABLE_HEIGHT, VR::DS, s("150"));
        put(TAG_ROTATION_DIRECTION, VR::CS, s("CW"));
        put(TAG_EXPOSURE_TIME, VR::IS, s("1000"));
        put(TAG_XRAY_TUBE_CURRENT, VR::IS, s("300"));
        put(TAG_EXPOSURE, VR::IS, s("300"));
        put(TAG_CONVOLUTION_KERNEL, VR::SH, s(self.kernel));
        put(TAG_PATIENT_POSITION, VR::CS, s("HFS"));
        put(TAG_STUDY_INSTANCE_UID, VR::UI, s(&self.uids.study));
        put(TAG_SERIES_INSTANCE_UID, VR::UI, s(&self.uids.series));
        put(TAG_STUDY_ID, VR::SH, s("1"));
        put(TAG_SERIES_NUMBER, VR::IS, s("1"));
        put(TAG_ACQUISITION_NUMBER, VR::IS, s("1"));
        put(TAG_INSTANCE_NUMBER, VR::IS, s(&(k + 1).to_string()));

        // Image plane.
        put(
            TAG_IMAGE_POSITION_PATIENT,
            VR::DS,
            strs(ipp.to_array().map(ds)),
        );
        put(
            TAG_IMAGE_ORIENTATION_PATIENT,
            VR::DS,
            strs([row.x, row.y, row.z, col.x, col.y, col.z].map(ds)),
        );
        put(
            TAG_FRAME_OF_REFERENCE_UID,
            VR::UI,
            s(&self.uids.frame_of_reference),
        );
        put(TAG_POSITION_REFERENCE_INDICATOR, VR::LO, s(""));
        put(TAG_SLICE_LOCATION, VR::DS, s(&ds(ipp.dot(normal))));
        put(
            TAG_IMAGE_COMMENTS,
            VR::LT,
            s(&format!(
                "Synthetic phantom, seed {}, recipe {}",
                self.seed, self.fingerprint
            )),
        );

        // Image pixel and CT image.
        put(TAG_SAMPLES_PER_PIXEL, VR::US, PrimitiveValue::from(1u16));
        put(TAG_PHOTOMETRIC_INTERPRETATION, VR::CS, s("MONOCHROME2"));
        put(TAG_ROWS, VR::US, PrimitiveValue::from(g.ny() as u16));
        put(TAG_COLUMNS, VR::US, PrimitiveValue::from(g.nx() as u16));
        put(
            TAG_PIXEL_SPACING,
            VR::DS,
            strs([ds(g.spacing[1]), ds(g.spacing[0])]),
        );
        let (bits_stored, intercept) = if signed {
            (16u16, "0")
        } else {
            (12u16, "-1024")
        };
        put(TAG_BITS_ALLOCATED, VR::US, PrimitiveValue::from(16u16));
        put(TAG_BITS_STORED, VR::US, PrimitiveValue::from(bits_stored));
        put(TAG_HIGH_BIT, VR::US, PrimitiveValue::from(bits_stored - 1));
        put(
            TAG_PIXEL_REPRESENTATION,
            VR::US,
            PrimitiveValue::from(u16::from(signed)),
        );
        put(
            TAG_WINDOW_CENTER,
            VR::DS,
            strs(["40", "400"].map(String::from)),
        );
        put(
            TAG_WINDOW_WIDTH,
            VR::DS,
            strs(["80", "2000"].map(String::from)),
        );
        put(TAG_RESCALE_INTERCEPT, VR::DS, s(intercept));
        put(TAG_RESCALE_SLOPE, VR::DS, s("1"));
        put(TAG_RESCALE_TYPE, VR::LO, s("HU"));
        put(
            TAG_WINDOW_EXPLANATION,
            VR::LO,
            strs(["BRAIN", "BONE"].map(String::from)),
        );
        put(TAG_PIXEL_DATA, VR::OW, PrimitiveValue::U16(pixels.into()));

        let meta = FileMetaTableBuilder::new()
            .media_storage_sop_class_uid(CT_IMAGE_STORAGE)
            .media_storage_sop_instance_uid(&sop_uid)
            .transfer_syntax(EXPLICIT_VR_LE)
            .build()
            .expect("complete file meta");
        obj.with_exact_meta(meta)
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
    let anatomy = Anatomy::build(&recipe.anatomy);
    let grid = recipe.grid.grid(&anatomy.bounds());
    let on_render = |f: f32| {
        if cancel.load(Ordering::Relaxed) {
            return std::ops::ControlFlow::Break(());
        }
        progress("Rendering", f * RENDER_SHARE);
        std::ops::ControlFlow::Continue(())
    };
    let out = match CtRenderer::new(recipe.ct.clone()).render(&anatomy, &grid, Some(&on_render)) {
        Ok(out) => out,
        Err(RenderError::Cancelled) => return,
        Err(e) => {
            report(ExportEvent::Failed(format!("Rendering failed: {e}")));
            return;
        }
    };

    let uids = ExportUids::for_export(&recipe, &settings);
    let series = CtSeries::new(
        &out.hu,
        &recipe,
        &settings,
        uids,
        chrono::Local::now().naive_local(),
    );
    let on_write = |done: usize| {
        let f = RENDER_SHARE + (1.0 - RENDER_SHARE) * done as f32 / series.len() as f32;
        progress("Writing", f);
    };
    let result = match &destination {
        ExportDestination::Folder(root) => write_folder(&series, root, &cancel, on_write)
            .map(|n| (n, 0, root.display().to_string())),
        ExportDestination::Zip(path) => {
            write_zip(&series, path, &cancel, on_write).map(|n| (n, 0, path.display().to_string()))
        }
        ExportDestination::ActiveConnection => match &connection {
            Some((be, address)) => store_series(&series, be.as_ref(), &cancel, on_write)
                .map(|(ok, failed)| (ok, failed, address.clone())),
            None => Err("no browser tab is connected".to_owned()),
        },
    };
    match result {
        Ok((written, failed, location)) => {
            info!(
                "[PHANTOM] exported seed {} as series {} ({written} written, {failed} failed) to {location}",
                recipe.seed(),
                series.uids.series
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

/// Write every slice under `root` in the store layout. Returns the files
/// written, in slice order.
fn write_files(
    series: &CtSeries,
    root: &Path,
    cancel: &AtomicBool,
    on_write: impl Fn(usize),
) -> Result<Vec<PathBuf>, String> {
    let dir = series
        .relative_dirs()
        .iter()
        .fold(root.to_path_buf(), |p, d| p.join(d));
    std::fs::create_dir_all(&dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    let mut written = Vec::with_capacity(series.len());
    for k in 0..series.len() {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".to_owned());
        }
        let path = dir.join(slice_file_name(k));
        write_atomic(&series.slice(k), &path)?;
        written.push(path);
        on_write(k + 1);
    }
    Ok(written)
}

fn write_folder(
    series: &CtSeries,
    root: &Path,
    cancel: &AtomicBool,
    on_write: impl Fn(usize),
) -> Result<usize, String> {
    write_files(series, root, cancel, on_write).map(|w| w.len())
}

/// Stage the files in a temp folder in the store layout, then zip them.
fn write_zip(
    series: &CtSeries,
    dest: &Path,
    cancel: &AtomicBool,
    on_write: impl Fn(usize),
) -> Result<usize, String> {
    let stage =
        std::env::temp_dir().join(format!("dicom-browser-phantom-{}", uuid::Uuid::new_v4()));
    let result = write_files(series, &stage, cancel, on_write).and_then(|files| {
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

/// Store every slice into `backend`, one shard of its preferred size at a
/// time (one association per shard on DIMSE). Returns `(stored, failed)`.
fn store_series(
    series: &CtSeries,
    backend: &dyn DicomBackend,
    cancel: &AtomicBool,
    on_write: impl Fn(usize),
) -> Result<(usize, usize), String> {
    let chunk = backend.store_chunk_size().max(1);
    let (mut stored, mut failed) = (0usize, 0usize);
    let mut first_error: Option<String> = None;
    let starts: Vec<usize> = (0..series.len()).step_by(chunk).collect();
    for start in starts {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".to_owned());
        }
        let end = (start + chunk).min(series.len());
        let mut items = (start..end).map(|k| StoreItem {
            number: (k + 1).to_string(),
            object: Ok(series.slice(k)),
        });
        let mut reported = 0usize;
        let result = backend.store_shard(
            CT_IMAGE_STORAGE,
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
    use phantom::{CtOutput, CtParams, Grid, PhantomParams};

    fn render(grid_of: impl Fn(&Anatomy) -> Grid) -> (PhantomRecipe, CtOutput) {
        let recipe = PhantomRecipe::from_seed(3);
        let anatomy = Anatomy::build(&recipe.anatomy);
        let out = CtRenderer::new(CtParams::default())
            .render(&anatomy, &grid_of(&anatomy), None)
            .unwrap();
        (recipe, out)
    }

    fn coarse(a: &Anatomy) -> Grid {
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
        let series = CtSeries::new(
            &out.hu,
            recipe,
            settings,
            ExportUids::for_export(recipe, settings),
            now(),
        );
        for k in (0..series.len()).filter(|k| Some(*k) != skip) {
            be.store_instance_object(&series.slice(k)).unwrap();
        }
        be.sync_paths(std::slice::from_ref(&dir)).unwrap();
        let be: Arc<dyn DicomBackend> = Arc::new(be);
        let (_, volume, window) = super::super::seg_worker::load_series_volume(
            &be,
            &series.uids.study,
            &series.uids.series,
        )
        .expect("series loads");
        assert_eq!(window, Some((40.0, 80.0)));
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
        let (dz, dy, dx) = v.spacing;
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
        let series = CtSeries::new(
            &out.hu,
            &recipe,
            &settings,
            ExportUids::for_export(&recipe, &settings),
            now(),
        );
        let obj = series.slice(0);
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
            anatomy: PhantomParams::from_seed(4),
            ..recipe
        };
        assert_ne!(ExportUids::for_export(&other, &det).series, a.series);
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
