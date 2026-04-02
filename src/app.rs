use std::sync::{Arc, mpsc::{self, Receiver}};

use dicom_object::open_file as dicom_open_file;
use eframe::CreationContext;
use egui::{Color32, RichText};

use crate::backend::{
    looks_like_address_input, resolve_address, AddressKind, BackendError,
    DicomBackend, Instance, LoadState, NavigationTarget, Patient, Series, StudyQuery,
};
use crate::backend::dimse::DimseBackend;
use crate::backend::dicomweb::DicomwebBackend;
use crate::backend::filesystem::FilesystemBackend;
use crate::config::{self, Config, DimseConfig};
use crate::ui::{
    address_bar::AddressBar,
    attribute_editor::AttributeEditorDialog,
    diff_viewer::DicomDiffViewer,
    series_viewer::{compute_auto_window, RawFrame, SeriesViewer},
    sidebar,
    tree_view::{self, TreeAction, TreeSelection, TreeViewState},
};

// ---------------------------------------------------------------------------
// Results sent back from worker threads
// ---------------------------------------------------------------------------

enum TaskResult {
    /// Initial patient/study list loaded from the backend.
    PatientsLoaded {
        result: Result<Vec<Patient>, BackendError>,
    },
    SeriesLoaded {
        pi: usize,
        si: usize,
        result: Result<Vec<Series>, BackendError>,
    },
    InstancesLoaded {
        pi: usize,
        si: usize,
        ri: usize,
        result: Result<Vec<Instance>, BackendError>,
    },
    InstanceFileReady {
        tab_idx: usize,
        series_desc: String,
        inst_num: String,
        result: Result<std::path::PathBuf, BackendError>,
    },
    /// Initial window/level determined for a series viewer tab.
    SeriesViewerWl {
        tab_idx: usize,
        wc: f64,
        ww: f64,
    },
    /// One decoded frame ready to append to the series viewer.
    SeriesViewerFrame {
        tab_idx: usize,
        frame: RawFrame,
    },
    /// Pixel data absent or decode failed.
    SeriesViewerError {
        tab_idx: usize,
        error: String,
    },
    /// Total number of frames expected for a series viewer tab.
    SeriesViewerTotal {
        tab_idx: usize,
        total: usize,
    },
    /// Progress of DICOM instance retrieval for a series viewer tab.
    SeriesViewerRetrieveProgress {
        tab_idx: usize,
        retrieved: usize,
        total: usize,
    },
    /// All frames have been sent; series viewer is complete.
    SeriesViewerDone {
        tab_idx: usize,
    },
    /// Two DICOM files are ready to load into the diff viewer.
    DiffViewerReady {
        tab_idx: usize,
        left_path: std::path::PathBuf,
        right_path: std::path::PathBuf,
        result: Result<(), String>,
    },
}

#[derive(Clone)]
enum PendingNavigation {
    Remote {
        study_uid: Option<String>,
        series_uid: Option<String>,
        sop_uid: Option<String>,
    },
}

// ---------------------------------------------------------------------------
// One open viewer tab — either an attribute view or a series image view
// ---------------------------------------------------------------------------

enum TabContent {
    Attribute {
        /// SOP Instance UID — used for deduplication.
        sop_uid: String,
        /// The downloaded file path (empty while loading).
        path: std::path::PathBuf,
        viewer: AttributeEditorDialog,
        loading: bool,
    },
    Series {
        /// Series Instance UID — used for deduplication.
        series_uid: String,
        viewer: SeriesViewer,
        /// Still fetching/decoding frames.
        loading: bool,
        /// Total expected frame count (0 = unknown).
        total_frames: usize,
        /// Number of DICOM instances retrieved so far.
        retrieved_instances: usize,
        /// Total number of DICOM instances to retrieve.
        total_instances: usize,
    },
    Diff {
        left_sop_uid: String,
        right_sop_uid: String,
        viewer: Option<DicomDiffViewer>,
        loading: bool,
        error: Option<String>,
    },
}

