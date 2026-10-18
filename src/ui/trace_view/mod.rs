//! DICOM Trace tab (plan-65 §7): association list, event table and detail
//! pane over a [`TraceStore`]. Rendering only — the store is filled by
//! `app::trace_worker`, and datasets are parsed through `dicom_trace`.

mod detail;
mod sidebar;
mod table;

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use dicom_trace::describe::{StatusCategory, describe_status};
use dicom_trace::{Budget, ConnectionId, EventBatch, EventId, EventKind, TraceEvent, TraceStore};
use egui::{Color32, RichText};

use self::detail::DetailState;

/// What the tab asks the app to do.
pub enum TraceAction {
    /// Open a captured instance (its spill file) like any other file.
    OpenInstance(PathBuf),
    /// Copy a captured instance to a place the user picks.
    SaveInstance {
        path: PathBuf,
        suggested_name: String,
    },
}

/// What the cached filtered index was built from.
#[derive(Clone, PartialEq)]
struct IndexKey {
    connection: Option<ConnectionId>,
    filter: String,
    failures_only: bool,
}

pub struct TraceViewer {
    pub store: TraceStore,
    source: PathBuf,
    selected_connection: Option<ConnectionId>,
    selected_event: Option<EventId>,
    filter: String,
    failures_only: bool,
    /// Events shown in the table, in order.
    index: Vec<EventId>,
    index_key: Option<IndexKey>,
    /// Events of the store already considered for `index`.
    indexed_upto: usize,
    scroll_to_selected: bool,
    detail: DetailState,
}

impl TraceViewer {
    pub fn new(source: PathBuf) -> Self {
        Self {
            store: TraceStore::new(Budget::default()),
            source,
            selected_connection: None,
            selected_event: None,
            filter: String::new(),
            failures_only: false,
            index: Vec::new(),
            index_key: None,
            indexed_upto: 0,
            scroll_to_selected: false,
            detail: DetailState::default(),
        }
    }

    pub fn source(&self) -> &Path {
        &self.source
    }

    /// Applies a pipeline batch. `false` once the event budget is spent.
    pub fn ingest(&mut self, batch: EventBatch) -> bool {
        self.store.ingest(batch)
    }

    pub fn show(&mut self, ui: &mut egui::Ui) -> Option<TraceAction> {
        let mut action = None;
        self.show_toolbar(ui);
        ui.separator();
        self.refresh_index();

        egui::Panel::left("trace_associations")
            .resizable(true)
            .min_size(220.0)
            .default_size(340.0)
            .show(ui, |ui| {
                if let Some(conn) = sidebar::show(ui, &self.store, self.selected_connection) {
                    self.selected_connection = conn;
                    self.scroll_to_selected = true;
                }
            });
        egui::Panel::bottom("trace_detail")
            .resizable(true)
            .min_size(120.0)
            .default_size(ui.available_height() * 0.45)
            .show(ui, |ui| {
                let (select, act) = self.detail.show(ui, &self.store, self.selected_event);
                if let Some(id) = select {
                    self.select_event(id);
                }
                action = act;
            });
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
                            self.selected_connection.is_none(),
                            std::mem::take(&mut self.scroll_to_selected),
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

    /// Selects an event, widening the view if the filter hides it.
    fn select_event(&mut self, id: EventId) {
        let Some(ev) = self.store.event(id) else {
            return;
        };
        if self.selected_connection.is_some_and(|c| c != ev.connection) {
            self.selected_connection = Some(ev.connection);
        }
        self.selected_event = Some(id);
        self.refresh_index();
        if !self.index.contains(&id) {
            self.filter.clear();
            self.failures_only = false;
        }
        self.scroll_to_selected = true;
    }

    fn show_toolbar(&mut self, ui: &mut egui::Ui) {
        let store = &self.store;
        let p = store.pipeline_stats();
        let s = store.stats();
        let warn = ui.visuals().warn_fg_color;
        let error = ui.visuals().error_fg_color;
        ui.horizontal_wrapped(|ui| {
            let name = self
                .source
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            ui.label(RichText::new(name).strong())
                .on_hover_text(self.source.display().to_string());
            if !store.finished() {
                ui.add(egui::Spinner::new());
                ui.label("decoding…");
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(100));
            }
            ui.separator();
            ui.label(format!(
                "{} packets · {} associations · {} events",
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
                ui.label(format!(
                    "{:.1} MB of instances",
                    s.spilled_bytes as f64 / 1_048_576.0
                ));
            }
            if let Some(e) = store.error() {
                ui.label(RichText::new(format!("Capture file error: {e}")).color(error));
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
                    .hint_text("Filter: AE title, IP, SOP class or instance UID, command")
                    .desired_width((ui.available_width() - 140.0).clamp(120.0, 360.0)),
            );
            if !self.filter.is_empty() && ui.small_button("✕").clicked() {
                self.filter.clear();
            }
            ui.checkbox(&mut self.failures_only, "Failures only");
        });
    }

    /// Brings `index` up to date: rebuilt when the filter or selection
    /// changed, extended with new events otherwise.
    fn refresh_index(&mut self) {
        let key = IndexKey {
            connection: self.selected_connection,
            filter: self.filter.trim().to_lowercase(),
            failures_only: self.failures_only,
        };
        if self.index_key.as_ref() != Some(&key) {
            self.index.clear();
            self.indexed_upto = 0;
            self.index_key = Some(key.clone());
        }
        let events = self.store.events();
        for ev in &events[self.indexed_upto..] {
            if key.connection.is_some_and(|c| c != ev.connection) {
                continue;
            }
            if key.failures_only && !is_failure(ev) {
                continue;
            }
            if !key.filter.is_empty() && !matches_filter(&self.store, ev, &key.filter) {
                continue;
            }
            self.index.push(ev.id);
        }
        self.indexed_upto = events.len();
    }
}

/// Status, rejection, abort, capture gap or decoding problem.
fn is_failure(ev: &TraceEvent) -> bool {
    match &ev.kind {
        EventKind::Dimse(m) => {
            m.parse_error.is_some()
                || m.dataset.as_ref().is_some_and(|d| d.parse_error.is_some())
                || m.status.is_some_and(|code| {
                    matches!(
                        describe_status(m.op, code).category,
                        StatusCategory::Failure | StatusCategory::Warning
                    )
                })
        }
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
    if has(&ev.kind.label()) {
        return true;
    }
    if let Some(conn) = store.connection(ev.connection) {
        let a = conn.association();
        if a.calling_ae.as_deref().is_some_and(has)
            || a.called_ae.as_deref().is_some_and(has)
            || has(&conn.meta.client.to_string())
            || has(&conn.meta.server.to_string())
        {
            return true;
        }
    }
    if let EventKind::Dimse(m) = &ev.kind {
        let uid_hit = |uid: Option<&str>| {
            uid.is_some_and(|u| has(u) || dicom_trace::describe::uid_name(u).is_some_and(has))
        };
        if uid_hit(m.command.sop_class())
            || uid_hit(m.command.sop_instance())
            || m.status
                .is_some_and(|c| has(&describe_status(m.op, c).text))
            || m.command.move_destination.as_deref().is_some_and(has)
            || m.dataset
                .as_ref()
                .is_some_and(|d| d.summary.iter().any(|(_, v)| has(v)))
        {
            return true;
        }
    }
    false
}

/// Colour of a DIMSE status.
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
