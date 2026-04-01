use std::sync::{Arc, mpsc::{self, Receiver}};

use dicom_object::open_file as dicom_open_file;
use eframe::CreationContext;
use egui::{Color32, RichText};

use crate::backend::{
    classify_address, AddressKind, BackendError, DicomBackend, Instance, LoadState, Patient,
    Series, StudyQuery,
};
use crate::backend::dimse::DimseBackend;
use crate::backend::dicomweb::DicomwebBackend;
use crate::backend::filesystem::FilesystemBackend;
use crate::config::{self, Config, DimseConfig};
use crate::ui::{
    address_bar::AddressBar,
    attribute_editor::AttributeEditorDialog,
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
        sop_uid: String,
        modality: String,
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
    /// All frames have been sent; series viewer is complete.
    SeriesViewerDone {
        tab_idx: usize,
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
    },
}

struct ViewerTab {
    /// Short display label shown on the tab strip.
    label: String,
    content: TabContent,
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

    // True while the initial patient/study query is in flight
    loading_patients: bool,

    // Status bar message
    status: String,
}

impl DicomBrowserApp {
    pub fn new(cc: &CreationContext) -> Self {
        Self::new_with_options(cc, true, true, None)
    }

    /// Create the app with explicit panel visibility and an optional file to preload
    /// into the instance viewer.
    pub fn new_with_options(
        _cc: &CreationContext,
        show_browser: bool,
        show_query_attrs: bool,
        preload_file: Option<&str>,
    ) -> Self {
        let cfg = Config::load_or_default();
        let dimse_config = cfg.dimse;
        let address_bar = AddressBar::from_history(cfg.address_history, cfg.last_address);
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
            loading_patients: false,
            status: if preload_file.is_some() {
                "File opened for viewing.".to_owned()
            } else {
                "Ready - enter an address and connect".to_owned()
            },
        };

        if show_browser && !app.address_bar.current.is_empty() {
            app.connect_to_address();
        }

        app
    }

    /// Switch to the appropriate backend for the current address bar value,
    /// then refresh data from it.
    fn connect_to_address(&mut self) {
        let addr = self.address_bar.current.trim().to_owned();
        if addr.is_empty() {
            self.status = "Address is empty".to_owned();
            return;
        }

        self.persist_address_history();

        self.backend = match classify_address(&addr) {
            AddressKind::Dimse => Some(Arc::new(DimseBackend::new(addr, self.dimse_config.clone()))),
            AddressKind::DICOMweb => Some(Arc::new(DicomwebBackend::new(addr))),
            AddressKind::FileSystem => {
                let db_path = config::config_dir().join("filesystem_cache.db");
                Some(Arc::new(FilesystemBackend::new(&addr, db_path)))
            }
        };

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
        self.status = "Querying…".to_owned();

        let tx = self.task_tx.clone();
        let backend = Arc::clone(backend);
        // The spinner in the tree area calls request_repaint() every frame, so
        // the channel will be drained promptly once the query result arrives.
        std::thread::spawn(move || {
            let result = backend.query_studies(&StudyQuery::default());
            let _ = tx.send(TaskResult::PatientsLoaded { result });
        });
    }
}

