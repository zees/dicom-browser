use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};
use std::thread;
use std::time::Duration;

use egui::{Button, ComboBox, Grid, RadioButton, ScrollArea, TextEdit, Ui};
use log::{error, info};
use serde_json::Value;

use crate::backend::dicomweb::http::{build_http_client, https_mismatch_hint, reqwest_error_chain};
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
// Update entry
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct UpdateEntry {
    pub timestamp: String,
    pub resource_type: String,
    pub resource_id: String,
    pub method: String,
    pub summary: String,
    /// Full FHIR resource as delivered in the notification Bundle. Drives the
    /// details panel (series listing, study identifiers, patient demographics)
    /// without re-querying the server.
    pub resource: Option<Value>,
    /// Resolved `Patient/{id}` reference if the resource carries one
    /// (ImagingStudy.subject, or Patient.id self-reference).
    pub patient_ref: Option<String>,
}

#[derive(Clone)]
enum PatientFetchState {
    Loading,
    Loaded(Value),
    Failed(String),
}

// ---------------------------------------------------------------------------
// Dialog
// ---------------------------------------------------------------------------

pub struct GetUpdatesDialog {
    pub open: bool,

    selected_fhir_idx: usize,
    criteria_kind: CriteriaKind,
    patient_id: String,
    webhook_url: String,
    webhook_port: String,

    subscription_url: Option<String>,
    fhir_address: String,
    jwt_token: Option<String>,

    /// Webhook listener resources. Lives independently of the subscription
    /// lifecycle — Subscribe/Unsubscribe only manage the FHIR-server-side
    /// record, never the local TCP socket. This avoids the Windows race where
    /// tiny_http's async socket release collides with a rapid re-bind.
    webhook_server: Option<WebhookServer>,
    update_rx: Option<mpsc::Receiver<UpdateEntry>>,

    updates: Vec<UpdateEntry>,
    status: String,

    /// Index into `updates` for the row whose details panel is shown.
    selected_index: Option<usize>,
    /// Patient resources fetched on demand for the details panel, keyed by
    /// the `Patient/{id}` reference. Survives Unsubscribe so previously
    /// resolved patients remain visible.
    patient_cache: HashMap<String, PatientFetchState>,
    patient_tx: mpsc::Sender<(String, PatientFetchState)>,
    patient_rx: mpsc::Receiver<(String, PatientFetchState)>,
}

struct WebhookServer {
    port: u16,
    shutdown: Arc<AtomicBool>,
    thread: thread::JoinHandle<()>,
}

impl Default for GetUpdatesDialog {
    fn default() -> Self {
        let (patient_tx, patient_rx) = mpsc::channel();
        Self {
            open: false,
            selected_fhir_idx: 0,
            criteria_kind: CriteriaKind::PatientById,
            patient_id: String::new(),
            webhook_url: "http://localhost:9090/webhook/fhir".to_owned(),
            webhook_port: "9090".to_owned(),
            subscription_url: None,
            fhir_address: String::new(),
            jwt_token: None,
            webhook_server: None,
            update_rx: None,
            updates: Vec::new(),
            status: String::new(),
            selected_index: None,
            patient_cache: HashMap::new(),
            patient_tx,
            patient_rx,
        }
    }
}

impl Drop for GetUpdatesDialog {
    fn drop(&mut self) {
        self.cancel_subscription();
        self.stop_webhook_listener();
    }
}

impl GetUpdatesDialog {
    pub fn open(&mut self) {
        self.open = true;
    }

    pub fn show(&mut self, ctx: &egui::Context, connections: &[Connection]) {
        if !self.open {
            return;
        }

        let fhir_connections: Vec<(usize, String, FhirConfig)> = connections
            .iter()
            .enumerate()
            .filter_map(|(i, c)| {
                if let Connection::Fhir(cfg) = c {
                    let label = cfg.name.clone().unwrap_or_else(|| cfg.address.clone());
                    Some((i, label, cfg.clone()))
                } else {
                    None
                }
            })
            .collect();

        if let Some(rx) = &self.update_rx {
            while let Ok(entry) = rx.try_recv() {
                self.updates.push(entry);
                ctx.request_repaint();
            }
        }

        while let Ok((reference, state)) = self.patient_rx.try_recv() {
            self.patient_cache.insert(reference, state);
            ctx.request_repaint();
        }

        let mut open = self.open;
        egui::Window::new("FHIR Subscriptions")
            .open(&mut open)
            .default_width(620.0)
            .min_height(320.0)
            .resizable(true)
            .show(ctx, |ui| {
                self.show_contents(ui, &fhir_connections);
            });

        if !open {
            self.cancel_subscription();
            self.stop_webhook_listener();
            self.open = false;
        }
    }

