//! MetaImage → DICOM (plan-79 Phase 3): each file becomes a classic CT or MR
//! Image Storage series, slice by slice, delivered through `dicom_export`.
//!
//! MetaImage carries no identity, so the patient is the one the user typed
//! (by default the folder's placeholder, as the viewer shows it) or the one a
//! folder's import manifest gives (Phase 3c, `dicomhelper::metaimage_manifest`,
//! which also groups files into studies and sets descriptive attributes).
//! The objects say `PatientIdentityRemoved = YES`, and nothing claims an
//! acquisition:
//! `DERIVED\SECONDARY`, no acquisition date, no patient position, no scanner
//! parameters. UIDs are derived from the voxels and the geometry, so
//! converting the same file again gives the same UIDs.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use dicom_core::{PrimitiveValue, VR};
use dicom_dictionary_std::tags;
use log::{info, warn};
use rayon::prelude::*;
use sha2::{Digest, Sha256};

use super::dicom_export::{
    ExportItem, ObjectSet, code, derive_uid, ds, finish, put, put_seq, stage_dir, store_set, strs,
    text, write_files, zip_staged,
};
use super::phantom_export::MANUFACTURER;
use crate::backend::DicomBackend;
use crate::config::StoreLayout;
use crate::dicomhelper::metaimage_manifest::{Attr, ManifestEntry};
use crate::dicomhelper::store_layout::{PathParts, relative_dirs};
use crate::model::metaimage::{self, MetaImageHeader, PixelEncoding};
use crate::ui::export_job::{ExportDestination, ExportEvent};
use crate::ui::metaimage_list::ConvertRequest;

pub(super) const CT_IMAGE_STORAGE: &str = "1.2.840.10008.5.1.4.1.1.2";
pub(super) const MR_IMAGE_STORAGE: &str = "1.2.840.10008.5.1.4.1.1.4";
/// The folder layout of a folder or zip conversion, as the phantom export's.
const OUTPUT_LAYOUT: StoreLayout = StoreLayout::PatientStudySeries;
/// LO values hold 64 characters.
const LO_CHARS: usize = 64;

/// Who the converted series belong to.
#[derive(Clone, Debug)]
pub(super) struct Identity {
    pub patient_id: String,
    pub patient_name: String,
}

/// Who a converted series belongs to, which study it joins, and what the
/// manifest adds.
#[derive(Clone, Debug)]
pub(super) struct SeriesMeta {
    pub identity: Identity,
    pub scope: StudyScope,
    pub series_number: u32,
    /// From the manifest: written after (and over) the converter's defaults.
    pub attributes: Vec<Attr>,
    /// The identity came from a manifest, not from the form.
    pub from_manifest: bool,
}

impl SeriesMeta {
    /// The series of `entry`, a file of the manifest of `folder`.
    pub fn from_manifest(entry: &ManifestEntry<'_>, folder: &Path) -> Self {
        Self {
            identity: Identity {
                patient_id: entry.patient.id.clone(),
                patient_name: entry.patient.name.clone(),
            },
            scope: StudyScope::Manifest {
                folder: folder.to_path_buf(),
                study_index: entry.study_index,
            },
            series_number: entry.series_index as u32 + 1,
            attributes: entry.attributes().cloned().collect(),
            from_manifest: true,
        }
    }

    fn attr(&self, keyword: &str) -> Option<String> {
        crate::dicomhelper::metaimage_manifest::text_of(&self.attributes, keyword)
    }
}

/// The UIDs of one converted file.
pub(super) struct SeriesUids {
    key: [u8; 32],
    pub study: String,
    pub frame_of_reference: String,
    pub series: String,
}

impl SeriesUids {
    /// `content` is the file's [`content_key`]. `study_scope` is what one
    /// study (and frame of reference) spans: the folder, or the file itself.
    pub fn new(
        content: &[u8; 32],
        modality: &str,
        enc: &PixelEncoding,
        patient_id: &str,
        study_scope: &[u8],
    ) -> Self {
        let study: [u8; 32] = Sha256::new()
            .chain_update("metaimage-study")
            .chain_update(patient_id.as_bytes())
            .chain_update([0])
            .chain_update(study_scope)
            .finalize()
            .into();
        let key: [u8; 32] = Sha256::new()
            .chain_update("metaimage-series")
            .chain_update(study)
            .chain_update(content)
            .chain_update(modality.as_bytes())
            .chain_update([u8::from(enc.signed)])
            .chain_update(enc.slope.to_be_bytes())
            .chain_update(enc.intercept.to_be_bytes())
            .finalize()
            .into();
        Self {
            study: derive_uid(&study, "study", 0),
            frame_of_reference: derive_uid(&study, "for", 0),
            series: derive_uid(&key, "series", 0),
            key,
        }
    }

    pub fn sop(&self, k: usize) -> String {
        derive_uid(&self.key, "image", k as u64)
    }
}

