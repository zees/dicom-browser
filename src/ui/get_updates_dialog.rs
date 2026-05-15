use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};
use std::thread;
use std::time::Duration;

use egui::{Button, ComboBox, Grid, RadioButton, ScrollArea, TextEdit, Ui};
use log::{error, info};
use serde_json::Value;

use crate::backend::dicomweb::http::build_http_client;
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

    webhook_shutdown: Option<Arc<AtomicBool>>,
    update_rx: Option<mpsc::Receiver<UpdateEntry>>,

    updates: Vec<UpdateEntry>,
    status: String,
}

impl Default for GetUpdatesDialog {
    fn default() -> Self {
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
            webhook_shutdown: None,
            update_rx: None,
            updates: Vec::new(),
            status: String::new(),
        }
    }
}

impl Drop for GetUpdatesDialog {
    fn drop(&mut self) {
        self.cancel_subscription();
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

        let mut open = self.open;
        egui::Window::new("Get Updates")
            .open(&mut open)
            .default_width(620.0)
            .min_height(320.0)
            .resizable(true)
            .show(ctx, |ui| {
                self.show_contents(ui, &fhir_connections);
            });

        if !open {
            self.cancel_subscription();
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
                    let selected_label = fhir_connections
                        .get(self.selected_fhir_idx)
                        .map(|(_, l, _)| l.as_str())
                        .unwrap_or("");
                    ComboBox::from_id_salt("fhir_server_combo")
                        .selected_text(selected_label)
                        .width(360.0)
                        .show_ui(ui, |ui| {
                            for (i, (_, label, _)) in fhir_connections.iter().enumerate() {
                                ui.selectable_value(&mut self.selected_fhir_idx, i, label);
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
            } else if ui.button("Unsubscribe").clicked() {
                self.cancel_subscription();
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

        ScrollArea::vertical()
            .id_salt("updates_scroll")
            .max_height(320.0)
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
                            for entry in &self.updates {
                                ui.label(&entry.timestamp);
                                ui.label(&entry.method);
                                ui.label(&entry.resource_type);
                                ui.label(&entry.resource_id);
                                ui.label(&entry.summary);
                                ui.end_row();
                            }
                        });
                }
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

                let (tx, rx) = mpsc::channel();
                let shutdown = Arc::new(AtomicBool::new(false));
                let sd = Arc::clone(&shutdown);
                thread::spawn(move || run_webhook_server(port, tx, sd));

                self.webhook_shutdown = Some(shutdown);
                self.update_rx = Some(rx);
                self.status = format!("Subscribed ({criteria})");
                info!("FHIR subscription created, criteria={criteria}");
            }
            Ok(resp) => {
                let status = resp.status();
                let text = resp.text().unwrap_or_default();
                self.status = format!("Subscribe failed: HTTP {status} — {text}");
            }
            Err(e) => {
                self.status = format!("Subscribe failed: {e}");
            }
        }
    }

    fn cancel_subscription(&mut self) {
        if let Some(sd) = self.webhook_shutdown.take() {
            sd.store(true, Ordering::Relaxed);
        }
        self.update_rx = None;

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
}

// ---------------------------------------------------------------------------
// Webhook listener thread
// ---------------------------------------------------------------------------

fn run_webhook_server(port: u16, tx: mpsc::Sender<UpdateEntry>, shutdown: Arc<AtomicBool>) {
    let server = match tiny_http::Server::http(format!("0.0.0.0:{port}")) {
        Ok(s) => s,
        Err(e) => {
            error!("Failed to start webhook listener on port {port}: {e}");
            return;
        }
    };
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
                        let _ = tx.send(UpdateEntry {
                            timestamp: now.clone(),
                            resource_type,
                            resource_id,
                            method,
                            summary,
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
