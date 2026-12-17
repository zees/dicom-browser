//! *Select instances…* tab (plan-67 §4).
//!
//! Opened from the tree-view context menu on a patient, study or series. It
//! shows the scope as a checkbox tree, filled by a query-only scope fetch —
//! nothing is downloaded — and hands the checked set on to *Trans-Move…*,
//! *Download…*, *Create Zip file…* or *Modify / Anonymize…*. Each moves or
//! retrieves only the checked instances.
//!
//! The search panel's *Show results* opens the same tab on the hits
//! (plan-67 §5), with a tree built from the browser model and no fetch.
//!
//! The tree and the worker are shared with the Zip and Anonymize tabs:
//! [`crate::ui::scope_tree::ScopeTree`] and
//! [`crate::app::scope_fetch_worker`].
//!
//! *Select with references…* (plan-78) opens it on the outgoing-reference
//! closure of one or more instances, collected from the local index by
//! [`crate::app::reference_selection_worker`]; see [`ReferenceSelection`].

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;

use egui::{Color32, RichText};

use crate::backend::references::ReferenceQueryable;
use crate::backend::scope_fetch::ScopeFetchMsg;
use crate::ui::scope_tree::{RowNote, ScopeTree};

/// Row-id prefix for this tab's scope tree.
pub const SCOPE_TREE_SALT: &str = "select";

const WARN_COLOR: Color32 = Color32::from_rgb(220, 180, 80);

/// What the user asked to do with the checked set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionRequest {
    TransMove,
    Download,
    CreateZip,
    Anonymize,
    /// *Complete image series* was toggled: collect the closure again with
    /// the new setting (plan-78 §4.2).
    RecollectReferences,
}

/// A selection tab opened by *Select with references…* (plan-78): what the
/// closure was collected from, so it can be collected again.
pub struct ReferenceSelection {
    /// SOP Instance UIDs the user picked.
    pub seeds: Vec<String>,
    /// "RTDOSE #1" or "3 picked instances", for the context label.
    pub seed_label: String,
    pub complete_image_series: bool,
    /// The connection's reference index.
    pub references: Arc<dyn ReferenceQueryable>,
    /// A worker is collecting the closure.
    loading: bool,
    /// The last collection failed.
    error: Option<String>,
    /// References not available locally / other-patient members, shown above
    /// the tree (§4.4).
    warnings: Vec<RowNote>,
}

impl ReferenceSelection {
    pub fn new(
        seeds: Vec<String>,
        seed_label: String,
        references: Arc<dyn ReferenceQueryable>,
    ) -> Self {
        Self {
            seeds,
            seed_label,
            complete_image_series: true,
            references,
            loading: true,
            error: None,
            warnings: Vec::new(),
        }
    }
}

pub struct SelectionTab {
    /// Heading above the tree.
    title: &'static str,
    /// Long label shown on tab hover.
    pub context_label: String,
    tree: ScopeTree,
    rx: Option<Receiver<ScopeFetchMsg>>,
    /// Set on drop so the query stops early.
    cancel: Arc<AtomicBool>,
    /// Set for *Select with references…*.
    references: Option<ReferenceSelection>,
}

impl SelectionTab {
    pub fn new(
        context_label: String,
        tree: ScopeTree,
        cancel: Arc<AtomicBool>,
        rx: Receiver<ScopeFetchMsg>,
    ) -> Self {
        Self {
            title: "Select instances",
            context_label,
            tree,
            rx: Some(rx),
            cancel,
            references: None,
        }
    }

    /// *Select with references…*: an empty tab showing "Collecting
    /// references…" until [`Self::set_reference_tree`] fills it.
    pub fn references_pending(
        context_label: String,
        patient_name: String,
        patient_id: String,
        references: ReferenceSelection,
    ) -> Self {
        Self {
            title: "Select with references",
            context_label,
            tree: ScopeTree::new(patient_name, patient_id, SCOPE_TREE_SALT).query_only(),
            rx: None,
            cancel: Arc::new(AtomicBool::new(false)),
            references: Some(references),
        }
    }

    pub fn reference_selection(&self) -> Option<&ReferenceSelection> {
        self.references.as_ref()
    }

    /// Start collecting again: empty the tree until the result arrives.
    pub fn mark_references_loading(&mut self) {
        if let Some(refs) = &mut self.references {
            refs.loading = true;
            refs.error = None;
            refs.warnings.clear();
            self.tree = ScopeTree::new(
                self.tree.patient_name().to_owned(),
                self.tree.patient_id().to_owned(),
                SCOPE_TREE_SALT,
            )
            .query_only();
        }
    }

    /// The collected closure as a finished tree, with the warnings to show
    /// above it.
    pub fn set_reference_tree(
        &mut self,
        mut tree: ScopeTree,
        context_label: String,
        warnings: Vec<RowNote>,
    ) {
        tree.mark_fetch_finished();
        self.tree = tree;
        self.context_label = context_label;
        if let Some(refs) = &mut self.references {
            refs.loading = false;
            refs.error = None;
            refs.warnings = warnings;
        }
    }

