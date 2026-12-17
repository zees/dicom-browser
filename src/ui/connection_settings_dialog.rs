use std::collections::HashMap;
use std::sync::mpsc;

use egui::{Button, CollapsingHeader, ComboBox, Grid, ScrollArea, Ui};

use crate::config::{
    ArchiveCacheMode, Connection, DicomWebConfig, DimseConfig, FhirConfig, FileSystemConfig,
    InstanceEncoding, RetrieveMethod, RetrieveMode, RtMetadataQuery, StoreLayout, WatchMode,
};
use crate::rt_bundle_cache::{QueryVerdict, RtBundleCache, RtKind};
use crate::sqlite_cache::archive_key;
use crate::ui::tab_strip::dialog_pages;

// ---------------------------------------------------------------------------
// Echo state
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum EchoState {
    Running,
    Ok(String),
    Err(String),
    CertPrompt {
        connection: Box<Connection>,
        error: String,
        diagnostics: Box<crate::backend::tls::CertDiagnostics>,
    },
}

// ---------------------------------------------------------------------------
// Capabilities state
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Capabilities {
    allow_header: Option<String>,
    status: u16,
    has_qido: bool,
    has_wado: bool,
    has_stow: bool,
    has_send: bool,
    qido_mime_types: Vec<String>,
    wado_mime_types: Vec<String>,
    stow_mime_types: Vec<String>,
    send_mime_types: Vec<String>,
    query_parameters: Vec<String>,
    /// The connection's configured instance encoding, to flag when the server
    /// does not list its media type (plan-49). Advisory only.
    instance_encoding: InstanceEncoding,
}

#[derive(Debug, Clone)]
enum CapabilitiesState {
    Running,
    Success(Capabilities),
    Err(String),
}

#[derive(Debug, Clone)]
struct PendingCertDecision {
    idx: usize,
    connection: Connection,
    error: String,
    diagnostics: crate::backend::tls::CertDiagnostics,
}

// ---------------------------------------------------------------------------
// Connection kind selector
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum ConnectionKind {
    Dimse,
    DicomWeb,
    Fhir,
    FileSystem,
}

impl ConnectionKind {
    fn label(&self) -> &'static str {
        match self {
            ConnectionKind::Dimse => "DIMSE",
            ConnectionKind::DicomWeb => "DICOMWeb",
            ConnectionKind::Fhir => "FHIR",
            ConnectionKind::FileSystem => "File System",
        }
    }

    fn from_connection(c: &Connection) -> Self {
        match c {
            Connection::Dimse(_) => ConnectionKind::Dimse,
            Connection::DicomWeb(_) => ConnectionKind::DicomWeb,
            Connection::Fhir(_) => ConnectionKind::Fhir,
            Connection::FileSystem(_) => ConnectionKind::FileSystem,
        }
    }
}

/// Hover text for one [`ArchiveCacheMode`], in the user's terms rather than
/// the plan's (plan-46 §6.1).
///
/// `ProbeStateOnly` gets its honesty note: with no snapshot there is no tree to
/// apply a delta to, so it cannot make *connecting* faster. What it buys is
/// that change markers resume from where the last session left off, and it does
/// so with nothing on disk but an integer.
fn archive_cache_hint(mode: ArchiveCacheMode) -> &'static str {
    match mode {
        ArchiveCacheMode::RememberAndUpdate => {
            "Keep this archive's patient and study list on this computer, so reopening it \
             shows the last known view at once while it is brought up to date in the \
             background.\n\n\
             The list is stored locally — turn this off for archives whose data may not be \
             kept on this workstation. Series, instances and images are never stored by \
             this setting."
        }
        ArchiveCacheMode::ProbeStateOnly => {
            "Store no patient data at all, but remember where this archive's change feed \
             left off.\n\n\
             Connecting is a full query, exactly as with \"Always query in full\" — with no \
             stored list there is nothing to show first. What this adds is that a change \
             made while the app was closed still marks the patient. For a site that \
             forbids patient data at rest."
        }
        ArchiveCacheMode::Off => {
            "Remember nothing about this archive between sessions. Every connect queries \
             it in full.\n\n\
             Switching to this deletes anything already stored for it."
        }
    }
}

/// Whether a service's advertised media types leave `media_type` out.
///
/// An empty list means "not advertised", not "unsupported", so it never flags.
/// Entries may carry parameters (`multipart/related; type="application/dicom"`);
/// the `type=` parameter counts as well as the bare type, so
/// `application/dicom+json` does not pass for `application/dicom` or vice versa.
fn media_type_unlisted(listed: &[String], media_type: &str) -> bool {
    if listed.is_empty() {
        return false;
    }
    !listed.iter().any(|entry| {
        let mut parts = entry.split(';').map(str::trim);
        let bare = parts.next().unwrap_or_default();
        bare.eq_ignore_ascii_case(media_type)
            || parts.any(|p| {
                p.split_once('=').is_some_and(|(k, v)| {
                    k.trim().eq_ignore_ascii_case("type")
                        && v.trim().trim_matches('"').eq_ignore_ascii_case(media_type)
                })
            })
    })
}

// ---------------------------------------------------------------------------
// RT metadata by query (plan-57)
// ---------------------------------------------------------------------------

/// The `rt_metadata_query` choice, and below it what the archive's answers
/// were found to be per RT kind, with a button to check them again.
fn show_rt_metadata_query(ui: &mut Ui, buf: &mut EntryEditBuffer) {
    ui.vertical(|ui| {
        ComboBox::from_id_salt("rt_metadata_query")
            .selected_text(buf.rt_metadata_query.label())
            .width(280.0)
            .show_ui(ui, |ui| {
                for mode in RtMetadataQuery::ALL {
                    ui.selectable_value(&mut buf.rt_metadata_query, mode, mode.label());
                }
            })
            .response
            .on_hover_text(
                "How the RT Bundles overview learns which plans, structure sets and \
                 doses belong together. Asking by query avoids retrieving every \
                 object; answers are checked once against a real read, and anything \
                 incomplete is retrieved. \"Always retrieve\" is the behaviour of \
                 earlier versions.",
            );
        let Some((key, verdicts)) = &mut buf.rt_query_verdicts else {
            return;
        };
        let line = RtKind::ALL
            .iter()
            .zip(verdicts.iter())
            .map(|(kind, v)| {
                let what = match kind {
                    RtKind::Plan => "plans",
                    RtKind::Struct => "structure sets",
                    RtKind::Dose => "doses",
                    RtKind::Kos => "key object selections",
                };
                let state = match v {
                    Some(QueryVerdict::Verified) => "verified",
                    Some(QueryVerdict::Unsupported) => "not supported",
                    None => "not yet checked",
                };
                format!("{what}: {state}")
            })
            .collect::<Vec<_>>()
            .join(" · ");
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new(line).small().weak());
            if verdicts.iter().any(Option::is_some)
                && ui
                    .small_button("Re-check")
                    .on_hover_text(
                        "Forget what was found, so the next RT Bundles overview of this \
                         archive checks its answers again",
                    )
                    .clicked()
            {
                *verdicts = [None; 3];
                // Off the UI thread, like the other cache writes.
                let key = key.clone();
                std::thread::spawn(move || {
                    RtBundleCache::open_default().forget_query_verdicts(&key);
                });
            }
        });
    });
}

// ---------------------------------------------------------------------------
// Edit buffer
// ---------------------------------------------------------------------------

