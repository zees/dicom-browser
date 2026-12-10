//! The query editor tab (plan-83 phases 3–4): build a C-FIND identifier from
//! a template, edit it freely — wrong on purpose included — run it, and see
//! every response raw. On a DICOMweb connection the identifier is sent as a
//! QIDO-RS request, which can be edited as text ([`qido`]).
//!
//! The tab owns its run: the receiver the worker streams into and the
//! [`QueryCancel`] that stops it. Closing the tab drops the receiver, so the
//! worker's next send fails and it stops the query (the TabId invariant, held
//! without a `TaskResult` round trip). Starting another run replaces both;
//! events of the old run then go nowhere.

mod editor;
mod qido;
mod results;
mod store;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError};

use dicom_core::header::Header;
use dicom_core::value::Value;
use dicom_core::{DataElement, Tag, VR};
use dicom_dictionary_std::tags;
use dicom_object::InMemDicomObject;
use egui::{Color32, RichText};

use crate::backend::{
    FindEvent, PRIORITY_HIGH, PRIORITY_LOW, PRIORITY_MEDIUM, QueryCancel, RawFindRequest,
};
use crate::dicomhelper::qr_keys::{
    self, DatePreset, FindscuTarget, InfoModel, Lint, LintContext, QrLevel, StoredQuery,
    TemplateKind,
};

use editor::EditorState;
use qido::QidoState;
use results::Results;
use store::{DocState, StoreUi};
pub use store::{LibraryEntry, QuerySource, SaveTarget};

const ERROR_COLOR: Color32 = Color32::from_rgb(210, 70, 70);
const WARNING_COLOR: Color32 = Color32::from_rgb(200, 150, 40);
const MUTED: Color32 = Color32::GRAY;

/// An open browser tab a query can run against (plan-83 D2).
#[derive(Debug, Clone)]
pub struct ConnectionChoice {
    pub browser_id: u64,
    pub label: String,
    /// A DICOMweb connection: queries go out as QIDO-RS.
    pub web: bool,
    /// A DIMSE connection: what *Copy as findscu* needs.
    pub findscu: Option<FindscuTarget>,
}

/// What the worker sends the tab: batches of events, or the transport error
/// that ended the run without a terminal event.
pub enum QueryMsg {
    Events(Vec<FindEvent>),
    Failed(String),
}

/// What the tab asks the app for.
pub enum QueryTabRequest {
    /// Run `request` against the browser tab `browser_id`'s backend, then
    /// hand the run over with [`QueryTab::attach_run`] (or report
    /// [`QueryTab::run_failed`]).
    Run {
        browser_id: u64,
        request: Box<RawFindRequest>,
    },
    /// Re-read the library and hand it over with [`QueryTab::set_library`].
    RefreshLibrary,
    /// Read the query at `path` into this tab, or into a new one on the same
    /// connection ([`QueryTab::load`]).
    Load {
        path: PathBuf,
        from_library: bool,
        new_tab: bool,
    },
    /// Pick a query file (`.json`, or a `.dcm` identifier) and load it.
    OpenFile,
    /// Write `query`, then report [`QueryTab::saved`].
    Save {
        query: Box<StoredQuery>,
        to: SaveTarget,
    },
    DeleteFromLibrary(PathBuf),
    /// Write the identifier as a DICOM file the user picks.
    ExportIdentifier {
        model: InfoModel,
        identifier: Box<InMemDicomObject>,
    },
    ExportResultsCsv(String),
    /// One `.dcm` per response identifier, into a folder the user picks.
    ExportResultsDcm {
        model: InfoModel,
        identifiers: Vec<InMemDicomObject>,
    },
    /// The user confirmed closing the tab over unsaved edits.
    CloseTab,
    /// STUDY-level rows into browser tab `browser_id`'s tree: replacing it
    /// (a filtered load, as a search is) or merged into it (plan-83 §8).
    LoadIntoBrowser {
        browser_id: u64,
        rows: Vec<InMemDicomObject>,
        replace: bool,
    },
    /// Select a row's node in browser tab `browser_id`'s tree, loading its
    /// study, series and instances as needed; a study the tree does not hold
    /// is queried and added first.
    Reveal {
        browser_id: u64,
        study_uid: String,
        series_uid: Option<String>,
        sop_uid: Option<String>,
    },
}

