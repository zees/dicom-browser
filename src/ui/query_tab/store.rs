//! Stored queries in the query tab (plan-83 phase 5): the toolbar that loads,
//! saves and exports them, the tab's run history, and the questions asked
//! before edits are thrown away.
//!
//! The tab does no I/O. It asks the app ([`QueryTabRequest`]) and the app
//! answers through [`QueryTab::load`], [`QueryTab::saved`],
//! [`QueryTab::set_library`] and [`QueryTab::notice`].

use std::collections::VecDeque;
use std::path::PathBuf;

use egui::RichText;

use super::{ERROR_COLOR, MUTED, QueryTab, QueryTabRequest};
use crate::dicomhelper::qr_keys::{StoredQuery, findscu_command, identifier_to_json};

/// Runs kept in the tab's history. In memory only: identifiers hold patient
/// data, and the history goes with the tab (plan-83 §7.5).
const HISTORY_LEN: usize = 30;

/// A query in the library, as the Load menu lists it.
#[derive(Debug, Clone)]
pub struct LibraryEntry {
    pub name: String,
    pub description: String,
    pub path: PathBuf,
}

/// Where the tab's query was loaded from or last saved to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuerySource {
    Library(PathBuf),
    File(PathBuf),
}

/// Where a save goes. `None`: a new library file, or a file the user picks.
#[derive(Debug, Clone)]
pub enum SaveTarget {
    Library(Option<PathBuf>),
    File(Option<PathBuf>),
}

/// The stored query behind the tab.
#[derive(Default)]
pub(super) struct DocState {
    pub(super) name: String,
    pub(super) description: String,
    pub(super) source: Option<QuerySource>,
    pub(super) created: Option<String>,
    /// [`StoredQuery::fingerprint`] of what was loaded or saved.
    pub(super) saved_fingerprint: Option<String>,
    /// The editor differs from the stored version (refreshed every frame).
    pub(super) dirty: bool,
}

pub(super) struct HistoryEntry {
    time: String,
    connection: String,
    query: StoredQuery,
    /// The run's summary line, once it ended.
    pub(super) outcome: Option<String>,
}

/// What waits for "discard your edits?".
enum Pending {
    Request(QueryTabRequest),
    Restore(usize),
    Close,
}

struct SaveAsDraft {
    name: String,
    description: String,
}

#[derive(Default)]
pub(super) struct StoreUi {
    library: Vec<LibraryEntry>,
    filter: String,
    save_as: Option<SaveAsDraft>,
    confirm: Option<Pending>,
    delete: Option<LibraryEntry>,
    notice: Option<Result<String, String>>,
    pub(super) history: VecDeque<HistoryEntry>,
}

impl QueryTab {
    /// The library's queries, from the app.
    pub fn set_library(&mut self, entries: Vec<LibraryEntry>) {
        self.store.library = entries;
    }

    /// A message from the app: what an export or save did, or why it failed.
    pub fn notice(&mut self, notice: Result<String, String>) {
        self.store.notice = Some(notice);
    }

    /// Load `query` exactly as stored: model, level, options and identifier,
    /// no template, nothing "fixed" (§7.3).
    pub fn load(&mut self, query: StoredQuery, source: Option<QuerySource>, warnings: Vec<String>) {
        self.apply_query(&query);
        self.doc = DocState {
            name: query.name.clone(),
            description: query.description.clone(),
            source,
            created: query.created.clone(),
            saved_fingerprint: None,
            dirty: false,
        };
        self.doc.saved_fingerprint = Some(self.snapshot().fingerprint());
        self.store.notice = (!warnings.is_empty()).then(|| {
            Err(format!(
                "Loaded with {} problem(s): {}",
                warnings.len(),
                warnings.join("; ")
            ))
        });
    }

    /// The app wrote `query` (as built by [`Self::stored_for_save`]) to
    /// `source`.
    pub fn saved(&mut self, source: QuerySource, query: &StoredQuery) {
        self.doc.name = query.name.clone();
        self.doc.description = query.description.clone();
        self.doc.created = query.created.clone();
        self.doc.source = Some(source);
        self.doc.saved_fingerprint = Some(self.snapshot().fingerprint());
        self.doc.dirty = false;
    }

    /// Whether closing the tab may go ahead now; otherwise the tab asks
    /// first and closes itself through [`QueryTabRequest::CloseTab`].
    pub fn request_close(&mut self) -> bool {
        if !self.doc.dirty {
            return true;
        }
        self.store.confirm = Some(Pending::Close);
        false
    }

    pub fn is_dirty(&self) -> bool {
        self.doc.dirty
    }

