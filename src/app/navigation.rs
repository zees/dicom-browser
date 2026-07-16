use log::error;
use std::sync::Arc;

use crate::backend::delete::DeleteCapable;
use crate::backend::dicomweb::DicomwebBackend;
use crate::backend::dimse::DimseBackend;
use crate::backend::fhir::FhirBackend;
use crate::backend::filesystem::FilesystemBackend;
use crate::backend::references::ReferenceQueryable;
use crate::backend::{
    DicomBackend, LoadState, NavigationTarget, QueryCancel, StudyQuery, looks_like_address_input,
    resolve_address,
};
use crate::config::{self, Config, Connection};
use crate::ui::attribute_editor::AttributeEditorDialog;
use crate::ui::tree_view::{TreeSelection, TreeViewState};

use super::DicomBrowserApp;
use super::recent_items::RecentItemKind;
use super::types::{
    BrowseHint, DiffSelection, DiffSource, PendingNavigation, SpecializedViewAction, TabContent,
    TaskResult, ViewerTab,
};

impl DicomBrowserApp {
    /// Switch to the appropriate backend for the current address bar value,
    /// then refresh data from it.
    pub(super) fn connect_to_address(&mut self) {
        let mut addr = self.address_bar.current.trim().to_owned();
        if let Some(search) = self.address_bar.search_value()
            && looks_like_address_input(&search)
        {
            addr = search;
            self.address_bar.current = addr.clone();
            self.address_bar.editing = addr.clone();
            self.address_bar.search.clear();
        }

        if addr.is_empty() {
            self.status = "Address is empty".to_owned();
            return;
        }

        let resolved = resolve_address(&addr, &self.address_bar.history);
        self.pending_navigation = None;

        self.persist_address_history();

        if let Some(old_backend) = self.backend.take()
            && let Err(e) = old_backend.shutdown()
        {
            error!("[APP] backend shutdown during switch failed: {e}");
        }
        // Drop zip temp dir after backend shutdown so any in-flight SQLite
        // operations finish before the directory is removed.
        self.backend_zip_guard = None;

        self.reference_backend = None;
        self.delete_backend = None;
        self.instance_refs.clear();
        // Search marks are positional indices into the patient tree; they are
        // meaningless (and misleading) once the archive changes.
        self.search = super::search::SearchUiState::default();
        self.search_marks.clear();
        // Capture the connection (for a possible availability probe) and its
        // "Query on Connect" preference before the value is moved into the backend.
        let connection_for_probe = resolved.connection.clone();
        let query_on_connect = resolved.connection.query_on_connect();
        let recent_kind = match &resolved.connection {
            Connection::Dimse(_) | Connection::DicomWeb(_) | Connection::Fhir(_) => {
                RecentItemKind::ServerAddress
            }
            Connection::FileSystem(_) => RecentItemKind::LocalFolder,
        };
        self.backend = match resolved.connection {
            Connection::Dimse(cfg) => Some(Arc::new(DimseBackend::new(cfg))),
            Connection::DicomWeb(cfg) => {
                let dw = Arc::new(DicomwebBackend::new(cfg));
                // Non-standard DICOMweb DELETE extension; servers without it
                // answer 405, which the delete tab surfaces as a failure.
                self.delete_backend = Some(Arc::clone(&dw) as Arc<dyn DeleteCapable>);
                Some(dw as Arc<dyn DicomBackend>)
            }
            Connection::Fhir(cfg) => Some(Arc::new(FhirBackend::new(cfg))),
            Connection::FileSystem(cfg) => {
                let db_path = config::config_dir().join("filesystem_cache.db");
                let fs = Arc::new(FilesystemBackend::new(cfg, db_path));
                self.reference_backend = Some(Arc::clone(&fs) as Arc<dyn ReferenceQueryable>);
                self.delete_backend = Some(Arc::clone(&fs) as Arc<dyn DeleteCapable>);
                Some(fs as Arc<dyn DicomBackend>)
            }
        };
        if let Some(store) = self.recent_items.as_mut() {
            let _ = match recent_kind {
                RecentItemKind::LocalFolder => {
                    store.record_local_folder(std::path::Path::new(&addr))
                }
                _ => store.record_server_address(&addr),
            };
        }

        match resolved.target {
            NavigationTarget::BrowseRoot | NavigationTarget::LocalBrowse { .. } => {}
            NavigationTarget::BrowseStudy { study_instance_uid } => {
                self.pending_navigation = Some(PendingNavigation::Remote {
                    study_uid: Some(study_instance_uid),
                    series_uid: None,
                    sop_uid: None,
                });
            }
            NavigationTarget::BrowseSeries {
                study_instance_uid,
                series_instance_uid,
            } => {
                self.pending_navigation = Some(PendingNavigation::Remote {
                    study_uid: Some(study_instance_uid),
                    series_uid: Some(series_instance_uid),
                    sop_uid: None,
                });
            }
            NavigationTarget::ViewInstance {
                study_instance_uid,
                series_instance_uid,
                sop_instance_uid,
            } => {
                self.pending_navigation = Some(PendingNavigation::Remote {
                    study_uid: Some(study_instance_uid),
                    series_uid: Some(series_instance_uid),
                    sop_uid: Some(sop_instance_uid),
                });
            }
            NavigationTarget::LocalInstance { path } => {
                if path
                    .extension()
                    .map(|e| e.eq_ignore_ascii_case("zip"))
                    .unwrap_or(false)
                {
                    self.start_zip_extraction(path);
                } else {
                    self.open_local_instance_file(path);
                }
            }
        }

        if self.backend.is_some() {
            // A new connection supersedes any query/echo still in flight, so the
            // in-flight guard in refresh_from_backend must not block it.
            self.loading_patients = false;
            // Query immediately when the connection is configured to, when the
            // user supplied a search term, or when a deep-link target must be
            // resolved. Otherwise only verify the archive is reachable and ask
            // the user to search.
            let has_search = self.address_bar.search_value().is_some();
            if query_on_connect || has_search || self.pending_navigation.is_some() {
                self.refresh_from_backend();
            } else {
                self.verify_availability_without_query(connection_for_probe);
            }
        }
    }