struct EntryEditBuffer {
    kind: ConnectionKind,
    name: String,
    address: String,
    // Query the archive immediately on connect (all kinds).
    query_on_connect: bool,
    // Search term pre-filled on connect (all kinds); blank = none.
    default_query: String,
    // A Send target, not an archive to browse (#163). Never set for FHIR.
    send_only: bool,
    // DICOMweb — seconds between change-feed polls; "0" disables. Kept as text
    // so a half-typed value does not collapse to a default mid-edit.
    change_poll_secs: String,
    // Remote kinds — what this connection may remember about its archive
    // between sessions (plan-46 §6.1).
    archive_cache: ArchiveCacheMode,
    // Remote kinds — keep retrieved instances in the local instance cache
    // (plan-50 §5.2).
    instance_cache: bool,
    // DICOMweb — how instances travel on retrieve and store (plan-49).
    instance_encoding: InstanceEncoding,
    // DIMSE + DICOMweb — may the RT sweep read RT metadata by query (plan-57).
    rt_metadata_query: RtMetadataQuery,
    // The stored query verdicts of the edited connection's archive, read once
    // when the form opens, with the archive key they belong to. `None` for a
    // new connection or a kind that cannot ask.
    rt_query_verdicts: Option<(String, [Option<QueryVerdict>; 3])>,
    // FileSystem — folder layout used when storing into this connection.
    store_layout: StoreLayout,
    // FileSystem — watch the folder for outside changes while a tab has it open.
    watch: WatchMode,
    // Editable poll interval; kept separate so it survives toggling away from
    // Poll and back.
    watch_poll_secs: String,
    // Authentication
    jwt_token: String,
    // FHIR — server-reachable callback base URL for subscription webhooks.
    webhook_callback_url: String,
    // DIMSE — retrieval method
    retrieve_method: RetrieveMethod,
    retrieve_mode: RetrieveMode,
    move_aet: String,
    move_port: String,
    // DIMSE - TLS
    use_tls: bool,
    tls_server_name: String,
    // Mutual TLS — applies to DIMSE, DICOMweb and FHIR alike.
    tls_client_cert: String,
    tls_client_key: String,
    // DIMSE — expert
    calling_ae_title: String,
    connection_timeout_secs: String,
    response_timeout_secs: String,
    max_pdu_length: String,
    transfer_pdu_length: String,
    max_associations: String,
    cstore_chunk_size: String,
}

impl Default for EntryEditBuffer {
    fn default() -> Self {
        let defaults = DimseConfig::default();
        Self {
            kind: ConnectionKind::Dimse,
            name: String::new(),
            address: String::new(),
            query_on_connect: defaults.query_on_connect,
            default_query: String::new(),
            send_only: false,
            store_layout: StoreLayout::default(),
            watch: WatchMode::default(),
            watch_poll_secs: WatchMode::DEFAULT_POLL_SECS.to_string(),
            change_poll_secs: DicomWebConfig::DEFAULT_CHANGE_POLL_SECS.to_string(),
            archive_cache: ArchiveCacheMode::default(),
            instance_cache: false,
            instance_encoding: InstanceEncoding::default(),
            rt_metadata_query: RtMetadataQuery::default(),
            rt_query_verdicts: None,
            jwt_token: String::new(),
            webhook_callback_url: String::new(),
            retrieve_method: RetrieveMethod::default(),
            retrieve_mode: RetrieveMode::default(),
            move_aet: String::new(),
            move_port: String::new(),
            use_tls: defaults.use_tls,
            tls_server_name: defaults.tls_server_name.unwrap_or_default(),
            tls_client_cert: defaults.tls_client_cert.unwrap_or_default(),
            tls_client_key: defaults.tls_client_key.unwrap_or_default(),
            calling_ae_title: defaults.calling_ae_title,
            connection_timeout_secs: defaults.connection_timeout_secs.to_string(),
            response_timeout_secs: defaults.response_timeout_secs.to_string(),
            max_pdu_length: defaults.max_pdu_length.to_string(),
            transfer_pdu_length: defaults.transfer_pdu_length.to_string(),
            max_associations: defaults.max_associations.to_string(),
            cstore_chunk_size: defaults.cstore_chunk_size.to_string(),
        }
    }
}

impl EntryEditBuffer {
    /// The change-feed poll interval as edited.
    ///
    /// `0` is meaningful (polling off), so unlike `watch_mode` a zero is kept.
    /// Unparseable text falls back to the default rather than to `0`: a typo
    /// should not silently switch the feature off.
    fn change_poll_secs(&self) -> u64 {
        let text = self.change_poll_secs.trim();
        if text.is_empty() {
            return DicomWebConfig::DEFAULT_CHANGE_POLL_SECS;
        }
        text.parse::<u64>()
            .unwrap_or(DicomWebConfig::DEFAULT_CHANGE_POLL_SECS)
    }

    /// The watch mode as configured, folding the edited poll interval back in.
    fn watch_mode(&self) -> WatchMode {
        match self.watch {
            WatchMode::Poll { .. } => WatchMode::Poll {
                secs: self
                    .watch_poll_secs
                    .trim()
                    .parse::<u32>()
                    .ok()
                    .filter(|s| *s > 0)
                    .unwrap_or(WatchMode::DEFAULT_POLL_SECS),
            },
            other => other,
        }
    }

    fn from_connection(c: &Connection) -> Self {
        let mut buf = Self {
            kind: ConnectionKind::from_connection(c),
            ..Self::default()
        };
        buf.name = c.name().unwrap_or("").to_owned();
        buf.address = c.address().to_owned();
        buf.query_on_connect = c.query_on_connect();
        buf.default_query = c.default_query().unwrap_or("").to_owned();
        buf.send_only = c.send_only();
        buf.archive_cache = c.archive_cache();
        buf.instance_cache = c.instance_cache();
        if matches!(c, Connection::Dimse(_) | Connection::DicomWeb(_)) {
            buf.rt_metadata_query = c.rt_metadata_query();
            // One small read when the form opens, as the settings dialog reads
            // the cache sizes.
            let key = archive_key(c);
            let cache = RtBundleCache::open_default();
            let verdicts = RtKind::ALL.map(|k| cache.query_verdict(&key, k));
            buf.rt_query_verdicts = Some((key, verdicts));
        }
        if let Connection::DicomWeb(d) = c {
            buf.change_poll_secs = d.change_poll_secs.to_string();
            buf.instance_encoding = d.instance_encoding;
        }
        if let Connection::FileSystem(d) = c {
            buf.store_layout = d.store_layout;
            buf.watch = d.watch;
            if let WatchMode::Poll { secs } = d.watch {
                buf.watch_poll_secs = secs.to_string();
            }
        }
        if let Connection::DicomWeb(d) = c {
            buf.jwt_token = d.jwt_token.clone().unwrap_or_default();
            buf.tls_client_cert = d.tls_client_cert.clone().unwrap_or_default();
            buf.tls_client_key = d.tls_client_key.clone().unwrap_or_default();
        }
        if let Connection::Fhir(d) = c {
            buf.jwt_token = d.jwt_token.clone().unwrap_or_default();
            buf.webhook_callback_url = d.webhook_callback_url.clone().unwrap_or_default();
            buf.tls_client_cert = d.tls_client_cert.clone().unwrap_or_default();
            buf.tls_client_key = d.tls_client_key.clone().unwrap_or_default();
        }
        if let Connection::Dimse(d) = c {
            buf.jwt_token = d.jwt_token.clone().unwrap_or_default();
            buf.retrieve_method = d.retrieve_method.clone();
            buf.retrieve_mode = d.retrieve_mode.clone();
            buf.move_aet = d.move_aet.clone().unwrap_or_default();
            buf.move_port = d.move_port.map(|p| p.to_string()).unwrap_or_default();
            buf.use_tls = d.use_tls;
            buf.tls_server_name = d.tls_server_name.clone().unwrap_or_default();
            buf.tls_client_cert = d.tls_client_cert.clone().unwrap_or_default();
            buf.tls_client_key = d.tls_client_key.clone().unwrap_or_default();
            buf.calling_ae_title = d.calling_ae_title.clone();
            buf.connection_timeout_secs = d.connection_timeout_secs.to_string();
            buf.response_timeout_secs = d.response_timeout_secs.to_string();
            buf.max_pdu_length = d.max_pdu_length.to_string();
            buf.transfer_pdu_length = d.transfer_pdu_length.to_string();
            buf.max_associations = d.max_associations.to_string();
            buf.cstore_chunk_size = d.cstore_chunk_size.to_string();
        }
        buf
    }