struct ViewerTab {
    /// Short display label shown on the tab strip.
    label: String,
    content: TabContent,
}

#[derive(Clone)]
struct DiffSelection {
    study_uid: String,
    series_uid: String,
    sop_uid: String,
    sop_class_uid: String,
    label: String,
}

pub struct DicomBrowserApp {
    // Address bar
    address_bar: AddressBar,

    // Configuration (used when building backends)
    dimse_config: DimseConfig,

    // Active backend + data
    backend: Option<Arc<dyn DicomBackend>>,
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
    frame_inbox: std::collections::VecDeque<(usize, RawFrame)>,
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
        let dimse_config = cfg.dimse;
        let mut address_bar = AddressBar::from_history(cfg.address_history, cfg.last_address);

        if let Some(input) = startup_input {
            let input = input.trim();
            if !input.is_empty() {
                address_bar.current = input.to_owned();
                address_bar.editing = input.to_owned();
                if !address_bar.history.contains(&address_bar.current) {
                    address_bar.history.insert(0, address_bar.current.clone());
                    address_bar.history.truncate(20);
                }
            }
        }
        let patients = Vec::new();
        let tree_state = TreeViewState::from_patients(&patients);

        let mut instance_tabs: Vec<ViewerTab> = Vec::new();
        if let Some(path) = preload_file {
            let path_buf = std::path::PathBuf::from(path);
            let mut viewer = AttributeEditorDialog::default();
            viewer.view_file(&path_buf);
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
            dimse_config,
            backend: None,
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
        };

        if show_browser && !app.address_bar.current.is_empty() {
            app.connect_to_address();
        }

        app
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

        let resolved = resolve_address(&addr);
        self.pending_navigation = None;

        self.persist_address_history();

