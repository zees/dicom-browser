use std::sync::{Arc, mpsc::{self, Receiver, TryRecvError}};

use dicom_object::open_file as dicom_open_file;
use eframe::CreationContext;
use egui::{Color32, RichText};
use rfd::FileDialog;

mod series_worker;
mod tabs;
mod types;

use crate::backend::{
    looks_like_address_input, resolve_address, DicomBackend, LoadState,
    NavigationTarget, Patient, StudyQuery,
};
use crate::backend::dimse::DimseBackend;
use crate::backend::dicomweb::DicomwebBackend;
use crate::backend::filesystem::FilesystemBackend;
use crate::backend::references::{InstanceReferences, RefsLoadState, ReferenceQueryable};
use crate::config::{self, Config, Connection};
use crate::volume::RawFrame;
use crate::ui::{
    address_bar::AddressBar,
    attribute_editor::AttributeEditorDialog,
    diff_viewer::DicomDiffViewer,
    mpr_viewer::MprViewer,
    sidebar::{self, SidebarSearch},
    trans_move_dialog::{
        spawn_trans_move_worker, TransMoveDialog, TransMoveInstance, TransMoveSeries,
        TransMoveSpec, TransMoveStudy,
    },
    tree_view::{self, SearchMarks, TreeAction, TreeSelection, TreeViewState},
};

use self::series_worker::decode_series_frames;
use self::tabs::{show_instance_tabs, show_loading_spinner};
use self::types::{DiffSelection, PendingNavigation, TabContent, TaskResult, ViewerTab};

// ---------------------------------------------------------------------------
// Search state
// ---------------------------------------------------------------------------

#[derive(Default)]
struct SearchUiState {
    /// Whether the search panel is shown in the sidebar.
    active: bool,
    /// Scope (indices into patients/studies/series, set when user opens search).
    scope_pi: usize,
    scope_si: Option<usize>,
    scope_ri: Option<usize>,
    scope_ii: Option<usize>,
    /// Text field buffer shared between the sidebar and the running search.
    text: String,
    /// True while background C-FIND queries are in flight.
    running: bool,
    /// Generation counter – incremented on each new search to ignore stale results.
    gen: u64,
    /// Number of pending C-FIND queries.
    pending: usize,
    /// Total C-FIND queries launched for the current search (for progress display).
    total: usize,
    /// Text queued for the next search (if a search is triggered while one is running).
    queued: Option<String>,
}

pub struct DicomBrowserApp {
    // Address bar
    address_bar: AddressBar,

    // Active backend + data
    backend: Option<Arc<dyn DicomBackend>>,
    /// Only populated when the active backend is a FilesystemBackend.
    reference_backend: Option<Arc<dyn ReferenceQueryable>>,
    /// Cached reference data keyed by SOP Instance UID. Only populated for filesystem backend.
    instance_refs: std::collections::HashMap<String, InstanceReferences>,
    patients: Vec<Patient>,

    // Tree state
    tree_state: TreeViewState,
    selection: TreeSelection,

    // Panel visibility (toggled via View menu)
    show_browser: bool,
    show_query_attrs: bool,
    show_instance_viewer: bool,

    // Tabbed viewer (attribute views + series image views)
    instance_tabs: Vec<ViewerTab>,
    active_tab: usize,

    // Channel for receiving background task results
    task_rx: Receiver<TaskResult>,
    task_tx: mpsc::Sender<TaskResult>,

    // Frames buffered from the worker; released in small batches per repaint
    // so the progress bar advances visibly.
    frame_inbox: std::collections::VecDeque<(usize, usize, usize, RawFrame)>,
    // Tab indices for which SeriesViewerDone arrived but frame_inbox still
    // holds frames; finalized once the inbox drains.
    pending_done: std::collections::HashSet<usize>,

    // True while the initial patient/study query is in flight
    loading_patients: bool,

    // Status bar message
    status: String,

    // Deferred navigation extracted from an address with /study.../series.../instance...
    pending_navigation: Option<PendingNavigation>,

    // Base instance chosen as File A for DICOM diffing.
    diff_base: Option<DiffSelection>,

    // About window visibility.
    show_about_dialog: bool,

    // Trans-Move dialog.
    trans_move_dialog: TransMoveDialog,

    // Search state (sidebar search panel + background C-FIND queries).
    search: SearchUiState,
    // Tree node highlights for the last completed search.
    search_marks: SearchMarks,
}

impl DicomBrowserApp {
    pub fn new(cc: &CreationContext) -> Self {
        Self::new_with_options(cc, true, true, None, None)
    }

    /// Create the app with explicit panel visibility and an optional file to preload
    /// into the instance viewer.
    pub fn new_with_options(
        _cc: &CreationContext,
        show_browser: bool,
        show_query_attrs: bool,
        preload_file: Option<&str>,
        startup_input: Option<&str>,
    ) -> Self {
        let cfg = Config::load_or_default();
        let last_address = cfg.last_address().unwrap_or("").to_owned();
        let mut address_bar = AddressBar::from_history(cfg.connections, last_address);

        if let Some(input) = startup_input {
            let input = input.trim();
            if !input.is_empty() {
                address_bar.current = input.to_owned();
                address_bar.editing = input.to_owned();
                if !address_bar.history.iter().any(|c| c.address() == input) {
                    let conn = crate::backend::default_connection_for_address(input);
                    address_bar.history.insert(0, conn);
                    address_bar.history.truncate(20);
                }
            }
        }
        let patients = Vec::new();
        let tree_state = TreeViewState::from_patients(&patients);

        let mut instance_tabs: Vec<ViewerTab> = Vec::new();
        if let Some(path) = preload_file {
            let path_buf = std::path::PathBuf::from(path);
            let obj = dicom_open_file(&path_buf).ok();
            let mut viewer = AttributeEditorDialog::default();
            match obj {
                Some(o) => viewer.open_object(path_buf.clone(), o),
                None => viewer.open_file(&path_buf),
            }
            instance_tabs.push(ViewerTab {
                label: "—".to_owned(),
                content: TabContent::Attribute {
                    sop_uid: String::new(),
                    path: path_buf,
                    viewer,
                    loading: false,
                },
            });
        }

        let (task_tx, task_rx) = mpsc::channel::<TaskResult>();

        let mut app = Self {
            address_bar,
            backend: None,
            reference_backend: None,
            instance_refs: std::collections::HashMap::new(),
            patients,
            tree_state,
            selection: TreeSelection::default(),
            show_browser,
            show_query_attrs,
            show_instance_viewer: preload_file.is_some(),
            instance_tabs,
            active_tab: 0,
            task_rx,
            task_tx,
            frame_inbox: std::collections::VecDeque::new(),
            pending_done: std::collections::HashSet::new(),
            loading_patients: false,
            status: if preload_file.is_some() {
                "File opened for viewing.".to_owned()
            } else {
                "Ready - enter an address and connect".to_owned()
            },
            pending_navigation: None,
            diff_base: None,
            show_about_dialog: false,
            trans_move_dialog: TransMoveDialog::default(),
            search: SearchUiState::default(),
            search_marks: SearchMarks::default(),
        };

        if show_browser && !app.address_bar.current.is_empty() {
            app.connect_to_address();
        }

        app
    }

    /// Startup mode for two local files from CLI:
    /// open only the diff viewer initially, while View menu can re-enable panels.
    pub fn open_startup_local_diff_files(
        &mut self,
        left_path: std::path::PathBuf,
        right_path: std::path::PathBuf,
    ) {
        self.show_browser = false;
        self.show_query_attrs = false;
        self.show_instance_viewer = true;
        self.open_local_diff_files(left_path, right_path);
    }