    fn to_connection(&self) -> Connection {
        let name = {
            let n = self.name.trim().to_owned();
            if n.is_empty() { None } else { Some(n) }
        };
        let mut address = self.address.trim().trim_end_matches('/').to_owned();
        let mut use_tls = self.use_tls;
        if let Some(stripped) = address.strip_prefix("dimses://") {
            address = stripped.to_owned();
            use_tls = true;
        } else if let Some(stripped) = address.strip_prefix("dimse://") {
            address = stripped.to_owned();
            use_tls = false;
        }
        let jwt_token = {
            let t = self.jwt_token.trim().to_owned();
            if t.is_empty() { None } else { Some(t) }
        };
        let default_query = {
            let q = self.default_query.trim().to_owned();
            if q.is_empty() { None } else { Some(q) }
        };
        match self.kind {
            ConnectionKind::DicomWeb => Connection::DicomWeb(DicomWebConfig {
                name,
                address,
                jwt_token,
                tls_client_cert: self.client_cert(),
                tls_client_key: self.client_key(),
                query_on_connect: self.query_on_connect,
                default_query: default_query.clone(),
                send_only: self.send_only,
                change_poll_secs: self.change_poll_secs(),
                archive_cache: self.archive_cache,
                instance_cache: self.instance_cache,
                instance_encoding: self.instance_encoding,
                rt_metadata_query: self.rt_metadata_query,
            }),
            ConnectionKind::Fhir => Connection::Fhir(FhirConfig {
                name,
                address,
                jwt_token,
                tls_client_cert: self.client_cert(),
                tls_client_key: self.client_key(),
                query_on_connect: self.query_on_connect,
                default_query: default_query.clone(),
                webhook_callback_url: {
                    let u = self.webhook_callback_url.trim().to_owned();
                    if u.is_empty() { None } else { Some(u) }
                },
                archive_cache: self.archive_cache,
                instance_cache: self.instance_cache,
            }),
            ConnectionKind::FileSystem => Connection::FileSystem(FileSystemConfig {
                name,
                address,
                query_on_connect: self.query_on_connect,
                default_query: default_query.clone(),
                send_only: self.send_only,
                store_layout: self.store_layout,
                watch: self.watch_mode(),
            }),
            ConnectionKind::Dimse => Connection::Dimse(DimseConfig {
                name,
                address,
                jwt_token,
                query_on_connect: self.query_on_connect,
                default_query: default_query.clone(),
                send_only: self.send_only,
                archive_cache: self.archive_cache,
                instance_cache: self.instance_cache,
                rt_metadata_query: self.rt_metadata_query,
                retrieve_method: self.retrieve_method.clone(),
                retrieve_mode: self.retrieve_mode.clone(),
                move_aet: {
                    let s = self.move_aet.trim().to_owned();
                    if s.is_empty() { None } else { Some(s) }
                },
                move_port: self.move_port.trim().parse().ok(),
                use_tls,
                tls_server_name: {
                    let s = self.tls_server_name.trim().to_owned();
                    if s.is_empty() { None } else { Some(s) }
                },
                tls_client_cert: self.client_cert(),
                tls_client_key: self.client_key(),
                calling_ae_title: self.calling_ae_title.trim().to_owned(),
                connection_timeout_secs: self.connection_timeout_secs.trim().parse().unwrap_or(10),
                response_timeout_secs: self.response_timeout_secs.trim().parse().unwrap_or(0),
                max_pdu_length: self.max_pdu_length.trim().parse().unwrap_or(262_144),
                transfer_pdu_length: self.transfer_pdu_length.trim().parse().unwrap_or(0),
                max_associations: self.max_associations.trim().parse().unwrap_or(10),
                cstore_chunk_size: self.cstore_chunk_size.trim().parse().unwrap_or(25),
            }),
        }
    }

    fn client_cert(&self) -> Option<String> {
        let s = self.tls_client_cert.trim().to_owned();
        if s.is_empty() { None } else { Some(s) }
    }

    fn client_key(&self) -> Option<String> {
        let s = self.tls_client_key.trim().to_owned();
        if s.is_empty() { None } else { Some(s) }
    }

    fn aet_is_ret_format(&self) -> bool {
        let aet = self.move_aet.trim();
        aet.starts_with("RET") && aet[3..].parse::<u32>().is_ok()
    }

    /// A send-only target (#163) is never queried or retrieved from, so every
    /// browse/retrieve setting is hidden and exempt from validation. FHIR
    /// cannot be one.
    fn is_send_only(&self) -> bool {
        self.send_only && self.kind != ConnectionKind::Fhir
    }

    fn move_port_error(&self) -> bool {
        !self.is_send_only()
            && self.retrieve_method == RetrieveMethod::CMove
            && !self.move_port.trim().is_empty()
            && self.move_port.trim().parse::<u16>().is_err()
    }

    fn name_error(&self) -> bool {
        self.name.trim().is_empty()
    }

    fn is_valid(&self) -> bool {
        if self.name.trim().is_empty() || self.address.trim().is_empty() {
            return false;
        }
        if self.kind == ConnectionKind::Dimse
            && self.retrieve_method == RetrieveMethod::CMove
            && !self.is_send_only()
        {
            let port = self.move_port.trim();
            if port.is_empty() {
                return self.aet_is_ret_format();
            } else if port.parse::<u16>().is_err() {
                return false;
            }
        }
        true
    }
}

// ---------------------------------------------------------------------------
// Dialog
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Connections,
    PushDestinations,
    TlsCertificates,
}

pub struct ConnectionSettingsDialog {
    pub open: bool,
    active_tab: Tab,
    /// Size of the Connections page with its form closed, applied as the
    /// minimum size of every page so switching tabs never resizes the window.
    page_min_size: egui::Vec2,
    edit_idx: Option<usize>,
    buffer: EntryEditBuffer,
    show_form: bool,
    /// Echo result per connection index.
    echo_states: HashMap<usize, EchoState>,
    cert_prompt: Option<PendingCertDecision>,
    tls_message: Option<String>,
    /// Leaf-certificate summary for the client-certificate path in the edit
    /// buffer, keyed by that path. Immediate mode redraws every frame, so the
    /// file must not be re-read each time.
    client_cert_info: Option<(String, Result<crate::backend::tls::CertInfo, String>)>,
    echo_tx: mpsc::Sender<(usize, EchoState)>,
    echo_rx: mpsc::Receiver<(usize, EchoState)>,
    capabilities_states: HashMap<usize, CapabilitiesState>,
    capabilities_tx: mpsc::Sender<(usize, CapabilitiesState)>,
    capabilities_rx: mpsc::Receiver<(usize, CapabilitiesState)>,
    capabilities_dialog_idx: Option<usize>,
    /// Connections that have stopped existing at their old address — deleted,
    /// or edited to point somewhere else. The app drains this to evict their
    /// cached data; the dialog itself knows nothing about caches.
    pub dropped: Vec<Connection>,
    /// Connections whose [`ArchiveCacheMode`] was just changed, as saved.
    ///
    /// Switching a cache off must **discard what it holds**, not merely stop
    /// adding to it — anything else leaves patient data on disk for a user who
    /// explicitly said no (plan-46 §6.1). The app drains this and applies the
    /// new mode to that archive; the dialog still knows nothing about caches.
    pub cache_mode_changed: Vec<Connection>,
    /// Connections whose *Cache retrieved images* switch was just changed, as
    /// saved. Switching it off deletes that archive's cached instances
    /// (plan-50 §5.3); the app drains this.
    pub instance_cache_changed: Vec<Connection>,
}

impl Default for ConnectionSettingsDialog {
    fn default() -> Self {
        let (echo_tx, echo_rx) = mpsc::channel();
        let (capabilities_tx, capabilities_rx) = mpsc::channel();
        Self {
            open: false,
            active_tab: Tab::Connections,
            page_min_size: egui::Vec2::ZERO,
            edit_idx: None,
            buffer: EntryEditBuffer::default(),
            show_form: false,
            echo_states: HashMap::new(),
            cert_prompt: None,
            tls_message: None,
            client_cert_info: None,
            echo_tx,
            echo_rx,
            capabilities_states: HashMap::new(),
            capabilities_tx,
            capabilities_rx,
            capabilities_dialog_idx: None,
            dropped: Vec::new(),
            cache_mode_changed: Vec::new(),
            instance_cache_changed: Vec::new(),
        }
    }
}