        self.backend = match resolved.kind {
            AddressKind::Dimse => Some(Arc::new(DimseBackend::new(
                resolved.backend_address.clone(),
                self.dimse_config.clone(),
            ))),
            AddressKind::DICOMweb => Some(Arc::new(DicomwebBackend::new(
                resolved.backend_address.clone(),
            ))),
            AddressKind::FileSystem => {
                let db_path = config::config_dir().join("filesystem_cache.db");
                Some(Arc::new(FilesystemBackend::new(
                    resolved.backend_address.clone(),
                    db_path,
                )))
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
        cfg.dimse = self.dimse_config.clone();
        cfg.address_history = self.address_bar.history.clone();
        cfg.last_address = self.address_bar.current.clone();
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
        let sop_uid = dicom_open_file(&path)
            .ok()
            .and_then(|obj| {
                obj.element_by_name("SOPInstanceUID")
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
        viewer.view_file(&path);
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
                let result = backend.query_series(&uid);
                let _ = tx.send(TaskResult::SeriesLoaded { pi, si, result });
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
            self.patients[pi].studies[si].series[ri].load_state = LoadState::Loading;
            let tx = self.task_tx.clone();
            let backend = Arc::clone(self.backend.as_ref().expect("backend should exist"));
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let result = backend.query_instances(&study_uid, &series_uid);
                let _ = tx.send(TaskResult::InstancesLoaded { pi, si, ri, result });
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
                let result = backend.get_instance(&study_uid, &series_uid, &sop_uid, &sop_class_uid);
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

impl eframe::App for DicomBrowserApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.handle_os_drop(ui.ctx());

        // ----------------------------------------------------------------
        // Drain background task results
        // ----------------------------------------------------------------
        while let Ok(result) = self.task_rx.try_recv() {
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
                TaskResult::SeriesLoaded { pi, si, result } => {
                    match result {
                        Ok(series) => {
                            let n = series.len();
                            self.tree_state.series_open[pi][si] = vec![false; n];
                            self.patients[pi].studies[si].series = series;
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
                TaskResult::InstancesLoaded { pi, si, ri, result } => {
                    match result {
                        Ok(instances) => {
                            let n = instances.len();
                            self.patients[pi].studies[si].series[ri].instances = instances;
                            self.patients[pi].studies[si].series[ri].load_state = LoadState::Loaded;
                            self.status = format!("Loaded {n} instances");
                            self.try_progress_pending_navigation(ui.ctx());
                        }
                        Err(e) => {
                            self.patients[pi].studies[si].series[ri].load_state =
                                LoadState::Error(e.to_string());
                            self.status = format!("Error loading instances: {e}");
                            self.pending_navigation = None;
                        }
                    }
                }
                TaskResult::InstanceFileReady { tab_idx, series_desc, inst_num, result } => {
                    match result {
                        Ok(path) => {
                            if let Some(tab) = self.instance_tabs.get_mut(tab_idx) {
                                if let TabContent::Attribute { viewer, path: tab_path, loading, .. } = &mut tab.content {
                                    viewer.view_file(&path);
                                    *tab_path = path;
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
                        if let TabContent::Series { viewer, .. } = &mut tab.content {
                            viewer.window_center = wc;
                            viewer.window_width = ww;
                        }
                    }
                }
                TaskResult::SeriesViewerTotal { tab_idx, total } => {
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx) {
                        if let TabContent::Series { total_frames, .. } = &mut tab.content {
                            *total_frames = total;
                        }
                    }
                }
                TaskResult::SeriesViewerRetrieveProgress { tab_idx, retrieved, total } => {
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx) {
                        if let TabContent::Series {
                            retrieved_instances,
                            total_instances,
                            ..
                        } = &mut tab.content
                        {
                            *retrieved_instances = retrieved;
                            *total_instances = total;
                        }
                    }
                }
                TaskResult::SeriesViewerFrame { tab_idx, frame } => {
                    // Buffer — released in batches below so the progress bar
                    // advances across multiple repaints.
                    self.frame_inbox.push_back((tab_idx, frame));
                }
                TaskResult::SeriesViewerError { tab_idx, error } => {
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx) {
                        if let TabContent::Series { viewer, loading, .. } = &mut tab.content {
                            viewer.error = Some(error.clone());
                            *loading = false;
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
            }
        }

        // Release a small batch of frames per repaint so the progress bar
        // visibly advances.  Any remaining frames schedule another repaint.
        const MAX_FRAMES_PER_REPAINT: usize = 4;
        for _ in 0..MAX_FRAMES_PER_REPAINT {
            let Some((tab_idx, frame)) = self.frame_inbox.pop_front() else { break };
            if let Some(tab) = self.instance_tabs.get_mut(tab_idx) {
                if let TabContent::Series { viewer, .. } = &mut tab.content {
                    viewer.add_frame(frame);
                }
            }
        }

        // Finalize any tab whose Done arrived and whose inbox is now empty.
        let finalized: Vec<usize> = self.pending_done
            .iter()
            .filter(|&&idx| self.frame_inbox.iter().all(|(i, _)| *i != idx))
            .copied()
            .collect();
        for tab_idx in finalized {
            self.pending_done.remove(&tab_idx);
            if let Some(tab) = self.instance_tabs.get_mut(tab_idx) {
                if let TabContent::Series { loading, viewer, .. } = &mut tab.content {
                    *loading = false;
                    self.status = format!("Series loaded: {} frames", viewer.frame_count());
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
                    ui.menu_button("View", |ui| {
                        ui.checkbox(&mut self.show_browser, "Browser");
                        ui.checkbox(&mut self.show_query_attrs, "DICOM Query Attributes");
                        ui.checkbox(&mut self.show_instance_viewer, "Instance Viewer");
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
                    });
                    ui.add_space(4.0);
                }
            });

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
            let half_screen = ui.ctx().content_rect().width() / 2.0;
            egui::Panel::right("instance_viewer_panel")
                .resizable(true)
                .default_size(600.0)
                .min_size(400.0)
                .max_size(half_screen)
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
                    sidebar::show_sidebar(ui, &self.patients, &self.selection);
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
                                    let result = backend.get_instance(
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
                                matches!(&t.content, TabContent::Series { series_uid: u, .. } if *u == series_uid)
                            });
                            if let Some(idx) = already_open {
                                self.active_tab = idx;
                                self.show_instance_viewer = true;
                                self.show_query_attrs = false;
                                continue;
                            }

                            // Ensure instances are loaded — we need at least one to peek at pixel data
                            if series.load_state != LoadState::Loaded || series.instances.is_empty() {
                                self.status = "Expand the series first to load instance list.".to_owned();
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
                                content: TabContent::Series {
                                    series_uid: series_uid.clone(),
                                    viewer: SeriesViewer::new(128.0, 256.0),
                                    loading: true,
                                    total_frames: 0,
                                    retrieved_instances: 0,
                                    total_instances: series.instances.len(),
                                },
                            });
                            self.active_tab = tab_idx;
                            self.show_instance_viewer = true;
                            self.show_query_attrs = false;

                            // Collect all identifiers + order key (InstanceNumber).
                            let study_uid = study.study_instance_uid.clone();
                            let instances: Vec<(String, String, i32)> = series.instances.iter()
                                .map(|inst| {
                                    let num = inst.instance_number.parse::<i32>().unwrap_or(0);
                                    (
                                        inst.sop_instance_uid.clone(),
                                        inst.sop_class_uid.clone(),
                                        num,
                                    )
                                })
                                .collect();

                            let tx = self.task_tx.clone();
                            let ctx = ui.ctx().clone();
                            let backend = Arc::clone(self.backend.as_ref().unwrap());
                            std::thread::spawn(move || {
                                decode_series_frames(
                                    backend,
                                    study_uid,
                                    series_uid,
                                    instances,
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
                                let result = backend.query_series(&uid);
                                let _ = tx.send(TaskResult::SeriesLoaded { pi, si, result });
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
                            let tx = self.task_tx.clone();
                            let ctx = ui.ctx().clone();
                            let backend = Arc::clone(self.backend.as_ref().unwrap());
                            std::thread::spawn(move || {
                                let result = backend.query_instances(&study_uid, &series_uid);
                                let _ = tx.send(TaskResult::InstancesLoaded { pi, si, ri, result });
                                ctx.request_repaint();
                            });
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

    fn handle_os_drop(&mut self, ctx: &egui::Context) {
        let dropped_files = ctx.input(|i| i.raw.dropped_files.clone());
        if dropped_files.is_empty() {
            return;
        }

        let dropped_paths: Vec<std::path::PathBuf> = dropped_files
            .into_iter()
            .filter_map(|file| file.path)
            .collect();

        if dropped_paths.is_empty() {
            self.status = "Drop ignored: no local filesystem path provided".to_owned();
            return;
        }

        if dropped_paths.len() == 2 {
            let left = dropped_paths[0].clone();
            let right = dropped_paths[1].clone();

            if !left.exists() || !right.exists() {
                self.status = "Drop ignored: one or more paths do not exist".to_owned();
                return;
            }
            if !left.is_file() || !right.is_file() {
                self.status = "Drop ignored: diff requires two files".to_owned();
                return;
            }

            self.open_local_diff_files(left, right);
            return;
        }

        if dropped_paths.len() != 1 {
            self.status = "Drop ignored: please drop one file/folder or exactly two files".to_owned();
            return;
        }

        let path = dropped_paths[0].clone();
        if !path.exists() {
            self.status = format!("Drop ignored: path does not exist: {}", path.display());
            return;
        }

        let path_text = path.to_string_lossy().into_owned();
        self.address_bar.current = path_text.clone();
        self.address_bar.editing = path_text.clone();
        self.address_bar.search.clear();
        if !self.address_bar.history.contains(&path_text) {
            self.address_bar.history.insert(0, path_text);
            self.address_bar.history.truncate(20);
        }

        self.connect_to_address();
    }
}

// ---------------------------------------------------------------------------
// Vertical tab bar + content area for the instance viewer
// ---------------------------------------------------------------------------

fn show_instance_tabs(
    tabs: &mut Vec<ViewerTab>,
    active_tab: &mut usize,
    ui: &mut egui::Ui,
) {
    if tabs.is_empty() {
        ui.centered_and_justified(|ui| {
            ui.label(
                RichText::new("Double-click an instance in the tree to view it here.")
                    .italics()
                    .color(Color32::GRAY),
            );
        });
        return;
    }

    let mut close_idx: Option<usize> = None;
    let mut clicked_tab: Option<usize> = None;

    // ── Tab bar (left side panel) ──────────────────────────────────────────
    egui::Panel::left("instance_tab_bar")
        .resizable(false)
        .exact_size(100.0)
        .show_inside(ui, |ui| {
            ui.add_space(4.0);
            egui::ScrollArea::vertical()
                .id_salt("instance_tab_scroll")
                .show(ui, |ui| {
                    for (i, tab) in tabs.iter().enumerate() {
                        let is_active = *active_tab == i;
                        let loading = tab_is_loading(tab);
                        ui.horizontal(|ui| {
                            let close_resp = ui
                                .add(egui::Button::new("✕").small())
                                .on_hover_text("Close tab");
                            if close_resp.clicked() {
                                close_idx = Some(i);
                            }
                            if loading {
                                ui.add(egui::Spinner::new().size(14.0));
                                ui.label(&tab.label);
                            } else {
                                let hover = tab_hover_text(tab);
                                let label_resp = ui
                                    .selectable_label(is_active, &tab.label)
                                    .on_hover_text(hover);
                                if label_resp.clicked() {
                                    clicked_tab = Some(i);
                                }
                            }
                        });
                    }
                });
        });

    // ── Content area (central panel) ──────────────────────────────────────
    egui::CentralPanel::default()
        .show_inside(ui, |ui| {
            if let Some(idx) = close_idx {
                tabs.remove(idx);
                if !tabs.is_empty() && *active_tab >= tabs.len() {
                    *active_tab = tabs.len() - 1;
                }
            }
            if let Some(i) = clicked_tab {
                *active_tab = i;
            }
            if let Some(tab) = tabs.get_mut(*active_tab) {
                match &mut tab.content {
                    TabContent::Attribute { loading: true, .. } => {
                        show_loading_spinner(ui, "Fetching instance…");
                    }
                    TabContent::Attribute { viewer, .. } => {
                        viewer.show_inline(ui);
                    }
                    TabContent::Series {
                        loading,
                        viewer,
                        total_frames,
                        retrieved_instances,
                        total_instances,
                        ..
                    } => {
                        let loaded = viewer.frame_count();
                        let frame_total = *total_frames;
                        let retrieve_total = *total_instances;
                        let retrieved = *retrieved_instances;
                        let has_retrieve_progress = *loading && retrieve_total > 0;
                        let has_decode_progress = *loading && frame_total > 0;

                        if *loading && loaded == 0 {
                            // Nothing displayable yet — show centered indicator.
                            ui.centered_and_justified(|ui| {
                                ui.vertical_centered(|ui| {
                                    if has_retrieve_progress {
                                        let progress = retrieved as f32 / retrieve_total as f32;
                                        ui.add(
                                            egui::ProgressBar::new(progress)
                                                .text(format!("Retrieving: {retrieved} / {retrieve_total} instances"))
                                                .animate(true),
                                        );
                                        ui.add_space(6.0);
                                    }
                                    if has_decode_progress {
                                        let progress = loaded as f32 / frame_total as f32;
                                        ui.add(
                                            egui::ProgressBar::new(progress)
                                                .text(format!("Decoding: {loaded} / {frame_total} frames"))
                                                .animate(true),
                                        );
                                    }
                                    if !has_retrieve_progress && !has_decode_progress {
                                        ui.add(egui::Spinner::new().size(32.0));
                                    }
                                    ui.add_space(8.0);
                                    ui.label(
                                        egui::RichText::new("Retrieving and decoding series…")
                                            .italics()
                                            .color(egui::Color32::GRAY),
                                    );
                                });
                            });
                            // Keep repainting so the drain loop picks up new task results.
                            ui.ctx().request_repaint();
                        } else {
                            // Show frames (possibly partial) + stage progress while loading.
                            if *loading {
                                if has_retrieve_progress {
                                    let progress = retrieved as f32 / retrieve_total as f32;
                                    ui.add(
                                        egui::ProgressBar::new(progress)
                                            .text(format!("Retrieving: {retrieved} / {retrieve_total} instances"))
                                            .animate(true),
                                    );
                                }
                                if has_decode_progress {
                                    let progress = loaded as f32 / frame_total as f32;
                                    ui.add(
                                        egui::ProgressBar::new(progress)
                                            .text(format!("Decoding: {loaded} / {frame_total} frames"))
                                            .animate(true),
                                    );
                                }
                                ui.ctx().request_repaint();
                            }
                            viewer.show(ui);
                        }
                    }
                    TabContent::Diff {
                        loading,
                        viewer,
                        error,
                        ..
                    } => {
                        if *loading {
                            show_loading_spinner(ui, "Fetching files for DICOM diff…");
                            ui.ctx().request_repaint();
                        } else if let Some(err) = error {
                            ui.centered_and_justified(|ui| {
                                ui.label(
                                    RichText::new(err.as_str())
                                        .color(Color32::from_rgb(200, 80, 80))
                                        .italics(),
                                );
                            });
                        } else if let Some(viewer) = viewer {
                            viewer.show(ui);
                        } else {
                            ui.centered_and_justified(|ui| {
                                ui.label(
                                    RichText::new("No diff data available")
                                        .italics()
                                        .color(Color32::GRAY),
                                );
                            });
                        }
                    }
                }
            }
        });
}

fn tab_is_loading(tab: &ViewerTab) -> bool {
    match &tab.content {
        TabContent::Attribute { loading, .. } => *loading,
        TabContent::Series { loading, .. } => *loading,
        TabContent::Diff { loading, .. } => *loading,
    }
}

fn tab_hover_text(tab: &ViewerTab) -> String {
    match &tab.content {
        TabContent::Attribute { path, .. } => path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        TabContent::Series { series_uid, .. } => series_uid.clone(),
        TabContent::Diff {
            left_sop_uid,
            right_sop_uid,
            ..
        } => format!("{} vs {}", left_sop_uid, right_sop_uid),
    }
}

fn show_loading_spinner(ui: &mut egui::Ui, msg: &str) {
    ui.centered_and_justified(|ui| {
        ui.vertical_centered(|ui| {
            ui.add(egui::Spinner::new().size(32.0));
            ui.add_space(8.0);
            ui.label(
                egui::RichText::new(msg)
                    .italics()
                    .color(egui::Color32::GRAY),
            );
        });
    });
}

// ---------------------------------------------------------------------------
// Background worker: decode all frames for a series
// ---------------------------------------------------------------------------

fn decode_series_frames(
    backend: Arc<dyn DicomBackend>,
    study_uid: String,
    series_uid: String,
    instances: Vec<(String, String, i32)>, // (sop_uid, sop_class_uid, instance_number)
    tab_idx: usize,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
) {
    use dicom_core::Tag;
    use dicom_pixeldata::PixelDecoder;

    // Multi-frame IOD SOP class UIDs (Enhanced CT, MR, XA, SC, PET, etc.)
    // These carry all frames in a single instance and must NOT be sorted by instance number.
    const MULTIFRAME_CLASSES: &[&str] = &[
        "1.2.840.10008.5.1.4.1.1.2.1",   // Enhanced CT
        "1.2.840.10008.5.1.4.1.1.4.1",   // Enhanced MR
        "1.2.840.10008.5.1.4.1.1.4.2",   // Enhanced MR Color
        "1.2.840.10008.5.1.4.1.1.12.1.1",// Enhanced XA
        "1.2.840.10008.5.1.4.1.1.12.2.1",// Enhanced XRF
        "1.2.840.10008.5.1.4.1.1.20",    // NM Image
        "1.2.840.10008.5.1.4.1.1.128",   // PET Image (already multi-frame)
        "1.2.840.10008.5.1.4.1.1.130",   // Enhanced PET
        "1.2.840.10008.5.1.4.1.1.77.1.5.4", // Ophthalmic Tomography
        "1.2.840.10008.5.1.4.1.1.7",     // Secondary Capture (may be multi-frame)
    ];

    // Determine ordering from query metadata (no extra metadata I/O).
    let mut ordered = instances;
    let is_multiframe = MULTIFRAME_CLASSES.contains(&ordered[0].1.as_str());
    if !is_multiframe {
        ordered.sort_by_key(|(_, _, num)| *num);
        let total = ordered.len();
        let _ = tx.send(TaskResult::SeriesViewerTotal { tab_idx, total });
        let _ = tx.send(TaskResult::SeriesViewerRetrieveProgress {
            tab_idx,
            retrieved: 0,
            total,
        });
        ctx.request_repaint();
    }

    let total_instances = ordered.len();

    // Retrieval pool: bounded parallel C-GET/WADO/file fetch.
    let workers = usize::min(10, total_instances.max(1));
    let (job_tx, job_rx) = mpsc::channel::<(usize, String, String)>();
    let job_rx = std::sync::Arc::new(std::sync::Mutex::new(job_rx));
    let (path_tx, path_rx) = mpsc::channel::<(usize, Result<std::path::PathBuf, String>)>();

    for _ in 0..workers {
        let backend_r = Arc::clone(&backend);
        let study_uid_r = study_uid.clone();
        let series_uid_r = series_uid.clone();
        let job_rx_r = std::sync::Arc::clone(&job_rx);
        let path_tx_r = path_tx.clone();
        std::thread::spawn(move || {
            loop {
                let job = {
                    let guard = job_rx_r.lock();
                    match guard {
                        Ok(rx) => rx.recv(),
                        Err(_) => return,
                    }
                };
                let (idx, sop, class) = match job {
                    Ok(j) => j,
                    Err(_) => return,
                };

                let out = backend_r
                    .get_instance(&study_uid_r, &series_uid_r, &sop, &class)
                    .map_err(|e| format!("Could not retrieve instance {sop}: {e}"));
                let _ = path_tx_r.send((idx, out));
            }
        });
    }
    drop(path_tx);

    for (idx, (sop, class, _)) in ordered.iter().enumerate() {
        let _ = job_tx.send((idx, sop.clone(), class.clone()));
    }
    drop(job_tx);

    // Consumer: decode as soon as each retrieval completes.
    // We intentionally allow temporary out-of-order display during loading
    // to avoid head-of-line blocking stalls.
    let mut retrieved_count = 0usize;
    let mut decoded_instances = 0usize;
    let mut wl_sent = false;
    let mut window_center: Option<f64> = None;
    let mut window_width: Option<f64> = None;

    while decoded_instances < total_instances {
        let (_idx, retrieved) = match path_rx.recv() {
            Ok(v) => v,
            Err(_) => break,
        };

        let path = match retrieved {
            Ok(path) => {
                retrieved_count += 1;
                if !is_multiframe {
                    let _ = tx.send(TaskResult::SeriesViewerRetrieveProgress {
                        tab_idx,
                        retrieved: retrieved_count,
                        total: total_instances,
                    });
                    ctx.request_repaint();
                }
                path
            }
            Err(err) => {
                let _ = tx.send(TaskResult::SeriesViewerError {
                    tab_idx,
                    error: err,
                });
                ctx.request_repaint();
                return;
            }
        };

        decoded_instances += 1;

        let obj = match dicom_open_file(&path) {
            Ok(o) => o,
            Err(e) => {
                let _ = tx.send(TaskResult::SeriesViewerError {
                    tab_idx,
                    error: format!("Could not open {}: {e}", path.display()),
                });
                ctx.request_repaint();
                return;
            }
        };

        if !wl_sent {
            if obj.element_opt(Tag(0x7FE0, 0x0010)).ok().flatten().is_none() {
                let _ = tx.send(TaskResult::SeriesViewerError {
                    tab_idx,
                    error: "This series has no pixel data.".to_owned(),
                });
                ctx.request_repaint();
                return;
            }

            window_center = obj
                .element_opt(Tag(0x0028, 0x1050))
                .ok()
                .flatten()
                .and_then(|e| e.to_float64().ok());
            window_width = obj
                .element_opt(Tag(0x0028, 0x1051))
                .ok()
                .flatten()
                .and_then(|e| e.to_float64().ok());
        }

        let decoded = match obj.decode_pixel_data() {
            Ok(d) => d,
            Err(e) => {
                let _ = tx.send(TaskResult::SeriesViewerError {
                    tab_idx,
                    error: format!("Could not decode pixel data: {e}"),
                });
                ctx.request_repaint();
                return;
            }
        };

        let nframes = decoded.number_of_frames();
        let rows = decoded.rows();
        let cols = decoded.columns();
        let bits = decoded.bits_allocated();
        let repr = decoded.pixel_representation() as u16;
        let photometric = decoded.photometric_interpretation().to_string();
        let invert = photometric.contains("MONOCHROME1");

        let slope: f64 = obj
            .element_opt(Tag(0x0028, 0x1053))
            .ok()
            .flatten()
            .and_then(|e| e.to_float64().ok())
            .unwrap_or(1.0);
        let intercept: f64 = obj
            .element_opt(Tag(0x0028, 0x1052))
            .ok()
            .flatten()
            .and_then(|e| e.to_float64().ok())
            .unwrap_or(0.0);

        for frame_idx in 0..nframes {
            let raw = match decoded.frame_data(frame_idx) {
                Ok(d) => d.to_vec(),
                Err(e) => {
                    let _ = tx.send(TaskResult::SeriesViewerError {
                        tab_idx,
                        error: format!("Frame {frame_idx} decode error: {e}"),
                    });
                    ctx.request_repaint();
                    return;
                }
            };

            let frame = if photometric.contains("RGB") || photometric.contains("YBR") {
                let rgba: Vec<u8> = if bits == 8 {
                    raw.chunks(3)
                        .flat_map(|px| {
                            let (r, g, b) = if px.len() >= 3 { (px[0], px[1], px[2]) } else { (0, 0, 0) };
                            if photometric.contains("YBR") {
                                let y = px[0] as f32;
                                let cb = px[1] as f32 - 128.0;
                                let cr = px[2] as f32 - 128.0;
                                let r = (y + 1.402 * cr).clamp(0.0, 255.0) as u8;
                                let g = (y - 0.344_136 * cb - 0.714_136 * cr).clamp(0.0, 255.0) as u8;
                                let b = (y + 1.772 * cb).clamp(0.0, 255.0) as u8;
                                [r, g, b, 255u8]
                            } else {
                                [r, g, b, 255u8]
                            }
                        })
                        .collect()
                } else {
                    vec![128u8; (rows * cols * 4) as usize]
                };
                RawFrame::Rgb { rgba, rows, cols }
            } else {
                RawFrame::Gray {
                    bytes: raw,
                    rows,
                    cols,
                    bits_allocated: bits,
                    pixel_repr: repr,
                    rescale_slope: slope,
                    rescale_intercept: intercept,
                    invert,
                }
            };

            if !wl_sent {
                let (wc, ww) = match (window_center, window_width) {
                    (Some(c), Some(w)) if w > 0.0 => (c, w),
                    _ => compute_auto_window(&frame),
                };
                let _ = tx.send(TaskResult::SeriesViewerWl { tab_idx, wc, ww });
                wl_sent = true;
            }

            let _ = tx.send(TaskResult::SeriesViewerFrame { tab_idx, frame });
            ctx.request_repaint();
        }
    }

    let _ = tx.send(TaskResult::SeriesViewerDone { tab_idx });
    ctx.request_repaint();
}
