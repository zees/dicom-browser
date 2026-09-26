use std::sync::Arc;

use crate::app::trans_move_worker::spawn_trans_move_worker;
use crate::backend::trans_move::{
    LocalTransMoveInstance, LocalTransMoveSeries, TransMoveInstance, TransMoveRequest,
    TransMoveSeries, TransMoveSource, TransMoveSpec, TransMoveStudy, TransMoveTransport,
};
use crate::backend::{DicomBackend, resolve_address};
use crate::config::{AppSettings, Connection, FileSystemConfig, StoreLayout};
use crate::ui::address_bar::should_persist_in_server_history;
use dicom_object::open_file as dicom_open_file;

use super::DicomBrowserApp;
use super::types::{DiffSelection, DiffSource};

impl DicomBrowserApp {
    /// Build a `TransMoveSpec` from the tree selection indices.
    pub(super) fn build_trans_move_spec(
        &self,
        pi: usize,
        si: Option<usize>,
        ri: Option<usize>,
        ii: Option<usize>,
    ) -> Option<TransMoveSpec> {
        let backend = self.browser_tabs[self.active_browser].backend.as_ref()?;
        let source_label = format!(
            "{} — {}",
            backend.name(),
            self.build_scope_label(pi, si, ri, ii)
        );

        let studies = match (si, ri, ii) {
            // Single instance
            (Some(si), Some(ri), Some(ii)) => {
                let study = &self.browser_tabs[self.active_browser].patients[pi].studies[si];
                let series = &study.series[ri];
                let inst = &series.instances[ii];
                vec![TransMoveStudy {
                    study_uid: study.study_instance_uid.clone(),
                    series: vec![TransMoveSeries {
                        series_uid: series.series_instance_uid.clone(),
                        series_label: format!(
                            "[{}] {} – {}",
                            series.modality, series.series_number, series.series_description
                        ),
                        modality: series.modality.clone(),
                        instances: vec![TransMoveInstance {
                            sop_uid: inst.sop_instance_uid.clone(),
                            sop_class_uid: inst.sop_class_uid.clone(),
                            instance_number: inst.instance_number.clone(),
                        }],
                    }],
                }]
            }
            // Single series (instances may or may not be loaded)
            (Some(si), Some(ri), None) => {
                let study = &self.browser_tabs[self.active_browser].patients[pi].studies[si];
                let series = &study.series[ri];
                let instances = series
                    .instances
                    .iter()
                    .map(|i| TransMoveInstance {
                        sop_uid: i.sop_instance_uid.clone(),
                        sop_class_uid: i.sop_class_uid.clone(),
                        instance_number: i.instance_number.clone(),
                    })
                    .collect();
                vec![TransMoveStudy {
                    study_uid: study.study_instance_uid.clone(),
                    series: vec![TransMoveSeries {
                        series_uid: series.series_instance_uid.clone(),
                        series_label: format!(
                            "[{}] {} – {}",
                            series.modality, series.series_number, series.series_description
                        ),
                        modality: series.modality.clone(),
                        instances,
                    }],
                }]
            }
            // Single study (series may or may not be loaded)
            (Some(si), None, _) => {
                let study = &self.browser_tabs[self.active_browser].patients[pi].studies[si];
                let series = study
                    .series
                    .iter()
                    .map(|s| {
                        let instances = s
                            .instances
                            .iter()
                            .map(|i| TransMoveInstance {
                                sop_uid: i.sop_instance_uid.clone(),
                                sop_class_uid: i.sop_class_uid.clone(),
                                instance_number: i.instance_number.clone(),
                            })
                            .collect();
                        TransMoveSeries {
                            series_uid: s.series_instance_uid.clone(),
                            series_label: format!(
                                "[{}] {} – {}",
                                s.modality, s.series_number, s.series_description
                            ),
                            modality: s.modality.clone(),
                            instances,
                        }
                    })
                    .collect();
                vec![TransMoveStudy {
                    study_uid: study.study_instance_uid.clone(),
                    series,
                }]
            }
            // Patient — all studies
            (None, _, _) => self.browser_tabs[self.active_browser].patients[pi]
                .studies
                .iter()
                .map(|study| {
                    let series = study
                        .series
                        .iter()
                        .map(|s| {
                            let instances = s
                                .instances
                                .iter()
                                .map(|i| TransMoveInstance {
                                    sop_uid: i.sop_instance_uid.clone(),
                                    sop_class_uid: i.sop_class_uid.clone(),
                                    instance_number: i.instance_number.clone(),
                                })
                                .collect();
                            TransMoveSeries {
                                series_uid: s.series_instance_uid.clone(),
                                series_label: format!(
                                    "[{}] {} – {}",
                                    s.modality, s.series_number, s.series_description
                                ),
                                modality: s.modality.clone(),
                                instances,
                            }
                        })
                        .collect();
                    TransMoveStudy {
                        study_uid: study.study_instance_uid.clone(),
                        series,
                    }
                })
                .collect(),
        };

        Some(TransMoveSpec {
            studies,
            source_label,
        })
    }

