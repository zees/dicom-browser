//! FHIR notifications tree view — a viewer-area tab.
//!
//! Renders received subscription notifications as a three-level tree:
//! subscription → resource type → individual timestamped notifications, over a
//! borrowed [`FhirInbox`] of the app's FHIR state. A details panel under the tree
//! shows the selected notification's resource (study series listing, patient
//! demographics). Fetching a missing patient is the app's job: `show` only
//! reports it as a [`PatientRequest`].

use std::collections::HashMap;

use egui::{Color32, Grid, RichText, ScrollArea, Ui};
use serde_json::Value;

use crate::backend::fhir::updates::{
    PatientFetchState, SubscriptionInfo, UpdateEntry, format_human_name, imaging_study_uid,
    series_modality,
};

/// What the notifications tree reads from the app's FHIR state.
pub struct FhirInbox<'a> {
    /// Our monitored subscriptions across all servers, in display order.
    pub subscriptions: Vec<&'a SubscriptionInfo>,
    /// Received notifications keyed by local subscription id.
    pub notifications: &'a HashMap<String, Vec<UpdateEntry>>,
    /// Patient resources fetched so far, keyed by reference.
    pub patient_cache: &'a HashMap<String, PatientFetchState>,
}

/// The selected notification references a patient nobody has fetched yet.
pub struct PatientRequest {
    /// Local id of the subscription the notification arrived on, which names
    /// the server to fetch from.
    pub local_id: String,
    pub reference: String,
}

/// Per-tab UI state for the notifications tree. The notification data itself
/// lives in the app's FHIR state; this only tracks the current selection.
#[derive(Default)]
pub struct FhirNotificationsView {
    /// Selected notification as `(local_subscription_id, index)`.
    selected: Option<(String, usize)>,
}

impl FhirNotificationsView {
    /// Render the tree and the details panel. Returns the patient the selected
    /// notification needs, if it isn't in the cache yet.
    pub fn show(&mut self, ui: &mut Ui, fhir: &FhirInbox<'_>) -> Option<PatientRequest> {
        ui.horizontal(|ui| {
            ui.heading("FHIR Notifications");
            ui.add_space(8.0);
            ui.label(
                RichText::new(format!(
                    "{} received",
                    fhir.notifications.values().map(Vec::len).sum::<usize>()
                ))
                .color(Color32::GRAY),
            );
        });
        ui.separator();

        if fhir.subscriptions.is_empty() && fhir.notifications.is_empty() {
            ui.add_space(8.0);
            ui.label(
                RichText::new("No subscriptions. Open Tools ▸ FHIR Subscriptions to create one.")
                    .italics()
                    .color(Color32::GRAY),
            );
            return None;
        }

        // Build the display order: each of our monitored subscriptions (across
        // all servers), followed by any orphan notification buckets (received
        // for a local id no current subscription maps to) so nothing is hidden.
        let mut known_ids: Vec<String> = Vec::new();
        let mut rows: Vec<Row> = Vec::new();
        for sub in &fhir.subscriptions {
            let local_id = sub.local_id().unwrap_or_default();
            known_ids.push(local_id.clone());
            rows.push(Row {
                local_id,
                title: subscription_title(&sub.criteria, &sub.status),
                resource_type: sub.resource_type().to_owned(),
            });
        }
        for (local_id, entries) in fhir.notifications {
            if local_id.is_empty() || known_ids.contains(local_id) || entries.is_empty() {
                continue;
            }
            let rt = entries
                .first()
                .map(|e| e.resource_type.clone())
                .unwrap_or_default();
            rows.push(Row {
                local_id: local_id.clone(),
                title: format!("(unknown subscription {local_id})"),
                resource_type: rt,
            });
        }

        let mut clicked: Option<(String, usize)> = None;
        ScrollArea::vertical()
            .id_salt("fhir_notif_tree")
            .max_height(ui.available_height() * 0.55)
            .show(ui, |ui| {
                for row in &rows {
                    let entries = fhir.notifications.get(&row.local_id);
                    let count = entries.map(Vec::len).unwrap_or(0);
                    let header = format!("{}  ({count})", row.title);
                    egui::CollapsingHeader::new(header)
                        .id_salt(("fhir_sub", &row.local_id))
                        .default_open(true)
                        .show(ui, |ui| {
                            let type_label = if row.resource_type.is_empty() {
                                "resource".to_owned()
                            } else {
                                row.resource_type.clone()
                            };
                            egui::CollapsingHeader::new(format!("{type_label}  ({count})"))
                                .id_salt(("fhir_type", &row.local_id))
                                .default_open(true)
                                .show(ui, |ui| {
                                    let Some(entries) = entries else {
                                        ui.label(
                                            RichText::new("No notifications yet.")
                                                .italics()
                                                .color(Color32::GRAY),
                                        );
                                        return;
                                    };
                                    // Newest first.
                                    for (i, entry) in entries.iter().enumerate().rev() {
                                        let selected = self.selected.as_ref()
                                            == Some(&(row.local_id.clone(), i));
                                        let text = format!(
                                            "{}  {}  {}",
                                            entry.timestamp,
                                            method_label(&entry.method),
                                            notification_line(entry),
                                        );
                                        if ui.selectable_label(selected, text).clicked() {
                                            clicked = Some((row.local_id.clone(), i));
                                        }
                                    }
                                });
                        });
                }
            });

        if let Some(sel) = clicked {
            self.selected = Some(sel);
        }

        ui.add_space(6.0);
        ui.separator();
        ui.add_space(4.0);
        self.show_details(ui, fhir);

        // The patient is fetched from the server that owns the subscription,
        // which the app resolves from the local id.
        let (lid, idx) = self.selected.as_ref()?;
        let reference = fhir
            .notifications
            .get(lid)
            .and_then(|v| v.get(*idx))
            .and_then(|e| e.patient_ref.as_ref())?;
        (!fhir.patient_cache.contains_key(reference)).then(|| PatientRequest {
            local_id: lid.clone(),
            reference: reference.clone(),
        })
    }

