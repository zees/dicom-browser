use std::sync::{Arc, mpsc::{self, Receiver}};

use eframe::CreationContext;
use egui::{Color32, RichText};

use crate::backend::{
    classify_address, AddressKind, BackendError, DicomBackend, Instance, LoadState, Patient,
    Series, StudyQuery,
};
use crate::backend::dimse::DimseBackend;
use crate::backend::dicomweb::DicomwebBackend;
use crate::config::{Config, DimseConfig};
use crate::ui::{
    address_bar::AddressBar,
    attribute_editor::AttributeEditorDialog,
    sidebar,
    tree_view::{self, TreeAction, TreeSelection, TreeViewState},
};

use egui_extras;

// ---------------------------------------------------------------------------
// Results sent back from worker threads
// ---------------------------------------------------------------------------

enum TaskResult {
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
}

// ---------------------------------------------------------------------------
// One open instance tab
// ---------------------------------------------------------------------------

struct InstanceTab {
    /// Short display label shown on the tab (modality, e.g. "CT").
    label: String,
    /// SOP Instance UID — used for deduplication.
    sop_uid: String,
    /// The downloaded file path (empty while loading).
    path: std::path::PathBuf,
    viewer: AttributeEditorDialog,
    /// True while the background thread is fetching the file.
    loading: bool,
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

    // Tabbed instance viewer (read-only, embedded in the main window)
    instance_tabs: Vec<InstanceTab>,
    active_tab: usize,

    // Channel for receiving background task results
    task_rx: Receiver<TaskResult>,
    task_tx: mpsc::Sender<TaskResult>,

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

        let mut instance_tabs: Vec<InstanceTab> = Vec::new();
        if let Some(path) = preload_file {
            let path_buf = std::path::PathBuf::from(path);
            let mut viewer = AttributeEditorDialog::default();
            viewer.view_file(&path_buf);
            instance_tabs.push(InstanceTab {
                label: "—".to_owned(),
                sop_uid: String::new(),
                path: path_buf,
                viewer,
                loading: false,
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
                self.status = "Filesystem backend is not implemented".to_owned();
                self.patients.clear();
                self.tree_state = TreeViewState::from_patients(&self.patients);
                self.selection = TreeSelection::default();
                None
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

        match backend.query_studies(&StudyQuery::default()) {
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
}

impl eframe::App for DicomBrowserApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // ----------------------------------------------------------------
        // Drain background task results
        // ----------------------------------------------------------------
        while let Ok(result) = self.task_rx.try_recv() {
            match result {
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
                                tab.viewer.view_file(&path);
                                tab.path = path;
                                tab.loading = false;
                            }
                            self.status = format!(
                                "Opened full instance: {} | Instance #{}",
                                series_desc, inst_num
                            );
                        }
                        Err(e) => {
                            if let Some(tab) = self.instance_tabs.get_mut(tab_idx) {
                                tab.loading = false;
                                tab.label = "!".to_owned();
                            }
                            self.status = format!("Could not retrieve instance object: {e}");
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
            egui::Panel::right("instance_viewer_panel")
                .resizable(true)
                .default_size(600.0)
                .min_size(400.0)
                .show_inside(ui, |ui| {
                    show_instance_tabs(
                        &mut self.instance_tabs,
                        &mut self.active_tab,
                        ui,
                    );
                });
        }

        if self.show_query_attrs {
            egui::Panel::right("sidebar")
                .resizable(true)
                .default_size(420.0)
                .min_size(280.0)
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

                            // Check for already-open tab by SOP UID before spawning
                            let already_open = self.instance_tabs.iter().position(|t| {
                                t.sop_uid == sop_uid
                            });
                            if let Some(idx) = already_open {
                                self.active_tab = idx;
                                self.show_instance_viewer = true;
                            } else {
                                // Reserve a tab slot in Loading state immediately
                                let tab_idx = self.instance_tabs.len();
                                self.instance_tabs.push(InstanceTab {
                                    label: modality.clone(),
                                    sop_uid: sop_uid.clone(),
                                    path: std::path::PathBuf::new(),
                                    viewer: AttributeEditorDialog::default(),
                                    loading: true,
                                });
                                self.active_tab = tab_idx;
                                self.show_instance_viewer = true;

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
    tabs: &mut Vec<InstanceTab>,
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

    // Use Strip to avoid nested Panel feedback loops that cause the
    // parent Panel::right to grow with every repaint.
    egui_extras::StripBuilder::new(ui)
        .size(egui_extras::Size::exact(100.0))  // tab bar
        .size(egui_extras::Size::remainder())   // content
        .horizontal(|mut strip| {
            // ── Tab bar ────────────────────────────────────────────────────
            strip.cell(|ui| {
                ui.add_space(4.0);
                egui::ScrollArea::vertical()
                    .id_salt("instance_tab_scroll")
                    .show(ui, |ui| {
                        for (i, tab) in tabs.iter().enumerate() {
                            let is_active = *active_tab == i;
                            // Compact row: label on the left, close button on the right.
                            ui.horizontal(|ui| {
                                let close_resp = ui
                                    .add(egui::Button::new("✕").small())
                                    .on_hover_text("Close tab");
                                if close_resp.clicked() {
                                    close_idx = Some(i);
                                }
                                if tab.loading {
                                    ui.add(egui::Spinner::new().size(14.0));
                                    ui.label(&tab.label);
                                } else {
                                    let label_resp = ui
                                        .selectable_label(is_active, &tab.label)
                                        .on_hover_text(
                                            tab.path
                                                .file_name()
                                                .unwrap_or_default()
                                                .to_string_lossy(),
                                        );
                                    if label_resp.clicked() {
                                        clicked_tab = Some(i);
                                    }
                                }
                            });
                        }
                    });
            });

            // ── Content area ───────────────────────────────────────────────
            strip.cell(|ui| {
                // Apply close here (inside strip, before we borrow tabs again).
                if let Some(idx) = close_idx {
                    tabs.remove(idx);
                    if !tabs.is_empty() && *active_tab >= tabs.len() {
                        *active_tab = tabs.len() - 1;
                    }
                    close_idx = None;
                }
                if let Some(i) = clicked_tab {
                    *active_tab = i;
                }
                if let Some(tab) = tabs.get_mut(*active_tab) {
                    if tab.loading {
                        ui.centered_and_justified(|ui| {
                            ui.vertical_centered(|ui| {
                                ui.add(egui::Spinner::new().size(32.0));
                                ui.add_space(8.0);
                                ui.label(
                                    egui::RichText::new("Fetching instance…")
                                        .italics()
                                        .color(egui::Color32::GRAY),
                                );
                            });
                        });
                    } else {
                        tab.viewer.show_inline(ui);
                    }
                }
            });
        });
}