    /// Switch to the appropriate backend for the current address bar value,
    /// then refresh data from it.
    fn connect_to_address(&mut self) {
        let mut addr = self.address_bar.current.trim().to_owned();
        if let Some(search) = self.address_bar.search_value() {
            if looks_like_address_input(&search) {
                addr = search;
                self.address_bar.current = addr.clone();
                self.address_bar.editing = addr.clone();
                self.address_bar.search.clear();
            }
        }

        if addr.is_empty() {
            self.status = "Address is empty".to_owned();
            return;
        }

        let resolved = resolve_address(&addr, &self.address_bar.history);
        self.pending_navigation = None;

        self.persist_address_history();

        self.reference_backend = None;
        self.instance_refs.clear();
        self.backend = match resolved.connection {
            Connection::Dimse(cfg) => Some(Arc::new(DimseBackend::new(cfg))),
            Connection::DicomWeb(cfg) => Some(Arc::new(DicomwebBackend::new(cfg))),
            Connection::FileSystem(cfg) => {
                let db_path = config::config_dir().join("filesystem_cache.db");
                let fs = Arc::new(FilesystemBackend::new(cfg, db_path));
                self.reference_backend = Some(Arc::clone(&fs) as Arc<dyn ReferenceQueryable>);
                Some(fs as Arc<dyn DicomBackend>)
            }
        };

        match resolved.target {
            NavigationTarget::BrowseRoot | NavigationTarget::LocalBrowse { .. } => {}
            NavigationTarget::BrowseStudy {
                study_instance_uid,
            } => {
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
                self.open_local_instance_file(path);
            }
        }

        if self.backend.is_some() {
            self.refresh_from_backend();
        }
    }

    fn persist_address_history(&self) {
        let mut cfg = Config::load_or_default();
        cfg.connections = self.address_bar.history.clone();
        cfg.last_connection_idx = self.address_bar.history
            .iter()
            .position(|c| c.address() == self.address_bar.current);
        let _ = cfg.save();
    }

    fn refresh_from_backend(&mut self) {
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
        let search_value = self
            .address_bar
            .search_value()
            .map(|v| if v.starts_with('*') && v.ends_with('*') {
                v
            } else {
                format!("*{}*", v.trim_matches('*'))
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
            let mut query = StudyQuery::default();
            query.patient_name = search_value;
            let result = backend.query_studies(&query);
            let _ = tx.send(TaskResult::PatientsLoaded { result });
        });
    }

    fn open_local_instance_file(&mut self, path: std::path::PathBuf) {
        let obj = dicom_open_file(&path).ok();
        let sop_uid = obj
            .as_ref()
            .and_then(|o| {
                o.element_by_name("SOPInstanceUID")
                    .ok()
                    .and_then(|e| e.to_str().ok())
                    .map(|s| s.into_owned())
            })
            .unwrap_or_else(|| path.to_string_lossy().into_owned());

        if let Some(idx) = self.instance_tabs.iter().position(|t| {
            matches!(&t.content, TabContent::Attribute { sop_uid: u, .. } if *u == sop_uid)
        }) {
            self.active_tab = idx;
            self.show_instance_viewer = true;
            self.show_query_attrs = false;
            return;
        }

        let mut viewer = AttributeEditorDialog::default();
        match obj {
            Some(o) => viewer.open_object(path.clone(), o),
            None => viewer.open_file(&path),
        }
        self.instance_tabs.push(ViewerTab {
            label: "FS".to_owned(),
            content: TabContent::Attribute {
                sop_uid,
                path,
                viewer,
                loading: false,
            },
        });
        self.active_tab = self.instance_tabs.len() - 1;
        self.show_instance_viewer = true;
        self.show_query_attrs = false;
    }

    fn make_diff_selection(&self, pi: usize, si: usize, ri: usize, ii: usize) -> DiffSelection {
        let study = &self.patients[pi].studies[si];
        let series = &study.series[ri];
        let instance = &series.instances[ii];
        DiffSelection {
            study_uid: study.study_instance_uid.clone(),
            series_uid: series.series_instance_uid.clone(),
            sop_uid: instance.sop_instance_uid.clone(),
            sop_class_uid: instance.sop_class_uid.clone(),
            label: format!("{} #{}", series.modality, instance.instance_number),
        }
    }

    fn find_diff_selection_by_sop_uid(&self, sop_uid: &str) -> Option<DiffSelection> {
        self.patients.iter().find_map(|patient| {
            patient.studies.iter().find_map(|study| {
                study.series.iter().find_map(|series| {
                    series.instances.iter().find_map(|instance| {
                        (instance.sop_instance_uid == sop_uid).then(|| DiffSelection {
                            study_uid: study.study_instance_uid.clone(),
                            series_uid: series.series_instance_uid.clone(),
                            sop_uid: instance.sop_instance_uid.clone(),
                            sop_class_uid: instance.sop_class_uid.clone(),
                            label: format!("{} #{}", series.modality, instance.instance_number),
                        })
                    })
                })
            })
        })
    }

    fn open_diff_tab_with_left_path(
        &mut self,
        left_uid: String,
        left_path: std::path::PathBuf,
        right: DiffSelection,
        ctx: &egui::Context,
    ) {
        let Some(backend) = self.backend.as_ref() else {
            self.status = "No active backend".to_owned();
            return;
        };

        if left_uid == right.sop_uid {
            self.status = "Diff requires two different instances".to_owned();
            return;
        }

        if let Some(idx) = self.instance_tabs.iter().position(|tab| {
            matches!(
                &tab.content,
                TabContent::Diff {
                    left_sop_uid,
                    right_sop_uid,
                    ..
                } if *left_sop_uid == left_uid && *right_sop_uid == right.sop_uid
            )
        }) {
            self.active_tab = idx;
            self.show_instance_viewer = true;
            self.show_query_attrs = false;
            return;
        }

        let tab_idx = self.instance_tabs.len();
        self.instance_tabs.push(ViewerTab {
            label: "DIFF".to_owned(),
            content: TabContent::Diff {
                left_sop_uid: left_uid.clone(),
                right_sop_uid: right.sop_uid.clone(),
                viewer: None,
                loading: true,
                error: None,
            },
        });
        self.active_tab = tab_idx;
        self.show_instance_viewer = true;
        self.show_query_attrs = false;

        let tx = self.task_tx.clone();
        let ctx = ctx.clone();
        let backend = Arc::clone(backend);
        std::thread::spawn(move || {
            let right_path = backend.get_instance(
                &right.study_uid,
                &right.series_uid,
                &right.sop_uid,
                &right.sop_class_uid,
            );
            match right_path {
                Ok(right_path) => {
                    let _ = tx.send(TaskResult::DiffViewerReady {
                        tab_idx,
                        left_path,
                        right_path,
                        result: Ok(()),
                    });
                }
                Err(e) => {
                    let _ = tx.send(TaskResult::DiffViewerReady {
                        tab_idx,
                        left_path: std::path::PathBuf::new(),
                        right_path: std::path::PathBuf::new(),
                        result: Err(format!("Could not retrieve selected instance: {e}")),
                    });
                }
            }
            ctx.request_repaint();
        });

        self.status = format!("Preparing diff against open file: {}", right.label);
    }

