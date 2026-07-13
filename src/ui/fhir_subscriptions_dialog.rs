//! FHIR subscription **management** dialog.
//!
//! Create, list, check and delete rest-hook subscriptions on a FHIR server. The
//! subscription list is fetched from the server; a "Show all" toggle reveals
//! subscriptions created by other clients too. Received notifications are shown
//! separately in the notifications tree tab (`ui::fhir_notifications_view`) — this
//! dialog only manages the server-side records.
//!
//! All shared state (webhook listener, fetched list, notifications) lives in
//! [`FhirState`]; this struct holds only the dialog's transient UI selections.

use egui::{Button, ComboBox, Grid, RadioButton, ScrollArea, TextEdit, Ui};

use crate::app::fhir_state::FhirState;
use crate::config::{Connection, FhirConfig};

// ---------------------------------------------------------------------------
// Criteria selection
// ---------------------------------------------------------------------------

#[derive(PartialEq, Clone, Copy)]
enum CriteriaKind {
    AllPatients,
    PatientById,
    AllStudies,
}

impl CriteriaKind {
    fn label(self) -> &'static str {
        match self {
            CriteriaKind::AllPatients => "All Patient changes",
            CriteriaKind::PatientById => "Patient by ID",
            CriteriaKind::AllStudies => "All ImagingStudy changes",
        }
    }

    fn needs_patient_id(self) -> bool {
        self == CriteriaKind::PatientById
    }

    fn build_criteria(self, patient_id: &str) -> String {
        match self {
            CriteriaKind::AllPatients => "Patient?".to_owned(),
            CriteriaKind::PatientById => format!("Patient?_id={}", patient_id.trim()),
            CriteriaKind::AllStudies => "ImagingStudy?".to_owned(),
        }
    }
}

// ---------------------------------------------------------------------------
// Dialog
// ---------------------------------------------------------------------------

pub struct FhirSubscriptionsDialog {
    pub open: bool,
    selected_fhir_idx: usize,
    criteria_kind: CriteriaKind,
    patient_id: String,
    show_all: bool,
    /// Refresh the list from the server on the next frame (set when opened or
    /// when the selected server changes).
    needs_refresh: bool,
    /// On the next frame, pre-select the currently-active connection instead of
    /// leaving the default index 0. Set when the dialog is opened so it targets
    /// the server you're connected to rather than the first one in history.
    sync_to_active: bool,
}

impl Default for FhirSubscriptionsDialog {
    fn default() -> Self {
        Self {
            open: false,
            selected_fhir_idx: 0,
            criteria_kind: CriteriaKind::PatientById,
            patient_id: String::new(),
            show_all: false,
            needs_refresh: false,
            sync_to_active: false,
        }
    }
}

/// A deferred, borrow-safe action collected while iterating the subscription
/// table, applied after the loop.
enum RowAction {
    Check(String),
    Delete(String),
}

impl FhirSubscriptionsDialog {
    pub fn open(&mut self) {
        self.open = true;
        self.needs_refresh = true;
        self.sync_to_active = true;
    }

