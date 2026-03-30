use eframe::CreationContext;
use egui::{Color32, RichText};

use crate::backend::{classify_address, AddressKind, DicomBackend, LoadState, Patient, StudyQuery};
use crate::backend::dimse::DimseBackend;
use crate::backend::dicomweb::DicomwebBackend;
use crate::config::{Config, DimseConfig};
use crate::ui::{
    address_bar::AddressBar,
    attribute_editor::AttributeEditorDialog,
    sidebar,
    tree_view::{self, TreeAction, TreeSelection, TreeViewState},
};

pub struct DicomBrowserApp {
    // Address bar
    address_bar: AddressBar,

    // Configuration (used when building backends)
    dimse_config: DimseConfig,

    // Active backend + data
    backend: Option<Box<dyn DicomBackend>>,
    patients: Vec<Patient>,

    // Tree state
    tree_state: TreeViewState,
    selection: TreeSelection,

    // Attribute viewer (read-only when opened from browser)
    attribute_viewer: AttributeEditorDialog,

    // Status bar message
    status: String,
}

impl DicomBrowserApp {
    pub fn new(_cc: &CreationContext) -> Self {
        let cfg = Config::load_or_default();
        let dimse_config = cfg.dimse;
        let address_bar = AddressBar::from_history(cfg.address_history, cfg.last_address);
        let patients = Vec::new();
        let tree_state = TreeViewState::from_patients(&patients);

        let mut app = Self {
            address_bar,
            dimse_config,
            backend: None,
            patients,
            tree_state,
            selection: TreeSelection::default(),
            attribute_viewer: AttributeEditorDialog::default(),
            status: "Ready - enter an address and connect".to_owned(),
        };

        if !app.address_bar.current.is_empty() {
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
            AddressKind::Dimse => Some(Box::new(DimseBackend::new(addr, self.dimse_config.clone()))),
            AddressKind::DICOMweb => Some(Box::new(DicomwebBackend::new(addr))),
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
        // Top bar: address + toolbar
        // ----------------------------------------------------------------
        egui::Panel::top("top_panel")
            .min_size(48.0)
            .show_inside(ui, |ui| {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.heading("🏥");
                    ui.add_space(4.0);
                    if self.address_bar.show(ui) {
                        self.connect_to_address();
                    }
                });
                ui.add_space(4.0);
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
        // Right sidebar: attribute table
        // ----------------------------------------------------------------
        egui::Panel::right("sidebar")
            .resizable(true)
            .default_size(420.0)
            .min_size(280.0)
            .show_inside(ui, |ui| {
                sidebar::show_sidebar(ui, &self.patients, &self.selection);
            });

        // ----------------------------------------------------------------
        // Left/center: tree view
        // ----------------------------------------------------------------
        egui::CentralPanel::default().show_inside(ui, |ui| {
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

                        match backend.get_instance(
                            &study_uid,
                            &series_uid,
                            &sop_uid,
                            &sop_class_uid,
                        ) {
                            Ok(path) => {
                                self.attribute_viewer.open_file(&path);
                                self.status = format!(
                                    "Opened full instance: {} | Instance #{}",
                                    series.series_description,
                                    instance.instance_number
                                );
                            }
                            Err(e) => {
                                self.status = format!("Could not retrieve instance object: {e}");
                            }
                        }
                    }
                    TreeAction::LoadSeries(pi, si) => {
                        let Some(backend) = self.backend.as_ref() else {
                            self.status = "No active backend".to_owned();
                            continue;
                        };
                        let uid = self.patients[pi].studies[si].study_instance_uid.clone();
                        match backend.query_series(&uid) {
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
                    TreeAction::LoadInstances(pi, si, ri) => {
                        let Some(backend) = self.backend.as_ref() else {
                            self.status = "No active backend".to_owned();
                            continue;
                        };
                        let study_uid = self.patients[pi].studies[si].study_instance_uid.clone();
                        let series_uid = self.patients[pi].studies[si].series[ri]
                            .series_instance_uid
                            .clone();
                        match backend.query_instances(&study_uid, &series_uid) {
                            Ok(instances) => {
                                let n = instances.len();
                                self.patients[pi].studies[si].series[ri].instances = instances;
                                self.patients[pi].studies[si].series[ri].load_state =
                                    LoadState::Loaded;
                                self.status = format!("Loaded {n} instances");
                            }
                            Err(e) => {
                                self.patients[pi].studies[si].series[ri].load_state =
                                    LoadState::Error(e.to_string());
                                self.status = format!("Error loading instances: {e}");
                            }
                        }
                    }
                }
            }
        });

        // ----------------------------------------------------------------
        // Attribute viewer dialog (floating window)
        // ----------------------------------------------------------------
        self.attribute_viewer.show(ui.ctx());
    }
}