    /// The tab's state as a query, the identifier as edited.
    pub(super) fn snapshot(&self) -> StoredQuery {
        StoredQuery {
            name: self.doc.name.clone(),
            description: self.doc.description.clone(),
            presets: self.presets.clone(),
            priority: self.priority,
            sop_class: self.sop_class.clone(),
            qido: self.qido.options.clone(),
            qido_override: self.qido.override_text.clone(),
            created: self.doc.created.clone(),
            modified: None,
            ..StoredQuery::new(self.model, self.level, self.identifier.clone())
        }
    }

    /// What a save writes: presets resolved into the identifier for tools
    /// that do not know them (the presets themselves are kept), and the
    /// times stamped.
    pub(super) fn stored_for_save(&self, name: String, description: String) -> StoredQuery {
        let now = chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false);
        StoredQuery {
            name,
            description,
            identifier: self.identifier_to_send(),
            created: Some(self.doc.created.clone().unwrap_or_else(|| now.clone())),
            modified: Some(now),
            ..self.snapshot()
        }
    }

    pub(super) fn refresh_dirty(&mut self) {
        self.doc.dirty = self
            .doc
            .saved_fingerprint
            .as_ref()
            .is_some_and(|f| *f != self.snapshot().fingerprint());
    }

    /// A run started: remember it.
    pub(super) fn record_run(&mut self) {
        let entry = HistoryEntry {
            time: chrono::Local::now().format("%H:%M:%S").to_string(),
            connection: self.connection_label().unwrap_or("?").to_owned(),
            query: self.snapshot(),
            outcome: None,
        };
        self.store.history.push_front(entry);
        self.store.history.truncate(HISTORY_LEN);
    }

    fn save_request(&self, to: SaveTarget, name: String, description: String) -> QueryTabRequest {
        QueryTabRequest::Save {
            query: Box::new(self.stored_for_save(name, description)),
            to,
        }
    }

    /// Ask before `pending` replaces unsaved edits.
    fn guarded(&mut self, pending: Pending) -> Option<QueryTabRequest> {
        if self.doc.dirty {
            self.store.confirm = Some(pending);
            return None;
        }
        self.run_pending(pending)
    }

    fn run_pending(&mut self, pending: Pending) -> Option<QueryTabRequest> {
        match pending {
            Pending::Request(r) => Some(r),
            Pending::Restore(i) => {
                if let Some(q) = self.store.history.get(i).map(|h| h.query.clone()) {
                    self.apply_query(&q);
                }
                None
            }
            Pending::Close => Some(QueryTabRequest::CloseTab),
        }
    }
}