    fn open_diff_tab(&mut self, left: DiffSelection, right: DiffSelection, ctx: &egui::Context) {
        let Some(backend) = self.backend.as_ref() else {
            self.status = "No active backend".to_owned();
            return;
        };

        if left.sop_uid == right.sop_uid {
            self.status = "Diff requires two different instances".to_owned();
            return;
        }

        if let Some(idx) = self.instance_tabs.iter().position(|tab| {
            matches!(
                &tab.content,
                TabContent::Diff {
                    left_sop_uid,
                    right_sop_uid,
                    ..
                } if *left_sop_uid == left.sop_uid && *right_sop_uid == right.sop_uid
            )
        }) {
            self.active_tab = idx;
            self.show_instance_viewer = true;
            self.show_query_attrs = false;
            return;
        }

        let tab_idx = self.instance_tabs.len();
        self.instance_tabs.push(ViewerTab {
            label: "DIFF".to_owned(),
            content: TabContent::Diff {
                left_sop_uid: left.sop_uid.clone(),
                right_sop_uid: right.sop_uid.clone(),
                viewer: None,
                loading: true,
                error: None,
            },
        });
        self.active_tab = tab_idx;
        self.show_instance_viewer = true;
        self.show_query_attrs = false;

        let tx = self.task_tx.clone();
        let ctx = ctx.clone();
        let backend = Arc::clone(backend);
        std::thread::spawn(move || {
            let left_path = backend.get_instance(
                &left.study_uid,
                &left.series_uid,
                &left.sop_uid,
                &left.sop_class_uid,
            );
            let right_path = backend.get_instance(
                &right.study_uid,
                &right.series_uid,
                &right.sop_uid,
                &right.sop_class_uid,
            );

            match (left_path, right_path) {
                (Ok(left_path), Ok(right_path)) => {
                    let _ = tx.send(TaskResult::DiffViewerReady {
                        tab_idx,
                        left_path,
                        right_path,
                        result: Ok(()),
                    });
                }
                (Err(e), _) => {
                    let _ = tx.send(TaskResult::DiffViewerReady {
                        tab_idx,
                        left_path: std::path::PathBuf::new(),
                        right_path: std::path::PathBuf::new(),
                        result: Err(format!("Could not retrieve file A: {e}")),
                    });
                }
                (_, Err(e)) => {
                    let _ = tx.send(TaskResult::DiffViewerReady {
                        tab_idx,
                        left_path: std::path::PathBuf::new(),
                        right_path: std::path::PathBuf::new(),
                        result: Err(format!("Could not retrieve file B: {e}")),
                    });
                }
            }
            ctx.request_repaint();
        });

        self.status = format!("Preparing diff: {} vs {}", left.label, right.label);
    }