/// A hash of the voxels and the geometry: the same file always hashes alike.
/// Slices are hashed in parallel, then their hashes in order.
pub(super) fn content_key(h: &MetaImageHeader, voxels: &[f32]) -> [u8; 32] {
    let [nx, ny, _] = h.dims;
    let slices: Vec<[u8; 32]> = voxels
        .par_chunks((nx * ny).max(1))
        .map(|s| {
            let mut hasher = Sha256::new();
            let mut buf = Vec::with_capacity(s.len() * 4);
            for v in s {
                buf.extend_from_slice(&v.to_le_bytes());
            }
            hasher.update(&buf);
            hasher.finalize().into()
        })
        .collect();
    let mut hasher = Sha256::new();
    for d in h.dims {
        hasher.update((d as u64).to_be_bytes());
    }
    for v in h
        .spacing
        .iter()
        .chain(&h.offset)
        .chain(h.direction.iter().flatten())
    {
        hasher.update(v.to_be_bytes());
    }
    for s in &slices {
        hasher.update(s);
    }
    hasher.finalize().into()
}

/// `s` cut to `n` characters.
fn cut(s: &str, n: usize) -> String {
    s.chars().take(n).collect::<String>().trim_end().to_owned()
}

/// One file as a DICOM image series; [`ObjectSet::item`] builds slice `k`.
pub(super) struct ImageSeries<'a> {
    h: &'a MetaImageHeader,
    voxels: &'a [f32],
    modality: &'static str,
    sop_class: &'static str,
    enc: PixelEncoding,
    window: (f64, f64),
    meta: &'a SeriesMeta,
    pub uids: SeriesUids,
    series_number: u32,
    study_description: String,
    series_description: String,
    source_name: String,
    date: String,
    time: String,
}

