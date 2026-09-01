//! "Create Zip file…" tab.
//!
//! Opened from the tree-view context menu on any level of the DICOM hierarchy
//! (Patient / Study / Series / Instance). It shows the scope as a checkbox tree
//! while, in the background, the app:
//!   1. queries the hierarchy below the selected scope (series + instances), and
//!   2. retrieves every instance into a temporary folder.
//!
//! Instances that have already landed in the temp folder are drawn in a brighter
//! font. The user can prune the selection at any level (deselecting a parent
//! clears its children; individual children can be re-checked afterwards) and
//! finally press **Zip it** to write the checked subset into a hierarchical
//! `.zip` archive at a location of their choosing.
//!
//! The scope tree itself and the worker that fills it are shared:
//! [`crate::ui::scope_tree::ScopeTree`] and
//! [`crate::app::scope_fetch_worker`]. What lives here is the zip-specific
//! part — the archive layout and the writer's progress.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;

use egui::{Color32, RichText};

use crate::app::TempDirGuard;
use crate::backend::scope_fetch::ScopeFetchMsg;
use crate::backend::zip_writer::{ZipEntry, ZipResult, run_zip};
use crate::ui::scope_tree::ScopeTree;

/// Row-id prefix for this tab's scope tree.
pub const SCOPE_TREE_SALT: &str = "create_zip";

// ---------------------------------------------------------------------------
// Zip layout / status
// ---------------------------------------------------------------------------

enum ZipStatus {
    Idle,
    Running { done: usize, total: usize },
    Done(PathBuf),
    Error(String),
}

