use std::sync::Arc;

use crate::app::trans_move_worker::spawn_trans_move_worker;
use crate::backend::dicomweb::DicomwebBackend;
use crate::backend::dimse::DimseBackend;
use crate::backend::fhir::FhirBackend;
use crate::backend::filesystem::FilesystemBackend;
use crate::backend::trans_move::{
    LocalTransMoveInstance, LocalTransMoveSeries, TransMoveInstance, TransMoveRequest,
    TransMoveSeries, TransMoveSource, TransMoveSpec, TransMoveStudy, TransMoveTransport,
};
use crate::backend::{DicomBackend, resolve_address};
use crate::config::Connection;
use dicom_object::open_file as dicom_open_file;

use super::DicomBrowserApp;
use super::types::DiffSelection;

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

    /// Called when the user presses Send in the dialog.
    pub(super) fn start_trans_move(&mut self, req: TransMoveRequest, ctx: &egui::Context) {
        // For Direct mode, resolve and build a target backend.
        // For push modes, no target backend is needed.
        let target: Option<Arc<dyn DicomBackend>> = match &req.transport {
            TransMoveTransport::Direct => {
                let resolved = resolve_address(&req.target_address, &self.address_bar.history);
                let backend: Arc<dyn DicomBackend> = match resolved.connection {
                    Connection::Dimse(cfg) => Arc::new(DimseBackend::new(cfg)),
                    Connection::DicomWeb(cfg) => Arc::new(DicomwebBackend::new(cfg)),
                    Connection::Fhir(cfg) => Arc::new(FhirBackend::new(cfg)),
                    Connection::FileSystem(cfg) => {
                        let db = crate::config::config_dir().join("filesystem_cache.db");
                        Arc::new(FilesystemBackend::new(cfg, db))
                    }
                };
                Some(backend)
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
}