impl<'a> ImageSeries<'a> {
    /// `modality` is `"CT"` or `"MR"`. Fails for a grid DICOM can't hold.
    pub fn new(
        path: &Path,
        h: &'a MetaImageHeader,
        voxels: &'a [f32],
        modality: &'static str,
        meta: &'a SeriesMeta,
        now: chrono::NaiveDateTime,
    ) -> Result<Self, String> {
        let [nx, ny, nz] = h.dims;
        if nx > u16::MAX as usize || ny > u16::MAX as usize {
            return Err(format!(
                "{nx}×{ny} pixels per slice; DICOM rows and columns stop at 65535"
            ));
        }
        if voxels.len() != nx * ny * nz {
            return Err(format!(
                "{} voxels read, the grid has {}",
                voxels.len(),
                nx * ny * nz
            ));
        }
        let sop_class = match modality {
            "CT" => CT_IMAGE_STORAGE,
            "MR" => MR_IMAGE_STORAGE,
            other => return Err(format!("cannot write modality {other}")),
        };
        let enc = PixelEncoding::for_values(voxels);
        let content = content_key(h, voxels);
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "MetaImage".to_owned());
        let source_name = path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| stem.clone());
        let folder_name = |folder: &Path| {
            folder
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| folder.display().to_string())
        };
        let (scope, default_study): (Vec<u8>, String) = match &meta.scope {
            StudyScope::Folder(folder) => (
                folder.to_string_lossy().as_bytes().to_vec(),
                format!("MetaImage {}", folder_name(folder)),
            ),
            StudyScope::File => (content.to_vec(), format!("MetaImage {stem}")),
            StudyScope::Manifest {
                folder,
                study_index,
            } => {
                let mut key = b"manifest\0".to_vec();
                key.extend_from_slice(folder.to_string_lossy().as_bytes());
                key.push(0);
                key.extend_from_slice(&(*study_index as u64).to_be_bytes());
                (key, format!("MetaImage {}", folder_name(folder)))
            }
        };
        let study_description = meta.attr("StudyDescription").unwrap_or(default_study);
        let series_description = meta
            .attr("SeriesDescription")
            .unwrap_or_else(|| stem.clone());
        let series_number = meta
            .attr("SeriesNumber")
            .and_then(|n| n.trim().parse().ok())
            .unwrap_or(meta.series_number);
        Ok(Self {
            h,
            voxels,
            modality,
            sop_class,
            window: metaimage::initial_window(modality, voxels),
            uids: SeriesUids::new(&content, modality, &enc, &meta.identity.patient_id, &scope),
            enc,
            meta,
            series_number,
            study_description: cut(&study_description, LO_CHARS),
            series_description: cut(&series_description, LO_CHARS),
            source_name,
            date: now.format("%Y%m%d").to_string(),
            time: now.format("%H%M%S").to_string(),
        })
    }

    pub fn encoding(&self) -> &PixelEncoding {
        &self.enc
    }

    fn dirs(&self) -> Vec<String> {
        relative_dirs(
            OUTPUT_LAYOUT,
            &PathParts {
                patient_id: &self.meta.identity.patient_id,
                patient_name: &self.meta.identity.patient_name,
                study_date: &self.date,
                study_description: &self.study_description,
                study_uid: &self.uids.study,
                modality: self.modality,
                series_description: &self.series_description,
                series_uid: &self.uids.series,
            },
        )
    }

    /// The instance of slice `k` (0 = the volume's first slice).
    fn slice(&self, k: usize) -> dicom_object::DefaultDicomObject {
        let h = self.h;
        let [nx, ny, _] = h.dims;
        let [dx, dy, dz] = h.spacing;
        let [row, col, normal] = h.direction;
        let ipp: [f64; 3] = std::array::from_fn(|c| h.offset[c] + k as f64 * dz * normal[c]);
        let sop_uid = self.uids.sop(k);
        let slice_voxels = &self.voxels[k * nx * ny..(k + 1) * nx * ny];
        let pixels: Vec<u16> = slice_voxels.iter().map(|&v| self.enc.stored(v)).collect();

        let mut obj = dicom_object::InMemDicomObject::new_empty();
        let o = &mut obj;
        // SOP common, patient, study, series, equipment.
        put(o, tags::SPECIFIC_CHARACTER_SET, VR::CS, text("ISO_IR 192"));
        put(o, tags::INSTANCE_CREATION_DATE, VR::DA, text(&self.date));
        put(o, tags::INSTANCE_CREATION_TIME, VR::TM, text(&self.time));
        put(o, tags::SOP_CLASS_UID, VR::UI, text(self.sop_class));
        put(o, tags::SOP_INSTANCE_UID, VR::UI, text(&sop_uid));
        for tag in [tags::STUDY_DATE, tags::SERIES_DATE, tags::CONTENT_DATE] {
            put(o, tag, VR::DA, text(&self.date));
        }
        for tag in [tags::STUDY_TIME, tags::SERIES_TIME, tags::CONTENT_TIME] {
            put(o, tag, VR::TM, text(&self.time));
        }
        put(o, tags::ACCESSION_NUMBER, VR::SH, text(""));
        put(o, tags::MODALITY, VR::CS, text(self.modality));
        put(o, tags::MANUFACTURER, VR::LO, text(MANUFACTURER));
        put(o, tags::REFERRING_PHYSICIAN_NAME, VR::PN, text(""));
        put(
            o,
            tags::STUDY_DESCRIPTION,
            VR::LO,
            text(&self.study_description),
        );
        put(
            o,
            tags::SERIES_DESCRIPTION,
            VR::LO,
            text(&self.series_description),
        );
        put(
            o,
            tags::SOFTWARE_VERSIONS,
            VR::LO,
            text(&format!("dicom-browser {}", env!("CARGO_PKG_VERSION"))),
        );
        put(
            o,
            tags::PATIENT_NAME,
            VR::PN,
            text(&self.meta.identity.patient_name),
        );
        put(
            o,
            tags::PATIENT_ID,
            VR::LO,
            text(&self.meta.identity.patient_id),
        );
        put(o, tags::PATIENT_BIRTH_DATE, VR::DA, text(""));
        put(o, tags::PATIENT_SEX, VR::CS, text(""));
        put(o, tags::PATIENT_IDENTITY_REMOVED, VR::CS, text("YES"));
        put(
            o,
            tags::DEIDENTIFICATION_METHOD,
            VR::LO,
            text(if self.meta.from_manifest {
                "Converted from MetaImage; identity from an import manifest"
            } else {
                "Synthetic identity: converted from MetaImage, no source identity"
            }),
        );
        if self.meta.attributes.iter().any(|a| a.characteristic) {
            // Age, sex, size, weight or ethnic groups are kept (PS3.15 E.3.6).
            put_seq(
                o,
                tags::DEIDENTIFICATION_METHOD_CODE_SEQUENCE,
                vec![code(
                    "113108",
                    "DCM",
                    "Retain Patient Characteristics Option",
                )],
            );
        }
        put(o, tags::STUDY_INSTANCE_UID, VR::UI, text(&self.uids.study));
        put(
            o,
            tags::SERIES_INSTANCE_UID,
            VR::UI,
            text(&self.uids.series),
        );
        put(o, tags::STUDY_ID, VR::SH, text(""));
        put(
            o,
            tags::SERIES_NUMBER,
            VR::IS,
            text(&self.series_number.to_string()),
        );
        put(o, tags::INSTANCE_NUMBER, VR::IS, text(&(k + 1).to_string()));
        put(o, tags::PATIENT_POSITION, VR::CS, text(""));
        put(
            o,
            tags::FRAME_OF_REFERENCE_UID,
            VR::UI,
            text(&self.uids.frame_of_reference),
        );
        put(o, tags::POSITION_REFERENCE_INDICATOR, VR::LO, text(""));

        // General image: derived, from which file.
        let mut image_type = vec!["DERIVED".to_owned(), "SECONDARY".to_owned()];
        if self.modality == "CT" {
            // CT Image Type value 3 is AXIAL or LOCALIZER (PS3.3 C.8.2.1.1.1).
            image_type.push("AXIAL".to_owned());
        }
        put(o, tags::IMAGE_TYPE, VR::CS, strs(image_type));
        put(
            o,
            tags::DERIVATION_DESCRIPTION,
            VR::ST,
            text(&format!("Converted from MetaImage {}", self.source_name)),
        );
        put(o, tags::ACQUISITION_NUMBER, VR::IS, text(""));
        if self.enc.lossy {
            put(o, tags::LOSSY_IMAGE_COMPRESSION, VR::CS, text("01"));
            put(
                o,
                tags::IMAGE_COMMENTS,
                VR::LT,
                text(&format!(
                    "Values quantised to 16 bits on conversion, step {}",
                    ds(self.enc.slope)
                )),
            );
        }

        // Image plane.
        put(o, tags::SLICE_THICKNESS, VR::DS, text(&ds(dz)));
        put(o, tags::SPACING_BETWEEN_SLICES, VR::DS, text(&ds(dz)));
        put(o, tags::IMAGE_POSITION_PATIENT, VR::DS, strs(ipp.map(ds)));
        put(
            o,
            tags::IMAGE_ORIENTATION_PATIENT,
            VR::DS,
            strs([row[0], row[1], row[2], col[0], col[1], col[2]].map(ds)),
        );
        let location: f64 = (0..3).map(|c| ipp[c] * normal[c]).sum();
        put(o, tags::SLICE_LOCATION, VR::DS, text(&ds(location)));
        put(o, tags::PIXEL_SPACING, VR::DS, strs([ds(dy), ds(dx)]));

        // CT / MR image: the required attributes, empty where nothing is known.
        match self.modality {
            "CT" => {
                put(o, tags::KVP, VR::DS, text(""));
                put(o, tags::RESCALE_TYPE, VR::LO, text("HU"));
            }
            _ => {
                put(o, tags::SCANNING_SEQUENCE, VR::CS, text("RM"));
                put(o, tags::SEQUENCE_VARIANT, VR::CS, text("NONE"));
                put(o, tags::SCAN_OPTIONS, VR::CS, text(""));
                put(o, tags::MR_ACQUISITION_TYPE, VR::CS, text(""));
                put(o, tags::REPETITION_TIME, VR::DS, text(""));
                put(o, tags::ECHO_TIME, VR::DS, text(""));
                put(o, tags::ECHO_TRAIN_LENGTH, VR::IS, text(""));
            }
        }

        // Image pixel.
        put(
            o,
            tags::SAMPLES_PER_PIXEL,
            VR::US,
            PrimitiveValue::from(1u16),
        );
        put(
            o,
            tags::PHOTOMETRIC_INTERPRETATION,
            VR::CS,
            text("MONOCHROME2"),
        );
        put(o, tags::ROWS, VR::US, PrimitiveValue::from(ny as u16));
        put(o, tags::COLUMNS, VR::US, PrimitiveValue::from(nx as u16));
        put(o, tags::BITS_ALLOCATED, VR::US, PrimitiveValue::from(16u16));
        put(o, tags::BITS_STORED, VR::US, PrimitiveValue::from(16u16));
        put(o, tags::HIGH_BIT, VR::US, PrimitiveValue::from(15u16));
        put(
            o,
            tags::PIXEL_REPRESENTATION,
            VR::US,
            PrimitiveValue::from(u16::from(self.enc.signed)),
        );
        // Rescale is not part of the MR Image IOD; written for MR too, since
        // readers (this one included) apply it, and quantised data need it.
        put(
            o,
            tags::RESCALE_INTERCEPT,
            VR::DS,
            text(&ds(self.enc.intercept)),
        );
        put(o, tags::RESCALE_SLOPE, VR::DS, text(&ds(self.enc.slope)));
        let (wc, ww) = self.window;
        put(o, tags::WINDOW_CENTER, VR::DS, text(&ds(wc)));
        put(o, tags::WINDOW_WIDTH, VR::DS, text(&ds(ww.max(1.0))));
        put(
            o,
            tags::PIXEL_DATA,
            VR::OW,
            PrimitiveValue::U16(pixels.into()),
        );
        // The manifest's attributes last, over the defaults above (the
        // allowlist keeps them off UIDs, geometry and pixels).
        for a in &self.meta.attributes {
            put(o, a.tag, a.vr, a.value.clone());
        }
        finish(obj, self.sop_class, &sop_uid)
    }
}