    /// Render the dialog. Returns `true` if the user asked to open the
    /// notifications view. `active_address` is the FHIR base URL of the
    /// currently-connected server (if any), used to pre-select the right server
    /// when the dialog opens.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        fhir: &mut FhirState,
        connections: &[Connection],
        active_address: Option<&str>,
    ) -> bool {
        if !self.open {
            return false;
        }

        let fhir_connections: Vec<(String, FhirConfig)> = connections
            .iter()
            .filter_map(|c| {
                if let Connection::Fhir(cfg) = c {
                    let label = cfg.name.clone().unwrap_or_else(|| cfg.address.clone());
                    Some((label, cfg.clone()))
                } else {
                    None
                }
            })
            .collect();

        // On open, target the server we're actually connected to rather than the
        // first FHIR connection in history.
        if self.sync_to_active {
            self.sync_to_active = false;
            if let Some(active) = active_address {
                let norm = |s: &str| s.trim().trim_end_matches('/').to_owned();
                let active = norm(active);
                if let Some(idx) = fhir_connections
                    .iter()
                    .position(|(_, cfg)| norm(&cfg.address) == active)
                {
                    self.selected_fhir_idx = idx;
                }
            }
        }

        if self.selected_fhir_idx >= fhir_connections.len() {
            self.selected_fhir_idx = 0;
        }
        let selected_cfg = fhir_connections
            .get(self.selected_fhir_idx)
            .map(|(_, c)| c.clone());

        // One-shot auto-refresh when opened, before rendering the table.
        if self.needs_refresh {
            self.needs_refresh = false;
            if let Some(cfg) = &selected_cfg {
                fhir.refresh_list(cfg);
            }
        }

        let mut open = self.open;
        let mut open_notifications = false;
        egui::Window::new("FHIR Subscriptions")
            .open(&mut open)
            .default_width(700.0)
            .min_height(360.0)
            .resizable(true)
            .show(ctx, |ui| {
                open_notifications =
                    self.show_contents(ui, fhir, &fhir_connections, selected_cfg.as_ref());
            });

        self.open = open;
        open_notifications
    }

    fn show_contents(
        &mut self,
        ui: &mut Ui,
        fhir: &mut FhirState,
        fhir_connections: &[(String, FhirConfig)],
        selected_cfg: Option<&FhirConfig>,
    ) -> bool {
        let mut open_notifications = false;

        // -- Server selection ------------------------------------------------
        Grid::new("fhir_sub_config")
            .num_columns(2)
            .spacing([8.0, 4.0])
            .show(ui, |ui| {
                ui.label("FHIR server:");
                if fhir_connections.is_empty() {
                    ui.label("No FHIR connections configured.");
                } else {
                    ui.horizontal(|ui| {
                        let selected_label = fhir_connections
                            .get(self.selected_fhir_idx)
                            .map(|(l, _)| l.as_str())
                            .unwrap_or("");
                        let prev = self.selected_fhir_idx;
                        ComboBox::from_id_salt("fhir_server_combo")
                            .selected_text(selected_label)
                            .width(300.0)
                            .show_ui(ui, |ui| {
                                for (i, (label, _)) in fhir_connections.iter().enumerate() {
                                    ui.selectable_value(&mut self.selected_fhir_idx, i, label);
                                }
                            });
                        if self.selected_fhir_idx != prev {
                            self.needs_refresh = true;
                        }
                        if ui.button("Check").clicked()
                            && let Some(cfg) = selected_cfg
                        {
                            fhir.check_capability(cfg);
                        }
                        if ui.button("Refresh").clicked()
                            && let Some(cfg) = selected_cfg
                        {
                            fhir.refresh_list(cfg);
                        }
                    });
                }
                ui.end_row();

                // The webhook callback address is configured per FHIR connection
                // (Connection Settings); the listener port is a General Setting.
                ui.label("Webhook:");
                match selected_cfg {
                    Some(cfg) => {
                        let callback = cfg
                            .webhook_callback_url
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                            .map(|s| s.to_owned())
                            .unwrap_or_else(|| {
                                format!("http://localhost:{} (default)", fhir.bind_port)
                            });
                        ui.label(callback).on_hover_text(
                            "Set per connection in Connection Settings; listener port in \
                             Settings ▸ General.",
                        );
                    }
                    None => {
                        ui.label("—");
                    }
                }
                ui.end_row();
            });

        ui.add_space(6.0);
        ui.separator();
        ui.add_space(4.0);

        // -- Create ----------------------------------------------------------
        ui.strong("Create subscription");
        Grid::new("fhir_sub_create")
            .num_columns(2)
            .spacing([8.0, 4.0])
            .show(ui, |ui| {
                ui.label("Subscribe to:");
                ui.vertical(|ui| {
                    for kind in [
                        CriteriaKind::AllPatients,
                        CriteriaKind::PatientById,
                        CriteriaKind::AllStudies,
                    ] {
                        if ui
                            .add(RadioButton::new(self.criteria_kind == kind, kind.label()))
                            .clicked()
                        {
                            self.criteria_kind = kind;
                        }
                    }
                });
                ui.end_row();

                if self.criteria_kind.needs_patient_id() {
                    ui.label("Patient FHIR ID:");
                    ui.add(
                        TextEdit::singleline(&mut self.patient_id)
                            .hint_text("e.g. P001")
                            .desired_width(360.0),
                    );
                    ui.end_row();
                }
            });

        let patient_id_ok =
            !self.criteria_kind.needs_patient_id() || !self.patient_id.trim().is_empty();
        let can_create = selected_cfg.is_some() && patient_id_ok;
        if ui.add_enabled(can_create, Button::new("Create")).clicked()
            && let Some(cfg) = selected_cfg
        {
            let criteria = self.criteria_kind.build_criteria(&self.patient_id);
            fhir.create(cfg, &criteria);
        }

        ui.add_space(6.0);
        ui.separator();
        ui.add_space(4.0);

        // -- Existing subscriptions ------------------------------------------
        ui.horizontal(|ui| {
            ui.strong("Subscriptions on server");
            ui.add_space(8.0);
            ui.checkbox(&mut self.show_all, "Show all (incl. other clients)");
            ui.add_space(8.0);
            if ui.button("Open notifications view").clicked() {
                open_notifications = true;
            }
        });
        ui.add_space(2.0);

        let client_id = fhir.client_id.clone();
        let mut action: Option<RowAction> = None;
        ScrollArea::vertical()
            .id_salt("fhir_sub_list")
            .max_height(220.0)
            .show(ui, |ui| {
                let rows: Vec<_> = fhir
                    .subscriptions
                    .iter()
                    .filter(|s| self.show_all || s.is_ours(&client_id))
                    .cloned()
                    .collect();
                if rows.is_empty() {
                    ui.label("No subscriptions.");
                    return;
                }
                Grid::new("fhir_sub_grid")
                    .num_columns(5)
                    .striped(true)
                    .spacing([10.0, 3.0])
                    .show(ui, |ui| {
                        ui.strong("Criteria");
                        ui.strong("Status");
                        ui.strong("Ours");
                        ui.strong("Endpoint");
                        ui.strong("Actions");
                        ui.end_row();
                        for sub in &rows {
                            ui.label(if sub.criteria.is_empty() {
                                "(none)"
                            } else {
                                &sub.criteria
                            });
                            let status = match &sub.error {
                                Some(e) => format!("{} — {e}", sub.status),
                                None => sub.status.clone(),
                            };
                            ui.label(status);
                            ui.label(if sub.is_ours(&client_id) { "✓" } else { "" });
                            ui.label(&sub.endpoint);
                            ui.horizontal(|ui| {
                                if ui.small_button("Check").clicked() {
                                    action = Some(RowAction::Check(sub.url.clone()));
                                }
                                if ui.small_button("Delete").clicked() {
                                    action = Some(RowAction::Delete(sub.url.clone()));
                                }
                            });
                            ui.end_row();
                        }
                    });
            });

        if let (Some(act), Some(cfg)) = (action, selected_cfg) {
            match act {
                RowAction::Check(url) => fhir.refresh_status(cfg, &url),
                RowAction::Delete(url) => fhir.delete(cfg, &url),
            }
        }

        if !fhir.status.is_empty() {
            ui.add_space(6.0);
            ui.separator();
            ui.add_space(4.0);
            ui.label(&fhir.status);
        }

        open_notifications
    }
}