impl ConnectionSettingsDialog {
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        entries: &mut Vec<Connection>,
        send_destinations: &mut Vec<crate::config::SendDestination>,
    ) -> bool {
        // Drain completed echo results.
        while let Ok((idx, state)) = self.echo_rx.try_recv() {
            match state {
                EchoState::CertPrompt {
                    connection,
                    error,
                    diagnostics,
                } => {
                    self.echo_states.insert(idx, EchoState::Err(error.clone()));
                    self.cert_prompt = Some(PendingCertDecision {
                        idx,
                        connection: *connection,
                        error,
                        diagnostics: *diagnostics,
                    });
                }
                other => {
                    self.echo_states.insert(idx, other);
                }
            }
            ctx.request_repaint();
        }

        while let Ok((idx, state)) = self.capabilities_rx.try_recv() {
            self.capabilities_states.insert(idx, state);
            ctx.request_repaint();
        }

        let mut changed = false;
        if !self.open {
            return false;
        }
        let mut open = self.open;
        egui::Window::new("Connection Settings")
            .open(&mut open)
            .resizable(true)
            .min_width(660.0)
            .show(ctx, |ui| {
                changed = self.show_contents(ui, entries, send_destinations);
            });
        self.open = open;
        let cert_changed = self.show_cert_prompt(ctx, entries);
        self.show_capabilities_dialog(ctx);
        changed || cert_changed
    }

    fn show_contents(
        &mut self,
        ui: &mut Ui,
        entries: &mut Vec<Connection>,
        send_destinations: &mut Vec<crate::config::SendDestination>,
    ) -> bool {
        const TABS: [(Tab, &str); 3] = [
            (Tab::Connections, "Connections"),
            (Tab::PushDestinations, "Push Destinations"),
            (Tab::TlsCertificates, "TLS certificates"),
        ];
        let mut changed = false;
        self.active_tab = dialog_pages(ui, self.active_tab, &TABS, |ui, tab| {
            // The window auto-sizes to its page, so the shorter pages would
            // shrink it on every tab switch. Every page claims at least the
            // size of the Connections page (list only, form closed), which is
            // the tallest resting state and the one the dialog opens in.
            // `set_min_size` claims space from the cursor, not from the page's
            // top, so the measurement must start there too or it grows by the
            // offset every frame.
            let start = ui.cursor().min;
            ui.set_min_size(self.page_min_size);
            match tab {
                Tab::Connections => {
                    changed = self.show_connections_tab(ui, entries);
                    if !self.show_form {
                        let used = ui.min_rect().max - start;
                        self.page_min_size = self.page_min_size.max(used);
                    }
                }
                Tab::PushDestinations => changed = show_send_destinations(ui, send_destinations),
                Tab::TlsCertificates => self.show_tls_tab(ui),
            }
        });
        changed
    }

    /// The saved-connection list plus the add/edit form beneath it.
    fn show_connections_tab(&mut self, ui: &mut Ui, entries: &mut Vec<Connection>) -> bool {
        let mut changed = false;
        let mut to_delete: Option<usize> = None;
        let mut to_edit: Option<usize> = None;
        let mut to_echo: Option<usize> = None;
        let mut to_capabilities: Option<usize> = None;

        // ---- Saved connection list ------------------------------------------
        ScrollArea::vertical()
            .max_height(180.0)
            .id_salt("conn_scroll")
            .show(ui, |ui| {
                if entries.is_empty() {
                    ui.label(egui::RichText::new("No saved connections.").weak());
                } else {
                    Grid::new("conn_list")
                        .num_columns(6)
                        .striped(true)
                        .spacing([8.0, 4.0])
                        .show(ui, |ui| {
                            for (i, conn) in entries.iter().enumerate() {
                                ui.label(conn.display_label());
                                let kind = match conn {
                                    // Retrieval is irrelevant for a target.
                                    Connection::Dimse(_) if conn.send_only() => "DIMSE",
                                    Connection::Dimse(d) => match d.retrieve_method {
                                        RetrieveMethod::CGet => "DIMSE C-GET",
                                        RetrieveMethod::CMove => "DIMSE C-MOVE",
                                    },
                                    Connection::DicomWeb(_) => "DICOMWeb",
                                    Connection::Fhir(_) => "FHIR",
                                    Connection::FileSystem(_) => "File System",
                                };
                                if conn.send_only() {
                                    ui.label(format!("{kind} · send only"));
                                } else {
                                    ui.label(kind);
                                }

                                // Echo result indicator + optional capabilities badge
                                ui.horizontal(|ui| {
                                    match self.echo_states.get(&i) {
                                        None => {
                                            ui.label("");
                                        }
                                        Some(EchoState::Running) => {
                                            ui.label(egui::RichText::new("⟳ …").weak());
                                        }
                                        Some(EchoState::Ok(msg)) => {
                                            ui.label(
                                                egui::RichText::new(format!("✓ {msg}")).color(
                                                    egui::Color32::from_rgb(0x2e, 0x8b, 0x57),
                                                ),
                                            )
                                            .on_hover_text(msg);
                                        }
                                        Some(EchoState::Err(msg)) => {
                                            ui.label(
                                                egui::RichText::new("✗ Failed")
                                                    .color(egui::Color32::RED),
                                            )
                                            .on_hover_text(msg);
                                        }
                                        Some(EchoState::CertPrompt { error, .. }) => {
                                            ui.label(
                                                egui::RichText::new("⚠ Cert")
                                                    .color(egui::Color32::DARK_RED),
                                            )
                                            .on_hover_text(error);
                                        }
                                    }
                                    if matches!(conn, Connection::DicomWeb(_)) {
                                        match self.capabilities_states.get(&i) {
                                            Some(CapabilitiesState::Running) => {
                                                ui.label(egui::RichText::new("📋⟳").weak())
                                                    .on_hover_text("Querying capabilities…");
                                            }
                                            Some(CapabilitiesState::Success(caps)) => {
                                                let services: Vec<&str> = [
                                                    caps.has_qido.then_some("QIDO"),
                                                    caps.has_wado.then_some("WADO"),
                                                    caps.has_stow.then_some("STOW"),
                                                    caps.has_send.then_some("SEND"),
                                                ]
                                                .into_iter()
                                                .flatten()
                                                .collect();
                                                let tip = if services.is_empty() {
                                                    format!(
                                                        "HTTP {} — no capabilities body",
                                                        caps.status
                                                    )
                                                } else {
                                                    format!(
                                                        "HTTP {} — {}",
                                                        caps.status,
                                                        services.join(", ")
                                                    )
                                                };
                                                ui.label(egui::RichText::new("📋").color(
                                                    egui::Color32::from_rgb(0x2e, 0x8b, 0x57),
                                                ))
                                                .on_hover_text(tip);
                                            }
                                            Some(CapabilitiesState::Err(msg)) => {
                                                ui.label(
                                                    egui::RichText::new("📋")
                                                        .color(egui::Color32::RED),
                                                )
                                                .on_hover_text(msg.clone());
                                            }
                                            None => {}
                                        }
                                    }
                                });

                                if ui.small_button("🔔 Echo").clicked() {
                                    to_echo = Some(i);
                                }
                                if ui.small_button("✏ Edit").clicked() {
                                    to_edit = Some(i);
                                }
                                if ui.small_button("🗑 Delete").clicked() {
                                    to_delete = Some(i);
                                }
                                ui.end_row();
                            }
                        });
                }
            });

        if let Some(i) = to_echo
            && let Some(conn) = entries.get(i).cloned()
        {
            self.spawn_echo(i, conn);
        }
        if let Some(i) = to_delete {
            let removed = entries.remove(i);
            self.dropped.push(removed);
            self.echo_states.remove(&i);
            self.capabilities_states.remove(&i);
            if self.edit_idx == Some(i) {
                self.show_form = false;
                self.edit_idx = None;
            }
            changed = true;
        }
        if let Some(i) = to_edit {
            self.buffer = EntryEditBuffer::from_connection(&entries[i]);
            self.edit_idx = Some(i);
            self.show_form = true;
        }

        ui.separator();

        if ui.button("+ Add new connection").clicked() {
            self.buffer = EntryEditBuffer::default();
            self.edit_idx = None;
            self.show_form = true;
        }

        // ---- Edit / add form ------------------------------------------------
        if self.show_form {
            ui.add_space(8.0);
            ui.label(
                egui::RichText::new(if self.edit_idx.is_some() {
                    "Edit connection"
                } else {
                    "New connection"
                })
                .strong(),
            );
            // The same check that refuses the connection on open (plan-70 §3),
            // so the operator sees why before trying it.
            if crate::audit::is_enabled()
                && let Some(why) = self.buffer.to_connection().atna_violation()
            {
                ui.colored_label(egui::Color32::from_rgb(230, 140, 0), format!("⚠ {why}"));
            }
            ui.add_space(4.0);

            Grid::new("edit_form")
                .num_columns(2)
                .spacing([8.0, 6.0])
                .show(ui, |ui| {
                    ui.label("Type:");
                    ComboBox::from_id_salt("conn_kind_combo")
                        .selected_text(self.buffer.kind.label())
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.buffer.kind,
                                ConnectionKind::Dimse,
                                "DIMSE",
                            );
                            ui.selectable_value(
                                &mut self.buffer.kind,
                                ConnectionKind::DicomWeb,
                                "DICOMWeb",
                            );
                            ui.selectable_value(
                                &mut self.buffer.kind,
                                ConnectionKind::Fhir,
                                "FHIR",
                            );
                            ui.selectable_value(
                                &mut self.buffer.kind,
                                ConnectionKind::FileSystem,
                                "File System",
                            );
                        });
                    ui.end_row();

                    ui.label("Name:");
                    ui.text_edit_singleline(&mut self.buffer.name);
                    ui.end_row();

                    if self.buffer.name_error() {
                        ui.label("");
                        ui.label(
                            egui::RichText::new("⚠ Name is required")
                                .color(egui::Color32::RED)
                                .small(),
                        );
                        ui.end_row();
                    }

                    ui.label("Address:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.buffer.address)
                            .hint_text("AET@host:port  |  http://…  |  /path")
                            .desired_width(280.0),
                    );
                    ui.end_row();

                    // FHIR is query-only: nothing can be sent to it.
                    if self.buffer.kind != ConnectionKind::Fhir {
                        ui.label("Send target only:");
                        ui.checkbox(&mut self.buffer.send_only, "Only receives data")
                            .on_hover_text(
                                "For a destination that can only receive data. It is \
                                 offered as a target in the Send dialog, but not in the \
                                 address bar or the connection pickers.",
                            );
                        ui.end_row();
                    }
                    let send_only = self.buffer.is_send_only();

                    // Nothing below is queried for a send-only target.
                    if !send_only {
                        ui.label("Query on connect:");
                        ui.checkbox(
                            &mut self.buffer.query_on_connect,
                            "Query immediately after connecting",
                        )
                        .on_hover_text(
                            "When off, connecting only checks that the archive is reachable and \
                         prompts you to search for a patient name or ID.",
                        );
                        ui.end_row();

                        ui.label("Default query:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.buffer.default_query)
                                .hint_text("Patient Name or ID (optional)")
                                .desired_width(280.0),
                        )
                        .on_hover_text(
                            "Filled into the search field when a tab connects to this \
                         archive, and queried right away — even with \"Query on \
                         connect\" off. Clear the search field and press Search to \
                         list everything.",
                        );
                        ui.end_row();
                    }

                    // Directly after "Query on connect", and only for the
                    // remote kinds: a filesystem connection's own index already
                    // is the snapshot (plan-46 §3).
                    if self.buffer.kind != ConnectionKind::FileSystem && !send_only {
                        ui.label("Remember this\narchive:");
                        egui::ComboBox::from_id_salt("archive_cache_mode")
                            .selected_text(self.buffer.archive_cache.label())
                            .width(280.0)
                            .show_ui(ui, |ui| {
                                for mode in ArchiveCacheMode::ALL {
                                    ui.selectable_value(
                                        &mut self.buffer.archive_cache,
                                        mode,
                                        mode.label(),
                                    )
                                    .on_hover_text(archive_cache_hint(mode));
                                }
                            })
                            .response
                            .on_hover_text(archive_cache_hint(self.buffer.archive_cache));
                        ui.end_row();

                        // Beside "Remember this archive", and like it only
                        // for the remote kinds: a filesystem connection's data
                        // is already local (plan-50 §5.2).
                        let global_on = crate::instance_cache::global().is_some();
                        ui.label("Image cache:");
                        ui.vertical(|ui| {
                            ui.add_enabled(
                                global_on,
                                egui::Checkbox::new(
                                    &mut self.buffer.instance_cache,
                                    "Cache retrieved images on this computer",
                                ),
                            )
                            .on_hover_text(
                                "Keep the images retrieved from this archive on this computer,                                  so a series opens again without being downloaded. This stores                                  patient data locally. Switching it off deletes what is stored                                  for this archive.",
                            )
                            .on_disabled_hover_text("Enable the image cache in Settings first.");
                            if !global_on {
                                ui.label(
                                    egui::RichText::new("Enable the image cache in Settings first.")
                                        .small()
                                        .weak(),
                                );
                            }
                        });
                        ui.end_row();
                    }

                    if matches!(
                        self.buffer.kind,
                        ConnectionKind::Dimse | ConnectionKind::DicomWeb
                    ) && !send_only
                    {
                        ui.label("RT metadata:");
                        show_rt_metadata_query(ui, &mut self.buffer);
                        ui.end_row();
                    }

                    if self.buffer.kind == ConnectionKind::DicomWeb && !send_only {
                        ui.label("Change polling:");
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.buffer.change_poll_secs)
                                    .desired_width(60.0),
                            );
                            ui.label("seconds (0 = off)");
                        })
                        .response
                        .on_hover_text(
                            "How often to ask the archive what changed, so patients with new \
                             data are marked in the tree. Only has an effect against a server \
                             that offers a change feed; others are never asked.",
                        );
                        ui.end_row();
                    }

                    // Shown for send-only targets too: STOW-RS uses it.
                    if self.buffer.kind == ConnectionKind::DicomWeb {
                        ui.label("Instance encoding:");
                        ui.vertical(|ui| {
                            egui::ComboBox::from_id_salt("dicomweb_instance_encoding")
                                .selected_text(self.buffer.instance_encoding.label())
                                .width(280.0)
                                .show_ui(ui, |ui| {
                                    for enc in InstanceEncoding::ALL {
                                        ui.selectable_value(
                                            &mut self.buffer.instance_encoding,
                                            enc,
                                            enc.label(),
                                        );
                                    }
                                })
                                .response
                                .on_hover_text(
                                    "How instances are transferred on retrieve (WADO-RS) and \
                                     store (STOW-RS). Queries always use JSON.\n\n\
                                     JSON + bulk data suits servers or gateways that do not \
                                     serve or accept application/dicom. Retrieved objects are \
                                     rebuilt from JSON, so they are equivalent to the stored \
                                     ones but not byte-identical.",
                                );
                            ui.label(
                                egui::RichText::new(match self.buffer.instance_encoding {
                                    InstanceEncoding::Part10 => {
                                        "Part-10 files, as stored. Works with most servers."
                                    }
                                    InstanceEncoding::Json => {
                                        "Metadata as JSON, pixel data fetched separately."
                                    }
                                })
                                .weak()
                                .small(),
                            );
                        });
                        ui.end_row();
                    }

                    if self.buffer.kind == ConnectionKind::FileSystem {
                        ui.label("Store layout:");
                        egui::ComboBox::from_id_salt("fs_store_layout")
                            .selected_text(self.buffer.store_layout.label())
                            .width(280.0)
                            .show_ui(ui, |ui| {
                                for layout in StoreLayout::ALL {
                                    ui.selectable_value(
                                        &mut self.buffer.store_layout,
                                        layout,
                                        layout.label(),
                                    );
                                }
                            })
                            .response
                            .on_hover_text(
                                "Folder structure used when data is stored into this folder:\n\
                                 <patient>/<study>/<series>/<sop-uid>.dcm\n\n\
                                 Applies to newly stored files only — files already in the \
                                 folder are left where they are, and are still found when \
                                 reading.",
                            );
                        ui.end_row();

                        // Only a folder open in a tab is watched.
                        if !send_only {
                            ui.label("Watch folder:");
                            ui.horizontal(|ui| {
                                egui::ComboBox::from_id_salt("fs_watch_mode")
                                    .selected_text(self.buffer.watch.label())
                                    .width(if matches!(self.buffer.watch, WatchMode::Poll { .. }) {
                                        190.0
                                    } else {
                                        280.0
                                    })
                                    .show_ui(ui, |ui| {
                                        for mode in WatchMode::all() {
                                            let selected = self.buffer.watch.same_kind(mode);
                                            if ui.selectable_label(selected, mode.label()).clicked()
                                            {
                                                self.buffer.watch = mode;
                                            }
                                        }
                                    })
                                    .response
                                    .on_hover_text(
                                        "While this folder is open in a tab, notice files added, \
                                     changed or removed by other programs and update the index.\n\n\
                                     Network shares often cannot report changes made by another \
                                     computer — use Poll for those.",
                                    );
                                if matches!(self.buffer.watch, WatchMode::Poll { .. }) {
                                    ui.add(
                                        egui::TextEdit::singleline(
                                            &mut self.buffer.watch_poll_secs,
                                        )
                                        .desired_width(40.0),
                                    )
                                    .on_hover_text(
                                        "Seconds between checks. Each check re-reads the whole \
                                     folder tree, so keep it high on a large archive.",
                                    );
                                    ui.label("s");
                                }
                            });
                            ui.end_row();
                        }
                    }

                    if self.buffer.kind != ConnectionKind::FileSystem {
                        ui.label("JWT token\n(optional):");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.buffer.jwt_token)
                                .password(true)
                                .hint_text("Bearer token for authentication")
                                .desired_width(280.0),
                        );
                        ui.end_row();
                    }

                    if self.buffer.kind == ConnectionKind::Fhir {
                        ui.label("Webhook callback\nURL (optional):");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.buffer.webhook_callback_url)
                                .hint_text("http://this-host:9090")
                                .desired_width(280.0),
                        )
                        .on_hover_text(
                            "Base URL this server should use to reach THIS app for FHIR \
                             subscription notifications (scheme + host + port). The \
                             /webhook/fhir/… path is added automatically. Leave empty to \
                             default to http://localhost:{listener port}.",
                        );
                        ui.end_row();
                    }

                    // HTTP-based kinds negotiate TLS from the URL scheme, so the
                    // client certificate is offered unconditionally — it is only
                    // ever sent if an https:// server actually asks for one.
                    // DIMSE puts these rows under its own "Use TLS" checkbox.
                    if matches!(
                        self.buffer.kind,
                        ConnectionKind::DicomWeb | ConnectionKind::Fhir
                    ) {
                        self.show_client_cert_rows(ui);
                    }
                });

            if self.buffer.kind == ConnectionKind::Dimse {
                Grid::new("dimse_form")
                    .num_columns(2)
                    .spacing([8.0, 6.0])
                    .show(ui, |ui| {
                        // Retrieval settings; nothing is retrieved from a
                        // send-only target.
                        if !self.buffer.is_send_only() {
                            ui.label("Retrieve method:");
                            ComboBox::from_id_salt("retrieve_method_combo")
                                .selected_text(match self.buffer.retrieve_method {
                                    RetrieveMethod::CGet => "C-GET (default)",
                                    RetrieveMethod::CMove => "C-MOVE",
                                })
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(
                                        &mut self.buffer.retrieve_method,
                                        RetrieveMethod::CGet, "C-GET (default)",
                                    );
                                    ui.selectable_value(
                                        &mut self.buffer.retrieve_method,
                                        RetrieveMethod::CMove, "C-MOVE",
                                    );
                                });
                            ui.end_row();

                            if self.buffer.retrieve_method == RetrieveMethod::CMove {
                                ui.label("Local Move AET:");
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.buffer.move_aet)
                                        .hint_text("e.g. MY_SCU"),
                                );
                                ui.end_row();

                                ui.label("Local Move port\n(optional):");
                                ui.vertical(|ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.buffer.move_port)
                                            .hint_text("e.g. 11112"),
                                    );
                                    if self.buffer.aet_is_ret_format() {
                                        ui.label(
                                            egui::RichText::new(
                                                "AET is RET<n> format — port derived automatically if blank.",
                                            )
                                            .small()
                                            .weak(),
                                        );
                                    }
                                });
                                ui.end_row();

                                if self.buffer.move_port_error() {
                                    ui.label("");
                                    ui.label(
                                        egui::RichText::new("⚠ Invalid port number (1–65535)")
                                            .color(egui::Color32::RED)
                                            .small(),
                                    );
                                    ui.end_row();
                                }
                            }

                            // One setting for both methods; only the operation
                            // named in the labels differs.
                            let (series_label, parallel_label) = match self.buffer.retrieve_method {
                                RetrieveMethod::CGet => {
                                    ("Series C-GET (default)", "Parallel instance C-GET")
                                }
                                RetrieveMethod::CMove => {
                                    ("Series C-MOVE (default)", "Parallel instance C-MOVE")
                                }
                            };
                            ui.label("Retrieve mode:");
                            ComboBox::from_id_salt("retrieve_mode_combo")
                                .selected_text(match self.buffer.retrieve_mode {
                                    RetrieveMode::SeriesGet => series_label,
                                    RetrieveMode::ParallelInstanceGet => parallel_label,
                                })
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(
                                        &mut self.buffer.retrieve_mode,
                                        RetrieveMode::SeriesGet, series_label,
                                    );
                                    ui.selectable_value(
                                        &mut self.buffer.retrieve_mode,
                                        RetrieveMode::ParallelInstanceGet, parallel_label,
                                    );
                                });
                            ui.end_row();
                        }

                        ui.label("Use TLS:");
                        ui.checkbox(&mut self.buffer.use_tls, "DIMSE over TLS");
                        ui.end_row();

                        if self.buffer.use_tls {
                            ui.label("TLS server name\n(optional):");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.buffer.tls_server_name)
                                    .hint_text("Hostname for certificate validation"),
                            );
                            ui.end_row();

                            self.show_client_cert_rows(ui);
                        }
                    });

                ui.add_space(4.0);
                CollapsingHeader::new("Expert settings")
                    .id_salt("dimse_expert")
                    .show(ui, |ui| {
                        Grid::new("expert_form")
                            .num_columns(2)
                            .spacing([8.0, 6.0])
                            .show(ui, |ui| {
                                ui.label("Calling AE title:");
                                ui.text_edit_singleline(&mut self.buffer.calling_ae_title);
                                ui.end_row();

                                ui.label("Connect timeout (s):");
                                ui.text_edit_singleline(&mut self.buffer.connection_timeout_secs);
                                ui.end_row();

                                ui.label("Response timeout (s)\n(0 = no timeout):");
                                ui.text_edit_singleline(&mut self.buffer.response_timeout_secs);
                                ui.end_row();

                                ui.label("Max PDU length:");
                                ui.text_edit_singleline(&mut self.buffer.max_pdu_length);
                                ui.end_row();

                                ui.label("Transfer PDU length\n(0 = same as max):");
                                ui.text_edit_singleline(&mut self.buffer.transfer_pdu_length);
                                ui.end_row();

                                ui.label("Max associations:");
                                ui.text_edit_singleline(&mut self.buffer.max_associations);
                                ui.end_row();

                                ui.label("C-STORE batch size\n(instances/association):");
                                ui.text_edit_singleline(&mut self.buffer.cstore_chunk_size);
                                ui.end_row();
                            });
                    });
            }

            if self.buffer.kind == ConnectionKind::DicomWeb {
                ui.add_space(6.0);
                let is_running = matches!(
                    self.edit_idx.and_then(|i| self.capabilities_states.get(&i)),
                    Some(CapabilitiesState::Running)
                );
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            !is_running && self.buffer.is_valid() && self.edit_idx.is_some(),
                            Button::new("📋 Query Capabilities"),
                        )
                        .clicked()
                    {
                        to_capabilities = Some(self.edit_idx.unwrap());
                    }
                    if is_running {
                        ui.label(egui::RichText::new("⟳ Querying…").weak());
                    }
                });
            }

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(self.buffer.is_valid(), Button::new("💾  Save"))
                    .clicked()
                {
                    let conn = self.buffer.to_connection();
                    match self.edit_idx {
                        Some(i) => {
                            // Re-pointing a connection at a different address
                            // orphans everything cached under the old one.
                            let previous = std::mem::replace(&mut entries[i], conn);
                            if archive_key(&previous) != archive_key(&entries[i]) {
                                self.dropped.push(previous.clone());
                            }
                            if previous.archive_cache() != entries[i].archive_cache() {
                                self.cache_mode_changed.push(entries[i].clone());
                            }
                            if previous.instance_cache() != entries[i].instance_cache() {
                                self.instance_cache_changed.push(entries[i].clone());
                            }
                        }
                        None => entries.push(conn),
                    }
                    self.show_form = false;
                    self.edit_idx = None;
                    changed = true;
                }
                if ui.button("Cancel").clicked() {
                    self.show_form = false;
                    self.edit_idx = None;
                }
            });
        }

        if let Some(i) = to_capabilities {
            let cfg = DicomWebConfig {
                address: self.buffer.address.clone(),
                name: None,
                jwt_token: {
                    let t = self.buffer.jwt_token.trim().to_owned();
                    if t.is_empty() { None } else { Some(t) }
                },
                tls_client_cert: self.buffer.client_cert(),
                tls_client_key: self.buffer.client_key(),
                query_on_connect: self.buffer.query_on_connect,
                default_query: None,
                send_only: false,
                change_poll_secs: self.buffer.change_poll_secs(),
                archive_cache: self.buffer.archive_cache,
                instance_cache: false,
                instance_encoding: self.buffer.instance_encoding,
                rt_metadata_query: self.buffer.rt_metadata_query,
            };
            self.spawn_capabilities(i, cfg);
            self.capabilities_dialog_idx = Some(i);
        }

        changed
    }

    /// The global trust store: certificates every TLS connection accepts.
    fn show_tls_tab(&mut self, ui: &mut Ui) {
        ui.label(
            egui::RichText::new(
                "Trusted certificates apply to every TLS connection. A server \
                 certificate that is not trusted is offered for import when an \
                 Echo fails.",
            )
            .small()
            .color(egui::Color32::from_gray(160)),
        );
        ui.add_space(4.0);
        let trust_path = crate::backend::tls::trusted_certs_path();
        let trust_count = crate::backend::tls::count_trusted_certs().unwrap_or(0);
        ui.label(format!("Bundle: {}", trust_path.display()));
        ui.label(format!("Loaded certificates: {trust_count}"));
        if let Some(msg) = &self.tls_message {
            ui.label(msg);
        }
        ui.horizontal(|ui| {
            if ui.button("Import PEM/CRT").clicked() {
                let picked = rfd::FileDialog::new()
                    .add_filter("Certificates", &["pem", "crt", "cer"])
                    .pick_file();
                if let Some(path) = picked {
                    self.tls_message = match crate::backend::tls::import_pem_file(&path) {
                        Ok(count) => Some(format!(
                            "Imported {count} certificate(s) from {}",
                            path.display()
                        )),
                        Err(e) => Some(format!("Import failed: {e}")),
                    };
                }
            }
            if ui.button("Clear local trust store").clicked() {
                self.tls_message = match crate::backend::tls::clear_trusted_certs() {
                    Ok(()) => Some("Cleared local trusted certificate bundle".to_owned()),
                    Err(e) => Some(format!("Clear failed: {e}")),
                };
            }
        });
    }

    /// Client-certificate (mutual TLS) rows, shared by DIMSE, DICOMweb and
    /// FHIR. Only the paths are stored in `connections.toml`; the files are read
    /// when a connection is opened.
    fn show_client_cert_rows(&mut self, ui: &mut Ui) {
        ui.label("Client certificate\n(optional):");
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.buffer.tls_client_cert)
                    .hint_text("PEM chain, leaf first")
                    .desired_width(190.0),
            )
            .on_hover_text(
                "Certificate presented when the server asks for one (mutual TLS). It is \
                 only ever sent if the server requests it, so configuring one is safe \
                 for servers that do not. The private key may be in this same file \
                 (combined PEM) or in a separate file. Encrypted keys and .pfx/.p12 \
                 archives are not supported — convert them with openssl first.",
            );
            if ui.button("Browse…").clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .add_filter("Certificates", &["pem", "crt", "cer"])
                    .pick_file()
            {
                self.buffer.tls_client_cert = path.display().to_string();
            }
            if !self.buffer.tls_client_cert.trim().is_empty() && ui.button("✖").clicked() {
                self.buffer.tls_client_cert.clear();
                self.buffer.tls_client_key.clear();
            }
        });
        ui.end_row();

        if self.buffer.tls_client_cert.trim().is_empty() {
            self.client_cert_info = None;
            return;
        }

        ui.label("Client key\n(optional):");
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.buffer.tls_client_key)
                    .hint_text("Same file as certificate")
                    .desired_width(190.0),
            )
            .on_hover_text("Leave empty when the private key is in the certificate file above.");
            if ui.button("Browse…").clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .add_filter("Keys", &["pem", "key"])
                    .pick_file()
            {
                self.buffer.tls_client_key = path.display().to_string();
            }
        });
        ui.end_row();

        let path = self.buffer.tls_client_cert.trim().to_owned();
        if self.client_cert_info.as_ref().map(|(p, _)| p) != Some(&path) {
            let info = crate::backend::tls::describe_client_identity(&path);
            self.client_cert_info = Some((path, info));
        }
        if let Some((_, result)) = &self.client_cert_info {
            ui.label("");
            match result {
                Ok(info) => {
                    ui.label(
                        egui::RichText::new(format!(
                            "{}\nexpires {}",
                            info.subject, info.not_after
                        ))
                        .small()
                        .weak(),
                    );
                }
                Err(e) => {
                    ui.label(
                        egui::RichText::new(format!("⚠ {e}"))
                            .color(egui::Color32::RED)
                            .small(),
                    );
                }
            }
            ui.end_row();
        }
    }

    fn spawn_echo(&mut self, idx: usize, conn: Connection) {
        self.echo_states.insert(idx, EchoState::Running);
        let tx = self.echo_tx.clone();
        std::thread::spawn(move || {
            let result = crate::backend::echo_connection(&conn);
            let state = match result {
                Ok(msg) => EchoState::Ok(msg),
                Err(msg) => {
                    if let Some(diagnostics) =
                        crate::backend::tls::diagnose_connection_certificate(&conn, &msg)
                    {
                        EchoState::CertPrompt {
                            connection: Box::new(conn.clone()),
                            error: msg,
                            diagnostics: Box::new(diagnostics),
                        }
                    } else {
                        EchoState::Err(msg)
                    }
                }
            };
            let _ = tx.send((idx, state));
        });
    }

    fn spawn_capabilities(&mut self, idx: usize, config: DicomWebConfig) {
        self.capabilities_states
            .insert(idx, CapabilitiesState::Running);
        let tx = self.capabilities_tx.clone();
        std::thread::spawn(move || {
            let state = match crate::backend::dicomweb::query_capabilities(&config) {
                Err(msg) => CapabilitiesState::Err(msg),
                Ok(result) => {
                    let studies = result.body.as_ref().and_then(|b| b.studies.as_ref());
                    let qido = studies.and_then(|s| s.qido_rs.as_ref());
                    let wado = studies.and_then(|s| s.wado_rs.as_ref());
                    let stow = studies.and_then(|s| s.stow_rs.as_ref());
                    let send = studies.and_then(|s| s.send_rs.as_ref());
                    CapabilitiesState::Success(Capabilities {
                        allow_header: result.allow_header,
                        status: result.status,
                        has_qido: qido.is_some(),
                        has_wado: wado.is_some(),
                        has_stow: stow.is_some(),
                        has_send: send.is_some(),
                        qido_mime_types: qido.map(|s| s.mime_types.clone()).unwrap_or_default(),
                        wado_mime_types: wado.map(|s| s.mime_types.clone()).unwrap_or_default(),
                        stow_mime_types: stow.map(|s| s.mime_types.clone()).unwrap_or_default(),
                        send_mime_types: send.map(|s| s.mime_types.clone()).unwrap_or_default(),
                        query_parameters: qido
                            .map(|s| s.query_parameters.clone())
                            .unwrap_or_default(),
                        instance_encoding: config.instance_encoding,
                    })
                }
            };
            let _ = tx.send((idx, state));
        });
    }

    fn show_capabilities_dialog(&mut self, ctx: &egui::Context) {
        let Some(idx) = self.capabilities_dialog_idx else {
            return;
        };
        let mut open = true;
        egui::Window::new("Server Capabilities")
            .open(&mut open)
            .resizable(true)
            .min_width(420.0)
            .show(ctx, |ui| match self.capabilities_states.get(&idx) {
                None | Some(CapabilitiesState::Running) => {
                    ui.label(egui::RichText::new("⟳ Querying…").weak());
                }
                Some(CapabilitiesState::Err(msg)) => {
                    ui.colored_label(egui::Color32::RED, format!("✗ {msg}"));
                }
                Some(CapabilitiesState::Success(caps)) => {
                    Grid::new("caps_dialog_grid")
                        .num_columns(2)
                        .spacing([12.0, 4.0])
                        .show(ui, |ui| {
                            ui.label("HTTP status:");
                            ui.label(caps.status.to_string());
                            ui.end_row();
                            if let Some(allow) = &caps.allow_header {
                                ui.label("Allow:");
                                ui.label(allow);
                                ui.end_row();
                            }
                            ui.label("QIDO-RS:");
                            ui.label(if caps.has_qido {
                                "✓ advertised"
                            } else {
                                "— not advertised"
                            });
                            ui.end_row();
                            ui.label("WADO-RS:");
                            ui.label(if caps.has_wado {
                                "✓ advertised"
                            } else {
                                "— not advertised"
                            });
                            ui.end_row();
                            ui.label("STOW-RS:");
                            ui.label(if caps.has_stow {
                                "✓ advertised"
                            } else {
                                "— not advertised"
                            });
                            ui.end_row();
                            ui.label("SEND-RS:");
                            ui.label(if caps.has_send {
                                "✓ advertised"
                            } else {
                                "— not advertised"
                            });
                            ui.end_row();
                            if !caps.send_mime_types.is_empty() {
                                ui.label("SEND-RS MIME:");
                                ui.label(caps.send_mime_types.join(", "));
                                ui.end_row();
                            }
                            if !caps.qido_mime_types.is_empty() {
                                ui.label("QIDO-RS MIME:");
                                ui.label(caps.qido_mime_types.join(", "));
                                ui.end_row();
                            }
                            if !caps.wado_mime_types.is_empty() {
                                ui.label("WADO-RS MIME:");
                                ui.label(caps.wado_mime_types.join(", "));
                                ui.end_row();
                            }
                            if !caps.stow_mime_types.is_empty() {
                                ui.label("STOW-RS MIME:");
                                ui.label(caps.stow_mime_types.join(", "));
                                ui.end_row();
                            }
                        });
                    // Advisory only (plan-49): nothing is blocked and the
                    // setting is never changed on the user's behalf.
                    let enc = caps.instance_encoding;
                    for (service, listed) in [
                        ("WADO-RS", &caps.wado_mime_types),
                        ("STOW-RS", &caps.stow_mime_types),
                    ] {
                        if media_type_unlisted(listed, enc.media_type()) {
                            ui.colored_label(
                                egui::Color32::from_rgb(220, 160, 0),
                                format!(
                                    "⚠ {service} does not list {} — the connection's \
                                     Instance encoding may be refused.",
                                    enc.media_type()
                                ),
                            );
                        }
                    }
                    if !caps.query_parameters.is_empty() {
                        CollapsingHeader::new(format!(
                            "QIDO-RS query parameters ({})",
                            caps.query_parameters.len()
                        ))
                        .id_salt("caps_dialog_qido_params")
                        .default_open(false)
                        .show(ui, |ui| {
                            for param in &caps.query_parameters {
                                ui.label(egui::RichText::new(param).monospace().small());
                            }
                        });
                    }
                }
            });
        if !open {
            self.capabilities_dialog_idx = None;
        }
    }

    fn show_cert_prompt(&mut self, ctx: &egui::Context, entries: &mut [Connection]) -> bool {
        let Some(prompt) = self.cert_prompt.clone() else {
            return false;
        };

        let mut open = true;
        let action = crate::ui::tls_cert_dialog::show_tls_cert_dialog(
            ctx,
            &mut open,
            &prompt.diagnostics,
            &prompt.error,
            crate::ui::tls_cert_dialog::TlsCertDialogTexts {
                title: "Untrusted TLS Certificate",
                warning: "Connection attempted without trust. The certificate below was collected in unverified diagnostics mode.",
                warning_color: egui::Color32::DARK_RED,
                trust_label: "Trust & retry",
                cancel_label: "Cancel",
                min_width: 620.0,
                id_prefix: "settings",
            },
        );

        if matches!(
            action,
            crate::ui::tls_cert_dialog::TlsCertDialogAction::Trust
        ) {
            let result = crate::backend::tls::apply_cert_trust(
                prompt.connection.clone(),
                &prompt.diagnostics,
            );
            let can_retry = result.can_proceed();

            let mut changed = false;
            if prompt.idx < entries.len() {
                entries[prompt.idx] = result.connection.clone();
                changed = true;
            }

            if can_retry {
                self.spawn_echo(prompt.idx, result.connection.clone());
            }
            self.tls_message = Some(result.status_message("Retrying connection test..."));
            self.cert_prompt = None;
            changed
        } else if matches!(
            action,
            crate::ui::tls_cert_dialog::TlsCertDialogAction::Cancel
        ) {
            self.cert_prompt = None;
            self.tls_message = Some("Certificate trust was cancelled".to_owned());
            false
        } else {
            false
        }
    }
}