impl ObjectSet for ImageSeries<'_> {
    fn len(&self) -> usize {
        self.h.dims[2]
    }

    fn sop_class(&self, _: usize) -> &str {
        self.sop_class
    }

    fn item(&self, k: usize) -> ExportItem {
        ExportItem {
            dirs: self.dirs(),
            file_name: format!("{}_{:04}.dcm", self.modality, k + 1),
            object: self.slice(k),
        }
    }
}

/// What one study spans.
#[derive(Clone, Debug)]
pub(super) enum StudyScope {
    /// Every file of the folder: one study, one frame of reference.
    Folder(PathBuf),
    /// Each file on its own.
    File,
    /// A study of the folder's manifest, by its position under its patient.
    Manifest { folder: PathBuf, study_index: usize },
}

/// Convert the request's files one after another (one volume in memory at a
/// time), reporting to the list tab. `connection` is the active connection
/// and its address, for [`ExportDestination::ActiveConnection`].
pub(super) fn run_conversion(
    req: ConvertRequest,
    connection: Option<(Arc<dyn DicomBackend>, String)>,
    ctx: egui::Context,
) {
    let report = |event: ExportEvent| {
        let _ = req.reply.send(event);
        ctx.request_repaint();
    };
    let cancelled = || req.cancel.load(Ordering::Relaxed);
    if req.destination == ExportDestination::ActiveConnection && connection.is_none() {
        report(ExportEvent::Failed(
            "no browser tab is connected".to_owned(),
        ));
        return;
    }
    let form = |i: usize| SeriesMeta {
        identity: Identity {
            patient_id: req.patient_id.trim().to_owned(),
            patient_name: req.patient_name.trim().to_owned(),
        },
        scope: if req.study_per_file {
            StudyScope::File
        } else {
            StudyScope::Folder(req.folder.clone())
        },
        series_number: i as u32 + 1,
        attributes: Vec::new(),
        from_manifest: false,
    };
    let now = chrono::Local::now().naive_local();
    let n = req.files.len().max(1) as f32;
    let stage =
        matches!(req.destination, ExportDestination::Zip(_)).then(|| stage_dir("metaimage"));
    let mut zipped: Vec<PathBuf> = Vec::new();
    let (mut written, mut failed, mut skipped) = (0usize, 0usize, 0usize);

    for (i, (path, choice)) in req.files.iter().enumerate() {
        if cancelled() {
            break;
        }
        let name = path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        let progress = |what: &str, f: f32| {
            report(ExportEvent::Progress {
                label: format!("{} of {}: {name}, {what}", i + 1, req.files.len()),
                fraction: (i as f32 + f) / n,
            })
        };
        progress("reading", 0.0);
        let loaded = metaimage::read_header(path)
            .and_then(|h| metaimage::read_voxels(path, &h, &req.cancel).map(|v| (h, v)));
        let (header, voxels) = match loaded {
            Ok(x) => x,
            Err(_) if cancelled() => break,
            Err(e) => {
                warn!("[MHA] convert {}: {e}", path.display());
                report(ExportEvent::Notice(format!("{name}: skipped, {e}")));
                skipped += 1;
                continue;
            }
        };
        let entry = req.manifest.as_deref().and_then(|m| m.entry(&name));
        let meta = match &entry {
            Some(e) => SeriesMeta::from_manifest(e, &req.folder),
            None => {
                if req.manifest.is_some() {
                    report(ExportEvent::Notice(format!(
                        "{name}: not in the manifest, converted with the form's patient"
                    )));
                }
                form(i)
            }
        };
        let modality = choice.resolve(&header, &voxels);
        let series = match ImageSeries::new(path, &header, &voxels, modality, &meta, now) {
            Ok(s) => s,
            Err(e) => {
                report(ExportEvent::Notice(format!("{name}: skipped, {e}")));
                skipped += 1;
                continue;
            }
        };
        let enc = series.encoding();
        if enc.lossy {
            report(ExportEvent::Notice(format!(
                "{name}: values do not fit 16-bit integers, quantised to steps of {}",
                ds(enc.slope)
            )));
        }
        let total = series.len().max(1) as f32;
        let on_write = |done: usize| progress("writing", done as f32 / total);
        let result = match (&req.destination, &stage) {
            (ExportDestination::Folder(root), _) => {
                write_files(&series, root, &req.cancel, on_write).map(|f| (f.len(), 0))
            }
            (ExportDestination::Zip(_), Some(stage)) => {
                write_files(&series, stage, &req.cancel, on_write).map(|f| {
                    let n = f.len();
                    zipped.extend(f);
                    (n, 0)
                })
            }
            (ExportDestination::ActiveConnection, _) => match &connection {
                Some((be, _)) => store_set(&series, be.as_ref(), &req.cancel, on_write),
                None => Err("no browser tab is connected".to_owned()),
            },
            (ExportDestination::Zip(_), None) => unreachable!("a zip conversion has a stage"),
        };
        match result {
            Ok((ok, bad)) => {
                info!(
                    "[MHA] converted {} as {modality} series {} ({ok} written, {bad} failed)",
                    path.display(),
                    series.uids.series
                );
                written += ok;
                failed += bad;
            }
            Err(_) if cancelled() => break,
            Err(e) => {
                warn!("[MHA] convert {}: {e}", path.display());
                report(ExportEvent::Notice(format!("{name}: {e}")));
                failed += series.len();
            }
        }
    }

    let location = match &req.destination {
        ExportDestination::Folder(root) => Ok(root.display().to_string()),
        ExportDestination::Zip(dest) if !cancelled() && !zipped.is_empty() => {
            let stage = stage.as_deref().expect("a zip conversion has a stage");
            zip_staged(stage, &zipped, dest).map(|_| dest.display().to_string())
        }
        ExportDestination::Zip(dest) => Ok(dest.display().to_string()),
        ExportDestination::ActiveConnection => Ok(connection
            .as_ref()
            .map(|(_, a)| a.clone())
            .unwrap_or_default()),
    };
    if let Some(stage) = &stage {
        let _ = std::fs::remove_dir_all(stage);
    }
    if cancelled() {
        info!("[MHA] conversion cancelled after {written} instances");
        return;
    }
    match location {
        Err(e) => report(ExportEvent::Failed(e)),
        Ok(_) if written == 0 => report(ExportEvent::Failed(if skipped > 0 {
            "no file could be converted (see the notes above)".to_owned()
        } else {
            "nothing was written".to_owned()
        })),
        Ok(location) => report(ExportEvent::Done {
            written,
            failed,
            location,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    use std::sync::atomic::AtomicBool;

    use crate::backend::filesystem::FilesystemBackend;
    use crate::backend::watch::WatchableRoot;
    use crate::config::FileSystemConfig;
    use crate::model::metaimage::ModalityChoice;

    struct Dir(PathBuf);
    impl Dir {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!("dcmb-mha-x-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A 4×3×5 file of `element` values from `value(i, j, k)`, oblique.
    fn write_mha(
        dir: &Path,
        name: &str,
        element: &str,
        enc: impl Fn(f64) -> Vec<u8>,
        value: impl Fn(usize, usize, usize) -> f64,
    ) -> PathBuf {
        let (c, s) = (20f64.to_radians().cos(), 20f64.to_radians().sin());
        let path = dir.join(name);
        let mut f = std::fs::File::create(&path).unwrap();
        write!(
            f,
            "NDims = 3\nDimSize = 4 3 5\nElementSpacing = 0.5 0.75 2.5\n\
             Offset = -10 20 -30\nTransformMatrix = {c} {s} 0 {} {c} 0 0 0 1\n\
             ElementType = {element}\nElementDataFile = LOCAL\n",
            -s
        )
        .unwrap();
        for k in 0..5 {
            for j in 0..3 {
                for i in 0..4 {
                    f.write_all(&enc(value(i, j, k))).unwrap();
                }
            }
        }
        path
    }

    fn load_back(
        files: &[PathBuf],
        root: &Path,
        study: &str,
        series: &str,
    ) -> crate::model::ImageVolume {
        let be = FilesystemBackend::new(
            FileSystemConfig {
                name: None,
                address: root.to_string_lossy().into_owned(),
                query_on_connect: true,
                default_query: None,
                send_only: false,
                store_layout: StoreLayout::PatientStudySeries,
                watch: crate::config::WatchMode::default(),
            },
            root.join("cache.db"),
        );
        assert!(!files.is_empty());
        be.sync_paths(&[root.to_path_buf()]).unwrap();
        let be: Arc<dyn DicomBackend> = Arc::new(be);
        let (_, volume, _) =
            super::super::seg_worker::load_series_volume(&be, study, series).expect("series loads");
        volume
    }

    fn identity() -> Identity {
        Identity {
            patient_id: "MHA-TEST".into(),
            patient_name: "MHA^test".into(),
        }
    }

    /// MHA → DICOM → `ImageVolume`: the same geometry as the MHA read
    /// directly, and the same values (exactly for integers, within half a
    /// step for floats).
    #[test]
    fn converted_series_loads_back() {
        type Encode = Box<dyn Fn(f64) -> Vec<u8>>;
        let dir = Dir::new();
        let cases: [(&str, &str, Encode, &str); 3] = [
            (
                "ct.mha",
                "MET_SHORT",
                Box::new(|v| (v as i16).to_le_bytes().to_vec()),
                "CT",
            ),
            (
                "mr.mha",
                "MET_USHORT",
                Box::new(|v| (v as u16).to_le_bytes().to_vec()),
                "MR",
            ),
            (
                "f.mha",
                "MET_FLOAT",
                Box::new(|v| (v as f32).to_le_bytes().to_vec()),
                "MR",
            ),
        ];
        for (name, element, enc, modality) in cases {
            let value = |i: usize, j: usize, k: usize| match element {
                "MET_SHORT" => -1024.0 + (i + 10 * j + 100 * k) as f64 * 7.0,
                "MET_USHORT" => 40000.0 + (i + 4 * j + 12 * k) as f64,
                _ => 0.1 * (i + 4 * j + 12 * k) as f64,
            };
            let path = write_mha(&dir.0, name, element, enc, value);
            let h = metaimage::read_header(&path).unwrap();
            let voxels = metaimage::read_voxels(&path, &h, &AtomicBool::new(false)).unwrap();
            let meta = SeriesMeta {
                identity: identity(),
                scope: StudyScope::Folder(dir.0.clone()),
                series_number: 1,
                attributes: Vec::new(),
                from_manifest: false,
            };
            let series = ImageSeries::new(
                &path,
                &h,
                &voxels,
                modality,
                &meta,
                chrono::NaiveDate::from_ymd_opt(2026, 1, 2)
                    .unwrap()
                    .and_hms_opt(3, 4, 5)
                    .unwrap(),
            )
            .unwrap();
            let root = dir.0.join(format!("out-{name}"));
            let files = write_files(&series, &root, &AtomicBool::new(false), |_| {}).unwrap();
            assert_eq!(files.len(), 5);
            let v = load_back(&files, &root, &series.uids.study, &series.uids.series);

            let direct = metaimage::to_image_volume(&h, voxels.clone(), modality);
            assert_eq!(v.data.dim(), direct.data.dim(), "{name}");
            for c in 0..3 {
                assert!(
                    (v.origin[c] - direct.origin[c]).abs() < 1e-3,
                    "{name} origin"
                );
            }
            let (a, b) = (v.iop.unwrap(), direct.iop.unwrap());
            for c in 0..6 {
                assert!((a[c] - b[c]).abs() < 1e-5, "{name} iop {a:?} vs {b:?}");
            }
            let (dz, dy, dx) = v.geometry.uniform_spacing().expect("uniform");
            assert_eq!((dz, dy, dx), (2.5, 0.75, 0.5), "{name}");
            let tol = if series.encoding().lossy {
                series.encoding().slope / 2.0 + 1e-6
            } else {
                0.0
            };
            for (got, want) in v.data.iter().zip(direct.data.iter()) {
                assert!(
                    (*got as f64 - *want as f64).abs() <= tol,
                    "{name}: {got} vs {want}"
                );
            }
            assert_eq!(series.encoding().lossy, element == "MET_FLOAT", "{name}");
            assert_eq!(v.modality.as_deref(), Some(modality), "{name}");
        }
    }

    /// The whole job, twice: the same UIDs each time, a Done event, and
    /// files of one folder in one study.
    #[test]
    fn conversion_is_deterministic() {
        let dir = Dir::new();
        let a = write_mha(
            &dir.0,
            "a.mha",
            "MET_SHORT",
            |v| (v as i16).to_le_bytes().to_vec(),
            |i, _, _| i as f64,
        );
        let b = write_mha(
            &dir.0,
            "b.mha",
            "MET_SHORT",
            |v| (v as i16).to_le_bytes().to_vec(),
            |_, j, _| j as f64,
        );
        let run = |out: &Path, study_per_file: bool| {
            let (tx, rx) = std::sync::mpsc::channel();
            run_conversion(
                ConvertRequest {
                    files: vec![
                        (a.clone(), ModalityChoice::Ct),
                        (b.clone(), ModalityChoice::Ct),
                    ],
                    folder: dir.0.clone(),
                    patient_id: "MHA-TEST".into(),
                    patient_name: "MHA^test".into(),
                    study_per_file,
                    manifest: None,
                    destination: ExportDestination::Folder(out.to_path_buf()),
                    reply: tx,
                    cancel: Arc::new(AtomicBool::new(false)),
                },
                None,
                egui::Context::default(),
            );
            let events: Vec<ExportEvent> = rx.try_iter().collect();
            assert!(
                matches!(
                    events.last(),
                    Some(ExportEvent::Done {
                        written: 10,
                        failed: 0,
                        ..
                    })
                ),
                "the job ends with Done"
            );
            let mut uids: Vec<(String, String, String)> = walk(out)
                .iter()
                .map(|p| {
                    let o = dicom_object::open_file(p).unwrap();
                    let s = |t| o.element(t).unwrap().to_str().unwrap().trim().to_owned();
                    (
                        s(tags::STUDY_INSTANCE_UID),
                        s(tags::SERIES_INSTANCE_UID),
                        s(tags::SOP_INSTANCE_UID),
                    )
                })
                .collect();
            uids.sort();
            uids
        };
        let first = run(&dir.0.join("out1"), false);
        let again = run(&dir.0.join("out2"), false);
        assert_eq!(first, again, "same file, same UIDs");
        let studies: std::collections::BTreeSet<_> = first.iter().map(|u| &u.0).collect();
        let series: std::collections::BTreeSet<_> = first.iter().map(|u| &u.1).collect();
        assert_eq!(
            (studies.len(), series.len()),
            (1, 2),
            "one study per folder"
        );
        let per_file = run(&dir.0.join("out3"), true);
        let studies: std::collections::BTreeSet<_> = per_file.iter().map(|u| &u.0).collect();
        assert_eq!(studies.len(), 2, "one study per file");
    }

    #[test]
    fn unreadable_files_are_noted_and_skipped() {
        let dir = Dir::new();
        let good = write_mha(
            &dir.0,
            "g.mha",
            "MET_SHORT",
            |v| (v as i16).to_le_bytes().to_vec(),
            |_, _, _| 1.0,
        );
        let bad = dir.0.join("bad.mha");
        std::fs::write(&bad, "not a header").unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        run_conversion(
            ConvertRequest {
                files: vec![(bad, ModalityChoice::Auto), (good, ModalityChoice::Auto)],
                folder: dir.0.clone(),
                patient_id: "P".into(),
                patient_name: "P".into(),
                study_per_file: false,
                manifest: None,
                destination: ExportDestination::Folder(dir.0.join("out")),
                reply: tx,
                cancel: Arc::new(AtomicBool::new(false)),
            },
            None,
            egui::Context::default(),
        );
        let events: Vec<ExportEvent> = rx.try_iter().collect();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, ExportEvent::Notice(m) if m.starts_with("bad.mha: skipped")))
        );
        assert!(matches!(
            events.last(),
            Some(ExportEvent::Done { written: 5, .. })
        ));
    }

    /// With a manifest: its patients, studies and attributes; a file it does
    /// not list gets the form's patient and a notice.
    #[test]
    fn manifest_sets_patients_studies_and_attributes() {
        use crate::dicomhelper::metaimage_manifest::{self, FORMAT};
        let dir = Dir::new();
        let short = |v: f64| (v as i16).to_le_bytes().to_vec();
        for (name, k) in [("a.mha", 1.0), ("b.mha", 2.0), ("c.mha", 3.0)] {
            write_mha(&dir.0, name, "MET_SHORT", short, move |i, _, _| {
                i as f64 * k
            });
        }
        let text = format!(
            r#"{{"format": "{FORMAT}", "version": 1, "patients": [
              {{ "attributes": {{ "PatientID": "P1", "PatientName": "One^Test", "PatientSex": "M",
                                  "EthnicGroups": ["Group A", "Group B"] }},
                 "studies": [{{ "attributes": {{ "PatientAge": "036M", "StudyDescription": "Head" }},
                   "series": [{{ "file": "a.mha", "modality": "CT",
                     "attributes": {{ "SeriesDescription": "Alpha", "SeriesNumber": 7 }} }}] }}] }},
              {{ "attributes": {{ "PatientID": "P2" }},
                 "studies": [{{ "series": [{{ "file": "b.mha" }}] }}] }}
            ]}}"#
        );
        let manifest = Arc::new(metaimage_manifest::parse(&text, &dir.0).expect("valid"));
        let out = dir.0.join("out");
        let (tx, rx) = std::sync::mpsc::channel();
        run_conversion(
            ConvertRequest {
                files: ["a.mha", "b.mha", "c.mha"]
                    .map(|n| (dir.0.join(n), ModalityChoice::Ct))
                    .to_vec(),
                folder: dir.0.clone(),
                patient_id: "FORM".into(),
                patient_name: "Form^Patient".into(),
                study_per_file: false,
                manifest: Some(manifest),
                destination: ExportDestination::Folder(out.clone()),
                reply: tx,
                cancel: Arc::new(AtomicBool::new(false)),
            },
            None,
            egui::Context::default(),
        );
        let events: Vec<ExportEvent> = rx.try_iter().collect();
        assert!(events.iter().any(
            |e| matches!(e, ExportEvent::Notice(m) if m.starts_with("c.mha: not in the manifest"))
        ));
        assert!(matches!(
            events.last(),
            Some(ExportEvent::Done { written: 15, .. })
        ));

        // The first slice of each series, by patient ID.
        let mut by_patient = std::collections::BTreeMap::new();
        for p in walk(&out) {
            let o = dicom_object::open_file(&p).unwrap();
            let s = |t| {
                o.element(t)
                    .ok()
                    .map(|e| e.to_str().unwrap().trim().to_owned())
            };
            if s(tags::INSTANCE_NUMBER).as_deref() == Some("1") {
                by_patient.insert(s(tags::PATIENT_ID).unwrap(), o);
            }
        }
        assert_eq!(
            by_patient.keys().map(String::as_str).collect::<Vec<_>>(),
            ["FORM", "P1", "P2"]
        );
        let get = |id: &str, t| {
            by_patient[id]
                .element(t)
                .ok()
                .map(|e| e.to_str().unwrap().trim().to_owned())
        };
        assert_eq!(get("P1", tags::PATIENT_NAME).as_deref(), Some("One^Test"));
        assert_eq!(get("P1", tags::PATIENT_SEX).as_deref(), Some("M"));
        assert_eq!(
            get("P1", tags::ETHNIC_GROUPS).as_deref(),
            Some("Group A\\Group B")
        );
        assert_eq!(get("P1", tags::PATIENT_AGE).as_deref(), Some("036M"));
        assert_eq!(get("P1", tags::STUDY_DESCRIPTION).as_deref(), Some("Head"));
        assert_eq!(
            get("P1", tags::SERIES_DESCRIPTION).as_deref(),
            Some("Alpha")
        );
        assert_eq!(get("P1", tags::SERIES_NUMBER).as_deref(), Some("7"));
        assert_eq!(
            get("P1", tags::PATIENT_IDENTITY_REMOVED).as_deref(),
            Some("YES")
        );
        let codes = by_patient["P1"]
            .element(tags::DEIDENTIFICATION_METHOD_CODE_SEQUENCE)
            .expect("characteristics kept: 113108")
            .items()
            .unwrap()
            .to_vec();
        assert_eq!(
            codes[0]
                .element(tags::CODE_VALUE)
                .unwrap()
                .to_str()
                .unwrap()
                .trim(),
            "113108"
        );
        // P2 sets no characteristic; the form's patient has none either.
        for id in ["P2", "FORM"] {
            assert!(
                by_patient[id]
                    .element(tags::DEIDENTIFICATION_METHOD_CODE_SEQUENCE)
                    .is_err(),
                "{id}"
            );
        }
        assert_eq!(get("P2", tags::SERIES_DESCRIPTION).as_deref(), Some("b"));
        assert_eq!(
            get("FORM", tags::PATIENT_NAME).as_deref(),
            Some("Form^Patient")
        );
        let studies: std::collections::BTreeSet<_> = ["P1", "P2", "FORM"]
            .iter()
            .map(|id| get(id, tags::STUDY_INSTANCE_UID).unwrap())
            .collect();
        assert_eq!(
            studies.len(),
            3,
            "a study per manifest study, and the form's"
        );
    }

    fn walk(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                out.extend(walk(&p));
            } else if p.extension().is_some_and(|x| x == "dcm") {
                out.push(p);
            }
        }
        out
    }
}