struct Running {
    /// `None` between the Run click and the app attaching the worker's
    /// channel (the same frame).
    rx: Option<Receiver<QueryMsg>>,
    cancel: QueryCancel,
    stop_requested: bool,
}

/// A change of model or level waiting for the user to confirm that the
/// template is re-applied over their edits.
#[derive(Clone, Copy)]
struct PendingTarget {
    model: InfoModel,
    level: QrLevel,
}

pub struct QueryTab {
    id: egui::Id,
    browser_id: Option<u64>,
    connections: Vec<ConnectionChoice>,
    model: InfoModel,
    level: QrLevel,
    /// C-FIND-RQ Priority (0000,0700).
    priority: u16,
    /// Affected SOP Class to send in place of the model's. Not editable in
    /// the UI (phase 7 is out of scope for now); a stored query keeps it.
    sop_class: Option<String>,
    template_kind: TemplateKind,
    /// SpecificCharacterSet a template inserts (the app's C-FIND default).
    charset: Option<String>,
    identifier: InMemDicomObject,
    /// Top-level keys the last applied template put in; the others are
    /// marked "not in template".
    template_tags: HashSet<Tag>,
    /// The identifier was edited since the template was applied.
    edited: bool,
    /// Top-level date keys holding a relative preset (§5.3).
    presets: Vec<(Tag, DatePreset)>,
    lints: Vec<Lint>,
    lints_stale: bool,
    editor: EditorState,
    pending_target: Option<PendingTarget>,
    running: Option<Running>,
    results: Results,
    qido: QidoState,
    doc: DocState,
    store: StoreUi,
}

impl QueryTab {
    /// A Study Root STUDY query with the app's own keys, Patient Name taken
    /// from the address bar's search text the way the browser sends it.
    pub fn new(
        browser_id: Option<u64>,
        search: Option<&str>,
        charset: Option<String>,
        salt: u64,
    ) -> Self {
        let mut tab = Self {
            id: egui::Id::unique(("query_tab", salt)),
            browser_id,
            connections: Vec::new(),
            model: InfoModel::StudyRoot,
            level: QrLevel::Study,
            priority: PRIORITY_MEDIUM,
            template_kind: TemplateKind::AppDefault,
            charset,
            identifier: InMemDicomObject::new_empty(),
            template_tags: HashSet::new(),
            edited: false,
            presets: Vec::new(),
            lints: Vec::new(),
            lints_stale: true,
            editor: EditorState::default(),
            pending_target: None,
            running: None,
            results: Results::default(),
            qido: QidoState::new(),
            sop_class: None,
            doc: DocState::default(),
            store: StoreUi::default(),
        };
        tab.apply_template(false);
        if let Some(text) = search.map(str::trim).filter(|s| !s.is_empty()) {
            let value = if text.starts_with('*') && text.ends_with('*') {
                text.to_owned()
            } else {
                format!("*{}*", text.trim_matches('*'))
            };
            tab.identifier
                .put(DataElement::new(tags::PATIENT_NAME, VR::PN, value));
            tab.template_tags.insert(tags::PATIENT_NAME);
        }
        tab
    }

    /// The tab strip's label.
    pub fn title(&self) -> String {
        let name = if self.doc.name.is_empty() {
            "Query"
        } else {
            self.doc.name.as_str()
        };
        let dirty = if self.doc.dirty { " •" } else { "" };
        match self.connection_label() {
            Some(label) => format!("{name}{dirty} · {label}"),
            None => format!("{name}{dirty}"),
        }
    }