    /// Collecting the closure failed: show why, with nothing to act on.
    pub fn set_reference_error(&mut self, error: String) {
        self.tree.mark_fetch_finished();
        if let Some(refs) = &mut self.references {
            refs.loading = false;
            refs.error = Some(error);
        }
    }

    /// A tab over a tree that is already complete: search results, seeded
    /// from the browser model with nothing left to query.
    pub fn search_results(context_label: String, tree: ScopeTree) -> Self {
        Self::complete("Search results", context_label, tree)
    }

    /// A tab over the instances picked with Ctrl/Shift-click in the main tree
    /// (plan-67 §7), likewise seeded from the browser model.
    pub fn picked(context_label: String, tree: ScopeTree) -> Self {
        Self::complete("Select instances", context_label, tree)
    }

    fn complete(title: &'static str, context_label: String, mut tree: ScopeTree) -> Self {
        tree.mark_fetch_finished();
        Self {
            title,
            context_label,
            tree,
            rx: None,
            cancel: Arc::new(AtomicBool::new(false)),
            references: None,
        }
    }

    pub fn tree(&self) -> &ScopeTree {
        &self.tree
    }

    fn poll(&mut self, ctx: &egui::Context) {
        let mut msgs = Vec::new();
        let mut disconnected = false;
        if let Some(rx) = &self.rx {
            loop {
                match rx.try_recv() {
                    Ok(msg) => msgs.push(msg),
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        self.tree.apply_msgs(msgs);
        if disconnected {
            self.tree.mark_fetch_finished();
            self.rx = None;
        }
        // A reference collection repaints when its result arrives; only a
        // scope query streams into the tree.
        if self.rx.is_some() && !self.tree.query_done() {
            ctx.request_repaint();
        }
    }

    pub fn show_inline(&mut self, ui: &mut egui::Ui) -> Option<SelectionRequest> {
        self.poll(ui.ctx());

        let (checked, _) = self.tree.selection_counts();
        let series = self.tree.checked_series_count();
        let collecting = self.references.as_ref().is_some_and(|r| r.loading);
        let query_done = self.tree.query_done() && !collecting;
        let mut request = None;

        ui.horizontal(|ui| {
            ui.strong(self.title);
            ui.weak(&self.context_label);
        });
        ui.add_space(2.0);

        ui.horizontal(|ui| {
            ui.label(format!(
                "{checked} instance{} in {series} series selected",
                if checked == 1 { "" } else { "s" }
            ));
            if !query_done {
                ui.add(egui::Spinner::new().size(14.0));
                ui.weak(if collecting {
                    "Collecting references…"
                } else {
                    "Querying…"
                });
            }
        });

        if let Some(refs) = &mut self.references {
            let resp = ui
                .add_enabled(
                    !refs.loading,
                    egui::Checkbox::new(&mut refs.complete_image_series, "Complete image series"),
                )
                .on_hover_text(
                    "An image that is referenced brings its whole series along: a \
                     structure set names only the slices it contours, and a CT \
                     missing the others is of no use to whoever receives it.",
                );
            if resp.changed() {
                request = Some(SelectionRequest::RecollectReferences);
            }
            if let Some(err) = &refs.error {
                ui.colored_label(
                    Color32::from_rgb(220, 90, 80),
                    format!("Could not collect the references: {err}"),
                );
            }
            for w in &refs.warnings {
                ui.label(RichText::new(format!("⚠ {}", w.text)).color(WARN_COLOR))
                    .on_hover_text(&w.hover);
            }
        }

        let query_errors = self.tree.query_errors();
        if !query_errors.is_empty() {
            ui.label(
                RichText::new(format!(
                    "⚠ {} query problem(s) — some items may be missing.",
                    query_errors.len()
                ))
                .color(WARN_COLOR),
            )
            .on_hover_text(query_errors.join("\n"));
        }

        ui.separator();

        ui.horizontal(|ui| {
            let enabled = query_done && checked > 0;
            let why = if !query_done {
                "Wait until the query has finished"
            } else {
                "Select at least one instance"
            };
            for (text, hover, req) in [
                (
                    "➡ Trans-Move…",
                    "Send the checked instances to another archive",
                    SelectionRequest::TransMove,
                ),
                (
                    "⬇ Download…",
                    "Download only the checked instances into a folder",
                    SelectionRequest::Download,
                ),
                (
                    "📦 Create Zip file…",
                    "Download only the checked instances and zip them",
                    SelectionRequest::CreateZip,
                ),
                (
                    "Modify / Anonymize…",
                    "Download only the checked instances and modify them",
                    SelectionRequest::Anonymize,
                ),
            ] {
                if ui
                    .add_enabled(enabled, egui::Button::new(text))
                    .on_hover_text(hover)
                    .on_disabled_hover_text(why)
                    .clicked()
                {
                    request = Some(req);
                }
            }
        });
        ui.weak("Shift-click a checkbox to set a range; right-click a series for more.");

        ui.separator();

        egui::ScrollArea::vertical()
            .id_salt("selection_tree")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                self.tree.show(ui);
            });

        request
    }
}

impl Drop for SelectionTab {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}