    fn try_progress_pending_navigation(&mut self, ctx: &egui::Context) {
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

        let Some((pi, si)) = self
            .patients
            .iter()
            .enumerate()
            .find_map(|(pi, patient)| {
                patient.studies.iter().enumerate().find_map(|(si, study)| {
                    (study.study_instance_uid == target_study_uid).then_some((pi, si))
                })
            })
        else {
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
            let series_uid = self.patients[pi].studies[si].series[ri].series_instance_uid.clone();
            let modality = self.patients[pi].studies[si].series[ri].modality.clone();
            self.patients[pi].studies[si].series[ri].load_state = LoadState::Loading;
            let tx = self.task_tx.clone();
            let backend = Arc::clone(self.backend.as_ref().expect("backend should exist"));
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let result = backend.query_instances(&study_uid, &series_uid, &modality);
                let _ = tx.send(TaskResult::InstancesLoaded { pi, si, ri, search_gen: None, result });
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

        let already_open = self.instance_tabs.iter().position(|t| {
            matches!(&t.content, TabContent::Attribute { sop_uid: u, .. } if *u == sop_uid)
        });
        if let Some(idx) = already_open {
            self.active_tab = idx;
            self.show_instance_viewer = true;
            self.show_query_attrs = false;
        } else {
            let tab_idx = self.instance_tabs.len();
            self.instance_tabs.push(ViewerTab {
                label: modality,
                content: TabContent::Attribute {
                    sop_uid: sop_uid.clone(),
                    path: std::path::PathBuf::new(),
                    viewer: AttributeEditorDialog::default(),
                    loading: true,
                },
            });
            self.active_tab = tab_idx;
            self.show_instance_viewer = true;
            self.show_query_attrs = false;

            let tx = self.task_tx.clone();
            let backend = Arc::clone(self.backend.as_ref().expect("backend should exist"));
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let result = backend.get_instance_object(
                    &study_uid, &series_uid, &sop_uid, &sop_class_uid,
                );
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

    // ── Search helpers ───────────────────────────────────────────────────────

    /// Launch background C-FIND queries for unloaded series in the search scope,
    /// then finalize immediately if everything is already loaded.
    fn start_search_queries(&mut self, ctx: &egui::Context) {
        let Some(_backend) = self.backend.as_ref() else { return };

        self.search.running = true;
        self.search.gen += 1;
        self.search.pending = 0;
        self.search.total = 0;
        self.search_marks.clear();

        let gen = self.search.gen;
        let pi = self.search.scope_pi;
        let scope_si = self.search.scope_si;
        let scope_ri = self.search.scope_ri;
        let scope_ii = self.search.scope_ii;

        // Instance-level scope: instance already in tree, no C-FIND needed.
        if scope_ii.is_some() {
            self.search.running = false;
            self.finalize_search();
            return;
        }

        // Collect (si, ri) pairs that need an instance-level C-FIND.
        let mut needs_load: Vec<(usize, usize)> = Vec::new();

        if let (Some(si), Some(ri)) = (scope_si, scope_ri) {
            // Series-level scope.
            if self.patients[pi].studies[si].series[ri].load_state != LoadState::Loaded
                && self.patients[pi].studies[si].series[ri].load_state != LoadState::Loading
            {
                needs_load.push((si, ri));
            }
        } else {
            // Study-level or patient-level scope: iterate all visible series.
            let si_range: Vec<usize> = match scope_si {
                Some(si) => vec![si],
                None => (0..self.patients[pi].studies.len()).collect(),
            };
            for si in si_range {
                let study = &self.patients[pi].studies[si];
                // Skip studies whose series list hasn't been loaded yet.
                if study.load_state != LoadState::Loaded {
                    continue;
                }
                for ri in 0..study.series.len() {
                    let state = &self.patients[pi].studies[si].series[ri].load_state;
                    if *state != LoadState::Loaded && *state != LoadState::Loading {
                        needs_load.push((si, ri));
                    }
                }
            }
        }

        self.search.pending = needs_load.len();
        self.search.total = needs_load.len();

        for (si, ri) in needs_load {
            self.patients[pi].studies[si].series[ri].load_state = LoadState::Loading;
            let study_uid = self.patients[pi].studies[si].study_instance_uid.clone();
            let series_uid = self.patients[pi].studies[si].series[ri].series_instance_uid.clone();
            let modality = self.patients[pi].studies[si].series[ri].modality.clone();
            let tx = self.task_tx.clone();
            let ctx_clone = ctx.clone();
            let backend = Arc::clone(self.backend.as_ref().unwrap());
            std::thread::spawn(move || {
                let result = backend.query_instances(&study_uid, &series_uid, &modality);
                let _ = tx.send(TaskResult::InstancesLoaded { pi, si, ri, search_gen: Some(gen), result });
                ctx_clone.request_repaint();
            });
        }

        if self.search.pending == 0 {
            // Everything was already loaded — finalize synchronously.
            self.search.running = false;
            self.finalize_search();
        }
    }

    /// Scan all loaded attributes in the search scope and populate `search_marks`.
    fn finalize_search(&mut self) {
        let needle = self.search.text.to_lowercase();
        self.search_marks.clear();
        if needle.is_empty() {
            return;
        }

        self.search_marks.active = true;
        let pi = self.search.scope_pi;
        let scope_si = self.search.scope_si;
        let scope_ri = self.search.scope_ri;
        let scope_ii = self.search.scope_ii;

        let attrs_match = |attrs: &[crate::backend::DicomAttribute]| -> bool {
            attrs.iter().any(|a| {
                a.tag.to_lowercase().contains(&needle)
                    || a.name.to_lowercase().contains(&needle)
                    || a.value.to_lowercase().contains(&needle)
            })
        };

        let si_range: Vec<usize> = match scope_si {
            Some(si) => vec![si],
            None => (0..self.patients[pi].studies.len()).collect(),
        };

        for si in si_range {
            let study = &self.patients[pi].studies[si];
            let mut study_hit = attrs_match(&study.attributes);

            let ri_range: Vec<usize> = match (scope_si, scope_ri) {
                (Some(_), Some(ri)) => vec![ri],
                _ => (0..study.series.len()).collect(),
            };

            for ri in ri_range {
                let series = &self.patients[pi].studies[si].series[ri];
                let mut series_hit = attrs_match(&series.attributes);

                let ii_range: Vec<usize> = match (scope_si, scope_ri, scope_ii) {
                    (Some(_), Some(_), Some(ii)) => vec![ii],
                    _ => (0..series.instances.len()).collect(),
                };

                for ii in ii_range {
                    let instance = &series.instances[ii];
                    if attrs_match(&instance.attributes) {
                        self.search_marks.instances.insert((pi, si, ri, ii));
                        series_hit = true;
                    }
                }

                if series_hit {
                    self.search_marks.series.insert((pi, si, ri));
                    study_hit = true;
                }
            }

            if study_hit {
                self.search_marks.studies.insert((pi, si));
                self.search_marks.patients.insert(pi);
            }
        }

        let total = self.search_marks.instances.len()
            + self.search_marks.series.len()
            + self.search_marks.studies.len();
        self.status = format!(
            "Search complete: {} node(s) matched \"{}\"",
            total, self.search.text
        );
    }
}

impl eframe::App for DicomBrowserApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.handle_os_drop(ui.ctx());

        // ----------------------------------------------------------------
        // Drain background task results
        // ----------------------------------------------------------------
        const MAX_TASK_RESULTS_PER_FRAME: usize = 32;
        let mut processed = 0usize;
        for _ in 0..MAX_TASK_RESULTS_PER_FRAME {
            let result = match self.task_rx.try_recv() {
                Ok(r) => r,
                Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
            };
            processed += 1;
            match result {
                TaskResult::PatientsLoaded { result } => {
                    self.loading_patients = false;
                    match result {
                        Ok(patients) => {
                            self.patients = patients;
                            self.tree_state = TreeViewState::from_patients(&self.patients);
                            self.selection = TreeSelection::default();
                            self.status = format!(
                                "Connected: {}  ({} patients)",
                                self.address_bar.current,
                                self.patients.len()
                            );
                            self.try_progress_pending_navigation(ui.ctx());
                        }
                        Err(e) => {
                            self.status = format!("Error: {e}");
                            self.pending_navigation = None;
                        }
                    }
                }
                TaskResult::SeriesStreamItem { pi, si, series } => {
                    self.patients[pi].studies[si].series.push(series);
                    self.tree_state.series_open[pi][si].push(false);
                    let loaded = self.patients[pi].studies[si].series.len();
                    self.status = format!("Loading series... ({loaded})");
                }
                TaskResult::SeriesStreamDone { pi, si, result } => {
                    match result {
                        Ok(()) => {
                            let n = self.patients[pi].studies[si].series.len();
                            self.patients[pi].studies[si].load_state = LoadState::Loaded;
                            self.status = format!("Loaded {n} series");
                            self.try_progress_pending_navigation(ui.ctx());
                        }
                        Err(e) => {
                            self.patients[pi].studies[si].load_state =
                                LoadState::Error(e.to_string());
                            self.status = format!("Error loading series: {e}");
                            self.pending_navigation = None;
                        }
                    }
                }
                TaskResult::InstancesLoaded { pi, si, ri, search_gen, result } => {
                    match result {
                        Ok(instances) => {
                            let n = instances.len();
                            self.patients[pi].studies[si].series[ri].instances = instances;
                            self.patients[pi].studies[si].series[ri].load_state = LoadState::Loaded;
                            if search_gen.is_none() {
                                self.status = format!("Loaded {n} instances");
                                self.try_progress_pending_navigation(ui.ctx());
                            }
                            if let Some(gen) = search_gen {
                                if gen == self.search.gen && self.search.running {
                                    self.search.pending = self.search.pending.saturating_sub(1);
                                    if self.search.pending == 0 {
                                        self.finalize_search();
                                        if let Some(queued_text) = self.search.queued.take() {
                                            self.search.text = queued_text;
                                            self.start_search_queries(ui.ctx());
                                        }
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            if let Some(gen) = search_gen {
                                // C-FIND error during search — decrement pending and continue
                                if gen == self.search.gen && self.search.running {
                                    self.search.pending = self.search.pending.saturating_sub(1);
                                    if self.search.pending == 0 {
                                        self.finalize_search();
                                        if let Some(queued_text) = self.search.queued.take() {
                                            self.search.text = queued_text;
                                            self.start_search_queries(ui.ctx());
                                        }
                                    }
                                }
                            } else {
                                self.patients[pi].studies[si].series[ri].load_state =
                                    LoadState::Error(e.to_string());
                                self.status = format!("Error loading instances: {e}");
                                self.pending_navigation = None;
                            }
                        }
                    }
                }
                TaskResult::InstanceFileReady { tab_idx, series_desc, inst_num, result } => {
                    match result {
                        Ok(obj) => {
                            if let Some(tab) = self.instance_tabs.get_mut(tab_idx) {
                                if let TabContent::Attribute { viewer, loading, .. } = &mut tab.content {
                                    viewer.view_object(obj);
                                    *loading = false;
                                }
                            }
                            self.status = format!(
                                "Opened full instance: {} | Instance #{}",
                                series_desc, inst_num
                            );
                        }
                        Err(e) => {
                            if let Some(tab) = self.instance_tabs.get_mut(tab_idx) {
                                if let TabContent::Attribute { loading, .. } = &mut tab.content {
                                    *loading = false;
                                }
                                tab.label = "!".to_owned();
                            }
                            self.status = format!("Could not retrieve instance object: {e}");
                        }
                    }
                }
                TaskResult::SeriesViewerWl { tab_idx, wc, ww } => {
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx) {
                        match &mut tab.content {
                            TabContent::Series { viewer, .. } => {
                                viewer.window_center = wc;
                                viewer.window_width  = ww;
                            }
                            TabContent::Mpr { viewer, .. } => {
                                viewer.window_center = wc;
                                viewer.window_width  = ww;
                            }
                            _ => {}
                        }
                    }
                }
                TaskResult::SeriesViewerTotal { tab_idx, total } => {
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx) {
                        match &mut tab.content {
                            TabContent::Series { total_frames, .. } => *total_frames = total,
                            TabContent::Mpr    { total_frames, .. } => *total_frames = total,
                            _ => {}
                        }
                    }
                }
                TaskResult::SeriesViewerRetrieveProgress { tab_idx, retrieved, total } => {
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx) {
                        match &mut tab.content {
                            TabContent::Series { retrieved_instances, total_instances, .. }
                            | TabContent::Mpr  { retrieved_instances, total_instances, .. } => {
                                *retrieved_instances = retrieved;
                                *total_instances     = total;
                            }
                            _ => {}
                        }
                    }
                }
                TaskResult::SeriesViewerFrame {
                    tab_idx,
                    instance_order,
                    frame_in_instance,
                    frame,
                } => {
                    // Buffer — released in batches below so the progress bar
                    // advances across multiple repaints.
                    self.frame_inbox
                        .push_back((tab_idx, instance_order, frame_in_instance, frame));
                }
                TaskResult::SeriesViewerError { tab_idx, error } => {
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx) {
                        match &mut tab.content {
                            TabContent::Series { viewer, loading, .. } => {
                                viewer.error = Some(error.clone());
                                *loading = false;
                            }
                            TabContent::Mpr { viewer, loading, .. } => {
                                viewer.error = Some(error.clone());
                                *loading = false;
                            }
                            _ => {}
                        }
                        tab.label = "!".to_owned();
                    }
                    self.status = format!("Series viewer error: {error}");
                }
                TaskResult::SeriesViewerDone { tab_idx } => {
                    // Mark as done; finalized below once frame_inbox is empty
                    // for this tab so we don't clear loading prematurely.
                    self.pending_done.insert(tab_idx);
                }
                TaskResult::SeriesViewerSpacing { tab_idx, spacing_mm } => {
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx) {
                        if let TabContent::Mpr { viewer, .. } = &mut tab.content {
                            viewer.spacing_mm = Some(spacing_mm);
                        }
                    }
                }
                TaskResult::MprVolumeReady { tab_idx, volume } => {
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx) {
                        if let TabContent::Mpr { viewer, loading, .. } = &mut tab.content {
                            viewer.apply_volume(volume);
                            *loading = false;
                            self.status = "MPR volume ready".to_owned();
                        }
                    }
                }
                TaskResult::DiffViewerReady {
                    tab_idx,
                    left_path,
                    right_path,
                    result,
                } => {
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx) {
                        if let TabContent::Diff {
                            viewer,
                            loading,
                            error,
                            ..
                        } = &mut tab.content
                        {
                            match result {
                                Ok(()) => match DicomDiffViewer::from_files(&left_path, &right_path) {
                                    Ok(diff) => {
                                        *viewer = Some(diff);
                                        *loading = false;
                                        *error = None;
                                        tab.label = "DIFF".to_owned();
                                        self.status = "DICOM diff loaded".to_owned();
                                    }
                                    Err(e) => {
                                        *viewer = None;
                                        *loading = false;
                                        *error = Some(e.clone());
                                        tab.label = "!".to_owned();
                                        self.status = format!("Could not build diff: {e}");
                                    }
                                },
                                Err(e) => {
                                    *viewer = None;
                                    *loading = false;
                                    *error = Some(e.clone());
                                    tab.label = "!".to_owned();
                                    self.status = format!("Diff load failed: {e}");
                                }
                            }
                        }
                    }
                }
                TaskResult::ReferencesLoaded { sop_uid, result } => {
                    let entry = self.instance_refs
                        .entry(sop_uid)
                        .or_insert_with(InstanceReferences::default);
                    match result {
                        Ok((from, to)) => {
                            entry.from = from;
                            entry.to = to;
                            entry.load_state = RefsLoadState::Loaded;
                        }
                        Err(e) => {
                            entry.load_state = RefsLoadState::Error(e.0);
                        }
                    }
                }
            }
        }
        // Avoid rendering all streamed updates in one frame when producers are
        // faster than UI paint; keep draining in chunks across repaints.
        if processed == MAX_TASK_RESULTS_PER_FRAME {
            ui.ctx().request_repaint();
        }

        // Release a small batch of frames per repaint so the progress bar
        // visibly advances.  Any remaining frames schedule another repaint.
        const MAX_FRAMES_PER_REPAINT: usize = 4;
        for _ in 0..MAX_FRAMES_PER_REPAINT {
            let Some((tab_idx, instance_order, frame_in_instance, frame)) = self.frame_inbox.pop_front() else { break };
            if let Some(tab) = self.instance_tabs.get_mut(tab_idx) {
                match &mut tab.content {
                    TabContent::Series { viewer, .. } => {
                        viewer.add_frame_with_order(frame, instance_order, frame_in_instance);
                    }
                    TabContent::Mpr { viewer, .. } => {
                        viewer.add_frame_with_order(frame, instance_order, frame_in_instance);
                    }
                    _ => {}
                }
            }
        }

        // Finalize any tab whose Done arrived and whose inbox is now empty.
        let finalized: Vec<usize> = self.pending_done
            .iter()
            .filter(|&&idx| self.frame_inbox.iter().all(|(i, _, _, _)| *i != idx))
            .copied()
            .collect();
        for tab_idx in finalized {
            self.pending_done.remove(&tab_idx);
            if let Some(tab) = self.instance_tabs.get_mut(tab_idx) {
                match &mut tab.content {
                    TabContent::Series { loading, viewer, .. } => {
                        viewer.sort_frames_by_order();
                        *loading = false;
                        self.status = format!("Series loaded: {} frames", viewer.frame_count());
                    }
                    TabContent::Mpr { loading, viewer, .. } => {
                        // Hand off the heavy build to a background thread so
                        // the UI stays responsive (the spinner keeps animating).
                        let (frames, order, spacing_mm) = viewer.prepare_for_build();
                        let tx  = self.task_tx.clone();
                        let ctx = ui.ctx().clone();
                        std::thread::spawn(move || {
                            // Sort frames by (instance_order, frame_in_instance).
                            let mut combined: Vec<_> = frames.into_iter().zip(order).collect();
                            combined.sort_by_key(|(_, o)| *o);
                            let sorted: Vec<_> = combined.into_iter().map(|(f, _)| f).collect();

                            if let Some(volume) = crate::volume::ImageVolume::build(&sorted, spacing_mm, None) {
                                let _ = tx.send(TaskResult::MprVolumeReady { tab_idx, volume });
                                ctx.request_repaint();
                            }
                        });
                        *loading = true; // stays loading until MprVolumeReady arrives
                        self.status = "Building MPR volume…".to_owned();
                    }
                    _ => {}
                }
            }
        }

        if !self.frame_inbox.is_empty() || !self.pending_done.is_empty() {
            ui.ctx().request_repaint();
        }

        // ----------------------------------------------------------------
        // Top bar: View menu + optional address bar (shown when browser is on)
        // ----------------------------------------------------------------
        egui::Panel::top("top_panel")
            .show_inside(ui, |ui| {
                egui::MenuBar::new().ui(ui, |ui| {
                    ui.menu_button("File", |ui| {
                        if ui.button("Open File...").clicked() {
                            if let Some(path) = FileDialog::new().pick_file() {
                                self.process_local_paths(vec![path]);
                            }
                            ui.close();
                        }
                        if ui.button("Open Folder...").clicked() {
                            if let Some(path) = FileDialog::new().pick_folder() {
                                self.process_local_paths(vec![path]);
                            }
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("Exit").clicked() {
                            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                            ui.close();
                        }
                    });
                    ui.menu_button("View", |ui| {
                        ui.checkbox(&mut self.show_browser, "Browser");
                        ui.checkbox(&mut self.show_query_attrs, "DICOM Query Attributes");
                        ui.checkbox(&mut self.show_instance_viewer, "Instance Viewer");
                    });
                    ui.menu_button("Help", |ui| {
                        if ui.button("About").clicked() {
                            self.show_about_dialog = true;
                            ui.close();
                        }
                    });
                });
                if self.show_browser {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.heading("🏥");
                        ui.add_space(4.0);
                        if self.address_bar.show(ui) {
                            self.connect_to_address();
                        }
                        if self.address_bar.settings_changed {
                            self.persist_address_history();
                        }
                    });
                    ui.add_space(4.0);
                }
            });

        if self.show_about_dialog {
            let mut about_open = self.show_about_dialog;
            egui::Window::new("About")
                .open(&mut about_open)
                .collapsible(false)
                .resizable(false)
                .show(ui.ctx(), |ui| {
                    ui.heading("DICOM Query Browser");
                    ui.label(format!("Version {}", env!("CARGO_PKG_VERSION")));
                    ui.add_space(6.0);
                    ui.label("Open DICOM files, browse studies/series/instances, and compare instances.");
                });
            self.show_about_dialog = about_open;
        }

        // Trans-Move dialog — show every frame while open; handle start requests.
        if self.trans_move_dialog.open {
            let ctx = ui.ctx().clone();
            if let Some(req) = self.trans_move_dialog.show(
                &ctx,
                ui,
                &mut self.address_bar.history,
            ) {
                self.start_trans_move(req, &ctx);
            }
        }

        // ----------------------------------------------------------------
        // Status bar (bottom)
        // ----------------------------------------------------------------
        egui::Panel::bottom("status_bar")
            .min_size(24.0)
            .show_inside(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(&self.status)
                            .small()
                            .color(Color32::from_gray(160)),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(self.backend.as_ref().map(|b| b.name()).unwrap_or("No backend"))
                                .small()
                                .color(Color32::from_gray(120)),
                        );
                    });
                });
            });

        // ----------------------------------------------------------------
        // Right panels — added furthest-right first.
        // Instance viewer is only a side panel when the browser is also
        // visible; when the browser is off it fills the central panel.
        // ----------------------------------------------------------------
        if self.show_instance_viewer && self.show_browser {
            let two_third_screen = ui.ctx().content_rect().width() * 2.0 / 3.0;
            egui::Panel::right("instance_viewer_panel")
                .resizable(true)
                .default_size(two_third_screen)
                .min_size(400.0)
                .max_size(two_third_screen)
                .show_inside(ui, |ui| {
                    show_instance_tabs(
                        &mut self.instance_tabs,
                        &mut self.active_tab,
                        ui,
                    );
                });
        }

        if self.show_query_attrs {
            let thirdscreen = ui.ctx().content_rect().width() / 3.0;
            egui::Panel::right("sidebar")
                .resizable(true)
                .default_size(420.0)
                .min_size(280.0)
                .max_size(thirdscreen)
                .show_inside(ui, |ui| {
                    let mut search_ctx = SidebarSearch {
                        active: self.search.active,
                        text: &mut self.search.text,
                        running: self.search.running,
                        pending: self.search.pending,
                        total: self.search.total,
                    };
                    let triggered = sidebar::show_sidebar(
                        ui,
                        &self.patients,
                        &self.selection,
                        &mut search_ctx,
                    );
                    if triggered {
                        if self.search.running {
                            // Queue for after current search finishes
                            self.search.queued = Some(self.search.text.clone());
                        } else if self.search.text.is_empty() {
                            // "Clear" pressed
                            self.search_marks.clear();
                        } else {
                            self.start_search_queries(ui.ctx());
                        }
                    }
                });
        }

        // ----------------------------------------------------------------
        // Central panel: tree view when browser is on; full-width instance
        // viewer when browser is off; otherwise an empty placeholder.
        // ----------------------------------------------------------------
        egui::CentralPanel::default().show_inside(ui, |ui| {
            if self.show_browser {
                ui.horizontal(|ui| {
                    ui.heading("Patients / Studies");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("⟳ Refresh").clicked() {
                            self.refresh_from_backend();
                        }
                        if ui.small_button("+ Unfold all").clicked() {
                            for v in &mut self.tree_state.patients_open {
                                *v = true;
                            }
                            for row in &mut self.tree_state.studies_open {
                                for v in row {
                                    *v = true;
                                }
                            }
                        }
                        if ui.small_button("- Collapse all").clicked() {
                            for v in &mut self.tree_state.patients_open {
                                *v = false;
                            }
                        }
                    });
                });
                ui.separator();

                if self.loading_patients {
                    show_loading_spinner(ui, "Querying patients…");
                    ui.ctx().request_repaint();
                }
                let open_attribute_files: Vec<(String, String)> = self
                    .instance_tabs
                    .iter()
                    .filter_map(|tab| {
                        if let TabContent::Attribute {
                            sop_uid,
                            path,
                            loading,
                            ..
                        } = &tab.content
                        {
                            if *loading || path.as_os_str().is_empty() {
                                return None;
                            }
                            let file_name = path
                                .file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .into_owned();
                            let label = if file_name.is_empty() {
                                tab.label.clone()
                            } else {
                                format!("{}: {}", tab.label, file_name)
                            };
                            Some((sop_uid.clone(), label))
                        } else {
                            None
                        }
                    })
                    .collect();
                let actions = tree_view::show_tree(
                    ui,
                    &self.patients,
                    &mut self.tree_state,
                    &mut self.selection,
                    &open_attribute_files,
                    &self.search_marks,
                    &self.instance_refs,
                    self.reference_backend.is_some(),
                );
                for action in actions {
                    match action {
                        TreeAction::InstanceActivated(pi, si, ri, ii) => {
                            let Some(_backend) = self.backend.as_ref() else {
                                self.status = "No active backend".to_owned();
                                continue;
                            };
                            let patient = &self.patients[pi];
                            let study = &patient.studies[si];
                            let series = &study.series[ri];
                            let instance = &series.instances[ii];
                            let study_uid = study.study_instance_uid.clone();
                            let series_uid = series.series_instance_uid.clone();
                            let sop_uid = instance.sop_instance_uid.clone();
                            let sop_class_uid = instance.sop_class_uid.clone();
                            let modality = series.modality.clone();
                            let series_desc = series.series_description.clone();
                            let inst_num = instance.instance_number.clone();

                            // Deduplicate by SOP UID
                            let already_open = self.instance_tabs.iter().position(|t| {
                                matches!(&t.content, TabContent::Attribute { sop_uid: u, .. } if *u == sop_uid)
                            });
                            if let Some(idx) = already_open {
                                self.active_tab = idx;
                                self.show_instance_viewer = true;
                                self.show_query_attrs = false;
                            } else {
                                let tab_idx = self.instance_tabs.len();
                                self.instance_tabs.push(ViewerTab {
                                    label: modality.clone(),
                                    content: TabContent::Attribute {
                                        sop_uid: sop_uid.clone(),
                                        path: std::path::PathBuf::new(),
                                        viewer: AttributeEditorDialog::default(),
                                        loading: true,
                                    },
                                });
                                self.active_tab = tab_idx;
                                self.show_instance_viewer = true;
                                self.show_query_attrs = false;

                                let tx = self.task_tx.clone();
                                let ctx = ui.ctx().clone();
                                let backend = Arc::clone(self.backend.as_ref().unwrap());
                                std::thread::spawn(move || {
                                    let result = backend.get_instance_object(
                                        &study_uid, &series_uid, &sop_uid, &sop_class_uid,
                                    );
                                    let _ = tx.send(TaskResult::InstanceFileReady {
                                        series_desc,
                                        inst_num,
                                        tab_idx,
                                        result,
                                    });
                                    ctx.request_repaint();
                                });
                            }
                        }
                        TreeAction::SelectDiffBase(pi, si, ri, ii) => {
                            let base = self.make_diff_selection(pi, si, ri, ii);
                            self.status = format!("Diff file A selected: {}", base.label);
                            self.diff_base = Some(base);
                        }
                        TreeAction::CompareWithDiffBase(pi, si, ri, ii) => {
                            let Some(base) = self.diff_base.clone() else {
                                self.status = "No diff file A selected yet. Right-click an instance and choose 'Set as Diff File A'.".to_owned();
                                continue;
                            };
                            let right = self.make_diff_selection(pi, si, ri, ii);
                            self.open_diff_tab(base, right, ui.ctx());
                        }
                        TreeAction::CompareWithOpenFile(pi, si, ri, ii, open_sop_uid) => {
                            let right = self.make_diff_selection(pi, si, ri, ii);

                            if let Some(left) = self.find_diff_selection_by_sop_uid(&open_sop_uid) {
                                self.open_diff_tab(left, right, ui.ctx());
                                continue;
                            }

                            let left_path = self.instance_tabs.iter().find_map(|tab| {
                                if let TabContent::Attribute {
                                    sop_uid,
                                    path,
                                    loading,
                                    ..
                                } = &tab.content
                                {
                                    if !*loading && *sop_uid == open_sop_uid && !path.as_os_str().is_empty() {
                                        return Some(path.clone());
                                    }
                                }
                                None
                            });

                            if let Some(path) = left_path {
                                self.open_diff_tab_with_left_path(open_sop_uid, path, right, ui.ctx());
                            } else {
                                self.status = "Selected open file is no longer available for diff".to_owned();
                            }
                        }
                        TreeAction::ViewSeries(pi, si, ri) => {
                            let Some(_backend) = self.backend.as_ref() else {
                                self.status = "No active backend".to_owned();
                                continue;
                            };
                            let study = &self.patients[pi].studies[si];
                            let series = &study.series[ri];
                            let series_uid = series.series_instance_uid.clone();
                            let series_desc = series.series_description.clone();
                            let modality = series.modality.clone();

                            // Deduplicate by series UID
                            let already_open = self.instance_tabs.iter().position(|t| {
                                matches!(&t.content,
                                    TabContent::Series { series_uid: u, .. }
                                    | TabContent::Mpr   { series_uid: u, .. }
                                    if *u == series_uid)
                            });
                            if let Some(idx) = already_open {
                                self.active_tab = idx;
                                self.show_instance_viewer = true;
                                self.show_query_attrs = false;
                                continue;
                            }

                            let tab_label = if series_desc.is_empty() {
                                modality.clone()
                            } else {
                                series_desc.clone()
                            };
                            let tab_idx = self.instance_tabs.len();
                            self.instance_tabs.push(ViewerTab {
                                label: tab_label,
                                content: TabContent::Mpr {
                                    series_uid: series_uid.clone(),
                                    viewer: MprViewer::new(128.0, 256.0),
                                    loading: true,
                                    total_frames: 0,
                                    retrieved_instances: 0,
                                    // Use the known count if instances are already
                                    // loaded; otherwise 0 (updated as frames arrive).
                                    total_instances: series.instances.len(),
                                },
                            });
                            self.active_tab = tab_idx;
                            self.show_instance_viewer = true;
                            self.show_query_attrs = false;

                            let study_uid = study.study_instance_uid.clone();
                            let tx = self.task_tx.clone();
                            let ctx = ui.ctx().clone();
                            let backend = Arc::clone(self.backend.as_ref().unwrap());
                            std::thread::spawn(move || {
                                decode_series_frames(
                                    backend,
                                    study_uid,
                                    series_uid,
                                    tab_idx,
                                    tx,
                                    ctx,
                                );
                            });
                        }
                        TreeAction::LoadSeries(pi, si) => {
                            if self.patients[pi].studies[si].load_state == LoadState::Loading {
                                continue; // already in flight
                            }
                            let Some(_backend) = self.backend.as_ref() else {
                                self.status = "No active backend".to_owned();
                                continue;
                            };
                            self.patients[pi].studies[si].load_state = LoadState::Loading;
                            let uid = self.patients[pi].studies[si].study_instance_uid.clone();
                            let tx = self.task_tx.clone();
                            let ctx = ui.ctx().clone();
                            let backend = Arc::clone(self.backend.as_ref().unwrap());
                            std::thread::spawn(move || {
                                let tx_item = tx.clone();
                                let ctx_item = ctx.clone();
                                let result = backend.query_series_stream(&uid, &mut |series| {
                                    let _ = tx_item.send(TaskResult::SeriesStreamItem {
                                        pi,
                                        si,
                                        series,
                                    });
                                    ctx_item.request_repaint();
                                });
                                let _ = tx.send(TaskResult::SeriesStreamDone { pi, si, result });
                                ctx.request_repaint();
                            });
                        }
                        TreeAction::LoadInstances(pi, si, ri) => {
                            if self.patients[pi].studies[si].series[ri].load_state == LoadState::Loading {
                                continue; // already in flight
                            }
                            let Some(_backend) = self.backend.as_ref() else {
                                self.status = "No active backend".to_owned();
                                continue;
                            };
                            self.patients[pi].studies[si].series[ri].load_state = LoadState::Loading;
                            let study_uid = self.patients[pi].studies[si].study_instance_uid.clone();
                            let series_uid = self.patients[pi].studies[si].series[ri]
                                .series_instance_uid.clone();
                            let modality = self.patients[pi].studies[si].series[ri].modality.clone();
                            let tx = self.task_tx.clone();
                            let ctx = ui.ctx().clone();
                            let backend = Arc::clone(self.backend.as_ref().unwrap());
                            std::thread::spawn(move || {
                                let result = backend.query_instances(&study_uid, &series_uid, &modality);
                                let _ = tx.send(TaskResult::InstancesLoaded { pi, si, ri, search_gen: None, result });
                                ctx.request_repaint();
                            });
                        }
                        TreeAction::OpenSearch { pi, si, ri, ii } => {
                            self.search.active = true;
                            self.search.scope_pi = pi;
                            self.search.scope_si = si;
                            self.search.scope_ri = ri;
                            self.search.scope_ii = ii;
                            self.show_query_attrs = true;
                        }
                        TreeAction::OpenTransMove { pi, si, ri, ii } => {
                            if let Some(spec) = self.build_trans_move_spec(pi, si, ri, ii) {
                                let first_addr = self.address_bar.history.first()
                                    .map(|c| c.address().to_owned());
                                self.trans_move_dialog.open_for(
                                    spec,
                                    first_addr.as_deref(),
                                );
                            } else {
                                self.status = "No active backend to move from.".to_owned();
                            }
                        }
                        TreeAction::LoadReferences(pi, si, ri, ii) => {
                            let Some(ref_backend) = self.reference_backend.as_ref() else {
                                continue;
                            };
                            let sop_uid = self.patients[pi].studies[si].series[ri]
                                .instances[ii].sop_instance_uid.clone();
                            // Skip if already loading or loaded.
                            if let Some(cached) = self.instance_refs.get(&sop_uid) {
                                if cached.load_state == RefsLoadState::Loading
                                    || cached.load_state == RefsLoadState::Loaded
                                {
                                    continue;
                                }
                            }
                            self.instance_refs
                                .entry(sop_uid.clone())
                                .or_insert_with(InstanceReferences::default)
                                .load_state = RefsLoadState::Loading;
                            let tx = self.task_tx.clone();
                            let ctx = ui.ctx().clone();
                            let backend = Arc::clone(ref_backend);
                            std::thread::spawn(move || {
                                let result = backend.references_from(&sop_uid)
                                    .and_then(|from| {
                                        backend.references_to(&sop_uid)
                                            .map(|to| (from, to))
                                    });
                                let _ = tx.send(TaskResult::ReferencesLoaded { sop_uid, result });
                                ctx.request_repaint();
                            });
                        }
                        TreeAction::NavigateToSop(target_uid) => {
                            // Find the instance across all loaded patients/studies/series.
                            'outer: for (pi, patient) in self.patients.iter().enumerate() {
                                for (si, study) in patient.studies.iter().enumerate() {
                                    for (ri, series) in study.series.iter().enumerate() {
                                        for (ii, inst) in series.instances.iter().enumerate() {
                                            if inst.sop_instance_uid == target_uid {
                                                self.selection = TreeSelection {
                                                    patient_idx: Some(pi),
                                                    study_idx: Some(si),
                                                    series_idx: Some(ri),
                                                    instance_idx: Some(ii),
                                                };
                                                // Ensure all parent nodes are open.
                                                self.tree_state.patients_open[pi] = true;
                                                self.tree_state.studies_open[pi][si] = true;
                                                self.tree_state.series_open[pi][si][ri] = true;
                                                break 'outer;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            } else if self.show_instance_viewer {
                // Browser is off — instance viewer fills the full central panel.
                show_instance_tabs(
                    &mut self.instance_tabs,
                    &mut self.active_tab,
                    ui,
                );
            } else {
                ui.centered_and_justified(|ui| {
                    ui.label(
                        RichText::new("All panels hidden. Use the View menu to show panels.")
                            .italics()
                            .color(Color32::GRAY),
                    );
                });
            }
        });
    }
}

impl DicomBrowserApp {
    fn process_local_paths(&mut self, local_paths: Vec<std::path::PathBuf>) {
        if local_paths.is_empty() {
            self.status = "Input ignored: no local filesystem path provided".to_owned();
            return;
        }

        if local_paths.len() == 2 {
            let left = local_paths[0].clone();
            let right = local_paths[1].clone();

            if !left.exists() || !right.exists() {
                self.status = "Input ignored: one or more paths do not exist".to_owned();
                return;
            }
            if !left.is_file() || !right.is_file() {
                self.status = "Input ignored: diff requires two files".to_owned();
                return;
            }

            self.open_local_diff_files(left, right);
            return;
        }

        if local_paths.len() != 1 {
            self.status = "Input ignored: provide one file/folder or exactly two files".to_owned();
            return;
        }

        let path = local_paths[0].clone();
        if !path.exists() {
            self.status = format!("Input ignored: path does not exist: {}", path.display());
            return;
        }

        let path_text = path.to_string_lossy().into_owned();
        self.address_bar.current = path_text.clone();
        self.address_bar.editing = path_text.clone();
        self.address_bar.search.clear();
        if !self.address_bar.history.iter().any(|c| c.address() == path_text) {
            self.address_bar.history.insert(0, crate::backend::default_connection_for_address(&path_text));
            self.address_bar.history.truncate(20);
        }

        self.connect_to_address();
    }

    fn sop_uid_or_path(path: &std::path::Path) -> String {
        dicom_open_file(path)
            .ok()
            .and_then(|obj| {
                obj.element_by_name("SOPInstanceUID")
                    .ok()
                    .and_then(|e| e.to_str().ok())
                    .map(|s| s.into_owned())
            })
            .unwrap_or_else(|| path.to_string_lossy().into_owned())
    }

    fn open_local_diff_files(
        &mut self,
        left_path: std::path::PathBuf,
        right_path: std::path::PathBuf,
    ) {
        let left_sop_uid = Self::sop_uid_or_path(&left_path);
        let right_sop_uid = Self::sop_uid_or_path(&right_path);

        if let Some(idx) = self.instance_tabs.iter().position(|t| {
            matches!(
                &t.content,
                TabContent::Diff {
                    left_sop_uid: l,
                    right_sop_uid: r,
                    ..
                } if (*l == left_sop_uid && *r == right_sop_uid)
                    || (*l == right_sop_uid && *r == left_sop_uid)
            )
        }) {
            self.active_tab = idx;
            self.show_instance_viewer = true;
            self.show_query_attrs = false;
            return;
        }

        match DicomDiffViewer::from_files(&left_path, &right_path) {
            Ok(viewer) => {
                self.instance_tabs.push(ViewerTab {
                    label: "DIFF".to_owned(),
                    content: TabContent::Diff {
                        left_sop_uid,
                        right_sop_uid,
                        viewer: Some(viewer),
                        loading: false,
                        error: None,
                    },
                });
                self.active_tab = self.instance_tabs.len() - 1;
                self.show_instance_viewer = true;
                self.show_query_attrs = false;
                self.status = format!(
                    "Opened diff: {} vs {}",
                    left_path.display(),
                    right_path.display()
                );
            }
            Err(e) => {
                self.status = format!("Could not open dropped files for diff: {e}");
            }
        }
    }

    /// Build a `TransMoveSpec` from the tree selection indices.
    fn build_trans_move_spec(
        &self,
        pi: usize,
        si: Option<usize>,
        ri: Option<usize>,
        ii: Option<usize>,
    ) -> Option<TransMoveSpec> {
        let backend = self.backend.as_ref()?;
        let source_label = format!("{} — {}", backend.name(), self.build_scope_label(pi, si, ri, ii));

        let studies = match (si, ri, ii) {
            // Single instance
            (Some(si), Some(ri), Some(ii)) => {
                let study = &self.patients[pi].studies[si];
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
                let study = &self.patients[pi].studies[si];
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
                        instances,
                    }],
                }]
            }
            // Single study (series may or may not be loaded)
            (Some(si), None, _) => {
                let study = &self.patients[pi].studies[si];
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
            (None, _, _) => self.patients[pi]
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

        Some(TransMoveSpec { studies, source_label })
    }

    fn build_scope_label(
        &self,
        pi: usize,
        si: Option<usize>,
        ri: Option<usize>,
        ii: Option<usize>,
    ) -> String {
        let patient = &self.patients[pi];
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

    /// Called when the user presses Trans-Move in the dialog.
    fn start_trans_move(&mut self, req: crate::ui::trans_move_dialog::TransMoveRequest, ctx: &egui::Context) {
        let Some(source) = self.backend.as_ref() else {
            self.status = "Trans-Move: no active source backend.".to_owned();
            return;
        };

        let resolved = crate::backend::resolve_address(
            &req.target_address,
            &self.address_bar.history,
        );
        let target: Arc<dyn DicomBackend> = match resolved.connection {
            Connection::Dimse(cfg) => Arc::new(DimseBackend::new(cfg)),
            Connection::DicomWeb(cfg) => Arc::new(DicomwebBackend::new(cfg)),
            Connection::FileSystem(cfg) => {
                let db = crate::config::config_dir().join("filesystem_cache.db");
                Arc::new(FilesystemBackend::new(cfg, db))
            }
        };

        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();

        self.trans_move_dialog.mark_running(rx, Arc::clone(&cancel));

        spawn_trans_move_worker(
            Arc::clone(source),
            target,
            req.spec,
            cancel,
            tx,
            ctx.clone(),
        );

        self.status = "Trans-Move started.".to_owned();
    }

    fn handle_os_drop(&mut self, ctx: &egui::Context) {
        let dropped_files = ctx.input(|i| i.raw.dropped_files.clone());
        if dropped_files.is_empty() {
            return;
        }

        let dropped_paths: Vec<std::path::PathBuf> = dropped_files
            .into_iter()
            .filter_map(|file| file.path)
            .collect();
        self.process_local_paths(dropped_paths);
    }
}

