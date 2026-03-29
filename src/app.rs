use eframe::CreationContext;
use egui::{Color32, RichText};

use crate::backend::DicomBackend;
use crate::backend::dummy::DummyBackend;
use crate::ui::{
    address_bar::AddressBar,
    sidebar,
    tree_view::{self, TreeSelection, TreeViewState},
    viewer_dialog::ViewerDialog,
};
use crate::backend::Patient;

pub struct DicomBrowserApp {
    // Address bar
    address_bar: AddressBar,

    // Active backend + data
    backend: Box<dyn DicomBackend>,
    patients: Vec<Patient>,

    // Tree state
    tree_state: TreeViewState,
    selection: TreeSelection,

    // Viewer dialog
    viewer_dialog: ViewerDialog,

    // Status bar message
    status: String,
}

impl DicomBrowserApp {
    pub fn new(_cc: &CreationContext) -> Self {
        let backend = Box::new(DummyBackend);
        let patients = backend.query_patients();
        let tree_state = TreeViewState::from_patients(&patients);

        Self {
            address_bar: AddressBar::default(),
            backend,
            patients,
            tree_state,
            selection: TreeSelection::default(),
            viewer_dialog: ViewerDialog::default(),
            status: "Ready – loaded dummy backend".to_owned(),
        }
    }

    fn refresh_from_backend(&mut self) {
        self.patients = self.backend.query_patients();
        self.tree_state = TreeViewState::from_patients(&self.patients);
        self.selection = TreeSelection::default();
        self.status = format!(
            "Connected with: {}  ({} patients)",
            self.address_bar.current,
            self.patients.len()
        );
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
                        self.refresh_from_backend();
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
                            RichText::new(self.backend.name())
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
                    if ui.small_button("▼ Unfold all").clicked() {
                        for v in &mut self.tree_state.patients_open { *v = true; }
                        for row in &mut self.tree_state.studies_open {
                            for v in row { *v = true; }
                        }
                    }
                    if ui.small_button("▲ Collapse all").clicked() {
                        for v in &mut self.tree_state.patients_open { *v = false; }
                    }
                });
            });
            ui.separator();

            if let Some((pi, si, ri, ii)) = tree_view::show_tree(
                ui,
                &self.patients,
                &mut self.tree_state,
                &mut self.selection,
            ) {
                // Double-click on instance → open viewer
                let patient = &self.patients[pi];
                let study = &patient.studies[si];
                let series = &study.series[ri];
                let instance = &series.instances[ii];
                self.viewer_dialog.open_for(patient, study, series, instance);
                self.status = format!(
                    "Opened Viewer: {} | Instance #{}",
                    series.series_description, instance.instance_number
                );
            }
        });

        // ----------------------------------------------------------------
        // Viewer dialog (floating window)
        // ----------------------------------------------------------------
        self.viewer_dialog.show(ui.ctx());
    }
}