impl eframe::App for DicomBrowserApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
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
                        }
                        Err(e) => {
                            self.status = format!("Error: {e}");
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
                        }
                        Err(e) => {
                            self.patients[pi].studies[si].load_state =
                                LoadState::Error(e.to_string());
                            self.status = format!("Error loading series: {e}");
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
                        }
                        Err(e) => {
                            self.patients[pi].studies[si].series[ri].load_state =
                                LoadState::Error(e.to_string());
                            self.status = format!("Error loading instances: {e}");
                        }
                    }
                }
                TaskResult::InstanceFileReady { tab_idx, sop_uid: _, modality: _, series_desc, inst_num, result } => {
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
                TaskResult::SeriesViewerFrame { tab_idx, frame } => {
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx) {
                        if let TabContent::Series { viewer, .. } = &mut tab.content {
                            viewer.add_frame(frame);
                        }
                    }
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
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx) {
                        if let TabContent::Series { loading, viewer, .. } = &mut tab.content {
                            *loading = false;
                            self.status = format!("Series loaded: {} frames", viewer.frame_count());
                        }
                    }
                }
            }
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
                let actions = tree_view::show_tree(
                    ui,
                    &self.patients,
                    &mut self.tree_state,
                    &mut self.selection,
                );
                for action in actions {
                    match action {
                        TreeAction::InstanceActivated(pi, si, ri, ii) => {
                            let Some(backend) = self.backend.as_ref() else {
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
                                        modality,
                                        series_desc,
                                        inst_num,
                                        sop_uid,
                                        tab_idx,
                                        result,
                                    });
                                    ctx.request_repaint();
                                });
                            }
                        }
                        TreeAction::ViewSeries(pi, si, ri) => {
                            let Some(backend) = self.backend.as_ref() else {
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
                                },
                            });
                            self.active_tab = tab_idx;
                            self.show_instance_viewer = true;
                            self.show_query_attrs = false;

                            // Collect all (study_uid, series_uid, sop_uid, sop_class_uid) pairs
                            let study_uid = study.study_instance_uid.clone();
                            let instances: Vec<(String, String)> = series.instances.iter()
                                .map(|inst| (inst.sop_instance_uid.clone(), inst.sop_class_uid.clone()))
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
                    TabContent::Series { loading, viewer, .. } => {
                        // Show spinner + any already-decoded frames while still loading
                        if *loading && viewer.frame_count() == 0 {
                            show_loading_spinner(ui, "Decoding series…");
                        } else {
                            viewer.show(ui);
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
    instances: Vec<(String, String)>, // (sop_uid, sop_class_uid)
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

    // --- Step 1: peek at the first instance to check pixel data presence ---
    let first_sop = instances[0].0.clone();
    let first_class = instances[0].1.clone();
    let (first_sop, first_class) = (&first_sop, &first_class);
    let first_path = match backend.get_instance(&study_uid, &series_uid, first_sop, first_class) {
        Ok(p) => p,
        Err(e) => {
            let _ = tx.send(TaskResult::SeriesViewerError {
                tab_idx,
                error: format!("Could not retrieve instance: {e}"),
            });
            ctx.request_repaint();
            return;
        }
    };

    let first_obj = match dicom_open_file(&first_path) {
        Ok(o) => o,
        Err(e) => {
            let _ = tx.send(TaskResult::SeriesViewerError {
                tab_idx,
                error: format!("Could not open DICOM file: {e}"),
            });
            ctx.request_repaint();
            return;
        }
    };

    // Check PixelData tag (7FE0,0010) presence
    if first_obj.element_opt(Tag(0x7FE0, 0x0010)).ok().flatten().is_none() {
        let _ = tx.send(TaskResult::SeriesViewerError {
            tab_idx,
            error: "This series has no pixel data.".to_owned(),
        });
        ctx.request_repaint();
        return;
    }

    let is_multiframe = MULTIFRAME_CLASSES.contains(&first_class.as_str());

    // Read W/L from first instance
    let window_center: Option<f64> = first_obj
        .element_opt(Tag(0x0028, 0x1050))
        .ok()
        .flatten()
        .and_then(|e| e.to_float64().ok());
    let window_width: Option<f64> = first_obj
        .element_opt(Tag(0x0028, 0x1051))
        .ok()
        .flatten()
        .and_then(|e| e.to_float64().ok());

    // --- Step 2: build sorted instance list (for non-multi-frame) ---
    // For multi-frame we only need the list as-is (one instance, many frames).
    // For single-frame we sort by InstanceNumber (0020,0013).
    let mut ordered: Vec<(String, String, i32)> = instances
        .into_iter()
        .map(|(sop, class)| (sop, class, 0i32))
        .collect();

    if !is_multiframe && ordered.len() > 1 {
        // Read instance numbers for all instances (best-effort; keep 0 on failure)
        // We already have the first file; for the rest we do quick fetches.
        // For large series this is expensive — we rely on the backend cache.
        for item in &mut ordered {
            let path = backend.get_instance(&study_uid, &series_uid, &item.0, &item.1);
            if let Ok(p) = path {
                if let Ok(obj) = dicom_open_file(&p) {
                    if let Ok(Some(e)) = obj.element_opt(Tag(0x0020, 0x0013)) {
                        item.2 = e.to_int::<i32>().unwrap_or(0);
                    }
                }
            }
        }
        ordered.sort_by_key(|x| x.2);
    }

    // --- Step 3: decode frames, streaming results ---
    let mut wl_sent = false;

    for (sop, class, _) in &ordered {
        let path = if sop == first_sop {
            first_path.clone()
        } else {
            match backend.get_instance(&study_uid, &series_uid, sop, class) {
                Ok(p) => p,
                Err(e) => {
                    let _ = tx.send(TaskResult::SeriesViewerError {
                        tab_idx,
                        error: format!("Could not retrieve instance {sop}: {e}"),
                    });
                    ctx.request_repaint();
                    return;
                }
            }
        };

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
                // Convert to RGBA
                let rgba: Vec<u8> = if bits == 8 {
                    raw.chunks(3)
                        .flat_map(|px| {
                            let (r, g, b) = if px.len() >= 3 { (px[0], px[1], px[2]) } else { (0, 0, 0) };
                            // YBR_FULL → RGB (approximate)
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

            // Send W/L before the first frame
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
