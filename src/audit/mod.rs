//! IHE ATNA audit trail (plan-70): typed audit events, written as DICOM
//! PS3.15 A.5 XML into a durable queue, sent to an Audit Record Repository
//! over syslog (or OTLP, decision 11) by one background thread.
//!
//! `emit` is the only call a feature needs. It is a no-op while ATNA mode is
//! off, and otherwise one local SQLite insert, cheap enough for any thread.
//! Audit does not travel on the diagnostic logging bus and is never
//! filtered by a log level (plan-70 decision 11).
//!
//! UI-independent: no egui here (the status badge polls [`status`]).

mod event;
#[cfg(feature = "otlp")]
mod otlp;
mod queue;
mod sender;
mod syslog;
mod transfers;
mod xml;

pub use transfers::{Instance, exported, flush_transfers, transferred};

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use chrono::Utc;
use log::{error, info, warn};

pub use event::{
    AlertKind, AlertSubject, AuditEvent, Direction, Outcome, PatientRef, Peer,
    QUERY_TRANSFER_SYNTAX, QueryRecord, file_uri,
};

use crate::config::AtnaSettings;
use queue::{NewMessage, Queue};

/// The repository link, as the settings page and the status bar show it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum LinkState {
    /// Nothing to send, no link open.
    #[default]
    Idle,
    Connected,
    /// The last connect or write failed; retrying with backoff.
    Failing(String),
    /// Messages are queued but no repository is configured.
    NotConfigured,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    pub enabled: bool,
    pub link: LinkState,
    /// Messages waiting to be sent.
    pub backlog: u64,
    /// Messages dropped because the queue was full, not yet reported to the
    /// repository.
    pub dropped: u64,
}

impl Status {
    /// Whether the status bar should draw attention to the audit trail.
    pub fn needs_attention(&self) -> bool {
        self.dropped > 0
            || (self.backlog > 0
                && matches!(self.link, LinkState::Failing(_) | LinkState::NotConfigured))
    }
}

type Repaint = Box<dyn Fn() + Send + Sync>;

/// A trace and span ID (lowercase hex), stored with a message for the OTLP
/// transport (decision 11).
pub(crate) type Trace = (String, String);

/// Builds the TLS client configuration for the repository link from the
/// configured identity. The real one trusts the OS roots and the pinned
/// certificates; tests substitute one that trusts their own CA.
pub(crate) type TlsConfigFn = Arc<
    dyn Fn(Option<crate::backend::tls::ClientIdentity>) -> Result<Arc<rustls::ClientConfig>, String>
        + Send
        + Sync,
>;

fn default_tls_config() -> TlsConfigFn {
    Arc::new(crate::backend::tls::build_rustls_client_config)
}

/// State shared by `emit` callers and the sender thread.
pub(crate) struct Shared {
    settings: Mutex<AtnaSettings>,
    /// Bumped on every settings change: the sender reconnects.
    generation: AtomicU64,
    queue_path: PathBuf,
    queue: Mutex<Option<Arc<Queue>>>,
    user: String,
    host: String,
    pid: u32,
    wake: Mutex<Wake>,
    cond: Condvar,
    status: Mutex<Status>,
    repaint: Mutex<Option<Repaint>>,
    done: Mutex<Option<Receiver<()>>>,
    pub(crate) tls_config: TlsConfigFn,
    /// Let the OTLP transport use plain `http://` to this machine. Only the
    /// tests set it: audit messages name patients (plan-70 §3).
    #[cfg_attr(not(feature = "otlp"), allow(dead_code))]
    pub(crate) otlp_loopback_http: bool,
}

#[derive(Default)]
struct Wake {
    pending: bool,
    stop: Option<Instant>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    fn new(settings: AtnaSettings, queue_path: PathBuf) -> Self {
        Self {
            settings: Mutex::new(settings),
            generation: AtomicU64::new(0),
            queue_path,
            queue: Mutex::new(None),
            user: crate::os_identity::operator_name(),
            host: crate::os_identity::workstation_name(),
            pid: std::process::id(),
            wake: Mutex::new(Wake::default()),
            cond: Condvar::new(),
            status: Mutex::new(Status::default()),
            repaint: Mutex::new(None),
            done: Mutex::new(None),
            tls_config: default_tls_config(),
            otlp_loopback_http: false,
        }
    }

    /// Record `event` if ATNA mode is on, linked to the current span.
    fn emit(&self, event: &AuditEvent) {
        self.emit_traced(event, crate::logging::otlp::current_trace_ids());
    }

    fn emit_traced(&self, event: &AuditEvent, trace: Option<Trace>) {
        if !lock(&self.settings).enabled {
            return;
        }
        if let Err(e) = self.enqueue(event, trace) {
            error!("[AUDIT] cannot record {}: {e}", event.summary());
        }
    }