    /// Take over a query's model, level, options and identifier as they are.
    fn apply_query(&mut self, q: &StoredQuery) {
        self.model = q.model;
        self.level = if q.level.valid_in(q.model) {
            q.level
        } else {
            QrLevel::Study
        };
        self.priority = q.priority;
        self.sop_class = q.sop_class.clone();
        self.identifier = q.identifier.clone();
        self.presets = q.presets.clone();
        self.qido.options = q.qido.clone();
        self.qido.override_text = q.qido_override.clone();
        // Every key counts as "in the template": nothing is marked added.
        self.template_tags = self.identifier.iter().map(|e| e.tag()).collect();
        // A level change re-applying a template asks first.
        self.edited = true;
        self.pending_target = None;
        self.editor.reset();
        self.lints_stale = true;
    }

    fn connection_label(&self) -> Option<&str> {
        self.connection().map(|c| c.label.as_str())
    }

    /// The open browser tab the query runs against.
    fn connection(&self) -> Option<&ConnectionChoice> {
        let id = self.browser_id?;
        self.connections.iter().find(|c| c.browser_id == id)
    }

    /// The browser tab the query runs against, by id.
    pub fn browser_id(&self) -> Option<u64> {
        self.browser_id
    }

    /// The open browser tabs, refreshed by the app every frame.
    pub fn set_connections(&mut self, connections: Vec<ConnectionChoice>) {
        self.connections = connections;
    }

    pub fn busy(&self) -> bool {
        self.running.is_some()
    }

    /// The app started the run the tab asked for.
    pub fn attach_run(&mut self, rx: Receiver<QueryMsg>, cancel: QueryCancel) {
        self.running = Some(Running {
            rx: Some(rx),
            cancel,
            stop_requested: false,
        });
    }

    /// The app could not start the run.
    pub fn run_failed(&mut self, message: String) {
        self.running = None;
        self.results.error = Some(message);
    }

    /// Stop a running query (C-CANCEL first, then abort; see `raw_find`).
    pub fn stop(&mut self) {
        if let Some(r) = &mut self.running {
            r.cancel.cancel();
            r.stop_requested = true;
        }
    }

    // ── Template ──

    /// Replace the identifier with the template for the current model, level
    /// and kind. `keep_added`: top-level keys the user added to the previous
    /// template stay, and show as not in the template.
    fn apply_template(&mut self, keep_added: bool) {
        let Some(mut fresh) = qr_keys::template(
            self.model,
            self.level,
            self.template_kind,
            self.charset.as_deref(),
        ) else {
            return;
        };
        let new_tags: HashSet<Tag> = fresh.iter().map(|e| e.tag()).collect();
        if keep_added {
            for elem in self.identifier.iter() {
                if !self.template_tags.contains(&elem.tag()) && !new_tags.contains(&elem.tag()) {
                    fresh.put(elem.clone());
                }
            }
        }
        self.presets.retain(|(t, _)| fresh.get(*t).is_some());
        self.identifier = fresh;
        self.template_tags = new_tags;
        self.edited = false;
        self.editor.reset();
        self.lints_stale = true;
    }

    /// Switch model/level: at once when nothing was edited, otherwise after
    /// the user confirms.
    fn retarget(&mut self, model: InfoModel, level: QrLevel) {
        let level = if level.valid_in(model) {
            level
        } else {
            QrLevel::Study
        };
        if self.edited {
            self.pending_target = Some(PendingTarget { model, level });
        } else {
            self.model = model;
            self.level = level;
            self.ensure_template_kind();
            self.apply_template(false);
        }
    }

    /// App default exists for Study Root only.
    fn ensure_template_kind(&mut self) {
        if qr_keys::template(self.model, self.level, self.template_kind, None).is_none() {
            self.template_kind = TemplateKind::Required;
        }
    }

    // ── Per frame ──

    /// What the run sends: the identifier with presets resolved for today.
    fn identifier_to_send(&self) -> InMemDicomObject {
        let today = chrono::Local::now().date_naive();
        qr_keys::resolve_presets(&self.identifier, &self.presets, today)
    }

    fn refresh_lints(&mut self) {
        if !self.lints_stale {
            return;
        }
        let ctx = LintContext::new(self.model, Some(self.level));
        self.lints = qr_keys::lint(&ctx, &self.identifier_to_send());
        self.lints_stale = false;
    }

