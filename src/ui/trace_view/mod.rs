//! DICOM Trace tab (plan-65 §7): connection list (DICOM associations and
//! DICOMweb/HTTP connections), event table and detail pane over a
//! [`TraceStore`]. Rendering only — the store is filled by
//! `app::trace_worker`, and datasets are parsed through `dicom_trace`.

mod detail;
mod live;
mod sidebar;
mod stats;
mod table;

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use dicom_trace::describe::StatusCategory;
use dicom_trace::export::Scope;
use dicom_trace::stats::TraceStatistics;
use dicom_trace::{
    Budget, ConnectionId, EventBatch, EventId, EventKind, KnownPeer, LiveAvailability, LiveConfig,
    TraceEvent, TraceStore,
};
use egui::{Color32, RichText};

use self::detail::DetailState;
use self::live::{LiveState, Phase};
use crate::config::{Connection, TraceLiveSettings};

/// What the tab asks the app to do.
pub enum TraceAction {
    /// Open a captured instance (its spill file) like any other file.
    OpenInstance(PathBuf),
    /// Copy a captured instance to a place the user picks.
    SaveInstance {
        path: PathBuf,
        suggested_name: String,
    },
    /// Start a live capture into this tab, replacing what it shows.
    StartLive {
        config: LiveConfig,
        /// The toolbar fields, to persist.
        remember: TraceLiveSettings,
    },
    StopLive,
    /// Check again whether libpcap/Npcap and capture rights are there.
    Reprobe,
    /// Set the capture rights on the binary (`pkexec setcap`).
    GrantRights,
    /// Restart the browser, so granted rights take effect.
    Restart,
    /// Export part of the trace (plan-65 §8): what the list has selected.
    Export {
        kind: ExportKind,
        scope: Selection,
    },
    /// Send captured instances to a configured connection.
    SendInstances {
        instances: Vec<CapturedFile>,
        target: Box<SendTarget>,
    },
}

/// A captured instance written to the spill directory.
#[derive(Clone)]
pub struct CapturedFile {
    pub path: PathBuf,
    /// From the C-STORE-RQ or the file meta; may be empty.
    pub sop_class: String,
    pub transfer_syntax: String,
}

impl CapturedFile {
    fn of(i: &dicom_trace::export::CapturedInstance) -> Option<Self> {
        match &i.dataset.storage {
            dicom_trace::DatasetStorage::Spilled(path) => Some(Self {
                path: path.clone(),
                sop_class: i.sop_class.clone().unwrap_or_default(),
                transfer_syntax: i.dataset.transfer_syntax.clone(),
            }),
            dicom_trace::DatasetStorage::InMemory(_) => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportKind {
    /// The packets of the connections, as pcapng.
    Packets,
    /// The rows the event table shows, as CSV.
    EventsCsv,
    /// C-FIND and QIDO-RS matches, one row each, as CSV.
    QueryCsv,
    /// The captured instances (C-STORE, DICOMweb), into a folder.
    Instances,
    /// The text report of the selected connection.
    Report,
}

/// A configured connection captured instances can be sent to.
#[derive(Clone)]
pub struct SendTarget {
    pub label: String,
    pub connection: Connection,
}

/// What the list has selected; the table shows its events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Selection {
    #[default]
    All,
    /// An association (with its C-MOVE sub-associations for exports) or
    /// an HTTP connection.
    Connection(ConnectionId),
    /// The HTTP traffic of one study (index into `TraceStore::web_studies`).
    Study(usize),
}

/// How the list shows HTTP traffic: by study across connections (a
/// DICOMweb client spreads one study over parallel connections and reuses
/// them for others), or by TCP connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum HttpGrouping {
    #[default]
    Study,
    Connection,
}

/// The data an export of a [`Selection`] covers.
pub enum ScopeData {
    All,
    Connections(Vec<ConnectionId>),
    /// A study's events, and the connections that carried them.
    Study(Vec<EventId>, Vec<ConnectionId>),
}

impl ScopeData {
    pub fn of(store: &TraceStore, sel: Selection) -> Self {
        match sel {
            Selection::All => ScopeData::All,
            Selection::Connection(c) => ScopeData::Connections(store.with_sub_associations(c)),
            Selection::Study(g) => match store.web_studies().get(g) {
                Some(s) => ScopeData::Study(s.events.clone(), s.connections.clone()),
                None => ScopeData::Study(Vec::new(), Vec::new()),
            },
        }
    }