    fn show_details(&self, ui: &mut Ui, fhir: &FhirInbox<'_>) {
        let Some((lid, idx)) = self.selected.as_ref() else {
            ui.label(
                RichText::new("Select a notification to see details.")
                    .italics()
                    .color(Color32::GRAY),
            );
            return;
        };
        let Some(entry) = fhir.notifications.get(lid).and_then(|v| v.get(*idx)) else {
            ui.label("Select a notification to see details.");
            return;
        };

        ScrollArea::vertical()
            .id_salt("fhir_notif_details")
            .show(ui, |ui| {
                ui.strong(format!(
                    "{} {} — {}",
                    entry.method, entry.resource_type, entry.resource_id
                ));
                ui.add_space(4.0);
                match entry.resource_type.as_str() {
                    "ImagingStudy" => render_imaging_study_details(ui, entry, fhir),
                    "Patient" => match entry.resource.as_ref() {
                        Some(resource) => render_patient_details(ui, resource),
                        None => {
                            ui.label("No resource body in notification.");
                        }
                    },
                    _ => {
                        if entry.summary.is_empty() {
                            ui.label("No additional details.");
                        } else {
                            ui.label(&entry.summary);
                        }
                    }
                }
            });
    }
}

struct Row {
    local_id: String,
    title: String,
    resource_type: String,
}

fn subscription_title(criteria: &str, status: &str) -> String {
    let crit = if criteria.is_empty() {
        "(no criteria)"
    } else {
        criteria
    };
    format!("{crit}  [{status}]")
}

fn method_label(method: &str) -> &str {
    if method.is_empty() { "—" } else { method }
}

/// One-line label for a notification row: prefer the summary, fall back to the
/// resource id.
fn notification_line(entry: &UpdateEntry) -> String {
    if !entry.summary.is_empty() {
        entry.summary.clone()
    } else if !entry.resource_id.is_empty() {
        format!("{}/{}", entry.resource_type, entry.resource_id)
    } else {
        entry.resource_type.clone()
    }
}