    /// Connect-without-querying: verify the archive is reachable (C-ECHO for
    /// DIMSE, an HTTP probe for DICOMweb/FHIR, a folder check for the filesystem)
    /// and prompt the user to search instead of listing every patient.
    pub(super) fn verify_availability_without_query(&mut self, connection: Connection) {
        self.patients = Vec::new();
        self.tree_state = TreeViewState::from_patients(&self.patients);
        self.selection = TreeSelection::default();
        self.patients_load_progress = None;
        self.query_deadline = None;
        self.query_cancel = None;
        self.browse_hint = BrowseHint::None;
        self.query_generation += 1;
        let query_gen = self.query_generation;
        // Reuse the loading flag purely to drive per-frame repaints so the probe
        // result is drained promptly; it is cleared when the result arrives.
        self.loading_patients = true;
        self.status = "Checking archive availability…".to_owned();

        let tx = self.task_tx.clone();
        std::thread::spawn(move || {
            let result = crate::backend::echo_connection(&connection);
            let _ = tx.send(TaskResult::AvailabilityChecked { query_gen, result });
        });
    }

    pub(super) fn persist_address_history(&self) {
        let mut cfg = Config::load_or_default();
        cfg.connections = self.address_bar.history.clone();
        cfg.last_connection_idx = self
            .address_bar
            .history
            .iter()
            .position(|c| c.address() == self.address_bar.current);
        cfg.send_destinations = self.send_destinations.clone();
        let _ = cfg.save();
    }

