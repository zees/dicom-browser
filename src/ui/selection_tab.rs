//! *Select instances…* tab (plan-67 §4).
//!
//! Opened from the tree-view context menu on a patient, study or series. It
//! shows the scope as a checkbox tree, filled by a query-only scope fetch —
//! nothing is downloaded — and hands the checked set on to *Trans-Move…*,
//! *Create Zip file…* or *Modify / Anonymize…*. Only the last two retrieve
//! anything, and only the checked instances.
//!
//! The search panel's *Show results* opens the same tab on the hits
//! (plan-67 §5), with a tree built from the browser model and no fetch.
//!
//! The tree and the worker are shared with the Zip and Anonymize tabs:
//! [`crate::ui::scope_tree::ScopeTree`] and
//! [`crate::app::scope_fetch_worker`].

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;

use egui::{Color32, RichText};

use crate::backend::scope_fetch::ScopeFetchMsg;
use crate::ui::scope_tree::ScopeTree;

/// Row-id prefix for this tab's scope tree.
pub const SCOPE_TREE_SALT: &str = "select";

/// What the user asked to do with the checked set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionRequest {
    TransMove,
    CreateZip,
    Anonymize,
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
        if !self.tree.query_done() {
            ctx.request_repaint();
        }
    }

    pub fn show_inline(&mut self, ui: &mut egui::Ui) -> Option<SelectionRequest> {
        self.poll(ui.ctx());

        let (checked, _) = self.tree.selection_counts();
        let series = self.tree.checked_series_count();
        let query_done = self.tree.query_done();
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
                ui.weak("Querying…");
            }
        });

        let query_errors = self.tree.query_errors();
        if !query_errors.is_empty() {
            ui.label(
                RichText::new(format!(
                    "⚠ {} query problem(s) — some items may be missing.",
                    query_errors.len()
                ))
                .color(Color32::from_rgb(220, 180, 80)),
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
