//! Shared FHIR-subscription state owned by the app.
//!
//! Both the management dialog (`ui::fhir_subscriptions_dialog`) and the
//! notifications tree tab (`ui::fhir_notifications_view`) render this single
//! struct — through the borrowed views built here — and the app applies what
//! they report back, so it lives on `DicomBrowserApp` rather than inside either
//! UI component. It owns:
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

use crate::backend::dicomweb::http::HttpAuth;
use crate::backend::fhir::updates::{
    PatientFetchState, SubscriptionInfo, UpdateEntry, create_subscription, delete_subscription,
    fetch_patient_blocking, get_fhir_json, list_subscriptions, reactivate_subscription,
    run_webhook_server,
};
use crate::config::FhirConfig;
use crate::ui::fhir_notifications_view::{FhirInbox, PatientRequest};
use crate::ui::fhir_subscriptions_dialog::{FhirSubscriptionOp, FhirSubscriptionsView};

/// Why there are no FHIR notifications in ATNA mode.
const WEBHOOK_OFF_IN_ATNA_MODE: &str = "the FHIR webhook listener is not opened in ATNA mode \
     (Settings → ATNA / Audit): it cannot authenticate the server that calls it";

struct WebhookServer {
    port: u16,
    shutdown: Arc<AtomicBool>,
    thread: thread::JoinHandle<()>,
}

/// One of *our* subscriptions, wherever it lives. Carries the server it's on
/// (plus that server's credentials) so it can be renewed and its patients
/// fetched independently of the browsing backend. This is the cross-server
/// notification inbox's model.
#[derive(Clone)]
pub struct MonitoredSub {
    pub server_base: String,
    pub auth: HttpAuth,
    pub info: SubscriptionInfo,
}

impl MonitoredSub {
    pub fn local_id(&self) -> Option<String> {
        self.info.local_id()
    }
}