    pub(super) fn refresh_from_backend(&mut self) {
        let Some(backend) = self.backend.as_ref() else {
            self.status = "No active backend".to_owned();
            return;
        };

        if self.loading_patients {
            return; // query already in flight
        }

        self.patients = Vec::new();
        self.tree_state = TreeViewState::from_patients(&self.patients);
        self.selection = TreeSelection::default();
        self.loading_patients = true;
        self.patients_load_progress = None;
        self.browse_hint = BrowseHint::None;
        self.query_generation += 1;
        let query_gen = self.query_generation;
        // A fresh cancellation handle bounds this query to the configured
        // timeout; the UI watchdog also uses `query_deadline` to show the hint.
        let cancel = QueryCancel::with_timeout(self.query_timeout_secs);
        self.query_deadline = cancel.deadline();
        self.query_cancel = Some(cancel.clone());
        let search_value = self.address_bar.search_value().map(|v| {
            if v.starts_with('*') && v.ends_with('*') {
                v
            } else {
                format!("*{}*", v.trim_matches('*'))
            }
        });
        self.status = if let Some(v) = &search_value {
            format!("Querying… (search: {v})")
        } else {
            "Querying…".to_owned()
        };

        let tx = self.task_tx.clone();
        let backend = Arc::clone(backend);
        // The spinner in the tree area calls request_repaint() every frame, so
        // the channel will be drained promptly once the query result arrives.
        std::thread::spawn(move || {
            let query = StudyQuery {
                patient_name: search_value,
                ..StudyQuery::default()
            };
            let tx_progress = tx.clone();
            let result = backend.query_studies_cancellable(
                &query,
                &cancel,
                &mut |processed, total, parsed| {
                    let _ = tx_progress.send(TaskResult::PatientsLoadProgress {
                        processed,
                        total,
                        parsed,
                    });
                },
            );
            let _ = tx.send(TaskResult::PatientsLoaded { query_gen, result });
        });
    }