    pub fn scope(&self) -> Scope<'_> {
        match self {
            ScopeData::All => Scope::All,
            ScopeData::Connections(c) => Scope::Connections(c),
            ScopeData::Study(e, _) => Scope::Events(e),
        }
    }

    /// The connections whose packets an export takes.
    pub fn connections(&self, store: &TraceStore) -> Vec<ConnectionId> {
        match self {
            ScopeData::All => store.connections().iter().map(|c| c.meta.id).collect(),
            ScopeData::Connections(c) | ScopeData::Study(_, c) => c.clone(),
        }
    }
}

/// `#3 SCU → SCP and 2 C-MOVE sub-associations`, a study's label, or
/// *All connections*.
pub fn selection_label(store: &TraceStore, sel: Selection) -> String {
    match sel {
        Selection::All => "All connections".to_owned(),
        Selection::Connection(c) => {
            let label = store
                .connection(c)
                .map(|c| c.label())
                .unwrap_or_else(|| format!("#{}", c.0));
            match store.with_sub_associations(c).len() {
                n if n > 1 => format!("{label} and {} C-MOVE sub-associations", n - 1),
                _ => label,
            }
        }
        Selection::Study(g) => {
            let n = store
                .web_studies()
                .get(g)
                .map_or(0, |s| s.connections.len());
            format!("{} (over {n} connections)", store.web_study_label(g))
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Central {
    Events,
    Statistics,
}

enum Source {
    File(PathBuf),
    Live(Box<LiveState>),
}

/// What the cached filtered index was built from.
#[derive(Clone, PartialEq)]
struct IndexKey {
    selection: Selection,
    filter: String,
    failures_only: bool,
}

pub struct TraceViewer {
    pub store: TraceStore,
    source: Source,
    selection: Selection,
    grouping: HttpGrouping,
    selected_event: Option<EventId>,
    filter: String,
    failures_only: bool,
    /// Events shown in the table, in order.
    index: Vec<EventId>,
    index_key: Option<IndexKey>,
    /// Events of the store (or of the selected study) already considered
    /// for `index`.
    indexed_upto: usize,
    scroll_to_selected: bool,
    detail: DetailState,
    central: Central,
    /// Statistics and the (event count, packet count) they were computed at.
    stats: Option<((usize, u64), TraceStatistics)>,
    /// Configured peers, for association tags.
    peers: Vec<KnownPeer>,
    send_targets: Vec<SendTarget>,
}

impl TraceViewer {
    pub fn new(source: PathBuf) -> Self {
        Self::with_source(Source::File(source))
    }

    /// A live-capture tab, starting at its setup bar. `availability` is
    /// `None` while the startup probe is still running.
    pub fn new_live(
        availability: Option<LiveAvailability>,
        saved: &TraceLiveSettings,
        default_ports: String,
    ) -> Self {
        Self::with_source(Source::Live(Box::new(LiveState::new(
            availability,
            saved,
            default_ports,
        ))))
    }

    fn with_source(source: Source) -> Self {
        Self {
            store: TraceStore::new(Budget::default()),
            source,
            selection: Selection::All,
            grouping: HttpGrouping::Study,
            selected_event: None,
            filter: String::new(),
            failures_only: false,
            index: Vec::new(),
            index_key: None,
            indexed_upto: 0,
            scroll_to_selected: false,
            detail: DetailState::default(),
            central: Central::Events,
            stats: None,
            peers: Vec::new(),
            send_targets: Vec::new(),
        }
    }

    /// The configured connections: tags for the associations they took
    /// part in, and targets for *Send to*.
    pub fn set_connections(&mut self, peers: Vec<KnownPeer>, send_targets: Vec<SendTarget>) {
        self.peers = peers;
        self.send_targets = send_targets;
    }

    /// The events the table shows (filter and selection applied).
    pub fn filtered_events(&self) -> &[EventId] {
        &self.index
    }

    /// The capture file, `None` for a live capture.
    pub fn source(&self) -> Option<&Path> {
        match &self.source {
            Source::File(p) => Some(p),
            Source::Live(_) => None,
        }
    }

    pub fn is_live(&self) -> bool {
        matches!(self.source, Source::Live(_))
    }

    /// File path, or the interface of a live capture.
    pub fn title(&self) -> String {
        match &self.source {
            Source::File(p) => p.display().to_string(),
            Source::Live(l) => match &l.running_on {
                Some((dev, _)) => format!("live capture on {dev}"),
                None => "live capture".to_owned(),
            },
        }
    }

    /// Decoding a file, or capturing.
    pub fn busy(&self) -> bool {
        match &self.source {
            Source::File(_) => !self.store.finished(),
            Source::Live(l) => l.busy(),
        }
    }

    pub fn set_live_availability(&mut self, a: LiveAvailability) {
        if let Source::Live(l) = &mut self.source {
            l.set_availability(a);
        }
    }

    /// The capture is running; replaces what the tab showed before.
    pub fn live_started(&mut self, warnings: Vec<String>) {
        if let Source::Live(l) = &mut self.source {
            l.started(warnings);
        }
    }

    /// *Grant rights…* finished.
    pub fn live_rights_granted(&mut self, result: Result<(), String>) {
        if let Source::Live(l) = &mut self.source {
            l.rights_granted(result);
        }
    }

    pub fn live_failed(&mut self, message: String) {
        if let Source::Live(l) = &mut self.source {
            l.failed(message);
        }
    }

    /// Clears the trace for a new capture.
    pub fn reset(&mut self) {
        self.store = TraceStore::new(Budget::default());
        self.selection = Selection::All;
        self.selected_event = None;
        self.index.clear();
        self.index_key = None;
        self.indexed_upto = 0;
        self.detail = DetailState::default();
        self.stats = None;
    }

    /// Applies a pipeline batch. `false` once the event budget is spent.
    pub fn ingest(&mut self, batch: EventBatch) -> bool {
        let finished = batch.finished;
        let ok = self.store.ingest(batch);
        if finished && let Source::Live(l) = &mut self.source {
            l.phase = Phase::Stopped;
        }
        ok
    }

    pub fn show(&mut self, ui: &mut egui::Ui) -> Option<TraceAction> {
        let mut action = None;
        if let Source::Live(l) = &mut self.source {
            action = l.show(ui);
            ui.separator();
        }
        if let Some(a) = self.show_toolbar(ui) {
            action = Some(a);
        }
        ui.separator();
        self.refresh_index();

        egui::Panel::left("trace_associations")
            .resizable(true)
            .min_size(220.0)
            .default_size(340.0)
            .show(ui, |ui| {
                let grouping = self.grouping;
                let picked = sidebar::show(
                    ui,
                    &self.store,
                    &self.peers,
                    self.selection,
                    &mut self.grouping,
                );
                if let Some(sel) = picked {
                    self.selection = sel;
                    self.scroll_to_selected = true;
                } else if self.grouping != grouping && self.selection_hidden() {
                    self.selection = Selection::All;
                }
            });
        egui::Panel::bottom("trace_detail")
            .resizable(true)
            .min_size(120.0)
            .default_size(ui.available_height() * 0.45)
            .show(ui, |ui| {
                let (select, act) =
                    self.detail
                        .show(ui, &self.store, self.selected_event, &self.send_targets);
                if let Some(id) = select {
                    self.select_event(id);
                }
                if act.is_some() {
                    action = act;
                }
            });
        if self.central == Central::Statistics {
            let key = (
                self.store.events().len(),
                self.store.pipeline_stats().packets,
            );
            if self.stats.as_ref().is_none_or(|(k, _)| *k != key) {
                self.stats = Some((key, dicom_trace::stats::statistics(&self.store)));
            }
            let picked = egui::CentralPanel::no_frame()
                .show(ui, |ui| {
                    let (_, stats) = self.stats.as_ref().expect("computed above");
                    stats::show(ui, &self.store, &self.peers, stats)
                })
                .inner;
            if let Some(conn) = picked {
                self.selection = Selection::Connection(conn);
                if self.selection_hidden() {
                    self.grouping = HttpGrouping::Connection;
                }
                self.central = Central::Events;
            }
            return action;
        }
        let follow = matches!(&self.source, Source::Live(l) if l.phase == Phase::Running);
        // The table gets exactly the area the panels leave; scrolled
        // horizontally rather than widening the viewer when it is narrow.
        let clicked = egui::CentralPanel::no_frame()
            .show(ui, |ui| {
                egui::ScrollArea::horizontal()
                    .id_salt("trace_events_hscroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        table::show(
                            ui,
                            &self.store,
                            &self.index,
                            self.selected_event,
                            !matches!(self.selection, Selection::Connection(_)),
                            std::mem::take(&mut self.scroll_to_selected),
                            follow,
                        )
                    })
                    .inner
            })
            .inner;
        if let Some(id) = clicked {
            self.selected_event = Some(id);
        }
        action
    }

    /// The selection has no entry in the list as it is grouped now (an
    /// HTTP connection while grouped by study, or the reverse).
    fn selection_hidden(&self) -> bool {
        let http = |c: ConnectionId| {
            self.store
                .connection(c)
                .is_some_and(|c| c.meta.protocol == dicom_trace::Protocol::Http)
        };
        match (self.selection, self.grouping) {
            (Selection::Connection(c), HttpGrouping::Study) => http(c),
            (Selection::Study(_), HttpGrouping::Connection) => true,
            _ => false,
        }
    }

    /// Selects an event, widening the view if the filter hides it.
    fn select_event(&mut self, id: EventId) {
        let Some(ev) = self.store.event(id) else {
            return;
        };
        let study = self.store.web_study_of(id);
        let shown = match self.selection {
            Selection::All => true,
            Selection::Connection(c) => c == ev.connection,
            Selection::Study(g) => study == Some(g),
        };
        if !shown {
            self.selection = match (study, self.grouping) {
                (Some(g), HttpGrouping::Study) => Selection::Study(g),
                _ => Selection::Connection(ev.connection),
            };
        }
        self.selected_event = Some(id);
        self.refresh_index();
        if !self.index.contains(&id) {
            self.filter.clear();
            self.failures_only = false;
        }
        self.scroll_to_selected = true;
    }

    fn show_toolbar(&mut self, ui: &mut egui::Ui) -> Option<TraceAction> {
        let mut action = None;
        let store = &self.store;
        let p = store.pipeline_stats();
        let s = store.stats();
        let warn = ui.visuals().warn_fg_color;
        let error = ui.visuals().error_fg_color;
        let busy = self.busy();
        let live = self.is_live();
        ui.horizontal_wrapped(|ui| {
            let name = match self.source() {
                Some(p) => p
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                None => "Live capture".to_owned(),
            };
            ui.label(RichText::new(name).strong())
                .on_hover_text(self.title());
            if busy {
                ui.add(egui::Spinner::new());
                ui.label(if live { "capturing…" } else { "decoding…" });
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(100));
            }
            ui.separator();
            ui.label(format!(
                "{} packets · {} connections · {} events",
                p.packets,
                store.connections().len(),
                store.events().len()
            ));
            if s.failures > 0 {
                ui.label(RichText::new(format!("{} failed", s.failures)).color(error));
            }
            if s.warnings > 0 {
                ui.label(RichText::new(format!("{} warnings", s.warnings)).color(warn));
            }
            if p.gaps > 0 || p.dropped_packets > 0 {
                ui.label(
                    RichText::new(format!(
                        "⚠ {} capture gaps ({} bytes missing), {} packets dropped",
                        p.gaps, p.bytes_missing, p.dropped_packets
                    ))
                    .color(warn),
                )
                .on_hover_text("The capture is incomplete; affected associations are marked.");
            }
            if p.tls_streams > 0 {
                ui.label(format!("{} TLS streams (not decoded)", p.tls_streams));
            }
            if s.spilled_bytes > 0 {
                ui.label(format!("{} of instances", bytes_label(s.spilled_bytes)));
            }
            if p.recorded_bytes > 0 {
                ui.label(format!(
                    "{} of packets recorded",
                    bytes_label(p.recorded_bytes)
                ))
                .on_hover_text("Kept in the session's temporary folder for Export ▸ Packets");
            }
            if let Some(e) = store.error() {
                ui.label(RichText::new(format!("Capture error: {e}")).color(error));
            }
            if store.budget_exceeded() {
                ui.label(
                    RichText::new(format!(
                        "⚠ Event limit reached: decoding stopped, {} later events not shown",
                        s.events_over_budget
                    ))
                    .color(warn),
                );
            }
        });
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.filter)
                    .hint_text("Filter: AE title, IP, SOP class or UID, command, URL, status")
                    .desired_width((ui.available_width() - 140.0).clamp(120.0, 360.0)),
            );
            if !self.filter.is_empty() && ui.small_button("✕").clicked() {
                self.filter.clear();
            }
            ui.checkbox(&mut self.failures_only, "Failures only");
            ui.separator();
            ui.selectable_value(&mut self.central, Central::Events, "Events");
            ui.selectable_value(&mut self.central, Central::Statistics, "Statistics");
            ui.separator();
            ui.add_enabled_ui(!self.store.connections().is_empty(), |ui| {
                ui.menu_button("Export", |ui| {
                    action = self.export_menu(ui);
                });
            });
        });
        action
    }

    /// *Export ▾*: everything is scoped to the selection: an association
    /// (with its C-MOVE sub-associations), an HTTP connection, a study, or
    /// all of them.
    fn export_menu(&self, ui: &mut egui::Ui) -> Option<TraceAction> {
        let scope = self.selection;
        let data = ScopeData::of(&self.store, scope);
        ui.label(RichText::new(selection_label(&self.store, scope)).weak());
        let mut kind = None;
        let packets_hint = match scope {
            Selection::Study(_) => {
                "Every packet of the connections that carried this study (they may carry other studies too)"
            }
            _ => "The captured packets of these connections, for Wireshark or a ticket",
        };
        if ui
            .button("Packets (pcapng)…")
            .on_hover_text(packets_hint)
            .clicked()
        {
            kind = Some(ExportKind::Packets);
        }
        if ui
            .add_enabled(
                !self.index.is_empty(),
                egui::Button::new("Event table (CSV)…"),
            )
            .on_hover_text("The rows the table shows, with the filter applied")
            .clicked()
        {
            kind = Some(ExportKind::EventsCsv);
        }
        if ui
            .button("Query matches (CSV)…")
            .on_hover_text("One row per C-FIND or QIDO-RS match, one column per returned attribute")
            .clicked()
        {
            kind = Some(ExportKind::QueryCsv);
        }
        let instances = dicom_trace::export::captured_instances(&self.store, data.scope());
        if ui
            .add_enabled(
                !instances.is_empty(),
                egui::Button::new(format!("{} captured instances to folder…", instances.len())),
            )
            .clicked()
        {
            kind = Some(ExportKind::Instances);
        }
        let spilled: Vec<CapturedFile> = instances.iter().filter_map(CapturedFile::of).collect();
        let mut send = None;
        ui.add_enabled_ui(!spilled.is_empty() && !self.send_targets.is_empty(), |ui| {
            ui.menu_button(format!("Send {} instances to", spilled.len()), |ui| {
                send = send_target_menu(ui, &self.send_targets);
            });
        });
        if let Some(target) = send {
            ui.close();
            return Some(TraceAction::SendInstances {
                instances: spilled,
                target: Box::new(target),
            });
        }
        ui.separator();
        let no_selection = "Select a connection or study in the list first";
        let selected = scope != Selection::All;
        if ui
            .add_enabled(selected, egui::Button::new("Report…"))
            .on_disabled_hover_text(no_selection)
            .on_hover_text(
                "Negotiation (DICOM) and every operation with its status as text, for a ticket",
            )
            .clicked()
        {
            kind = Some(ExportKind::Report);
        }
        if ui
            .add_enabled(selected, egui::Button::new("Copy report"))
            .on_disabled_hover_text(no_selection)
            .clicked()
            && let Some(text) = report(&self.store, scope)
        {
            ui.ctx().copy_text(text);
            ui.close();
        }
        let kind = kind?;
        ui.close();
        Some(TraceAction::Export { kind, scope })
    }

    /// Brings `index` up to date: rebuilt when the filter or selection
    /// changed, extended with new events otherwise.
    fn refresh_index(&mut self) {
        let key = IndexKey {
            selection: self.selection,
            filter: self.filter.trim().to_lowercase(),
            failures_only: self.failures_only,
        };
        if self.index_key.as_ref() != Some(&key) {
            self.index.clear();
            self.indexed_upto = 0;
            self.index_key = Some(key.clone());
        }
        let store = &self.store;
        let keep = |ev: &TraceEvent| {
            (!key.failures_only || is_failure(ev))
                && (key.filter.is_empty() || matches_filter(store, ev, &key.filter))
        };
        if let Selection::Study(g) = key.selection {
            // A study's list can gain an event in the middle (a response
            // decoded before its request completed): rebuilt when it grows.
            let events = store
                .web_studies()
                .get(g)
                .map(|s| s.events.as_slice())
                .unwrap_or_default();
            if events.len() != self.indexed_upto {
                self.index = events
                    .iter()
                    .filter(|id| store.event(**id).is_some_and(keep))
                    .copied()
                    .collect();
                self.indexed_upto = events.len();
            }
            return;
        }
        let events = store.events();
        for ev in &events[self.indexed_upto..] {
            if let Selection::Connection(c) = key.selection
                && c != ev.connection
            {
                continue;
            }
            if keep(ev) {
                self.index.push(ev.id);
            }
        }
        self.indexed_upto = events.len();
    }
}