    fn reconfigure(&self, new: &AtnaSettings) {
        let old = self.settings();
        if old == *new {
            return;
        }
        let subject = || AlertSubject::config_file("settings.toml");
        let set = || *lock(&self.settings) = new.clone();
        let result = match (old.enabled, new.enabled) {
            (true, false) => {
                // Queued while still configured, so it goes out like any other.
                let r = self.enqueue_here(&AuditEvent::security_alert(
                    AlertKind::AuditRecordingStopped,
                    Outcome::Success,
                    subject(),
                    "ATNA mode was switched off in the settings",
                ));
                set();
                r
            }
            (false, true) => {
                set();
                self.enqueue_here(&AuditEvent::security_alert(
                    AlertKind::AuditRecordingStarted,
                    Outcome::Success,
                    subject(),
                    "ATNA mode was switched on in the settings",
                ))
            }
            (true, true) => {
                set();
                self.enqueue_here(&AuditEvent::security_alert(
                    AlertKind::SecurityConfiguration,
                    Outcome::Success,
                    subject(),
                    format!(
                        "Audit settings changed: {}",
                        changed_fields(&old, new).join(", ")
                    ),
                ))
            }
            (false, false) => {
                set();
                Ok(())
            }
        };
        if let Err(e) = result {
            error!("[AUDIT] cannot record the settings change: {e}");
        }
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.notify();
    }

    pub(crate) fn settings(&self) -> AtnaSettings {
        lock(&self.settings).clone()
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// The queue, opening (and creating) it on first use.
    fn queue(&self) -> Result<Arc<Queue>, String> {
        let mut q = lock(&self.queue);
        if let Some(q) = q.as_ref() {
            return Ok(Arc::clone(q));
        }
        let opened = Arc::new(Queue::open(&self.queue_path)?);
        *q = Some(Arc::clone(&opened));
        Ok(opened)
    }

    /// The queue if it is open, or exists on disk (a backlog from an earlier
    /// session): never creates the file for a user who never enabled ATNA.
    pub(crate) fn queue_if_open(&self) -> Option<Arc<Queue>> {
        if lock(&self.queue).is_none() && !self.queue_path.exists() {
            return None;
        }
        self.queue().map_err(|e| warn!("[AUDIT] {e}")).ok()
    }

    fn context(&self, settings: &AtnaSettings) -> xml::Context {
        xml::Context {
            source_id: settings
                .audit_source_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&self.host)
                .to_owned(),
            site_id: settings
                .enterprise_site_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            user: self.user.clone(),
            host: self.host.clone(),
            pid: self.pid,
        }
    }

    pub(crate) fn syslog_header(&self, settings: &AtnaSettings) -> syslog::Header {
        syslog::Header {
            hostname: self.host.clone(),
            app_name: xml::APP_NAME.to_owned(),
            procid: self.pid.to_string(),
            msgid: settings.msgid.trim().to_owned(),
        }
    }

    /// Write `event` to the queue, whether or not ATNA mode is on: the gate
    /// is in [`emit`]. Used directly for the messages that must go out while
    /// switching off (Audit Recording Stopped).
    fn enqueue(&self, event: &AuditEvent, trace: Option<Trace>) -> Result<(), String> {
        let settings = self.settings();
        let now = Utc::now();
        let msg = self.message(event, &settings, now, trace);
        let queue = self.queue()?;
        let dropped = queue.push(&msg, settings.queue_cap)?;
        if dropped > 0 {
            error!("[AUDIT] audit queue full: dropped the {dropped} oldest message(s)");
        }
        info!("[AUDIT] queued {}", event.summary());
        self.refresh_counts(&queue);
        self.notify();
        Ok(())
    }

    /// `event` as a queue row, written at `now`.
    fn message(
        &self,
        event: &AuditEvent,
        settings: &AtnaSettings,
        now: chrono::DateTime<Utc>,
        trace: Option<Trace>,
    ) -> NewMessage {
        // Only the OTLP transport uses them; A.5 has no field for them.
        let (trace_id, span_id) = trace.unzip();
        NewMessage {
            created: now,
            event_id: event.event_id().code.to_owned(),
            event_type: event.event_type().map_or("", |c| c.code).to_owned(),
            action: event.action().code().to_owned(),
            outcome: event.outcome().code(),
            trace_id,
            span_id,
            xml: xml::to_xml(event, &self.context(settings), now),
        }
    }

    /// [`Self::enqueue`], linked to the current span.
    fn enqueue_here(&self, event: &AuditEvent) -> Result<(), String> {
        self.enqueue(event, crate::logging::otlp::current_trace_ids())
    }

    fn notify(&self) {
        lock(&self.wake).pending = true;
        self.cond.notify_all();
    }