    pub(super) fn try_progress_pending_navigation(&mut self, ctx: &egui::Context) {
        let Some(PendingNavigation::Remote {
            study_uid,
            series_uid,
            sop_uid,
        }) = self.pending_navigation.clone()
        else {
            return;
        };

        let Some(target_study_uid) = study_uid else {
            self.pending_navigation = None;
            return;
        };

        let Some((pi, si)) = self.patients.iter().enumerate().find_map(|(pi, patient)| {
            patient.studies.iter().enumerate().find_map(|(si, study)| {
                (study.study_instance_uid == target_study_uid).then_some((pi, si))
            })
        }) else {
            self.status = format!("Study not found: {target_study_uid}");
            self.pending_navigation = None;
            return;
        };

        self.selection = TreeSelection {
            patient_idx: Some(pi),
            study_idx: Some(si),
            series_idx: None,
            instance_idx: None,
        };
        self.tree_state.patients_open[pi] = true;
        self.tree_state.studies_open[pi][si] = true;

        if self.patients[pi].studies[si].load_state == LoadState::NotLoaded {
            let uid = self.patients[pi].studies[si].study_instance_uid.clone();
            self.patients[pi].studies[si].load_state = LoadState::Loading;
            let tx = self.task_tx.clone();
            let backend = Arc::clone(self.backend.as_ref().expect("backend should exist"));
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let tx_item = tx.clone();
                let ctx_item = ctx.clone();
                let result = backend.query_series_stream(&uid, &mut |series| {
                    let _ = tx_item.send(TaskResult::SeriesStreamItem { pi, si, series });
                    ctx_item.request_repaint();
                });
                let _ = tx.send(TaskResult::SeriesStreamDone { pi, si, result });
                ctx.request_repaint();
            });
            return;
        }

        if self.patients[pi].studies[si].load_state == LoadState::Loading {
            return;
        }

        let Some(target_series_uid) = series_uid else {
            self.pending_navigation = None;
            self.status = format!("Loaded study: {target_study_uid}");
            return;
        };

        let Some(ri) = self.patients[pi].studies[si]
            .series
            .iter()
            .position(|series| series.series_instance_uid == target_series_uid)
        else {
            self.status = format!("Series not found: {target_series_uid}");
            self.pending_navigation = None;
            return;
        };

        self.selection.series_idx = Some(ri);
        self.tree_state.series_open[pi][si][ri] = true;

        if self.patients[pi].studies[si].series[ri].load_state == LoadState::NotLoaded {
            let study_uid = self.patients[pi].studies[si].study_instance_uid.clone();
            let series_uid = self.patients[pi].studies[si].series[ri]
                .series_instance_uid
                .clone();
            let modality = self.patients[pi].studies[si].series[ri].modality.clone();
            self.patients[pi].studies[si].series[ri].load_state = LoadState::Loading;
            let tx = self.task_tx.clone();
            let backend = Arc::clone(self.backend.as_ref().expect("backend should exist"));
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let result = backend.query_instances(&study_uid, &series_uid, &modality);
                let _ = tx.send(TaskResult::InstancesLoaded {
                    pi,
                    si,
                    ri,
                    search_gen: None,
                    result,
                });
                ctx.request_repaint();
            });
            return;
        }

        if self.patients[pi].studies[si].series[ri].load_state == LoadState::Loading {
            return;
        }

        let Some(target_sop_uid) = sop_uid else {
            self.pending_navigation = None;
            self.status = format!("Loaded series: {target_series_uid}");
            return;
        };

        let Some(ii) = self.patients[pi].studies[si].series[ri]
            .instances
            .iter()
            .position(|inst| inst.sop_instance_uid == target_sop_uid)
        else {
            self.status = format!("Instance not found: {target_sop_uid}");
            self.pending_navigation = None;
            return;
        };

        self.selection.instance_idx = Some(ii);
        self.tree_state.scroll_to_selection = true;
        self.tree_state.refs_open.insert((pi, si, ri, ii), true);

        let study = &self.patients[pi].studies[si];
        let series = &study.series[ri];
        let instance = &series.instances[ii];
        let study_uid = study.study_instance_uid.clone();
        let series_uid = series.series_instance_uid.clone();
        let sop_uid = instance.sop_instance_uid.clone();
        let sop_class_uid = instance.sop_class_uid.clone();
        let modality = series.modality.clone();
        let series_desc = series.series_description.clone();
        let inst_num = instance.instance_number.clone();

        let already_open = self.instance_tabs.iter().position(
            |t| matches!(&t.content, TabContent::Attribute { sop_uid: u, .. } if *u == sop_uid),
        );
        if let Some(idx) = already_open {
            self.active_tab = idx;
            self.show_viewer = true;
        } else {
            let tab_idx = self.instance_tabs.len();
            self.instance_tabs.push(ViewerTab {
                label: modality.clone(),
                content: TabContent::Attribute {
                    sop_uid: sop_uid.clone(),
                    path: std::path::PathBuf::new(),
                    diff_source: DiffSource::Remote(DiffSelection {
                        study_uid: study_uid.clone(),
                        series_uid: series_uid.clone(),
                        sop_uid: sop_uid.clone(),
                        sop_class_uid: sop_class_uid.clone(),
                        label: format!("{} #{}", series.modality, instance.instance_number),
                    }),
                    specialized_view: SpecializedViewAction::for_instance(
                        &modality,
                        &sop_class_uid,
                    ),
                    viewer: Box::new(AttributeEditorDialog::default()),
                    loading: true,
                },
            });
            self.active_tab = tab_idx;
            self.show_viewer = true;

            let tx = self.task_tx.clone();
            let backend = Arc::clone(self.backend.as_ref().expect("backend should exist"));
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let result =
                    backend.get_instance_object(&study_uid, &series_uid, &sop_uid, &sop_class_uid);
                let _ = tx.send(TaskResult::InstanceFileReady {
                    series_desc,
                    inst_num,
                    tab_idx,
                    result,
                });
                ctx.request_repaint();
            });
        }

        self.pending_navigation = None;
    }
}