fn render_imaging_study_details(ui: &mut Ui, entry: &UpdateEntry, fhir: &FhirInbox<'_>) {
    let Some(resource) = entry.resource.as_ref() else {
        ui.label("No resource body in notification.");
        return;
    };

    if let Some(uid) = imaging_study_uid(resource) {
        ui.label(format!("Study Instance UID: {uid}"));
    }
    if let Some(started) = resource.get("started").and_then(Value::as_str) {
        ui.label(format!("Started: {started}"));
    }
    if let Some(desc) = resource
        .get("description")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        ui.label(format!("Description: {desc}"));
    }
    let num_series = resource
        .get("numberOfSeries")
        .and_then(Value::as_u64)
        .or_else(|| {
            resource
                .get("series")
                .and_then(Value::as_array)
                .map(|a| a.len() as u64)
        });
    let num_instances = resource.get("numberOfInstances").and_then(Value::as_u64);
    if let Some(ns) = num_series {
        let line = match num_instances {
            Some(ni) => format!("Series: {ns} — Instances: {ni}"),
            None => format!("Series: {ns}"),
        };
        ui.label(line);
    }

    ui.add_space(6.0);
    ui.strong("Series");
    let series_array = resource
        .get("series")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if series_array.is_empty() {
        ui.label("(no series listed in notification)");
    } else {
        Grid::new("fhir_notif_series_grid")
            .num_columns(5)
            .striped(true)
            .spacing([8.0, 2.0])
            .show(ui, |ui| {
                ui.strong("#");
                ui.strong("Modality");
                ui.strong("Description");
                ui.strong("Instances");
                ui.strong("Series UID");
                ui.end_row();
                for s in &series_array {
                    let number = s
                        .get("number")
                        .map(|n| match n {
                            Value::Number(n) => n.to_string(),
                            Value::String(s) => s.clone(),
                            _ => String::new(),
                        })
                        .unwrap_or_default();
                    let modality = series_modality(s);
                    let description = s
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let instances = s
                        .get("numberOfInstances")
                        .and_then(Value::as_u64)
                        .map(|n| n.to_string())
                        .or_else(|| {
                            s.get("instance")
                                .and_then(Value::as_array)
                                .map(|a| a.len().to_string())
                        })
                        .unwrap_or_default();
                    let uid = s
                        .get("uid")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    ui.label(number);
                    ui.label(modality);
                    ui.label(description);
                    ui.label(instances);
                    ui.label(uid);
                    ui.end_row();
                }
            });
    }

    ui.add_space(8.0);
    ui.strong("Patient");
    match entry.patient_ref.as_deref() {
        None => {
            ui.label("(no patient reference on resource)");
        }
        Some(reference) => match fhir.patient_cache.get(reference) {
            Some(PatientFetchState::Loading) => {
                ui.label(format!("Loading {reference}…"));
            }
            Some(PatientFetchState::Loaded(p)) => render_patient_details(ui, p),
            Some(PatientFetchState::Failed(msg)) => {
                ui.label(format!("Patient lookup failed: {msg}"));
            }
            None => {
                ui.label(format!("{reference} (not fetched)"));
            }
        },
    }
}

fn render_patient_details(ui: &mut Ui, patient: &Value) {
    let name = patient
        .get("name")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .map(format_human_name)
        .unwrap_or_default();
    if !name.is_empty() {
        ui.label(format!("Name: {name}"));
    }
    if let Some(id) = patient.get("id").and_then(Value::as_str) {
        ui.label(format!("FHIR ID: {id}"));
    }
    if let Some(gender) = patient.get("gender").and_then(Value::as_str) {
        ui.label(format!("Gender: {gender}"));
    }
    if let Some(bd) = patient.get("birthDate").and_then(Value::as_str) {
        ui.label(format!("Birth date: {bd}"));
    }
    if let Some(identifiers) = patient.get("identifier").and_then(Value::as_array) {
        for ident in identifiers {
            let system = ident.get("system").and_then(Value::as_str).unwrap_or("");
            let value = ident.get("value").and_then(Value::as_str).unwrap_or("");
            if value.is_empty() {
                continue;
            }
            if system.is_empty() {
                ui.label(format!("Identifier: {value}"));
            } else {
                ui.label(format!("Identifier: {value} ({system})"));
            }
        }
    }
}
