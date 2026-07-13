//! Shared FHIR-subscription state owned by the app.
//!
//! Both the management dialog (`ui::fhir_subscriptions_dialog`) and the
//! notifications tree tab (`ui::fhir_notifications_view`) read and mutate this
//! single struct, so it lives on `DicomBrowserApp` rather than inside either UI
//! component. It owns:
//!
//! * the single webhook listener (one local TCP port shared by every
//!   subscription — notifications are routed by the trailing path segment), and
//! * the fetched subscription list plus the received notifications, keyed by our
//!   locally-generated subscription id.
//!
//! Networking/parsing stays in `backend::fhir::updates`; this module only
//! orchestrates it and holds the results. It is egui-aware only to the extent of
//! requesting repaints when background channels deliver.

use std::collections::HashMap;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::thread;
use std::time::Duration;

use log::{debug, error, info};
use serde_json::Value;

use crate::backend::fhir::updates::{
    PatientFetchState, SubscriptionInfo, UpdateEntry, create_subscription, delete_subscription,
    fetch_patient_blocking, get_fhir_json, list_subscriptions, run_webhook_server,
};
use crate::config::FhirConfig;

struct WebhookServer {
    port: u16,
    shutdown: Arc<AtomicBool>,
    thread: thread::JoinHandle<()>,
}

pub struct FhirState {
    /// Stable per-install id embedded in every webhook path.
    pub client_id: String,

    /// Local TCP port the single shared webhook listener binds. App-level (from
    /// settings). The server-reachable *host* is configured per FHIR connection
    /// (`FhirConfig::webhook_callback_url`), since it varies by network topology.
    pub bind_port: u16,

    /// Webhook listener resources. Lives independently of any single
    /// subscription — one listener serves them all, differentiated by path.
    webhook_server: Option<WebhookServer>,
    update_rx: Option<mpsc::Receiver<(String, UpdateEntry)>>,

    /// Last fetched subscription list for the selected server.
    pub subscriptions: Vec<SubscriptionInfo>,
    /// FHIR base URL the current `subscriptions` were fetched from.
    pub subscriptions_base: String,

    /// Received notifications keyed by our local subscription id (the trailing
    /// webhook path segment). Retained in memory only.
    pub notifications: HashMap<String, Vec<UpdateEntry>>,

    /// FHIR base + token last used, for on-demand Patient lookups.
    fhir_address: String,
    jwt_token: Option<String>,

    /// Patient resources fetched on demand for the details panel.
    pub patient_cache: HashMap<String, PatientFetchState>,
    patient_tx: mpsc::Sender<(String, PatientFetchState)>,
    patient_rx: mpsc::Receiver<(String, PatientFetchState)>,

    /// Last operation status/diagnostic, shown in the management dialog.
    pub status: String,
}

impl Drop for FhirState {
    fn drop(&mut self) {
        self.stop_listener();
    }
}

impl FhirState {
    pub fn new(client_id: String, bind_port: u16) -> Self {
        let (patient_tx, patient_rx) = mpsc::channel();
        Self {
            client_id,
            bind_port,
            webhook_server: None,
            update_rx: None,
            subscriptions: Vec::new(),
            subscriptions_base: String::new(),
            notifications: HashMap::new(),
            fhir_address: String::new(),
            jwt_token: None,
            patient_cache: HashMap::new(),
            patient_tx,
            patient_rx,
            status: String::new(),
        }
    }

    /// Drain the background channels once per frame, routing notifications to
    /// their subscription bucket and patient fetches to the cache. Must run
    /// every frame regardless of which UI surface (if any) is visible, so no
    /// notification is dropped while the tab/dialog is closed.
    pub fn pump(&mut self, ctx: &egui::Context) {
        let mut changed = false;
        if let Some(rx) = &self.update_rx {
            while let Ok((local_id, entry)) = rx.try_recv() {
                self.notifications.entry(local_id).or_default().push(entry);
                changed = true;
            }
        }
        while let Ok((reference, state)) = self.patient_rx.try_recv() {
            self.patient_cache.insert(reference, state);
            changed = true;
        }
        if changed {
            ctx.request_repaint();
        }
    }