    pub(super) fn build_scope_label(
        &self,
        pi: usize,
        si: Option<usize>,
        ri: Option<usize>,
        ii: Option<usize>,
    ) -> String {
        let patient = &self.browser_tabs[self.active_browser].patients[pi];
        match (si, ri, ii) {
            (Some(si), Some(ri), Some(ii)) => {
                let inst = &patient.studies[si].series[ri].instances[ii];
                format!("Instance #{}", inst.instance_number)
            }
            (Some(si), Some(ri), None) => {
                let s = &patient.studies[si].series[ri];
                format!("[{}] {}", s.modality, s.series_description)
            }
            (Some(si), None, _) => {
                let study = &patient.studies[si];
                format!("Study {}", study.study_date)
            }
            _ => format!("Patient {}", patient.patient_name),
        }
    }

    pub(super) fn build_trans_move_spec_for_selection(
        &self,
        selection: &DiffSelection,
    ) -> Option<TransMoveSpec> {
        for (pi, patient) in self.browser_tabs[self.active_browser]
            .patients
            .iter()
            .enumerate()
        {
            for (si, study) in patient.studies.iter().enumerate() {
                if study.study_instance_uid != selection.study_uid {
                    continue;
                }
                for (ri, series) in study.series.iter().enumerate() {
                    if series.series_instance_uid != selection.series_uid {
                        continue;
                    }
                    if let Some(ii) = series
                        .instances
                        .iter()
                        .position(|inst| inst.sop_instance_uid == selection.sop_uid)
                    {
                        return self.build_trans_move_spec(pi, Some(si), Some(ri), Some(ii));
                    }
                }
            }
        }
        None
    }

    pub(super) fn build_local_send_context(
        &self,
        path: &std::path::Path,
        label: &str,
    ) -> Result<(TransMoveSpec, TransMoveSource), String> {
        let obj = dicom_open_file(path)
            .map_err(|e| format!("Could not parse local DICOM file {}: {e}", path.display()))?;

        let instance_number = obj
            .element_by_name("InstanceNumber")
            .ok()
            .and_then(|e| e.to_str().ok())
            .map(|s| s.into_owned())
            .unwrap_or_else(|| "1".to_owned());
        let modality = obj
            .element_by_name("Modality")
            .ok()
            .and_then(|e| e.to_str().ok())
            .map(|s| s.into_owned())
            .unwrap_or_default();

        let series_label = if modality.is_empty() {
            label.to_owned()
        } else {
            format!("[{modality}] {label}")
        };

        Ok((
            TransMoveSpec {
                studies: Vec::new(),
                source_label: format!("Local file — {}", path.display()),
            },
            TransMoveSource::LocalFiles(vec![LocalTransMoveSeries {
                series_label,
                modality,
                instances: vec![LocalTransMoveInstance {
                    path: path.to_path_buf(),
                    instance_number,
                }],
            }]),
        ))
    }

    /// Save a typed Direct-mode target that matches no saved connection as a
    /// send-only one (#163), so the Send dialog offers it again next time. It
    /// stays out of the address bar; the settings dialog can edit or delete it.
    fn remember_send_target(&mut self, target: &Connection) {
        let history = &mut self.address_bar.history;
        if !should_persist_in_server_history(target.address())
            || history.iter().any(|c| c.address() == target.address())
        {
            return;
        }
        let mut target = target.clone();
        target.set_send_only(true);
        history.push(target);
        self.persist_address_history();
    }