// ---------------------------------------------------------------------------
// Send Destinations editor (free function, called from show_contents)
// ---------------------------------------------------------------------------

fn show_send_destinations(
    ui: &mut egui::Ui,
    destinations: &mut Vec<crate::config::SendDestination>,
) -> bool {
    use crate::config::SendDestination;

    let mut changed = false;
    let mut to_delete: Option<usize> = None;

    ui.label(
        egui::RichText::new(
            "AE titles / URLs the source archive delivers to in the Send dialog's \
             Server Push mode. The archive must know them; for Direct-mode \
             targets, add a connection marked \"Send target only\".",
        )
        .small()
        .color(egui::Color32::from_gray(160)),
    );
    ui.add_space(4.0);

    // Editable list — one row per destination.
    for (i, dest) in destinations.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            match dest {
                SendDestination::Dimse { ae_title, name } => {
                    ui.label(
                        egui::RichText::new("AET")
                            .small()
                            .monospace()
                            .color(egui::Color32::from_rgb(0x18, 0x5f, 0xa5)),
                    );
                    if ui
                        .add(
                            egui::TextEdit::singleline(ae_title)
                                .desired_width(120.0)
                                .hint_text("AE Title"),
                        )
                        .changed()
                    {
                        changed = true;
                    }
                    let mut n = name.clone().unwrap_or_default();
                    if ui
                        .add(
                            egui::TextEdit::singleline(&mut n)
                                .desired_width(120.0)
                                .hint_text("optional name"),
                        )
                        .changed()
                    {
                        *name = if n.trim().is_empty() {
                            None
                        } else {
                            Some(n.trim().to_owned())
                        };
                        changed = true;
                    }
                }
                SendDestination::DicomWeb { url, name } => {
                    ui.label(
                        egui::RichText::new("URL")
                            .small()
                            .monospace()
                            .color(egui::Color32::from_rgb(0x0f, 0x6e, 0x56)),
                    );
                    if ui
                        .add(
                            egui::TextEdit::singleline(url)
                                .desired_width(200.0)
                                .hint_text("http://..."),
                        )
                        .changed()
                    {
                        changed = true;
                    }
                    let mut n = name.clone().unwrap_or_default();
                    if ui
                        .add(
                            egui::TextEdit::singleline(&mut n)
                                .desired_width(120.0)
                                .hint_text("optional name"),
                        )
                        .changed()
                    {
                        *name = if n.trim().is_empty() {
                            None
                        } else {
                            Some(n.trim().to_owned())
                        };
                        changed = true;
                    }
                }
            }
            if ui.small_button("✕").on_hover_text("Remove").clicked() {
                to_delete = Some(i);
            }
        });
    }

    if let Some(idx) = to_delete {
        destinations.remove(idx);
        changed = true;
    }

    ui.add_space(4.0);
    ui.horizontal(|ui| {
        if ui.small_button("+ AE Title").clicked() {
            destinations.push(SendDestination::Dimse {
                name: None,
                ae_title: String::new(),
            });
            changed = true;
        }
        if ui.small_button("+ DICOMweb URL").clicked() {
            destinations.push(SendDestination::DicomWeb {
                name: None,
                url: "http://".to_owned(),
            });
            changed = true;
        }
    });

    changed
}

#[cfg(test)]
mod tests {
    use super::media_type_unlisted;

    fn list(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn an_empty_list_is_not_advertised_rather_than_unsupported() {
        assert!(!media_type_unlisted(&[], "application/dicom+json"));
    }

    #[test]
    fn listed_types_match_bare_or_as_the_multipart_type_parameter() {
        let wado = list(&[
            "multipart/related; type=\"application/dicom\"",
            "application/octet-stream",
        ]);
        assert!(!media_type_unlisted(&wado, "application/dicom"));
        assert!(media_type_unlisted(&wado, "application/dicom+json"));

        let json = list(&["application/dicom+json"]);
        assert!(!media_type_unlisted(&json, "application/dicom+json"));
        assert!(media_type_unlisted(&json, "application/dicom"));
    }
}