    fn drain_events(&mut self, ctx: &egui::Context) {
        let Some(rx) = self.running.as_ref().and_then(|r| r.rx.as_ref()) else {
            return;
        };
        let mut finished = false;
        loop {
            match rx.try_recv() {
                Ok(QueryMsg::Events(events)) => {
                    for e in events {
                        finished |= e.is_terminal();
                        self.results.push(e);
                    }
                }
                Ok(QueryMsg::Failed(message)) => {
                    self.results.error = Some(message);
                    finished = true;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if !finished && self.results.final_event.is_none() {
                        self.results.error =
                            Some("The query worker ended without a final response.".to_owned());
                    }
                    finished = true;
                    break;
                }
            }
            if finished {
                break;
            }
        }
        if finished {
            self.running = None;
            if let Some(h) = self.store.history.front_mut()
                && h.outcome.is_none()
            {
                h.outcome = Some(
                    self.results
                        .error
                        .clone()
                        .or_else(|| self.results.summary())
                        .unwrap_or_default(),
                );
            }
        } else {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }

    /// Draw the tab. Returns a request for the app when the user runs the
    /// query.
    pub fn show_inline(&mut self, ui: &mut egui::Ui) -> Option<QueryTabRequest> {
        self.drain_events(ui.ctx());
        self.refresh_lints();
        self.refresh_dirty();
        let mut request = store::show_toolbar(ui, self);
        ui.separator();

        // DICOMweb: what the identifier becomes, for the strip and for Run.
        let translated = self.connection().is_some_and(|c| c.web).then(|| {
            self.qido
                .translate(self.model, self.level, &self.identifier_to_send())
        });
        self.show_header(ui, translated.as_ref(), &mut request);
        if let Some(translated) = &translated {
            ui.separator();
            qido::show(ui, &mut self.qido, translated, self.id);
        }
        self.show_confirm_retarget(ui.ctx());
        if let Some(r) = store::show_dialogs(ui.ctx(), self) {
            request = Some(r);
        }
        ui.separator();

        egui::Panel::left(self.id.with("editor"))
            .resizable(true)
            .min_size(360.0)
            .default_size(560.0)
            .show(ui, |ui| {
                let changed = editor::show(ui, self);
                if changed {
                    self.edited = true;
                    self.lints_stale = true;
                }
            });
        if let Some(action) = results::show(ui, &mut self.results, self.id)
            && let Some(r) = self.result_request(action)
        {
            request = Some(r);
        }
        request
    }

    /// `translated`: the QIDO-RS request on a DICOMweb connection.
    /// A results action as a request for the app, to the browser tab the
    /// run went to.
    fn result_request(&mut self, action: results::ResultAction) -> Option<QueryTabRequest> {
        let Some(browser_id) = self.results.browser_id else {
            self.notice(Err(
                "The run has no browser tab to show its results in".to_owned()
            ));
            return None;
        };
        match action {
            results::ResultAction::LoadStudies { replace } => {
                Some(QueryTabRequest::LoadIntoBrowser {
                    browser_id,
                    rows: self.results.identifiers(),
                    replace,
                })
            }
            results::ResultAction::Reveal(i) => {
                let target = self.results.reveal_target(i)?;
                Some(QueryTabRequest::Reveal {
                    browser_id,
                    study_uid: target.study_uid,
                    series_uid: target.series_uid,
                    sop_uid: target.sop_uid,
                })
            }
        }
    }

    fn show_header(
        &mut self,
        ui: &mut egui::Ui,
        translated: Option<&Result<qr_keys::QidoQuery, String>>,
        request: &mut Option<QueryTabRequest>,
    ) {
        ui.horizontal_wrapped(|ui| {
            // Connection (D2): the browser tab, by id.
            ui.label("Connection:");
            let current = self
                .connection_label()
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    if self.browser_id.is_some() {
                        "connection closed".to_owned()
                    } else {
                        "none".to_owned()
                    }
                });
            let mut pick = None;
            egui::ComboBox::from_id_salt(self.id.with("conn"))
                .selected_text(current)
                .width(200.0)
                .show_ui(ui, |ui| {
                    for c in &self.connections {
                        if ui
                            .selectable_label(Some(c.browser_id) == self.browser_id, &c.label)
                            .clicked()
                        {
                            pick = Some(c.browser_id);
                        }
                    }
                    if self.connections.is_empty() {
                        ui.label(RichText::new("No browser tab is connected").color(MUTED));
                    }
                });
            if let Some(id) = pick {
                self.browser_id = Some(id);
            }

            ui.separator();
            let (mut model, mut level) = (self.model, self.level);
            egui::ComboBox::from_id_salt(self.id.with("model"))
                .selected_text(model.label())
                .show_ui(ui, |ui| {
                    for m in InfoModel::ALL {
                        ui.selectable_value(&mut model, m, m.label());
                    }
                });
            egui::ComboBox::from_id_salt(self.id.with("level"))
                .selected_text(level.code())
                .show_ui(ui, |ui| {
                    for &l in model.levels() {
                        ui.selectable_value(&mut level, l, l.code());
                    }
                });
            if (model, level) != (self.model, self.level) {
                self.retarget(model, level);
            }

            let priorities = [
                (PRIORITY_LOW, "LOW"),
                (PRIORITY_MEDIUM, "MEDIUM"),
                (PRIORITY_HIGH, "HIGH"),
            ];
            let current = priorities
                .iter()
                .find(|(p, _)| *p == self.priority)
                .map_or("?", |(_, l)| l);
            egui::ComboBox::from_id_salt(self.id.with("priority"))
                .selected_text(format!("Priority {current}"))
                .show_ui(ui, |ui| {
                    for (p, label) in priorities {
                        ui.selectable_value(&mut self.priority, p, label);
                    }
                })
                .response
                .on_hover_text("C-FIND-RQ Priority (0000,0700); SCPs may ignore it");

            ui.separator();
            ui.label("Template:");
            egui::ComboBox::from_id_salt(self.id.with("template"))
                .selected_text(self.template_kind.label())
                .show_ui(ui, |ui| {
                    for k in TemplateKind::ALL {
                        let available =
                            qr_keys::template(self.model, self.level, k, None).is_some();
                        ui.add_enabled_ui(available, |ui| {
                            ui.selectable_value(&mut self.template_kind, k, k.label())
                                .on_disabled_hover_text(
                                    "The browser sends no query of its own here",
                                );
                        });
                    }
                });
            if ui
                .button("Apply")
                .on_hover_text("Replace the identifier with the template (keys you added stay)")
                .clicked()
            {
                self.apply_template(true);
            }

            ui.separator();
            let target = self
                .browser_id
                .filter(|id| self.connections.iter().any(|c| c.browser_id == *id));
            if let Some(run) = &self.running {
                let label = if run.stop_requested {
                    "Stopping…"
                } else {
                    "⏹ Stop"
                };
                let stopping = run.stop_requested;
                let hover = if translated.is_some() {
                    "Stop waiting: the answer is discarded (HTTP has no cancel)"
                } else {
                    "Send a C-CANCEL; abort if the SCP does not end the query"
                };
                if ui
                    .add_enabled(!stopping, egui::Button::new(label))
                    .on_hover_text(hover)
                    .clicked()
                {
                    self.stop();
                }
                ui.spinner();
            } else {
                // DICOMweb: the request text, or why there is none.
                let qido_target = translated.map(|t| {
                    self.qido.target(t).ok_or_else(|| match t {
                        Err(e) if !self.qido.detached() => e.clone(),
                        _ => "The QIDO-RS request is empty".to_owned(),
                    })
                });
                let blocked = match (&target, &qido_target) {
                    (None, _) if self.browser_id.is_some() => {
                        Some("The connection's browser tab was closed: pick another".to_owned())
                    }
                    (None, _) => Some("Pick a connection first".to_owned()),
                    (_, Some(Err(e))) => Some(e.clone()),
                    _ => None,
                };
                let resp = ui.add_enabled(blocked.is_none(), egui::Button::new("▶ Run"));
                let resp = match &blocked {
                    Some(why) => resp.on_disabled_hover_text(why),
                    None => resp,
                };
                if resp.clicked()
                    && let Some(browser_id) = target
                {
                    let identifier = self.identifier_to_send();
                    let web = qido_target.is_some();
                    // Hand-typed QIDO-RS: the identifier is not what was sent.
                    let compare = !(web && self.qido.detached());
                    self.results.start(&identifier, web, compare);
                    // The level the archive was asked at: the identifier's,
                    // which QIDO-RS falls back from to the tab's. A hand-typed
                    // QIDO-RS request says it in its path, not known here.
                    let sent_level = identifier
                        .get(tags::QUERY_RETRIEVE_LEVEL)
                        .and_then(element_text)
                        .and_then(|v| QrLevel::from_code(&v));
                    let level = match (web, compare) {
                        (true, false) => None,
                        (true, true) => sent_level.or(Some(self.level)),
                        _ => sent_level,
                    };
                    self.results.set_origin(Some(browser_id), level);
                    *request = Some(QueryTabRequest::Run {
                        browser_id,
                        request: Box::new(RawFindRequest {
                            priority: self.priority,
                            sop_class_override: self.sop_class.clone(),
                            qido_target: qido_target.and_then(Result::ok),
                            ..RawFindRequest::new(self.model, identifier)
                        }),
                    });
                    self.record_run();
                    self.running = Some(Running {
                        rx: None,
                        cancel: QueryCancel::new(),
                        stop_requested: false,
                    });
                }
            }
            if let Some(summary) = self.results.summary() {
                ui.separator();
                ui.label(summary);
            }
        });
        if !self.editor.unapplied.is_empty() {
            ui.label(
                RichText::new(format!(
                    "⚠ {} value(s) could not be encoded and are not in the identifier",
                    self.editor.unapplied.len()
                ))
                .color(ERROR_COLOR),
            );
        }
    }

    fn show_confirm_retarget(&mut self, ctx: &egui::Context) {
        let Some(target) = self.pending_target else {
            return;
        };
        let mut decision = None;
        egui::Window::new("Change query level")
            .id(self.id.with("confirm_retarget"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(format!(
                    "Re-apply the {} template for {} {}?",
                    self.template_kind.label(),
                    target.model.label(),
                    target.level.code()
                ));
                ui.label(
                    RichText::new(
                        "Your values for template keys are replaced; keys you added stay.",
                    )
                    .color(MUTED),
                );
                ui.horizontal(|ui| {
                    if ui.button("Re-apply").clicked() {
                        decision = Some(true);
                    }
                    if ui.button("Cancel").clicked() {
                        decision = Some(false);
                    }
                });
            });
        match decision {
            Some(true) => {
                self.pending_target = None;
                self.model = target.model;
                self.level = target.level;
                self.ensure_template_kind();
                self.apply_template(true);
            }
            Some(false) => self.pending_target = None,
            None => {}
        }
    }
}

/// The value of a primitive element as text, `None` for a sequence.
fn element_text(elem: &dicom_object::mem::InMemElement) -> Option<String> {
    match elem.value() {
        Value::Primitive(pv) => Some(pv.to_str().into_owned()),
        _ => None,
    }
}

/// `Keyword (gggg,eeee)`, or the bare tag when the dictionary has no name.
fn tag_name(tag: Tag) -> String {
    match crate::dicomhelper::dicom_edit::dictionary_keyword(tag) {
        Some(kw) => format!("{kw} {tag}"),
        None => tag.to_string(),
    }
}

/// A DIMSE status with its class.
fn status_text(status: u16) -> String {
    let class = match status {
        0x0000 => "success",
        0xFF00 | 0xFF01 => "pending",
        0xFE00 => "cancelled",
        s if s & 0xF000 == 0xA000 || s & 0xF000 == 0xC000 => "failure",
        0x0122 | 0x0124 => "failure",
        0x0001 | 0xB000..=0xBFFF => "warning",
        _ => "?",
    };
    format!("{status:04X} {class}")
}

#[cfg(test)]
mod tests;