/// Result of discovering our subscriptions on one server, delivered from the
/// background startup sweep to the main thread.
type DiscoveryMsg = (String, Vec<MonitoredSub>);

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

    /// Last fetched subscription list for the *management dialog's* selected
    /// server (may include other clients' subscriptions when "Show all" is on).
    pub subscriptions: Vec<SubscriptionInfo>,
    /// FHIR base URL the current `subscriptions` were fetched from.
    pub subscriptions_base: String,

    /// Our subscriptions across *all* servers — the cross-server inbox that
    /// drives the notifications tree, independent of the browsing backend.
    /// Populated by the startup sweep and kept current by dialog refreshes.
    pub monitored: Vec<MonitoredSub>,

    /// Received notifications keyed by our local subscription id (the trailing
    /// webhook path segment). Retained in memory only.
    pub notifications: HashMap<String, Vec<UpdateEntry>>,
    /// Notifications received but not yet seen in the Notifications view.
    unread: usize,

    /// Patient resources fetched on demand for the details panel.
    pub patient_cache: HashMap<String, PatientFetchState>,
    patient_tx: mpsc::Sender<(String, PatientFetchState)>,
    patient_rx: mpsc::Receiver<(String, PatientFetchState)>,

    /// Background startup-discovery results (per server).
    discovery_tx: mpsc::Sender<DiscoveryMsg>,
    discovery_rx: mpsc::Receiver<DiscoveryMsg>,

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
        let (discovery_tx, discovery_rx) = mpsc::channel();
        Self {
            client_id,
            bind_port,
            webhook_server: None,
            update_rx: None,
            subscriptions: Vec::new(),
            subscriptions_base: String::new(),
            monitored: Vec::new(),
            notifications: HashMap::new(),
            unread: 0,
            patient_cache: HashMap::new(),
            patient_tx,
            patient_rx,
            discovery_tx,
            discovery_rx,
            status: String::new(),
        }
    }

    pub fn unread(&self) -> usize {
        self.unread
    }

    /// Mark all received notifications as seen (called when the Notifications
    /// view is shown).
    pub fn mark_read(&mut self) {
        self.unread = 0;
    }

    /// Drain the background channels once per frame: apply startup-discovery
    /// results, route notifications to their subscription bucket, and resolve
    /// patient fetches. Must run every frame regardless of which UI surface (if
    /// any) is visible, so no notification is dropped while the tab/dialog is
    /// closed. Returns a short arrival label for the newest notification this
    /// frame (for the status bar), or `None`.
    #[must_use]
    pub fn pump(&mut self, ctx: &egui::Context) -> Option<String> {
        let mut changed = false;

        // Startup discovery results (may bind the listener).
        let discovered: Vec<DiscoveryMsg> = self.discovery_rx.try_iter().collect();
        for (server_base, subs) in discovered {
            self.apply_discovery(server_base, subs);
            changed = true;
        }

        // Incoming notifications.
        let mut new_count = 0usize;
        let mut last_label: Option<String> = None;
        if let Some(rx) = &self.update_rx {
            while let Ok((local_id, entry)) = rx.try_recv() {
                last_label = Some(notification_label(&entry));
                new_count += 1;
                self.notifications.entry(local_id).or_default().push(entry);
            }
        }
        if new_count > 0 {
            self.unread += new_count;
            changed = true;
        }

        // Patient fetches.
        while let Ok((reference, state)) = self.patient_rx.try_recv() {
            self.patient_cache.insert(reference, state);
            changed = true;
        }

        if changed {
            ctx.request_repaint();
        }
        last_label.map(|l| format!("FHIR: {l}"))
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

    /// What the subscriptions dialog renders.
    pub fn subscriptions_view(&self) -> FhirSubscriptionsView<'_> {
        FhirSubscriptionsView {
            client_id: &self.client_id,
            bind_port: self.bind_port,
            subscriptions: &self.subscriptions,
            status: &self.status,
        }
    }

    /// Carry out an operation the subscriptions dialog asked for.
    pub fn run_op(&mut self, op: FhirSubscriptionOp) {
        match op {
            FhirSubscriptionOp::RefreshList(cfg) => self.refresh_list(&cfg),
            FhirSubscriptionOp::CheckCapability(cfg) => self.check_capability(&cfg),
            FhirSubscriptionOp::Create { cfg, criteria } => self.create(&cfg, &criteria),
            FhirSubscriptionOp::CheckStatus { cfg, url } => self.refresh_status(&cfg, &url),
            FhirSubscriptionOp::Delete { cfg, url } => self.delete(&cfg, &url),
        }
    }

    /// What the notifications tree renders.
    pub fn inbox(&self) -> FhirInbox<'_> {
        FhirInbox {
            subscriptions: self.monitored.iter().map(|m| &m.info).collect(),
            notifications: &self.notifications,
            patient_cache: &self.patient_cache,
        }
    }

    /// Start fetching the patient the notifications view asked for, from the
    /// server that owns the notification's subscription.
    pub fn request_patient(&mut self, request: &PatientRequest) {
        if let Some((base, auth)) = self.server_for_local_id(&request.local_id) {
            self.ensure_patient(&base, &auth, &request.reference);
        }
    }

    // -- Cross-server discovery (independent of the browsing backend) -------

    /// Kick off the background startup sweep: for each configured FHIR
    /// connection, discover our subscriptions and reactivate any the server
    /// marked error/off. Runs off the UI thread so an unreachable server can't
    /// stall startup; results arrive via `discovery_rx` and are applied in
    /// `pump`.
    pub fn begin_startup_discovery(&self, connections: Vec<FhirConfig>) {
        if connections.is_empty() {
            return;
        }
        // Reactivating subscriptions would point servers at a listener ATNA
        // mode never opens.
        if crate::audit::is_enabled() {
            info!("FHIR subscription discovery skipped: {WEBHOOK_OFF_IN_ATNA_MODE}");
            return;
        }
        let client_id = self.client_id.clone();
        let tx = self.discovery_tx.clone();
        thread::spawn(move || {
            for cfg in connections {
                let base = cfg.address.trim_end_matches('/').to_owned();
                let subs = discover_server(&base, &HttpAuth::from(&cfg), &client_id, true);
                if !subs.is_empty() {
                    let _ = tx.send((base, subs));
                }
            }
        });
    }

    /// Replace `server_base`'s slice of the monitored set with `subs`, then bind
    /// the shared listener if we now monitor anything.
    fn apply_discovery(&mut self, server_base: String, subs: Vec<MonitoredSub>) {
        self.monitored.retain(|m| m.server_base != server_base);
        self.monitored.extend(subs);
        if !self.monitored.is_empty()
            && let Err(msg) = self.ensure_listener(self.bind_port)
        {
            error!("{msg}");
            self.status = msg;
        }
    }

    // -- Lifecycle: webhook listener ---------------------------------------

    /// Bind the shared webhook listener on `bind_port` if not already bound on
    /// that port. Retries briefly to cover tiny_http's async socket release on
    /// Windows when rebinding.
    fn ensure_listener(&mut self, port: u16) -> Result<(), String> {
        // The listener cannot authenticate the FHIR server that calls it
        // (tiny_http verifies no client certificate), so ATNA mode keeps it
        // closed (plan-70 §3).
        if crate::audit::is_enabled() {
            self.stop_listener();
            return Err(format!("Cannot subscribe: {WEBHOOK_OFF_IN_ATNA_MODE}."));
        }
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

    /// Close the listener because ATNA mode was switched on.
    pub fn close_listener_for_atna(&mut self) {
        if self.webhook_server.is_some() {
            info!("Closing {WEBHOOK_OFF_IN_ATNA_MODE}");
            self.stop_listener();
            self.status = format!("Notifications stopped: {WEBHOOK_OFF_IN_ATNA_MODE}.");
        }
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

        // No criteria in the log: a patient-scoped one carries the PatientID,
        // and logs persist and get shared.
        info!("FHIR subscription create: POST {base}/Subscription endpoint={webhook_url}");
        match create_subscription(&base, &HttpAuth::from(cfg), criteria, &webhook_url) {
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

    /// Re-fetch the subscription list from `cfg` for the management dialog, and
    /// refresh this server's slice of the cross-server monitored set (binding the
    /// listener if any are ours). Does not reactivate — that's the startup
    /// sweep's job.
    pub fn refresh_list(&mut self, cfg: &FhirConfig) {
        let base = cfg.address.trim_end_matches('/').to_owned();

        match list_subscriptions(&base, &HttpAuth::from(cfg)) {
            Ok(list) => {
                let ours: Vec<MonitoredSub> = list
                    .iter()
                    .filter(|s| s.is_ours(&self.client_id))
                    .cloned()
                    .map(|info| MonitoredSub {
                        server_base: base.clone(),
                        auth: HttpAuth::from(cfg),
                        info,
                    })
                    .collect();
                info!(
                    "FHIR subscription list [{base}]: {} total, {} ours (client_id={})",
                    list.len(),
                    ours.len(),
                    self.client_id
                );
                // Per-subscription detail exposes the exact endpoint the server
                // stored — the usual reason "ours" filtering hides them (e.g. the
                // server rewrote the endpoint, or an R5 shape parsed empty).
                for s in &list {
                    // Criteria omitted: they may name a PatientID.
                    debug!(
                        "  sub: status={} ours={} endpoint={:?}",
                        s.status,
                        s.is_ours(&self.client_id),
                        s.endpoint
                    );
                }
                let total = list.len();
                self.subscriptions = list;
                self.subscriptions_base = base.clone();
                self.apply_discovery(base, ours);
                self.status = format!("{total} subscription(s) on server.");
            }
            Err(e) => {
                error!("FHIR subscription list failed: {e}");
                self.status = format!("List failed: {e}");
            }
        }
    }

    /// DELETE a subscription by URL, then refresh the list.
    pub fn delete(&mut self, cfg: &FhirConfig, url: &str) {
        match delete_subscription(url, &HttpAuth::from(cfg)) {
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
        let body = match get_fhir_json(url, &HttpAuth::from(cfg)) {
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
        let body = match get_fhir_json(&url, &HttpAuth::from(cfg)) {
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

    /// Spawn a one-shot Patient fetch for `reference` from `base` (the server of
    /// the subscription the notification came from), if not already cached.
    pub fn ensure_patient(&mut self, base: &str, auth: &HttpAuth, reference: &str) {
        if base.is_empty() || self.patient_cache.contains_key(reference) {
            return;
        }
        self.patient_cache
            .insert(reference.to_owned(), PatientFetchState::Loading);

        let base = base.to_owned();
        let auth = auth.clone();
        let tx = self.patient_tx.clone();
        let reference = reference.to_owned();
        thread::spawn(move || {
            let result = fetch_patient_blocking(&base, &auth, &reference);
            let _ = tx.send((reference, result));
        });
    }

    /// The server base + token for the subscription with `local_id`, if we
    /// monitor it. Used to fetch a notification's patient from the right server.
    pub fn server_for_local_id(&self, local_id: &str) -> Option<(String, HttpAuth)> {
        self.monitored
            .iter()
            .find(|m| m.local_id().as_deref() == Some(local_id))
            .map(|m| (m.server_base.clone(), m.auth.clone()))
    }
}

/// A short human label for a just-arrived notification, for the status bar.
fn notification_label(entry: &UpdateEntry) -> String {
    let action = if entry.method.is_empty() {
        "change"
    } else {
        entry.method.as_str()
    };
    if !entry.summary.is_empty() {
        format!("{} {action} — {}", entry.resource_type, entry.summary)
    } else if !entry.resource_id.is_empty() {
        format!("{} {} {action}", entry.resource_type, entry.resource_id)
    } else {
        format!("{} {action}", entry.resource_type)
    }
}

/// Query one FHIR server for our subscriptions, optionally reactivating any the
/// server marked `error`/`off`. Blocking/pure — safe to call off the UI thread.
/// Returns empty if the server is unreachable or has none of ours.
fn discover_server(
    base: &str,
    auth: &HttpAuth,
    client_id: &str,
    reactivate: bool,
) -> Vec<MonitoredSub> {
    let list = match list_subscriptions(base, auth) {
        Ok(l) => l,
        Err(e) => {
            debug!("FHIR discovery: skipping {base} ({e})");
            return Vec::new();
        }
    };
    let mut out = Vec::new();
    for mut info in list.into_iter().filter(|s| s.is_ours(client_id)) {
        if reactivate && matches!(info.status.as_str(), "error" | "off") {
            match reactivate_subscription(&info.url, auth) {
                Ok(()) => {
                    info!(
                        "FHIR: reactivated subscription {} (was {})",
                        info.url, info.status
                    );
                    info.status = "requested".to_owned();
                }
                Err(e) => error!("FHIR: reactivate {} failed: {e}", info.url),
            }
        }
        out.push(MonitoredSub {
            server_base: base.to_owned(),
            auth: auth.clone(),
            info,
        });
    }
    out
}