/// The toolbar row.
pub(super) fn show_toolbar(ui: &mut egui::Ui, tab: &mut QueryTab) -> Option<QueryTabRequest> {
    // Loads and restores replace the query: they ask first when it has
    // unsaved edits. Saves and exports go straight out.
    let mut out = None;
    let mut direct = None;
    let save_shortcut = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::S);
    let shortcut = ui.input_mut(|i| i.consume_shortcut(&save_shortcut));
    ui.horizontal_wrapped(|ui| {
        // Load ▾
        let load = ui.menu_button("📂 Load ▾", |ui| {
            ui.set_min_width(260.0);
            ui.add(
                egui::TextEdit::singleline(&mut tab.store.filter)
                    .hint_text("Filter")
                    .desired_width(240.0),
            );
            let filter = tab.store.filter.to_lowercase();
            let mut shown = 0;
            egui::ScrollArea::vertical()
                .max_height(320.0)
                .show(ui, |ui| {
                    for entry in &tab.store.library {
                        if !filter.is_empty() && !entry.name.to_lowercase().contains(&filter) {
                            continue;
                        }
                        shown += 1;
                        let mut hover = entry.path.display().to_string();
                        if !entry.description.is_empty() {
                            hover = format!("{}\n{hover}", entry.description);
                        }
                        let r = ui.button(&entry.name).on_hover_text(hover);
                        if r.clicked() {
                            out = Some(Pending::Request(QueryTabRequest::Load {
                                path: entry.path.clone(),
                                from_library: true,
                                new_tab: false,
                            }));
                            ui.close();
                        }
                        r.context_menu(|ui| {
                            if ui.button("Open in new tab").clicked() {
                                out = Some(Pending::Request(QueryTabRequest::Load {
                                    path: entry.path.clone(),
                                    from_library: true,
                                    new_tab: true,
                                }));
                                ui.close();
                            }
                            if ui.button("Delete…").clicked() {
                                tab.store.delete = Some(entry.clone());
                                ui.close();
                            }
                        });
                    }
                });
            if shown == 0 {
                ui.label(
                    RichText::new(if tab.store.library.is_empty() {
                        "No saved queries yet"
                    } else {
                        "None match the filter"
                    })
                    .color(MUTED),
                );
            }
            ui.separator();
            if ui.button("Open file…").clicked() {
                out = Some(Pending::Request(QueryTabRequest::OpenFile));
                ui.close();
            }
        });
        if load.response.clicked() {
            // Re-read the library each time the menu opens.
            tab.store.filter.clear();
            direct = Some(QueryTabRequest::RefreshLibrary);
        }

        let save = ui
            .button("💾 Save")
            .on_hover_text("Save over the stored query (Ctrl+S)");
        if save.clicked() || shortcut {
            let (name, description) = (tab.doc.name.clone(), tab.doc.description.clone());
            match tab.doc.source.clone() {
                Some(QuerySource::Library(p)) => {
                    direct =
                        Some(tab.save_request(SaveTarget::Library(Some(p)), name, description));
                }
                Some(QuerySource::File(p)) => {
                    direct = Some(tab.save_request(SaveTarget::File(Some(p)), name, description));
                }
                None => tab.open_save_as(),
            }
        }
        if ui
            .button("Save as…")
            .on_hover_text("Save to the library under a name")
            .clicked()
        {
            tab.open_save_as();
        }
        if ui.button("Save to file…").clicked() {
            let (name, description) = (tab.doc.name.clone(), tab.doc.description.clone());
            direct = Some(tab.save_request(SaveTarget::File(None), name, description));
        }

        ui.separator();
        ui.menu_button("🕘 History ▾", |ui| {
            ui.label(
                RichText::new("This tab's runs, newest first; kept in memory only").color(MUTED),
            );
            if tab.store.history.is_empty() {
                ui.label(RichText::new("No runs yet").color(MUTED));
            }
            for (i, h) in tab.store.history.iter().enumerate() {
                let text = format!(
                    "{} · {} {} · {} · {}",
                    h.time,
                    h.query.model.label(),
                    h.query.level.code(),
                    h.connection,
                    h.outcome.as_deref().unwrap_or("running…")
                );
                if ui
                    .button(text)
                    .on_hover_text("Restore this query into the editor")
                    .clicked()
                {
                    out = Some(Pending::Restore(i));
                    ui.close();
                }
            }
        });

        ui.menu_button("📤 Export ▾", |ui| {
            let findscu = tab.connection().and_then(|c| c.findscu.clone());
            let resp = ui.add_enabled(
                findscu.is_some(),
                egui::Button::new("Copy as findscu command line"),
            );
            let resp =
                resp.on_disabled_hover_text("Needs a DIMSE connection, for the AE titles and port");
            if resp.clicked()
                && let Some(target) = findscu
            {
                let cmd = findscu_command(&target, tab.model, &tab.identifier_to_send());
                ui.ctx().copy_text(cmd);
                tab.store.notice = Some(Ok("findscu command line copied".to_owned()));
                ui.close();
            }
            if ui.button("Copy identifier as DICOM JSON").clicked() {
                let json = identifier_to_json(&tab.identifier_to_send());
                ui.ctx()
                    .copy_text(serde_json::to_string_pretty(&json).unwrap_or_default());
                tab.store.notice = Some(Ok("Identifier copied as DICOM JSON".to_owned()));
                ui.close();
            }
            if ui
                .button("Identifier as .dcm file…")
                .on_hover_text("findscu reads a query from such a file")
                .clicked()
            {
                direct = Some(QueryTabRequest::ExportIdentifier {
                    model: tab.model,
                    identifier: Box::new(tab.identifier_to_send()),
                });
                ui.close();
            }
            ui.separator();
            let has_rows = tab.results.has_rows();
            if ui
                .add_enabled(has_rows, egui::Button::new("Results as CSV…"))
                .clicked()
            {
                direct = Some(QueryTabRequest::ExportResultsCsv(tab.results.to_csv()));
                ui.close();
            }
            if ui
                .add_enabled(has_rows, egui::Button::new("Results as .dcm files…"))
                .on_hover_text("One file per response identifier, into a folder")
                .clicked()
            {
                direct = Some(QueryTabRequest::ExportResultsDcm {
                    model: tab.model,
                    identifiers: tab.results.identifiers(),
                });
                ui.close();
            }
        });

        ui.separator();
        let name = if tab.doc.name.is_empty() {
            "unsaved query".to_owned()
        } else {
            tab.doc.name.clone()
        };
        let mut label = RichText::new(format!("{name}{}", if tab.doc.dirty { " •" } else { "" }));
        if tab.doc.name.is_empty() {
            label = label.color(MUTED);
        }
        let hover = match &tab.doc.source {
            Some(QuerySource::Library(p)) => format!("In the library: {}", p.display()),
            Some(QuerySource::File(p)) => format!("File: {}", p.display()),
            None => "Not saved".to_owned(),
        };
        ui.label(label).on_hover_text(hover);
        match &tab.store.notice {
            Some(Ok(m)) => {
                ui.label(RichText::new(m).color(MUTED));
            }
            Some(Err(m)) => {
                ui.label(RichText::new(format!("⚠ {m}")).color(ERROR_COLOR));
            }
            None => {}
        }
    });
    match out {
        Some(pending) => tab.guarded(pending).or(direct),
        None => direct,
    }
}