    /// The server-reachable callback base for `cfg`: its configured
    /// `webhook_callback_url`, or `http://localhost:{bind_port}` as a fallback
    /// for local development.
    fn callback_base(&self, cfg: &FhirConfig) -> String {
        cfg.webhook_callback_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("http://localhost:{}", self.bind_port))
    }

    /// The `channel.endpoint` URL for a given local subscription id, built from
    /// the connection's callback base plus our routing path.
    fn webhook_url_for(&self, callback_base: &str, local_id: &str) -> String {
        let base = callback_base.trim().trim_end_matches('/');
        format!("{base}/webhook/fhir/{}/{}", self.client_id, local_id)
    }

    /// Total received notifications across all subscriptions (for badges).
    pub fn notification_count(&self) -> usize {
        self.notifications.values().map(Vec::len).sum()
    }

    // -- Lifecycle: webhook listener ---------------------------------------

    /// Bind the shared webhook listener on `bind_port` if not already bound on
    /// that port. Retries briefly to cover tiny_http's async socket release on
    /// Windows when rebinding.
    fn ensure_listener(&mut self, port: u16) -> Result<(), String> {
        if let Some(ws) = &self.webhook_server {
            if ws.port == port {
                return Ok(());
            }
            self.stop_listener();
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
                return Err(format!(
                    "Cannot bind webhook listener on port {port}: {err}"
                ));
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

    fn stop_listener(&mut self) {
        if let Some(ws) = self.webhook_server.take() {
            ws.shutdown.store(true, Ordering::Relaxed);
            let _ = ws.thread.join();
        }
        self.update_rx = None;
    }

    // -- Subscription operations -------------------------------------------

    /// Create a new rest-hook subscription on `cfg` for `criteria`. Generates a
    /// fresh local id, ensures the listener is up, POSTs, then refreshes the
    /// list. Blocking (mirrors the app's other one-shot FHIR calls).
    pub fn create(&mut self, cfg: &FhirConfig, criteria: &str) {
        if let Err(msg) = self.ensure_listener(self.bind_port) {
            self.status = msg;
            return;
        }

        let local_id = uuid::Uuid::new_v4().to_string();
        let callback_base = self.callback_base(cfg);
        let webhook_url = self.webhook_url_for(&callback_base, &local_id);
        let base = cfg.address.trim_end_matches('/').to_owned();

        info!(
            "FHIR subscription create: POST {base}/Subscription criteria={criteria} endpoint={webhook_url}"
        );
        match create_subscription(&base, cfg.jwt_token.as_deref(), criteria, &webhook_url) {
            Ok(location) => {
                self.status = format!("Subscribed ({criteria})");
                info!("FHIR subscription created at {location}");
                self.refresh_list(cfg);
            }
            Err(e) => {
                error!("FHIR subscription create failed: {e}");
                self.status = format!("Subscribe failed: {e}");
            }
        }
    }

    /// Re-fetch the subscription list from `cfg` and, if any belong to us,
    /// (re)bind the listener so notifications resume — e.g. after a restart.
    pub fn refresh_list(&mut self, cfg: &FhirConfig) {
        let base = cfg.address.trim_end_matches('/').to_owned();
        self.fhir_address = base.clone();
        self.jwt_token = cfg.jwt_token.clone();

        match list_subscriptions(&base, cfg.jwt_token.as_deref()) {
            Ok(list) => {
                let ours = list.iter().filter(|s| s.is_ours(&self.client_id)).count();
                info!(
                    "FHIR subscription list [{base}]: {} total, {} ours (client_id={})",
                    list.len(),
                    ours,
                    self.client_id
                );
                // Per-subscription detail exposes the exact endpoint the server
                // stored — the usual reason "ours" filtering hides them (e.g. the
                // server rewrote the endpoint, or an R5 shape parsed empty).
                for s in &list {
                    debug!(
                        "  sub: status={} ours={} criteria={:?} endpoint={:?}",
                        s.status,
                        s.is_ours(&self.client_id),
                        s.criteria,
                        s.endpoint
                    );
                }
                self.subscriptions = list;
                self.subscriptions_base = base;
                if ours > 0
                    && let Err(msg) = self.ensure_listener(self.bind_port)
                {
                    self.status = msg;
                    return;
                }
                self.status = format!("{} subscription(s) on server.", self.subscriptions.len());
            }
            Err(e) => {
                error!("FHIR subscription list failed: {e}");
                self.status = format!("List failed: {e}");
            }
        }
    }

    /// DELETE a subscription by URL, then refresh the list.
    pub fn delete(&mut self, cfg: &FhirConfig, url: &str) {
        match delete_subscription(url, cfg.jwt_token.as_deref()) {
            Ok(()) => {
                info!("FHIR subscription cancelled: {url}");
                self.status = "Subscription deleted.".to_owned();
                self.refresh_list(cfg);
            }
            Err(e) => {
                error!("FHIR subscription DELETE failed: {e}");
                self.status = format!("Delete failed: {e}");
            }
        }
    }

    /// GET a single subscription and update its status/error in place. This is
    /// the "Check" diagnostic for one row.
    pub fn refresh_status(&mut self, cfg: &FhirConfig, url: &str) {
        let body = match get_fhir_json(url, cfg.jwt_token.as_deref()) {
            Ok(v) => v,
            Err(e) => {
                self.status = format!("Status refresh failed: {e}");
                return;
            }
        };
        let status = body
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_owned();
        let error = body
            .get("error")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        // Surface HAPI's matching-strategy tag when present.
        let mut extra = String::new();
        if let Some(tags) = body.pointer("/meta/tag").and_then(Value::as_array) {
            for tag in tags {
                if tag.get("system").and_then(Value::as_str)
                    == Some("https://hapifhir.io/fhir/CodeSystem/subscription-matching-strategy")
                    && let Some(code) = tag.get("code").and_then(Value::as_str)
                {
                    extra = format!(" — match: {code}");
                }
            }
        }

        if let Some(sub) = self.subscriptions.iter_mut().find(|s| s.url == url) {
            sub.status = status.clone();
            sub.error = error.clone();
        }
        self.status = match &error {
            Some(e) => format!("Status: {status} — {e}{extra}"),
            None => format!("Status: {status}{extra}"),
        };
    }

    /// GET the server's CapabilityStatement and report whether subscribing is
    /// possible. Pre-flight diagnostic; sets `status`.
    pub fn check_capability(&mut self, cfg: &FhirConfig) {
        let base = cfg.address.trim_end_matches('/');
        let url = format!("{base}/metadata");
        let body = match get_fhir_json(&url, cfg.jwt_token.as_deref()) {
            Ok(v) => v,
            Err(e) => {
                self.status = format!("Capability check failed: {e}");
                return;
            }
        };
        let fhir_version = body
            .get("fhirVersion")
            .and_then(Value::as_str)
            .unwrap_or("?");

        let mut found = false;
        let mut interactions: Vec<String> = Vec::new();
        if let Some(rests) = body.get("rest").and_then(Value::as_array) {
            for r in rests {
                if let Some(resources) = r.get("resource").and_then(Value::as_array) {
                    for res in resources {
                        if res.get("type").and_then(Value::as_str) == Some("Subscription") {
                            found = true;
                            if let Some(inters) = res.get("interaction").and_then(Value::as_array) {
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

        if !found {
            self.status = format!(
                "Cannot subscribe: server (FHIR {fhir_version}) does not advertise the Subscription resource in /metadata."
            );
        } else if !interactions.iter().any(|s| s == "create") {
            self.status = format!(
                "Cannot subscribe: Subscription is listed but 'create' is not in interactions [{}].",
                interactions.join(", ")
            );
        } else {
            self.status = format!(
                "Subscribing should be possible — FHIR {fhir_version}, interactions: [{}]. Note: /metadata cannot confirm the rest-hook delivery engine is enabled.",
                interactions.join(", ")
            );
        }
    }

    // -- Patient details ----------------------------------------------------

    /// Spawn a one-shot Patient fetch for `reference` if not already cached.
    pub fn ensure_patient(&mut self, reference: &str) {
        if self.patient_cache.contains_key(reference) || self.fhir_address.is_empty() {
            return;
        }
        self.patient_cache
            .insert(reference.to_owned(), PatientFetchState::Loading);

        let base = self.fhir_address.clone();
        let token = self.jwt_token.clone();
        let tx = self.patient_tx.clone();
        let reference = reference.to_owned();
        thread::spawn(move || {
            let result = fetch_patient_blocking(&base, token.as_deref(), &reference);
            let _ = tx.send((reference, result));
        });
    }
}