/// Status, rejection, abort, capture gap or decoding problem.
fn is_failure(ev: &TraceEvent) -> bool {
    let bad_status = ev.kind.status().is_some_and(|(_, info)| {
        matches!(
            info.category,
            StatusCategory::Failure | StatusCategory::Warning
        )
    });
    match &ev.kind {
        EventKind::Dimse(m) => {
            bad_status
                || m.parse_error.is_some()
                || m.dataset.as_ref().is_some_and(|d| d.parse_error.is_some())
        }
        EventKind::HttpRequest(r) => r.body.problem.is_some(),
        EventKind::HttpResponse(r) => bad_status || r.body.problem.is_some(),
        EventKind::AssociateRj { .. }
        | EventKind::Abort { .. }
        | EventKind::Desync { .. }
        | EventKind::ProtocolError { .. } => true,
        EventKind::AssociateRq(rq) => rq.lenient_note.is_some(),
        EventKind::AssociateAc(ac) => {
            ac.lenient_note.is_some() || ac.contexts.iter().any(|c| !c.accepted())
        }
        EventKind::ReleaseRq | EventKind::ReleaseRp => false,
    }
}

fn matches_filter(store: &TraceStore, ev: &TraceEvent, needle: &str) -> bool {
    let has = |s: &str| s.to_lowercase().contains(needle);
    if has(&ev.kind.label()) || ev.kind.status().is_some_and(|(_, info)| has(&info.text)) {
        return true;
    }
    if let Some(conn) = store.connection(ev.connection) {
        let a = conn.association();
        let h = conn.http();
        if a.and_then(|a| a.calling_ae.as_deref()).is_some_and(has)
            || a.and_then(|a| a.called_ae.as_deref()).is_some_and(has)
            || h.and_then(|h| h.host.as_deref()).is_some_and(has)
            || has(&conn.meta.client.to_string())
            || has(&conn.meta.server.to_string())
        {
            return true;
        }
    }
    let uid_hit = |uid: Option<&str>| {
        uid.is_some_and(|u| has(u) || dicom_trace::describe::uid_name(u).is_some_and(has))
    };
    let summary_hit = |d: &dicom_trace::DatasetRef| d.summary.iter().any(|(_, v)| has(v));
    match &ev.kind {
        EventKind::Dimse(m) => {
            uid_hit(m.command.sop_class())
                || uid_hit(m.command.sop_instance())
                || m.command.move_destination.as_deref().is_some_and(has)
                || m.dataset.as_ref().is_some_and(summary_hit)
        }
        EventKind::HttpRequest(r) => {
            has(&r.target)
                || r.body.content_type.as_deref().is_some_and(has)
                || r.body.instances().into_iter().any(summary_hit)
        }
        EventKind::HttpResponse(r) => {
            r.body.content_type.as_deref().is_some_and(has)
                || r.body.instances().into_iter().any(summary_hit)
                || r.stow.as_ref().is_some_and(|s| {
                    s.stored
                        .iter()
                        .chain(&s.failed)
                        .any(|i| uid_hit(i.sop_instance.as_deref()))
                })
        }
        _ => false,
    }
}