impl QueryTab {
    fn open_save_as(&mut self) {
        self.store.save_as = Some(SaveAsDraft {
            name: self.doc.name.clone(),
            description: self.doc.description.clone(),
        });
    }
}

/// The windows: Save as, discard edits, delete from the library.
pub(super) fn show_dialogs(ctx: &egui::Context, tab: &mut QueryTab) -> Option<QueryTabRequest> {
    let mut request = None;
    if let Some(draft) = &mut tab.store.save_as {
        let mut save = false;
        let mut cancel = false;
        egui::Window::new("Save query to the library")
            .id(tab.id.with("save_as"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                egui::Grid::new(tab.id.with("save_as_grid"))
                    .num_columns(2)
                    .show(ui, |ui| {
                        ui.label("Name:");
                        ui.add(egui::TextEdit::singleline(&mut draft.name).desired_width(300.0));
                        ui.end_row();
                        ui.label("Description:");
                        ui.add(
                            egui::TextEdit::multiline(&mut draft.description)
                                .desired_rows(3)
                                .desired_width(300.0),
                        );
                        ui.end_row();
                    });
                ui.horizontal(|ui| {
                    let named = !draft.name.trim().is_empty();
                    save = ui.add_enabled(named, egui::Button::new("Save")).clicked();
                    cancel = ui.button("Cancel").clicked();
                });
            });
        if save {
            let draft = tab.store.save_as.take().expect("open");
            // A new library entry; only Save writes over the loaded one.
            request = Some(tab.save_request(
                SaveTarget::Library(None),
                draft.name.trim().to_owned(),
                draft.description,
            ));
        } else if cancel {
            tab.store.save_as = None;
        }
    }

    if tab.store.confirm.is_some() {
        let mut decision = None;
        let what = match &tab.store.confirm {
            Some(Pending::Close) => "Close the tab",
            _ => "Replace the query",
        };
        egui::Window::new("Unsaved query edits")
            .id(tab.id.with("confirm_discard"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(format!(
                    "\"{}\" has edits that are not saved. {what} and discard them?",
                    tab.doc.name
                ));
                ui.horizontal(|ui| {
                    if ui.button("Discard").clicked() {
                        decision = Some(true);
                    }
                    if ui.button("Cancel").clicked() {
                        decision = Some(false);
                    }
                });
            });
        match decision {
            Some(true) => {
                let pending = tab.store.confirm.take().expect("open");
                request = tab.run_pending(pending);
            }
            Some(false) => tab.store.confirm = None,
            None => {}
        }
    }

    if let Some(entry) = tab.store.delete.clone() {
        let mut decision = None;
        egui::Window::new("Delete saved query")
            .id(tab.id.with("confirm_delete"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(format!("Delete \"{}\" from the library?", entry.name));
                ui.label(RichText::new(entry.path.display().to_string()).color(MUTED));
                ui.horizontal(|ui| {
                    if ui.button("Delete").clicked() {
                        decision = Some(true);
                    }
                    if ui.button("Cancel").clicked() {
                        decision = Some(false);
                    }
                });
            });
        match decision {
            Some(true) => {
                tab.store.delete = None;
                if tab.doc.source == Some(QuerySource::Library(entry.path.clone())) {
                    // The tab's query is no longer stored anywhere.
                    tab.doc.source = None;
                    tab.doc.saved_fingerprint = None;
                }
                request = Some(QueryTabRequest::DeleteFromLibrary(entry.path));
            }
            Some(false) => tab.store.delete = None,
            None => {}
        }
    }
    if tab.doc.dirty && tab.store.notice.as_ref().is_some_and(Result::is_ok) {
        // A stale "saved" message under a changed query misleads.
        tab.store.notice = None;
    }
    request
}