    fn show_contents(&mut self, ui: &mut Ui, fhir_connections: &[(usize, String, FhirConfig)]) {
        let subscribed = self.subscription_url.is_some();

        Grid::new("get_updates_config")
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
                            .map(|(_, l, _)| l.as_str())
                            .unwrap_or("");
                        ComboBox::from_id_salt("fhir_server_combo")
                            .selected_text(selected_label)
                            .width(280.0)
                            .show_ui(ui, |ui| {
                                for (i, (_, label, _)) in fhir_connections.iter().enumerate() {
                                    ui.selectable_value(&mut self.selected_fhir_idx, i, label);
                                }
                            });
                        if ui.button("Check").clicked() {
                            if let Some((_, _, cfg)) =
                                fhir_connections.get(self.selected_fhir_idx).cloned()
                            {
                                self.check_capability(&cfg);
                            }
                        }
                    });
                }
                ui.end_row();

                ui.label("Subscribe to:");
                ui.vertical(|ui| {
                    for kind in [
                        CriteriaKind::AllPatients,
                        CriteriaKind::PatientById,
                        CriteriaKind::AllStudies,
                    ] {
                        ui.add_enabled_ui(!subscribed, |ui| {
                            if ui
                                .add(RadioButton::new(self.criteria_kind == kind, kind.label()))
                                .clicked()
                            {
                                self.criteria_kind = kind;
                            }
                        });
                    }
                });
                ui.end_row();

                if self.criteria_kind.needs_patient_id() {
                    ui.label("Patient FHIR ID:");
                    ui.add_enabled(
                        !subscribed,
                        TextEdit::singleline(&mut self.patient_id)
                            .hint_text("e.g. P001")
                            .desired_width(360.0),
                    );
                    ui.end_row();
                }

                ui.label("Webhook URL:");
                ui.add_enabled(
                    !subscribed,
                    TextEdit::singleline(&mut self.webhook_url)
                        .hint_text("http://host:port/webhook/fhir")
                        .desired_width(360.0),
                );
                ui.end_row();

                ui.label("Local port:");
                let port_resp = ui.add_enabled(
                    !subscribed,
                    TextEdit::singleline(&mut self.webhook_port).desired_width(80.0),
                );
                if port_resp.changed() {
                    if let Ok(port) = self.webhook_port.trim().parse::<u16>() {
                        if self.webhook_url.starts_with("http://localhost:") {
                            self.webhook_url = format!("http://localhost:{port}/webhook/fhir");
                        }
                    }
                }
                ui.end_row();
            });

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if !subscribed {
                let patient_id_ok = !self.criteria_kind.needs_patient_id()
                    || !self.patient_id.trim().is_empty();
                let can_subscribe = !fhir_connections.is_empty()
                    && patient_id_ok
                    && !self.webhook_url.trim().is_empty()
                    && self.webhook_port.trim().parse::<u16>().is_ok();
                if ui
                    .add_enabled(can_subscribe, Button::new("Subscribe"))
                    .clicked()
                {
                    if let Some((_, _, cfg)) =
                        fhir_connections.get(self.selected_fhir_idx).cloned()
                    {
                        self.start_subscription(&cfg);
                    }
                }
            } else {
                if ui.button("Unsubscribe").clicked() {
                    self.cancel_subscription();
                }
                if ui.button("Refresh status").clicked() {
                    self.refresh_status();
                }
            }

            if !self.status.is_empty() {
                ui.add_space(8.0);
                ui.label(&self.status);
            }
        });

        ui.add_space(8.0);
        ui.separator();
        ui.add_space(4.0);
        ui.label(format!("Updates received: {}", self.updates.len()));
        ui.add_space(4.0);

        let mut clicked_row: Option<usize> = None;
        ScrollArea::vertical()
            .id_salt("updates_scroll")
            .max_height(200.0)
            .show(ui, |ui| {
                if self.updates.is_empty() {
                    ui.label("No updates yet.");
                } else {
                    Grid::new("updates_grid")
                        .num_columns(5)
                        .striped(true)
                        .spacing([8.0, 2.0])
                        .show(ui, |ui| {
                            ui.strong("Time");
                            ui.strong("Method");
                            ui.strong("Type");
                            ui.strong("ID");
                            ui.strong("Details");
                            ui.end_row();
                            for (i, entry) in self.updates.iter().enumerate() {
                                let selected = self.selected_index == Some(i);
                                let mut row_clicked = false;
                                // selectable_label on every cell so a click
                                // anywhere on the row selects it, and the
                                // shared `selected` flag paints the whole row
                                // with the selection background.
                                row_clicked |= ui
                                    .selectable_label(selected, &entry.timestamp)
                                    .clicked();
                                row_clicked |= ui
                                    .selectable_label(selected, &entry.method)
                                    .clicked();
                                row_clicked |= ui
                                    .selectable_label(selected, &entry.resource_type)
                                    .clicked();
                                row_clicked |= ui
                                    .selectable_label(selected, &entry.resource_id)
                                    .clicked();
                                row_clicked |= ui
                                    .selectable_label(selected, &entry.summary)
                                    .clicked();
                                ui.end_row();
                                if row_clicked {
                                    clicked_row = Some(i);
                                }
                            }
                        });
                }
            });

        if let Some(i) = clicked_row {
            self.selected_index = Some(i);
            self.ensure_patient_for_selection();
        }

        ui.add_space(8.0);
        ui.separator();
        ui.add_space(4.0);
        self.show_details_panel(ui);
    }

    fn show_details_panel(&self, ui: &mut Ui) {
        let Some(i) = self.selected_index else {
            ui.label("Select an update to see details.");
            return;
        };
        let Some(entry) = self.updates.get(i) else {
            ui.label("Select an update to see details.");
            return;
        };

        ScrollArea::vertical()
            .id_salt("details_scroll")
            .max_height(260.0)
            .show(ui, |ui| {
                ui.strong(format!(
                    "{} {} — {}",
                    entry.method, entry.resource_type, entry.resource_id
                ));
                ui.add_space(4.0);

                match entry.resource_type.as_str() {
                    "ImagingStudy" => self.show_imaging_study_details(ui, entry),
                    "Patient" => {
                        if let Some(resource) = entry.resource.as_ref() {
                            render_patient_details(ui, resource);
                        } else {
                            ui.label("No resource body in notification.");
                        }
                    }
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

    fn show_imaging_study_details(&self, ui: &mut Ui, entry: &UpdateEntry) {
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
            Grid::new("update_series_grid")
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
            Some(reference) => match self.patient_cache.get(reference) {
                Some(PatientFetchState::Loading) => {
                    ui.label(format!("Loading {reference}…"));
                }
                Some(PatientFetchState::Loaded(p)) => {
                    render_patient_details(ui, p);
                }
                Some(PatientFetchState::Failed(msg)) => {
                    ui.label(format!("Patient lookup failed: {msg}"));
                }
                None => {
                    ui.label(format!("{reference} (not fetched)"));
                }
            },
        }
    }

    /// If the currently selected row needs a patient resource we don't yet
    /// have, spawn a one-shot fetch and mark it Loading. Reuses the FHIR base
    /// URL + token captured at Subscribe time; never re-fetches a hit.
    fn ensure_patient_for_selection(&mut self) {
        let Some(i) = self.selected_index else { return };
        let Some(entry) = self.updates.get(i) else { return };
        let Some(reference) = entry.patient_ref.clone() else { return };
        if self.patient_cache.contains_key(&reference) {
            return;
        }
        if self.fhir_address.is_empty() {
            return;
        }
        self.patient_cache
            .insert(reference.clone(), PatientFetchState::Loading);

        let base = self.fhir_address.clone();
        let token = self.jwt_token.clone();
        let tx = self.patient_tx.clone();
        let ref_for_thread = reference.clone();
        thread::spawn(move || {
            let result = fetch_patient_blocking(&base, token.as_deref(), &ref_for_thread);
            let _ = tx.send((ref_for_thread, result));
        });
    }

    fn start_subscription(&mut self, cfg: &FhirConfig) {
        let port: u16 = match self.webhook_port.trim().parse() {
            Ok(p) => p,
            Err(_) => {
                self.status = "Invalid port number.".to_owned();
                return;
            }
        };

        if let Err(msg) = self.ensure_webhook_listener(port) {
            self.status = msg;
            return;
        }

        let criteria = self.criteria_kind.build_criteria(&self.patient_id);
        let webhook_url = self.webhook_url.trim().to_owned();
        let base = cfg.address.trim_end_matches('/').to_owned();

        let body = serde_json::json!({
            "resourceType": "Subscription",
            "status": "requested",
            "reason": "Notify on resource changes",
            "criteria": criteria,
            "channel": {
                "type": "rest-hook",
                "endpoint": webhook_url,
                "payload": "application/fhir+json"
            }
        });

        let client = build_http_client(Duration::from_secs(15), cfg.jwt_token.as_deref());
        let post_url = format!("{base}/Subscription");
        match client
            .post(&post_url)
            .header("Content-Type", "application/fhir+json")
            .json(&body)
            .send()
        {
            Ok(resp) if resp.status().is_success() => {
                let location = resp
                    .headers()
                    .get("Location")
                    .and_then(|v| v.to_str().ok())
                    .map(|s| {
                        if s.starts_with("http") {
                            s.to_owned()
                        } else {
                            format!("{base}/{}", s.trim_start_matches('/'))
                        }
                    })
                    .unwrap_or_else(|| format!("{base}/Subscription/unknown"));

                self.subscription_url = Some(location);
                self.fhir_address = base;
                self.jwt_token = cfg.jwt_token.clone();
                self.status = format!("Subscribed ({criteria})");
                info!("FHIR subscription created, criteria={criteria}");
            }
            Ok(resp) => {
                let status = resp.status();
                let text = resp.text().unwrap_or_default();
                self.status = format!("Subscribe failed: HTTP {status} — {text}");
            }
            Err(e) => {
                let hint = https_mismatch_hint(&post_url, &e);
                self.status = format!("Subscribe failed: {}{}", reqwest_error_chain(&e), hint);
            }
        }
    }

    /// Ensures the webhook listener is bound on `port`. If a listener is
    /// already running on the same port, reuses it (no socket churn). If on a
    /// different port, stops the old one and binds the new one. Retries the
    /// bind briefly to cover tiny_http's async socket release on Windows in
    /// the cases where we *do* have to rebind.
    fn ensure_webhook_listener(&mut self, port: u16) -> Result<(), String> {
        if let Some(ws) = &self.webhook_server {
            if ws.port == port {
                return Ok(());
            }
            self.stop_webhook_listener();
        }

        let addr = format!("0.0.0.0:{port}");
        let mut bound: Option<tiny_http::Server> = None;
        let mut last_err: Option<Box<dyn std::error::Error + Send + Sync>> = None;
        for attempt in 0..5 {
            match tiny_http::Server::http(&addr) {
                Ok(s) => {
                    bound = Some(s);
                    break;
                }
                Err(e) => {
                    last_err = Some(e);
                    if attempt < 4 {
                        thread::sleep(Duration::from_millis(150));
                    }
                }
            }
        }
        let server = match bound {
            Some(s) => s,
            None => {
                let err = last_err.expect("bind retry loop must produce an error on failure");
                error!("Failed to start webhook listener on port {port}: {err}");
                return Err(format!("Cannot bind webhook listener on port {port}: {err}"));
            }
        };

        let (tx, rx) = mpsc::channel();
        let shutdown = Arc::new(AtomicBool::new(false));
        let sd = Arc::clone(&shutdown);
        let handle = thread::spawn(move || run_webhook_server(server, port, tx, sd));

        self.webhook_server = Some(WebhookServer {
            port,
            shutdown,
            thread: handle,
        });
        self.update_rx = Some(rx);
        Ok(())
    }

    fn stop_webhook_listener(&mut self) {
        if let Some(ws) = self.webhook_server.take() {
            ws.shutdown.store(true, Ordering::Relaxed);
            let _ = ws.thread.join();
        }
        self.update_rx = None;
    }

    fn cancel_subscription(&mut self) {
        if let Some(url) = self.subscription_url.take() {
            let client = build_http_client(Duration::from_secs(10), self.jwt_token.as_deref());
            if let Err(e) = client.delete(&url).send() {
                error!("FHIR subscription DELETE failed: {e}");
            } else {
                info!("FHIR subscription cancelled: {url}");
            }
        }

        self.status = String::new();
    }

    /// GET the subscription resource and surface its current `status`,
    /// `error`, and the `channel.endpoint` the server has on record. This is
    /// the main diagnostic for "no updates arriving" — it distinguishes
    /// `requested` (server hasn't activated yet), `active` (delivering),
    /// `error` (server tried and failed — usually webhook unreachable), and
    /// `off`.
    fn refresh_status(&mut self) {
        let Some(url) = self.subscription_url.clone() else {
            self.status = "No active subscription.".to_owned();
            return;
        };

        let client = build_http_client(Duration::from_secs(10), self.jwt_token.as_deref());
        let resp = match client.get(&url).send() {
            Ok(r) => r,
            Err(e) => {
                let hint = https_mismatch_hint(&url, &e);
                self.status =
                    format!("Status refresh failed: {}{}", reqwest_error_chain(&e), hint);
                return;
            }
        };

        if !resp.status().is_success() {
            let code = resp.status();
            let text = resp.text().unwrap_or_default();
            self.status = format!("Status refresh: HTTP {code} — {text}");
            return;
        }

        let body: Value = match resp.json() {
            Ok(v) => v,
            Err(e) => {
                self.status = format!("Status refresh: invalid JSON ({e})");
                return;
            }
        };

        let sub_status = body
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let sub_error = body.get("error").and_then(Value::as_str);
        let endpoint = body
            .get("channel")
            .and_then(|c| c.get("endpoint"))
            .and_then(Value::as_str)
            .unwrap_or("(none)");

        let mut line = match sub_status {
            "active" => format!("Active — endpoint: {endpoint}"),
            "requested" => {
                format!("Requested (server has not activated yet) — endpoint: {endpoint}")
            }
            "error" => match sub_error {
                Some(e) if !e.is_empty() => format!("Error: {e} — endpoint: {endpoint}"),
                _ => format!("Error (no detail) — endpoint: {endpoint}"),
            },
            "off" => format!("Off — endpoint: {endpoint}"),
            other => format!("Status: {other} — endpoint: {endpoint}"),
        };

        // Surface HAPI's matching-strategy tag if present — tells you whether
        // the server is doing in-memory or database matching.
        if let Some(tags) = body.pointer("/meta/tag").and_then(Value::as_array) {
            for tag in tags {
                if tag.get("system").and_then(Value::as_str)
                    == Some("https://hapifhir.io/fhir/CodeSystem/subscription-matching-strategy")
                {
                    if let Some(code) = tag.get("code").and_then(Value::as_str) {
                        line.push_str(&format!(" — match: {code}"));
                    }
                }
            }
        }

        self.status = line;
    }

    /// GET the server's CapabilityStatement and check whether subscribing is
    /// possible. This is a pre-flight diagnostic: it rules out "server doesn't
    /// expose Subscription at all" but cannot rule out "subscription engine
    /// disabled" — HAPI in particular lists Subscription in /metadata even
    /// when rest-hook delivery is turned off, since CRUD on the resource is
    /// independent of the dispatcher.
    fn check_capability(&mut self, cfg: &FhirConfig) {
        let base = cfg.address.trim_end_matches('/');
        let url = format!("{base}/metadata");

        let client = build_http_client(Duration::from_secs(10), cfg.jwt_token.as_deref());
        let resp = match client.get(&url).send() {
            Ok(r) => r,
            Err(e) => {
                let hint = https_mismatch_hint(&url, &e);
                self.status =
                    format!("Capability check failed: {}{}", reqwest_error_chain(&e), hint);
                return;
            }
        };

        if !resp.status().is_success() {
            let code = resp.status();
            let text = resp.text().unwrap_or_default();
            self.status = format!("Capability check: HTTP {code} — {text}");
            return;
        }

        let body: Value = match resp.json() {
            Ok(v) => v,
            Err(e) => {
                self.status = format!("Capability check: invalid JSON ({e})");
                return;
            }
        };

        let fhir_version = body
            .get("fhirVersion")
            .and_then(Value::as_str)
            .unwrap_or("?");

        let mut found_subscription = false;
        let mut interactions: Vec<String> = Vec::new();
        if let Some(rests) = body.get("rest").and_then(Value::as_array) {
            for r in rests {
                if let Some(resources) = r.get("resource").and_then(Value::as_array) {
                    for res in resources {
                        if res.get("type").and_then(Value::as_str) == Some("Subscription") {
                            found_subscription = true;
                            if let Some(inters) = res.get("interaction").and_then(Value::as_array)
                            {
                                for i in inters {
                                    if let Some(code) = i.get("code").and_then(Value::as_str) {
                                        interactions.push(code.to_owned());
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if !found_subscription {
            self.status = format!(
                "Cannot subscribe: server (FHIR {fhir_version}) does not advertise the Subscription resource in /metadata."
            );
            return;
        }

        let can_create = interactions.iter().any(|s| s == "create");
        if !can_create {
            self.status = format!(
                "Cannot subscribe: Subscription resource is listed but 'create' is not in interactions [{}].",
                interactions.join(", ")
            );
            return;
        }

        self.status = format!(
            "Subscribing should be possible — FHIR {fhir_version}, Subscription interactions: [{}]. Note: /metadata cannot confirm whether the rest-hook delivery engine is enabled; if subscriptions stay at 'requested' after creation, that engine is off on the server.",
            interactions.join(", ")
        );
    }
}

// ---------------------------------------------------------------------------
// Webhook listener thread
// ---------------------------------------------------------------------------

fn run_webhook_server(
    server: tiny_http::Server,
    port: u16,
    tx: mpsc::Sender<UpdateEntry>,
    shutdown: Arc<AtomicBool>,
) {
    info!("FHIR webhook listener started on port {port}");

    loop {
        if shutdown.load(Ordering::Relaxed) {
            break;
        }
        match server.recv_timeout(Duration::from_millis(250)) {
            Ok(Some(mut req)) => {
                let mut body = String::new();
                let _ = req.as_reader().read_to_string(&mut body);
                let now = chrono::Local::now().format("%H:%M:%S").to_string();

                if let Ok(bundle) = serde_json::from_str::<Value>(&body) {
                    let entries = bundle
                        .get("entry")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    for entry in &entries {
                        let resource = entry.get("resource");
                        let resource_type = resource
                            .and_then(|r| r.get("resourceType"))
                            .and_then(Value::as_str)
                            .unwrap_or("Unknown")
                            .to_owned();
                        let resource_id = resource
                            .and_then(|r| r.get("id"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        let method = entry
                            .get("request")
                            .and_then(|r| r.get("method"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        let summary = make_summary(resource, &resource_type);
                        let patient_ref = extract_patient_ref(resource, &resource_type);
                        let _ = tx.send(UpdateEntry {
                            timestamp: now.clone(),
                            resource_type,
                            resource_id,
                            method,
                            summary,
                            resource: resource.cloned(),
                            patient_ref,
                        });
                    }
                }

                let _ = req.respond(tiny_http::Response::from_string("").with_status_code(200));
            }
            Ok(None) => {}
            Err(e) => {
                error!("Webhook listener error: {e}");
                break;
            }
        }
    }

    info!("FHIR webhook listener stopped");
}

/// Normalize the patient reference for an incoming notification to the form
/// `Patient/{id}` so the details cache can be keyed consistently regardless of
/// whether the server delivered a relative reference, an absolute URL, or a
/// Patient resource itself.
fn extract_patient_ref(resource: Option<&Value>, resource_type: &str) -> Option<String> {
    let resource = resource?;
    match resource_type {
        "Patient" => {
            let id = resource.get("id").and_then(Value::as_str)?;
            Some(format!("Patient/{id}"))
        }
        "ImagingStudy" => {
            let raw = resource
                .get("subject")
                .and_then(|s| s.get("reference"))
                .and_then(Value::as_str)?;
            // Strip any absolute URL prefix so cache keys collapse across
            // `Patient/X` and `https://srv/fhir/Patient/X` representations.
            let trimmed = raw.trim();
            if let Some(idx) = trimmed.rfind("Patient/") {
                Some(trimmed[idx..].to_owned())
            } else {
                Some(trimmed.to_owned())
            }
        }
        _ => None,
    }
}

fn fetch_patient_blocking(
    base: &str,
    token: Option<&str>,
    reference: &str,
) -> PatientFetchState {
    let url = if reference.starts_with("http://") || reference.starts_with("https://") {
        reference.to_owned()
    } else {
        format!(
            "{}/{}",
            base.trim_end_matches('/'),
            reference.trim_start_matches('/')
        )
    };

    let client = build_http_client(Duration::from_secs(10), token);
    let resp = match client
        .get(&url)
        .header("Accept", "application/fhir+json")
        .send()
    {
        Ok(r) => r,
        Err(e) => {
            let hint = https_mismatch_hint(&url, &e);
            return PatientFetchState::Failed(format!(
                "{}{}",
                reqwest_error_chain(&e),
                hint
            ));
        }
    };

    if !resp.status().is_success() {
        let code = resp.status();
        let body = resp.text().unwrap_or_default();
        return PatientFetchState::Failed(format!("HTTP {code} — {body}"));
    }

    match resp.json::<Value>() {
        Ok(v) => PatientFetchState::Loaded(v),
        Err(e) => PatientFetchState::Failed(format!("invalid JSON ({e})")),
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
            let system = ident
                .get("system")
                .and_then(Value::as_str)
                .unwrap_or("");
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

fn format_human_name(name: &Value) -> String {
    let family = name.get("family").and_then(Value::as_str).unwrap_or("");
    let given = name
        .get("given")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<&str>>()
                .join(" ")
        })
        .unwrap_or_default();
    if family.is_empty() && given.is_empty() {
        name.get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    } else if given.is_empty() {
        family.to_owned()
    } else {
        format!("{family}, {given}")
    }
}

fn imaging_study_uid(study: &Value) -> Option<String> {
    let identifiers = study.get("identifier").and_then(Value::as_array)?;
    for ident in identifiers {
        let system = ident.get("system").and_then(Value::as_str).unwrap_or("");
        if system.eq_ignore_ascii_case("urn:dicom:uid") {
            let value = ident.get("value").and_then(Value::as_str)?;
            return Some(strip_uid_prefix(value));
        }
    }
    identifiers
        .first()
        .and_then(|i| i.get("value").and_then(Value::as_str))
        .map(strip_uid_prefix)
}

fn strip_uid_prefix(s: &str) -> String {
    s.strip_prefix("urn:oid:")
        .or_else(|| s.strip_prefix("urn:dicom:uid:"))
        .unwrap_or(s)
        .to_owned()
}

fn series_modality(series: &Value) -> String {
    let modality = series.get("modality");
    if let Some(code) = modality.and_then(|m| m.get("code")).and_then(Value::as_str) {
        return code.to_owned();
    }
    if let Some(code) = modality
        .and_then(|m| m.get("coding"))
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|c| c.get("code"))
        .and_then(Value::as_str)
    {
        return code.to_owned();
    }
    String::new()
}

fn make_summary(resource: Option<&Value>, resource_type: &str) -> String {
    match resource_type {
        "Patient" => {
            let name = resource
                .and_then(|r| r.get("name"))
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(|n| n.get("text").or_else(|| n.get("family")))
                .and_then(Value::as_str)
                .unwrap_or("");
            let id = resource
                .and_then(|r| r.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("");
            format!("{name} ({id})").trim_matches(|c| c == '(' || c == ')' || c == ' ').to_owned()
        }
        "ImagingStudy" => {
            let desc = resource
                .and_then(|r| r.get("description"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let date = resource
                .and_then(|r| r.get("started"))
                .and_then(Value::as_str)
                .and_then(|s| s.get(..10))
                .unwrap_or("");
            format!("{desc} {date}").trim().to_owned()
        }
        _ => String::new(),
    }
}