    /// Called when the user presses Send in the dialog.
    pub(super) fn start_trans_move(&mut self, req: TransMoveRequest, ctx: &egui::Context) {
        // For Direct mode, resolve and build a target backend.
        // For push modes, no target backend is needed.
        let target: Option<Arc<dyn DicomBackend>> = match &req.transport {
            TransMoveTransport::Direct => {
                let resolved = resolve_address(&req.target_address, &self.address_bar.history);
                self.remember_send_target(&resolved.connection);
                Some(crate::backend::build_backend(resolved.connection).backend)
            }
            TransMoveTransport::CMovePush { .. } | TransMoveTransport::SendRsPush { .. } => None,
        };

        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();

        self.trans_move_dialog.mark_running(rx, Arc::clone(&cancel));

        spawn_trans_move_worker(
            req.source,
            target,
            req.spec,
            req.transport,
            cancel,
            tx,
            ctx.clone(),
        );

        self.status = "Transfer started.".to_owned();
    }

    /// Called when the user has picked a folder for "Download…". Starts the
    /// transfer immediately — there is no second dialog to fill in — using a
    /// throwaway filesystem backend built for `dir`.
    pub(super) fn start_download(
        &mut self,
        spec: TransMoveSpec,
        source: TransMoveSource,
        dir: &std::path::Path,
        ctx: &egui::Context,
    ) {
        let cfg = download_target_config(dir, self.download_store_layout);
        let target = crate::backend::build_backend(Connection::FileSystem(cfg)).backend;

        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();

        self.trans_move_dialog
            .open_for_download(spec.clone(), source.clone(), dir.to_path_buf());
        self.trans_move_dialog.mark_running(rx, Arc::clone(&cancel));

        spawn_trans_move_worker(
            source,
            Some(target),
            spec,
            TransMoveTransport::Direct,
            cancel,
            tx,
            ctx.clone(),
        );

        self.status = format!("Download to {} started.", dir.display());
    }
}

impl DicomBrowserApp {
    /// "Download…" from a viewer tab's menu: pick a folder and copy the tab's
    /// instance into it, from the backend (or local file) it was opened from.
    pub(super) fn download_tab_instance(&mut self, source: DiffSource, ctx: &egui::Context) {
        let (spec, source) = match source {
            DiffSource::Remote {
                selection, backend, ..
            } => {
                // The tree gives the nicer series/instance labels when the
                // instance is loaded there; otherwise the UIDs are enough.
                let spec = self
                    .build_trans_move_spec_for_selection(&selection)
                    .unwrap_or_else(|| spec_for_selection(&selection, backend.name()));
                (spec, TransMoveSource::Backend(backend))
            }
            DiffSource::Local { path, label, .. } => {
                match self.build_local_send_context(&path, &label) {
                    Ok(ctx) => ctx,
                    Err(error) => {
                        log::error!("[TAB] Download setup failed: {error}");
                        self.status = error;
                        return;
                    }
                }
            }
        };

        let mut dialog = rfd::FileDialog::new().set_title("Download to folder");
        if let Some(start) = AppSettings::load_or_default().download_start_dir() {
            dialog = dialog.set_directory(start);
        }
        let Some(dir) = dialog.pick_folder() else {
            return;
        };
        AppSettings::remember_download_dir(&dir);

        self.start_download(spec, source, &dir, ctx);
    }
}

/// A single-instance spec built from UIDs alone, for an instance that is not
/// (or no longer) loaded in the active browser tree.
fn spec_for_selection(selection: &DiffSelection, backend_name: &str) -> TransMoveSpec {
    TransMoveSpec {
        studies: vec![TransMoveStudy {
            study_uid: selection.study_uid.clone(),
            series: vec![TransMoveSeries {
                series_uid: selection.series_uid.clone(),
                series_label: selection.label.clone(),
                modality: String::new(),
                instances: vec![TransMoveInstance {
                    sop_uid: selection.sop_uid.clone(),
                    sop_class_uid: selection.sop_class_uid.clone(),
                    instance_number: String::new(),
                }],
            }],
        }],
        source_label: format!("{backend_name} — {}", selection.label),
    }
}