/// Replace characters that are illegal in path components and trim trailing
/// dots/whitespace (Windows). Returns `_` for an otherwise-empty result.
fn sanitize(s: &str) -> String {
    let mapped: String = s
        .chars()
        .map(|c| {
            if "\\/:*?\"<>|".contains(c) || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = mapped.trim().trim_end_matches('.').trim();
    if trimmed.is_empty() {
        "_".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Sanitize `label`, but fall back to `fallback` (e.g. a UID) when the label has
/// no meaningful content (empty, only separators, or only whitespace).
fn sanitize_or(label: &str, fallback: &str) -> String {
    let meaningful = label.chars().any(|c| c.is_alphanumeric());
    if meaningful {
        sanitize(label)
    } else {
        sanitize(fallback)
    }
}

// ---------------------------------------------------------------------------
// Tab
// ---------------------------------------------------------------------------

pub struct CreateZipTab {
    /// Long label shown on tab hover.
    pub context_label: String,
    /// The scope, its selection, and the progress of the fetch filling it.
    tree: ScopeTree,

    rx: Option<Receiver<ScopeFetchMsg>>,

    /// Shared handle to the temp folder; the folder is removed when this and
    /// the worker's handle are both dropped. Held so the retrieved files stay
    /// on disk for as long as the tab is open (including while zipping).
    temp_guard: Arc<TempDirGuard>,
    /// Set on drop so the background worker stops retrieving early.
    cancel: Arc<AtomicBool>,

    // ── Zip step ──────────────────────────────────────────────────────────
    zip_rx: Option<Receiver<ZipResult>>,
    zip_status: ZipStatus,
}

impl CreateZipTab {
    pub fn new(
        context_label: String,
        tree: ScopeTree,
        temp_guard: Arc<TempDirGuard>,
        cancel: Arc<AtomicBool>,
        rx: Receiver<ScopeFetchMsg>,
    ) -> Self {
        Self {
            context_label,
            tree,
            rx: Some(rx),
            temp_guard,
            cancel,
            zip_rx: None,
            zip_status: ZipStatus::Idle,
        }
    }

    // ── Message handling ──────────────────────────────────────────────────

    fn poll(&mut self, ctx: &egui::Context) {
        // Drain into a buffer first so the receiver borrow ends before the tree
        // is mutated.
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
            // Worker gone; assume everything that was coming has arrived.
            self.tree.mark_fetch_finished();
            self.rx = None;
        }
        // Poll the zip writer.
        let mut zip_disconnected = false;
        if let Some(rx) = &self.zip_rx {
            loop {
                match rx.try_recv() {
                    Ok(ZipResult::Progress { done, total }) => {
                        self.zip_status = ZipStatus::Running { done, total };
                    }
                    Ok(ZipResult::Done(path)) => {
                        self.zip_status = ZipStatus::Done(path);
                        zip_disconnected = true;
                    }
                    Ok(ZipResult::Error(e)) => {
                        self.zip_status = ZipStatus::Error(e);
                        zip_disconnected = true;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        zip_disconnected = true;
                        break;
                    }
                }
            }
        }
        if zip_disconnected {
            self.zip_rx = None;
        }
        // Keep the UI repainting while background work is in flight.
        if !self.tree.query_done()
            || !self.tree.retrieve_done()
            || matches!(self.zip_status, ZipStatus::Running { .. })
        {
            ctx.request_repaint();
        }
    }

    // ── Archive layout ────────────────────────────────────────────────────

    fn collect_entries(&self) -> Vec<ZipEntry> {
        let mut out = Vec::new();
        let patient_dir = sanitize_or(
            &format!("{}_{}", self.tree.patient_id(), self.tree.patient_name()),
            "patient",
        );
        self.tree.for_each_selected(|inst| {
            let study_dir = sanitize_or(
                &format!("{}_{}", inst.study_date, inst.study_description),
                inst.study_uid,
            );
            let series_dir = sanitize_or(
                &format!("{}_{}", inst.modality, inst.series_description),
                inst.series_uid,
            );
            out.push(ZipEntry {
                archive_path: format!(
                    "{}/{}/{}/{}.dcm",
                    patient_dir,
                    study_dir,
                    series_dir,
                    sanitize(inst.sop_uid)
                ),
                source: inst.path.to_owned(),
            });
        });
        out
    }

    // ── Rendering ─────────────────────────────────────────────────────────

    pub fn show_inline(&mut self, ui: &mut egui::Ui) {
        self.poll(ui.ctx());

        let (total, available) = self.tree.retrieval_counts();
        let (checked, ready) = self.tree.selection_counts();

        // ── Header ────────────────────────────────────────────────────────
        ui.horizontal(|ui| {
            ui.strong("Create Zip file");
            ui.weak(&self.context_label);
        });
        ui.add_space(2.0);

        // ── Query status ───────────────────────────────────────────────────
        if !self.tree.query_done() {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(14.0));
                ui.label("Querying hierarchy…");
            });
        }

        // ── Retrieval progress ─────────────────────────────────────────────
        if !self.tree.retrieve_done() {
            let frac = if total == 0 {
                0.0
            } else {
                available as f32 / total as f32
            };
            ui.add(
                egui::ProgressBar::new(frac)
                    .text(format!("Retrieving: {available} / {total} instances"))
                    .animate(true),
            );
        } else if available == total {
            ui.label(
                RichText::new(format!("All {total} instances available locally."))
                    .color(Color32::from_rgb(120, 200, 120)),
            );
        } else {
            ui.label(
                RichText::new(format!(
                    "{available} / {total} instances available ({} failed to retrieve).",
                    total - available
                ))
                .color(Color32::from_rgb(220, 180, 80)),
            );
        }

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

        // ── Action toolbar ─────────────────────────────────────────────────
        ui.horizontal(|ui| {
            let zip_running = matches!(self.zip_status, ZipStatus::Running { .. });
            let can_zip = self.tree.retrieve_done() && ready > 0 && !zip_running;
            let resp = ui
                .add_enabled(can_zip, egui::Button::new("📦 Zip it…"))
                .on_disabled_hover_text(if !self.tree.retrieve_done() {
                    "Wait for all instances to be retrieved"
                } else if ready == 0 {
                    "Select at least one available instance"
                } else {
                    "Zipping…"
                });
            if resp.clicked() {
                self.start_zip(ui.ctx());
            }

            ui.separator();
            ui.label(format!("Selected: {checked} instance(s)"));
            if checked != ready {
                ui.weak(format!("({ready} ready)"));
            }
        });

        match &self.zip_status {
            ZipStatus::Idle => {}
            ZipStatus::Running { done, total } => {
                let frac = if *total == 0 {
                    0.0
                } else {
                    *done as f32 / *total as f32
                };
                ui.add(
                    egui::ProgressBar::new(frac)
                        .text(format!("Writing archive: {done} / {total}"))
                        .animate(true),
                );
            }
            ZipStatus::Done(path) => {
                ui.label(
                    RichText::new(format!("✔ Archive written: {}", path.display()))
                        .color(Color32::from_rgb(120, 200, 120)),
                );
            }
            ZipStatus::Error(e) => {
                ui.label(RichText::new(format!("Zip failed: {e}")).color(Color32::RED));
            }
        }

        ui.separator();

        // ── Selection tree ─────────────────────────────────────────────────
        egui::ScrollArea::vertical()
            .id_salt("create_zip_tree")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                self.tree.show(ui);
            });
    }

    fn start_zip(&mut self, ctx: &egui::Context) {
        let entries = self.collect_entries();
        if entries.is_empty() {
            self.zip_status = ZipStatus::Error("Nothing selected to zip.".to_owned());
            return;
        }
        let default_name = format!(
            "{}.zip",
            sanitize_or(
                &format!("{}_{}", self.tree.patient_id(), self.tree.patient_name()),
                "dicom_export"
            )
        );
        let Some(dest) = rfd::FileDialog::new()
            .set_file_name(default_name)
            .add_filter("Zip archive", &["zip"])
            .save_file()
        else {
            return;
        };

        let (tx, rx) = std::sync::mpsc::channel();
        self.zip_rx = Some(rx);
        self.zip_status = ZipStatus::Running {
            done: 0,
            total: entries.len(),
        };
        let ctx = ctx.clone();
        // Hold a temp-folder handle for the lifetime of the zip thread so the
        // sources stay on disk even if the tab is closed mid-zip.
        let guard = Arc::clone(&self.temp_guard);
        std::thread::spawn(move || {
            run_zip(entries, dest, tx, || ctx.request_repaint());
            drop(guard);
        });
    }
}

impl Drop for CreateZipTab {
    fn drop(&mut self) {
        // Tell the worker to stop retrieving. The temp folder itself is removed
        // by `TempDirGuard` once every holder (this tab and the worker) is gone.
        self.cancel.store(true, Ordering::Relaxed);
    }
}