    pub(crate) fn stop_deadline(&self) -> Option<Instant> {
        lock(&self.wake).stop
    }

    /// Sleep until notified, or for `timeout`.
    pub(crate) fn wait(&self, timeout: Option<Duration>) {
        let mut wake = lock(&self.wake);
        if !wake.pending {
            wake = match timeout {
                Some(t) => {
                    self.cond
                        .wait_timeout(wake, t)
                        .unwrap_or_else(|e| e.into_inner())
                        .0
                }
                None => self.cond.wait(wake).unwrap_or_else(|e| e.into_inner()),
            };
        }
        wake.pending = false;
    }

    fn update_status(&self, f: impl FnOnce(&mut Status)) {
        let changed = {
            let mut s = lock(&self.status);
            let before = s.clone();
            f(&mut s);
            *s != before
        };
        if changed && let Some(repaint) = lock(&self.repaint).as_ref() {
            repaint();
        }
    }

    pub(crate) fn set_link(&self, link: LinkState) {
        self.update_status(|s| s.link = link);
    }

    pub(crate) fn refresh_counts(&self, queue: &Queue) {
        let backlog = queue.len().unwrap_or(0);
        let dropped = queue.dropped().unwrap_or(0);
        self.update_status(|s| {
            s.backlog = backlog;
            s.dropped = dropped;
        });
    }

    /// Once the repository is reachable again after the queue overflowed,
    /// say so in the trail itself (plan-70 decision 4).
    pub(crate) fn report_overflow(&self, queue: &Queue) {
        let Ok(n) = queue.dropped() else { return };
        if n == 0 {
            return;
        }
        let cap = self.settings().queue_cap;
        let event = AuditEvent::security_alert(
            AlertKind::AuditRecordingStopped,
            Outcome::SeriousFailure,
            AlertSubject::config_file(QUEUE_FILE),
            format!(
                "{n} audit message(s) were dropped: the local queue reached its limit of \
                 {cap} while the audit repository could not be reached"
            ),
        );
        match self.enqueue(&event, None) {
            Ok(()) => {
                if let Err(e) = queue.forget_dropped(n) {
                    warn!("[AUDIT] {e}");
                }
            }
            Err(e) => error!("[AUDIT] cannot queue the overflow alert: {e}"),
        }
    }
}

const QUEUE_FILE: &str = "audit_queue.db";

static AUDIT: OnceLock<Arc<Shared>> = OnceLock::new();

/// Start the audit trail: call once at startup, before anything can emit.
/// Starts the sender thread and, in ATNA mode, records Application Start.
pub fn init(settings: &AtnaSettings) {
    let shared = Arc::new(Shared::new(
        settings.clone(),
        crate::config::config_dir().join(QUEUE_FILE),
    ));
    let (tx, rx) = channel();
    *lock(&shared.done) = Some(rx);
    let thread_shared = Arc::clone(&shared);
    if let Err(e) = std::thread::Builder::new()
        .name("audit-sender".to_owned())
        .spawn(move || sender::run(thread_shared, tx))
    {
        error!("[AUDIT] cannot start the audit sender: {e}");
    }
    if AUDIT.set(shared).is_err() {
        warn!("[AUDIT] audit trail initialised twice; keeping the first");
        return;
    }
    if settings.enabled {
        for p in settings.problems() {
            warn!("[AUDIT] ATNA mode is on, but: {p}");
        }
        emit(AuditEvent::ApplicationActivity {
            start: true,
            note: None,
        });
    }
}

/// Record `event` in ATNA mode; nothing otherwise. Never blocks on the
/// network. A failure to queue is logged as an error: it is the one thing
/// that loses an audit record.
pub fn emit(event: AuditEvent) {
    if let Some(shared) = AUDIT.get() {
        shared.emit(&event);
    }
}

/// [`emit`] for a message sent outside the span of the work it records (the
/// transfer aggregator), with that work's trace.
pub(crate) fn emit_traced(event: AuditEvent, trace: Option<Trace>) {
    if let Some(shared) = AUDIT.get() {
        shared.emit_traced(&event, trace);
    }
}

/// Record a query this application sent to `peer` (plan-70 §4): `ok` when
/// it was answered, not when it failed or was refused. Callers that would
/// have to encode the query first check [`is_enabled`] before doing so.
pub fn query(peer: Peer, query: QueryRecord, ok: bool) {
    emit(AuditEvent::Query {
        peer,
        query,
        outcome: if ok {
            Outcome::Success
        } else {
            Outcome::SeriousFailure
        },
    });
}

pub fn is_enabled() -> bool {
    AUDIT.get().is_some_and(|s| lock(&s.settings).enabled)
}