/// The throwaway connection config a download stores into.
///
/// Deliberately **not** routed through [`resolve_address`]: that resolves
/// against the saved connections first, so a folder that happens to be a saved
/// connection would come back carrying *that* connection's `store_layout` and
/// silently override the Downloads setting — for some folders and not others,
/// with nothing in the UI saying so (plan-42 §3.3 / §7.2). The Downloads
/// setting always wins for a download.
///
/// `query_on_connect` is off because nothing may be tempted to scan or index a
/// download destination (plan-42 §7.4).
fn download_target_config(dir: &std::path::Path, layout: StoreLayout) -> FileSystemConfig {
    let mut cfg = FileSystemConfig::new(dir.to_string_lossy().into_owned());
    cfg.store_layout = layout;
    cfg.query_on_connect = false;
    cfg
}

#[cfg(test)]
mod download_tests {
    use super::download_target_config;
    use crate::backend::DicomBackend;
    use crate::backend::filesystem::FilesystemBackend;
    use crate::config::{AppSettings, FileSystemConfig, StoreLayout};
    use dicom_core::{DataElement, PrimitiveValue, Tag, VR};
    use dicom_object::mem::InMemDicomObject;
    use dicom_object::{DefaultDicomObject, FileMetaTableBuilder};
    use std::path::{Path, PathBuf};
    use uuid::Uuid;

    const SOP_CT: &str = "1.2.840.10008.5.1.4.1.1.2";
    const TS_EXPLICIT_LE: &str = "1.2.840.10008.1.2.1";

    fn temp_root() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dcmb-dl-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn el(tag: Tag, vr: VR, value: &str) -> DataElement<InMemDicomObject> {
        DataElement::new(tag, vr, PrimitiveValue::from(value))
    }

    /// One synthetic instance carrying every attribute the store layout reads.
    fn object(
        sop: &str,
        patient_id: &str,
        study_uid: &str,
        study_desc: &str,
        series_uid: &str,
        series_desc: &str,
    ) -> DefaultDicomObject {
        let inner = InMemDicomObject::from_element_iter(vec![
            el(Tag(0x0010, 0x0010), VR::PN, "DOE^JOHN"),
            el(Tag(0x0010, 0x0020), VR::LO, patient_id),
            el(Tag(0x0008, 0x0020), VR::DA, "20240101"),
            el(Tag(0x0008, 0x1030), VR::LO, study_desc),
            el(Tag(0x0020, 0x000D), VR::UI, study_uid),
            el(Tag(0x0008, 0x0060), VR::CS, "CT"),
            el(Tag(0x0008, 0x103E), VR::LO, series_desc),
            el(Tag(0x0020, 0x000E), VR::UI, series_uid),
            el(Tag(0x0008, 0x0018), VR::UI, sop),
        ]);
        let meta = FileMetaTableBuilder::new()
            .media_storage_sop_class_uid(SOP_CT)
            .media_storage_sop_instance_uid(sop)
            .transfer_syntax(TS_EXPLICIT_LE)
            .build()
            .expect("file meta");
        inner.with_exact_meta(meta)
    }

    /// A store-only backend for `dir`, built exactly as a download builds it.
    fn download_backend(dir: &Path, layout: StoreLayout) -> FilesystemBackend {
        let cfg = download_target_config(dir, layout);
        FilesystemBackend::new(cfg, dir.join("unused-cache.db"))
    }