/// The text report of a connection or study; `None` for everything.
pub fn report(store: &TraceStore, sel: Selection) -> Option<String> {
    match sel {
        Selection::All => None,
        Selection::Connection(c) => Some(dicom_trace::export::connection_report(store, c)),
        Selection::Study(g) => Some(dicom_trace::export::study_report(store, g)),
    }
}

/// The configured connections as menu entries; the one picked.
fn send_target_menu(ui: &mut egui::Ui, targets: &[SendTarget]) -> Option<SendTarget> {
    let mut picked = None;
    for t in targets {
        if ui.button(&t.label).clicked() {
            picked = Some(t.clone());
            ui.close();
        }
    }
    picked
}

/// `12.3 MB`.
fn bytes_label(n: u64) -> String {
    match n {
        n if n >= 1 << 30 => format!("{:.2} GB", n as f64 / (1u64 << 30) as f64),
        n if n >= 1 << 20 => format!("{:.1} MB", n as f64 / (1u64 << 20) as f64),
        n if n >= 1 << 10 => format!("{:.1} kB", n as f64 / 1024.0),
        n => format!("{n} B"),
    }
}

/// Colour of a DIMSE or HTTP status.
fn status_color(ui: &egui::Ui, category: StatusCategory) -> Color32 {
    match category {
        StatusCategory::Success => Color32::from_rgb(90, 180, 90),
        StatusCategory::Pending => ui.visuals().weak_text_color(),
        StatusCategory::Cancel | StatusCategory::Warning => ui.visuals().warn_fg_color,
        StatusCategory::Failure => ui.visuals().error_fg_color,
    }
}

/// `name (uid)`, or the bare UID when the dictionary doesn't know it.
fn uid_label(uid: &str) -> String {
    match dicom_trace::describe::uid_name(uid) {
        Some(name) => format!("{name} ({uid})"),
        None => uid.to_owned(),
    }
}

/// Local wall-clock time with milliseconds.
fn clock(ts: SystemTime) -> String {
    chrono::DateTime::<chrono::Local>::from(ts)
        .format("%H:%M:%S%.3f")
        .to_string()
}