/// The audit trail's state for the UI; `None` before [`init`].
pub fn status() -> Option<Status> {
    let shared = AUDIT.get()?;
    let mut s = lock(&shared.status).clone();
    s.enabled = lock(&shared.settings).enabled;
    Some(s)
}

/// Called whenever [`status`] changes (the UI asks for a repaint).
pub fn set_repaint(f: impl Fn() + Send + Sync + 'static) {
    if let Some(shared) = AUDIT.get() {
        *lock(&shared.repaint) = Some(Box::new(f));
    }
}

/// Apply changed ATNA settings. Switching the mode is itself audited
/// (Audit Recording Started / Stopped), and so is any other change while it
/// is on (Security Configuration).
pub fn reconfigure(new: &AtnaSettings) {
    if let Some(shared) = AUDIT.get() {
        shared.reconfigure(new);
    }
}

/// Names of the settings that differ, for the Security Configuration alert.
fn changed_fields(old: &AtnaSettings, new: &AtnaSettings) -> Vec<&'static str> {
    let mut out = Vec::new();
    let mut check = |changed: bool, name| {
        if changed {
            out.push(name);
        }
    };
    check(old.arr_host != new.arr_host, "repository host");
    check(old.arr_port != new.arr_port, "repository port");
    check(old.transport != new.transport, "transport");
    check(old.otlp_endpoint != new.otlp_endpoint, "OTLP endpoint");
    check(
        old.tls_client_cert != new.tls_client_cert,
        "client certificate",
    );
    check(old.tls_client_key != new.tls_client_key, "client key");
    check(
        old.audit_source_id != new.audit_source_id,
        "audit source ID",
    );
    check(
        old.enterprise_site_id != new.enterprise_site_id,
        "enterprise site ID",
    );
    check(old.msgid != new.msgid, "syslog MSGID");
    check(old.audit_viewing != new.audit_viewing, "audit viewing");
    check(old.queue_cap != new.queue_cap, "queue limit");
    out
}

/// Stop the sender, giving it up to `timeout` to send what is queued. What
/// is left stays in the queue and goes out at the next start.
pub fn shutdown(timeout: Duration) {
    let Some(shared) = AUDIT.get() else { return };
    lock(&shared.wake).stop = Some(Instant::now() + timeout);
    shared.notify();
    if let Some(rx) = lock(&shared.done).take() {
        let _ = rx.recv_timeout(timeout + Duration::from_millis(200));
    }
}

/// Send one Application Activity message straight to the repository (or
/// collector) that `settings` describe, not through the queue: the settings
/// page's Test button. Blocking; run it off the UI thread.
pub fn send_test(settings: &AtnaSettings) -> Result<String, String> {
    send_test_with(&Shared::new(settings.clone(), PathBuf::new()))
}

fn send_test_with(shared: &Shared) -> Result<String, String> {
    let settings = &shared.settings();
    let now = Utc::now();
    let event = AuditEvent::ApplicationActivity {
        start: true,
        note: Some("Connection test from the DICOM Browser settings".to_owned()),
    };
    let row = shared.message(&event, settings, now, None);
    let hint = |e: String| {
        if crate::backend::tls::looks_like_certificate_error(&e) {
            format!(
                "{e} — if the repository uses a private CA, import its certificate in \
                 Connection Settings (TLS trust store)"
            )
        } else {
            e
        }
    };
    if settings.transport == crate::config::AuditTransport::Otlp {
        return send_test_otlp(shared, settings, row).map_err(hint);
    }
    let message = syslog::message(&shared.syslog_header(settings), &row.xml, now, 0);
    let (host, port) = settings
        .arr_address()
        .ok_or("No Audit Record Repository host and port.")?;
    let mut link = sender::Link::connect(settings, shared).map_err(hint)?;
    link.send(&message)?;
    Ok(format!(
        "Test message sent to {host}:{port} ({}, {} bytes)",
        link.describe(),
        message.len()
    ))
}

#[cfg(feature = "otlp")]
fn send_test_otlp(
    shared: &Shared,
    settings: &AtnaSettings,
    row: NewMessage,
) -> Result<String, String> {
    let exporter = otlp::Exporter::new(settings, shared.otlp_loopback_http)?;
    let bytes = row.xml.len();
    let row = row.queued(0);
    let ctx = otlp::Context {
        source_id: shared.context(settings).source_id,
        header: shared.syslog_header(settings),
    };
    exporter.export(std::slice::from_ref(&row), &ctx)?;
    Ok(format!(
        "Test message accepted ({}, {bytes} bytes of audit XML)",
        exporter.describe()
    ))
}

#[cfg(not(feature = "otlp"))]
fn send_test_otlp(_: &Shared, _: &AtnaSettings, _: NewMessage) -> Result<String, String> {
    Err("This build has no OTLP support (cargo feature \"otlp\").".to_owned())
}

#[cfg(test)]
mod tests;