    /// Every `.dcm` below `root`, as paths relative to it, sorted.
    fn dcm_files(root: &Path) -> Vec<String> {
        let mut out: Vec<String> = walkdir::WalkDir::new(root)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|x| x == "dcm"))
            .map(|e| {
                e.path()
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        out.sort();
        out
    }

    // ── The config decision (plan-42 §3.3) ──────────────────────────────────

    #[test]
    fn download_config_carries_the_downloads_layout() {
        for layout in StoreLayout::ALL {
            let cfg = download_target_config(Path::new("/tmp/export"), layout);
            assert_eq!(cfg.store_layout, layout);
        }
    }

    #[test]
    fn download_config_never_scans_the_destination() {
        let cfg = download_target_config(Path::new("/tmp/export"), StoreLayout::default());
        assert!(!cfg.query_on_connect);
    }

    #[test]
    fn download_layout_wins_over_a_saved_connection_for_the_same_folder() {
        // A saved connection for the very same folder, configured Flat.
        let mut saved = FileSystemConfig::new("/tmp/export");
        saved.store_layout = StoreLayout::Flat;

        // The download config for that folder must still carry the Downloads
        // setting — resolving against saved connections would not.
        let cfg = download_target_config(Path::new("/tmp/export"), StoreLayout::PatientStudySeries);
        assert_eq!(cfg.address, saved.address);
        assert_eq!(cfg.store_layout, StoreLayout::PatientStudySeries);
    }

    #[test]
    fn settings_without_download_layout_default_to_the_hierarchy() {
        let s: AppSettings = toml::from_str("log_level = \"info\"").unwrap();
        assert_eq!(s.download_store_layout, StoreLayout::PatientStudySeries);
        assert!(s.download_dir.is_none());
    }

    // ── What lands on disk (plan-42 §3.6) ───────────────────────────────────

    #[test]
    fn download_stores_under_patient_study_series() {
        let dest = temp_root();
        let be = download_backend(&dest, StoreLayout::PatientStudySeries);
        be.store_instance_object(&object(
            "1.1", "PAT01", "1.2.400", "HEAD", "1.2.500", "AXIAL",
        ))
        .unwrap();

        let files = dcm_files(&dest);
        assert_eq!(files.len(), 1, "{files:?}");
        let parts: Vec<&str> = files[0].split('/').collect();
        assert_eq!(
            parts.len(),
            4,
            "expected patient/study/series/file: {files:?}"
        );
        assert!(parts[0].starts_with("PAT01_"), "{files:?}");
        assert_eq!(parts[3], "1.1.dcm");

        std::fs::remove_dir_all(&dest).ok();
    }

    #[test]
    fn download_flat_puts_every_file_in_the_root() {
        let dest = temp_root();
        let be = download_backend(&dest, StoreLayout::Flat);
        for sop in ["1.1", "1.2", "1.3"] {
            be.store_instance_object(&object(sop, "PAT01", "1.2.400", "HEAD", "1.2.500", "AXIAL"))
                .unwrap();
        }

        assert_eq!(dcm_files(&dest), vec!["1.1.dcm", "1.2.dcm", "1.3.dcm"]);

        std::fs::remove_dir_all(&dest).ok();
    }

    #[test]
    fn downloading_twice_overwrites_in_place() {
        let dest = temp_root();
        let be = download_backend(&dest, StoreLayout::PatientStudySeries);
        for _ in 0..2 {
            for sop in ["1.1", "1.2"] {
                be.store_instance_object(&object(
                    sop, "PAT01", "1.2.400", "HEAD", "1.2.500", "AXIAL",
                ))
                .unwrap();
            }
        }

        // Same SOP UID → same layout folder → same file name: no duplicates,
        // so an interrupted download is repaired by running it again.
        assert_eq!(dcm_files(&dest).len(), 2);

        std::fs::remove_dir_all(&dest).ok();
    }

    #[test]
    fn same_labels_but_different_uids_land_in_different_folders() {
        let dest = temp_root();
        let be = download_backend(&dest, StoreLayout::PatientStudySeries);
        // Two studies of one patient sharing a date and description, and two
        // series sharing a modality and description — plan-34's collision rule,
        // re-asserted through the download path.
        be.store_instance_object(&object(
            "1.1", "PAT01", "1.2.400", "HEAD", "1.2.500", "AXIAL",
        ))
        .unwrap();
        be.store_instance_object(&object(
            "1.2", "PAT01", "1.2.401", "HEAD", "1.2.501", "AXIAL",
        ))
        .unwrap();

        let files = dcm_files(&dest);
        assert_eq!(files.len(), 2, "{files:?}");
        let dirs: Vec<&str> = files
            .iter()
            .map(|f| f.rsplit_once('/').unwrap().0)
            .collect();
        assert_ne!(dirs[0], dirs[1], "distinct UIDs must not share a folder");
        // …but they stay under the one patient folder.
        let patients: std::collections::HashSet<&str> =
            files.iter().map(|f| f.split('/').next().unwrap()).collect();
        assert_eq!(patients.len(), 1, "{files:?}");

        std::fs::remove_dir_all(&dest).ok();
    }
}
