//! Drag-and-drop copy between the two panes of the split Tree View
//! (plan-81 §4–§7).
//!
//! A row drag builds its payload in the frame it starts, while tree
//! positions are still valid: a UID-only [`TransMoveSpec`], so nothing
//! positional outlives the frame (tree identity invariant). The drop target
//! is a whole pane, never a node — DICOM data lands in the target by its own
//! Patient / Study / Series identity. It is always a copy, always confirmed
//! (except into a folder once the user said not to ask), and runs on the
//! existing Trans-Move worker with both panes' live backends.

use std::path::PathBuf;
use std::sync::Arc;

use egui::{Color32, RichText};

use crate::backend::trans_move::{
    TransMoveSource, TransMoveSpec, TransMoveTransport, TransMoveUpdate,
};
use crate::backend::watch::ChangedScope;
use crate::config::{AppSettings, Connection, WatchMode};

use super::DicomBrowserApp;
use super::browser_tab::BrowserTab;
use super::search_results::picked_tree;
use super::spawn::spawn_stream;
use super::trans_move::{TRANSFER_BUSY, scope_label_of, trans_move_spec_of};
use super::trans_move_worker::spawn_trans_move_worker;
use super::types::TaskResult;

/// What is being dragged: built at drag start, carried by egui's
/// `DragAndDrop` until the drop.
pub(super) struct TreeDragPayload {
    /// The source tab, by `BrowserTab::id`.
    pub browser_id: u64,
    pub spec: TransMoveSpec,
    /// The studies the copy touches, for refreshing the target (§6).
    pub scopes: Vec<ChangedScope>,
    /// "NAME — Study 2024-01-01": the floating label and the confirmation.
    pub label: String,
}

/// A drop waiting for the user's confirmation (§5.3).
pub(super) struct PendingDrop {
    payload: Arc<TreeDragPayload>,
    target_id: u64,
    pos: egui::Pos2,
    /// The target is a folder connection: offer "Don't ask again".
    folder_target: bool,
    dont_ask: bool,
    /// Set once the popup has been drawn: the press that ended the drag must
    /// not count as a click away from it.
    armed: bool,
}

/// What dropping onto a pane would do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum DropVerdict {
    /// The pane the drag came from: no highlight, nothing happens.
    Ignore,
    /// Not a valid target, with the reason shown to the user.
    Refuse(&'static str),
    Accept,
}

/// The parts of a browser tab the refusal table looks at (§5.2), so it can be
/// tested without building a tab.
pub(super) struct DropEnd<'a> {
    pub id: u64,
    pub connection: Option<&'a Connection>,
    /// A live backend: the tab is connected.
    pub connected: bool,
    /// A temporary extract of a zip / `.dwz`.
    pub zip: bool,
}

impl<'a> DropEnd<'a> {
    pub(super) fn of(tab: &'a BrowserTab) -> Self {
        Self {
            id: tab.id,
            connection: tab.connection.as_ref(),
            connected: tab.backend.is_some(),
            zip: tab.backend_zip_guard.is_some(),
        }
    }
}

/// The refusal table of plan-81 §5.2, in order. `transfer_running`: the one
/// transfer slot is taken (Phase 2 runs one transfer at a time).
pub(super) fn drop_verdict(
    source: &DropEnd<'_>,
    target: &DropEnd<'_>,
    transfer_running: bool,
) -> DropVerdict {
    if source.id == target.id {
        return DropVerdict::Ignore;
    }
    let (Some(target_conn), true) = (target.connection, target.connected) else {
        return DropVerdict::Refuse("Connect this tab first");
    };
    if matches!(target_conn, Connection::Fhir(_)) {
        return DropVerdict::Refuse("This connection cannot receive DICOM");
    }
    if target.zip {
        return DropVerdict::Refuse("Read-only: a temporary extract");
    }
    let Some(source_conn) = source.connection else {
        return DropVerdict::Refuse("The source tab is not connected");
    };
    if crate::sqlite_cache::archive_key(source_conn)
        == crate::sqlite_cache::archive_key(target_conn)
    {
        return DropVerdict::Refuse("Same archive");
    }
    // Nested folders: the source's watcher would index the copies while the
    // copy is still reading the source — and the other way round.
    if let (Some(src), Some(dst)) = (fs_root(source_conn), fs_root(target_conn)) {
        if crate::backend::watch::is_within_root(&dst, &src) {
            return DropVerdict::Refuse("Folder is inside the source folder");
        }
        if crate::backend::watch::is_within_root(&src, &dst) {
            return DropVerdict::Refuse("The source folder is inside this folder");
        }
    }
    if transfer_running {
        return DropVerdict::Refuse("A transfer is running");
    }
    DropVerdict::Accept
}

/// A filesystem connection's root, compared the way `archive_key` compares
/// it: canonical when it exists, lowercase on Windows.
fn fs_root(conn: &Connection) -> Option<PathBuf> {
    let Connection::FileSystem(cfg) = conn else {
        return None;
    };
    let raw = cfg.address.trim();
    let path = std::fs::canonicalize(raw).unwrap_or_else(|_| PathBuf::from(raw));
    #[cfg(windows)]
    let path = PathBuf::from(path.to_string_lossy().to_lowercase());
    Some(path)
}

/// How the target tree learns about what a drop copied into it (§6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DropRefresh {
    /// The folder watcher or the server's change feed reports it anyway.
    Nothing,
    /// A folder nobody watches: light the "folder changed" dot.
    MarkFolderChanged,
    /// Ask the archive, as a change-feed report would (bounded reload of
    /// expanded patients, new patients discovered under the tab's filter).
    Requery,
}

pub(super) fn drop_refresh(
    connection: Option<&Connection>,
    watched: bool,
    has_feed: bool,
) -> DropRefresh {
    match connection {
        Some(Connection::FileSystem(cfg)) => {
            if watched && cfg.watch != WatchMode::Off {
                DropRefresh::Nothing
            } else {
                DropRefresh::MarkFolderChanged
            }
        }
        Some(Connection::DicomWeb(cfg)) if has_feed && cfg.change_poll_secs > 0 => {
            DropRefresh::Nothing
        }
        _ => DropRefresh::Requery,
    }
}

/// One study scope per study in `spec`, all of `patient_id`.
fn scopes_of(spec: &TransMoveSpec, patient_id: &str) -> Vec<ChangedScope> {
    spec.studies
        .iter()
        .map(|study| ChangedScope {
            patient_id: patient_id.to_owned(),
            study_instance_uid: Some(study.study_uid.clone()),
            series_instance_uid: None,
        })
        .collect()
}

impl DicomBrowserApp {
    /// A tree row started to be dragged (plan-81 §4). Runs inside the
    /// dragged pane's dispatch, so `self.browser()` is that pane's tab and the
    /// positions are this frame's. A dragged instance that is part of the
    /// Ctrl/Shift picks drags all the picks.
    pub(super) fn start_tree_drag(
        &mut self,
        pi: usize,
        si: Option<usize>,
        ri: Option<usize>,
        ii: Option<usize>,
        ctx: &egui::Context,
    ) {
        let tab = self.browser();
        let Some(patient) = tab.patient(pi) else {
            return;
        };
        let patient_name = crate::ui::tree_view::format_person_name(&patient.patient_name);
        let dragged_pick = match (si, ri, ii) {
            (Some(si), Some(ri), Some(ii)) => tab
                .instance(pi, si, ri, ii)
                .is_some_and(|inst| tab.multi_selection.contains(&inst.sop_instance_uid)),
            _ => false,
        };
        let built = if dragged_pick {
            tab.multi_selection
                .resolve(&tab.patients)
                .and_then(|(ppi, picks)| {
                    let patient = tab.patient(ppi)?;
                    let tree = picked_tree(&tab.patients, ppi, &picks, "tree_drag_picks");
                    let backend = tab.backend.as_ref()?;
                    let n = picks.len();
                    let label = format!(
                        "{} — {n} picked instance{}",
                        crate::ui::tree_view::format_person_name(&patient.patient_name),
                        if n == 1 { "" } else { "s" }
                    );
                    let spec = tree.to_trans_move_spec(format!("{} — {label}", backend.name()));
                    Some((spec, label, patient.patient_id.clone()))
                })
        } else {
            trans_move_spec_of(tab, pi, si, ri, ii).and_then(|spec| {
                let scope = scope_label_of(tab, pi, si, ri, ii)?;
                let label = if si.is_none() {
                    patient_name.clone()
                } else {
                    format!("{patient_name} — {scope}")
                };
                Some((spec, label, patient.patient_id.clone()))
            })
        };
        let Some((spec, label, patient_id)) = built else {
            return;
        };
        if spec.studies.is_empty() {
            self.status = "Nothing to copy: this patient lists no studies.".to_owned();
            return;
        }
        let payload = TreeDragPayload {
            browser_id: tab.id,
            scopes: scopes_of(&spec, &patient_id),
            spec,
            label,
        };
        egui::DragAndDrop::set_payload(ctx, payload);
    }

    /// The drop side of a drag (plan-81 §5.2), after the panes are drawn:
    /// outline the pane under the pointer (accent when it accepts the drop,
    /// red when not), set the cursor, float the drag's label, and on release
    /// over an accepting pane ask for confirmation — or copy straight away
    /// into a folder whose confirmation the user turned off.
    pub(super) fn show_tree_drop_zones(&mut self, ui: &egui::Ui, panes: &[(usize, egui::Rect)]) {
        let ctx = ui.ctx().clone();
        let Some(payload) = egui::DragAndDrop::payload::<TreeDragPayload>(&ctx) else {
            self.drop_hover = None;
            return;
        };
        let (pos, released) = ctx.input(|i| (i.pointer.latest_pos(), i.pointer.any_released()));
        let Some(pos) = pos else {
            return;
        };
        // Over a window or popup lying on the pane, the pane is not the target.
        let on_tree_layer = ctx.layer_id_at(pos).is_none_or(|l| l == ui.layer_id());
        let hovered = panes
            .iter()
            .find(|(_, rect)| on_tree_layer && rect.contains(pos))
            .copied();

        let verdict = hovered.map(|(bi, rect)| (bi, rect, self.cached_drop_verdict(&payload, bi)));
        match &verdict {
            Some((_, rect, DropVerdict::Accept)) => {
                ui.painter().rect_stroke(
                    rect.shrink(1.0),
                    2.0,
                    egui::Stroke::new(2.5, ui.visuals().selection.bg_fill),
                    egui::StrokeKind::Inside,
                );
                ctx.set_cursor_icon(egui::CursorIcon::Copy);
            }
            Some((_, rect, DropVerdict::Refuse(_))) => {
                ui.painter().rect_stroke(
                    rect.shrink(1.0),
                    2.0,
                    egui::Stroke::new(2.5, ui.visuals().error_fg_color),
                    egui::StrokeKind::Inside,
                );
                ctx.set_cursor_icon(egui::CursorIcon::NoDrop);
            }
            Some((_, _, DropVerdict::Ignore)) | None => {}
        }

        // The label that follows the pointer, with the reason a pane refuses.
        egui::Area::new(egui::Id::unique("tree_drag_label"))
            .order(egui::Order::Tooltip)
            .interactable(false)
            .fixed_pos(pos + egui::vec2(14.0, 14.0))
            .show(&ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.label(RichText::new(&payload.label).strong());
                    match &verdict {
                        Some((bi, _, DropVerdict::Accept)) => {
                            ui.label(format!("Copy to {}", self.browser_tabs[*bi].label()));
                        }
                        Some((_, _, DropVerdict::Refuse(reason))) => {
                            ui.label(RichText::new(*reason).color(ui.visuals().error_fg_color));
                        }
                        _ => {
                            ui.label(RichText::new("Drop on the other pane to copy").weak());
                        }
                    }
                });
            });

        if !released {
            return;
        }
        egui::DragAndDrop::clear_payload(&ctx);
        self.drop_hover = None;
        let Some((bi, _, DropVerdict::Accept)) = verdict else {
            return;
        };
        let target = &self.browser_tabs[bi];
        let folder_target = matches!(target.connection, Some(Connection::FileSystem(_)));
        let target_id = target.id;
        if folder_target && !AppSettings::load_or_default().confirm_folder_drops {
            self.start_drop_copy(&payload, target_id, &ctx);
            return;
        }
        self.pending_drop = Some(PendingDrop {
            payload,
            target_id,
            pos,
            folder_target,
            dont_ask: false,
            armed: false,
        });
    }

    /// [`drop_verdict`] for dropping `payload` onto tab `bi`, computed once
    /// per (source, target) pair while it is hovered: the archive keys of
    /// filesystem connections canonicalise paths, which is disk access.
    fn cached_drop_verdict(&mut self, payload: &TreeDragPayload, bi: usize) -> DropVerdict {
        let target_id = self.browser_tabs[bi].id;
        let running = self.trans_move_dialog.is_running();
        if let Some((s, t, r, v)) = &self.drop_hover
            && *s == payload.browser_id
            && *t == target_id
            && *r == running
        {
            return v.clone();
        }
        let verdict = match self.browser_idx_by_id(payload.browser_id) {
            Some(si) => drop_verdict(
                &DropEnd::of(&self.browser_tabs[si]),
                &DropEnd::of(&self.browser_tabs[bi]),
                running,
            ),
            None => DropVerdict::Refuse("The tab dragged from was closed"),
        };
        self.drop_hover = Some((payload.browser_id, target_id, running, verdict.clone()));
        verdict
    }

    /// The confirmation of a drop (§5.3): a small popup at the drop point,
    /// not a modal window. Enter copies; Esc or a click away cancels. Drawn
    /// before the panes, so its Enter / Esc are not taken by the tree.
    pub(super) fn show_pending_drop(&mut self, ctx: &egui::Context) {
        let Some((source_id, target_id)) = self
            .pending_drop
            .as_ref()
            .map(|p| (p.payload.browser_id, p.target_id))
        else {
            return;
        };
        let source = self
            .browser_idx_by_id(source_id)
            .map(|i| self.browser_tabs[i].label());
        let target = self
            .browser_idx_by_id(target_id)
            .map(|i| self.browser_tabs[i].label());
        let (Some(source), Some(target)) = (source, target) else {
            self.pending_drop = None;
            self.status =
                "Copy cancelled: the tab dragged from or dropped on was closed.".to_owned();
            return;
        };
        let pending = self.pending_drop.as_mut().expect("checked above");

        let mut copy = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
        let mut cancel = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        let scope = pending.payload.spec.scope_summary();
        let area = egui::Area::new(egui::Id::unique("tree_drop_confirm"))
            .order(egui::Order::Foreground)
            .fixed_pos(pending.pos)
            .constrain(true)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_max_width(420.0);
                    ui.label(RichText::new(format!("Copy {}", pending.payload.label)).strong());
                    if !scope.is_empty() {
                        ui.label(RichText::new(format!("({scope})")).weak());
                    }
                    ui.label(format!("from {source} to {target}?"));
                    if pending.folder_target {
                        ui.checkbox(&mut pending.dont_ask, "Don't ask again for folder targets")
                            .on_hover_text(
                                "Copies into a folder connection start without asking. \
                                 Undo in Settings. Remote archives always ask.",
                            );
                    }
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        if ui.button(RichText::new("Copy").strong()).clicked() {
                            copy = true;
                        }
                        if ui.button("Cancel").clicked() {
                            cancel = true;
                        }
                    });
                    ui.label(
                        RichText::new("Enter = Copy, Esc = Cancel")
                            .small()
                            .color(Color32::from_gray(140)),
                    );
                });
            });
        let clicked_away = pending.armed
            && ctx.input(|i| {
                i.pointer.any_pressed()
                    && i.pointer
                        .press_origin()
                        .is_some_and(|p| !area.response.rect.contains(p))
            });
        pending.armed = true;

        if copy {
            let pending = self.pending_drop.take().expect("checked above");
            if pending.dont_ask {
                AppSettings::stop_confirming_folder_drops();
            }
            self.start_drop_copy(&pending.payload, pending.target_id, ctx);
        } else if cancel || clicked_away {
            self.pending_drop = None;
        }
    }

    /// Start the copy of a confirmed drop: both tabs resolved by id (either
    /// gone aborts), the refusal table checked again (the tabs may have
    /// changed while the confirmation was up), then the Trans-Move worker on
    /// the two live backends, Direct, with the dialog as progress view.
    fn start_drop_copy(&mut self, payload: &TreeDragPayload, target_id: u64, ctx: &egui::Context) {
        let (Some(si), Some(ti)) = (
            self.browser_idx_by_id(payload.browser_id),
            self.browser_idx_by_id(target_id),
        ) else {
            self.status =
                "Copy cancelled: the tab dragged from or dropped on was closed.".to_owned();
            return;
        };
        let running = self.trans_move_dialog.is_running();
        match drop_verdict(
            &DropEnd::of(&self.browser_tabs[si]),
            &DropEnd::of(&self.browser_tabs[ti]),
            running,
        ) {
            DropVerdict::Accept => {}
            DropVerdict::Refuse(_) if running => {
                self.trans_move_dialog.open = true;
                self.status = TRANSFER_BUSY.to_owned();
                return;
            }
            DropVerdict::Refuse(reason) => {
                self.status = format!("Copy cancelled: {reason}.");
                return;
            }
            DropVerdict::Ignore => return,
        }
        let (Some(source), Some(target)) = (
            self.browser_tabs[si].backend.clone(),
            self.browser_tabs[ti].backend.clone(),
        ) else {
            return;
        };
        let target_label = self.browser_tabs[ti].label();

        if !self.trans_move_dialog.open_for_copy(
            payload.spec.clone(),
            TransMoveSource::Backend(Arc::clone(&source)),
            target_label.clone(),
        ) {
            self.status = TRANSFER_BUSY.to_owned();
            return;
        }
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (worker_tx, worker_rx) = std::sync::mpsc::channel::<TransMoveUpdate>();
        let (dialog_tx, dialog_rx) = std::sync::mpsc::channel::<TransMoveUpdate>();
        self.trans_move_dialog
            .mark_running(dialog_rx, Arc::clone(&cancel));

        spawn_trans_move_worker(
            TransMoveSource::Backend(source),
            Some(target),
            payload.spec.clone(),
            TransMoveTransport::Direct,
            cancel,
            worker_tx,
            ctx.clone(),
        );

        // The relay (§7): progress goes on to the dialog; the outcome, to the
        // task handler, which refreshes the target tree. It ends when the
        // worker drops its sender.
        let scopes = payload.scopes.clone();
        spawn_stream("drop-copy-relay", self.worker(), move |w| {
            let (mut done, mut errors) = (0, 0);
            for update in worker_rx {
                if let TransMoveUpdate::Done {
                    total_done,
                    total_errors,
                } = &update
                {
                    (done, errors) = (*total_done, *total_errors);
                }
                let _ = dialog_tx.send(update);
            }
            w.send(TaskResult::DropCopied {
                target_browser_id: target_id,
                scopes,
                done,
                errors,
            });
        });

        self.status = format!("Copying {} to {target_label}…", payload.label);
    }

    /// A drop's copy finished (§6): bring the target tree up to date by the
    /// path that already exists for its kind of connection.
    pub(super) fn on_drop_copied(
        &mut self,
        target_browser_id: u64,
        scopes: &[ChangedScope],
        done: usize,
        errors: usize,
        ctx: &egui::Context,
    ) {
        let status = if errors == 0 {
            format!("Copy complete — {done} transferred.")
        } else {
            format!("Copy complete — {done} transferred, {errors} errors.")
        };
        if done > 0
            && let Some(bi) = self.browser_idx_by_id(target_browser_id)
        {
            let tab = &self.browser_tabs[bi];
            match drop_refresh(
                tab.connection.as_ref(),
                tab.watch_backend.is_some(),
                tab.change_backend.is_some(),
            ) {
                DropRefresh::Nothing => {}
                DropRefresh::MarkFolderChanged => self.browser_tabs[bi].folder_changed = true,
                DropRefresh::Requery => {
                    self.on_changes_polled(&[target_browser_id], scopes, false, ctx);
                }
            }
        }
        self.status = status;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{DicomWebConfig, DimseConfig, FhirConfig, FileSystemConfig};

    fn fs(path: &str) -> Connection {
        Connection::FileSystem(FileSystemConfig::new(path))
    }

    fn end(id: u64, connection: Option<&Connection>) -> DropEnd<'_> {
        DropEnd {
            id,
            connection,
            connected: connection.is_some(),
            zip: false,
        }
    }

    #[test]
    fn a_pane_ignores_a_drag_from_itself() {
        let a = fs("/data/a");
        assert_eq!(
            drop_verdict(&end(1, Some(&a)), &end(1, Some(&a)), false),
            DropVerdict::Ignore
        );
    }

    #[test]
    fn a_blank_or_disconnected_tab_refuses() {
        let a = fs("/data/a");
        let b = fs("/data/b");
        assert_eq!(
            drop_verdict(&end(1, Some(&a)), &end(2, None), false),
            DropVerdict::Refuse("Connect this tab first")
        );
        let mut disconnected = end(2, Some(&b));
        disconnected.connected = false;
        assert_eq!(
            drop_verdict(&end(1, Some(&a)), &disconnected, false),
            DropVerdict::Refuse("Connect this tab first")
        );
    }

    #[test]
    fn the_same_archive_in_both_panes_refuses_whatever_the_spelling() {
        let a = fs("/data/a");
        let a2 = fs("/data/a/");
        assert_eq!(
            drop_verdict(&end(1, Some(&a)), &end(2, Some(&a2)), false),
            DropVerdict::Refuse("Same archive")
        );
        let d1 = Connection::Dimse(DimseConfig::new("PACS@host:104"));
        let d2 = Connection::Dimse(DimseConfig::new("PACS@HOST:104"));
        assert_eq!(
            drop_verdict(&end(1, Some(&d1)), &end(2, Some(&d2)), false),
            DropVerdict::Refuse("Same archive")
        );
    }

    #[test]
    fn nested_folders_refuse_both_ways() {
        let outer = fs("/data/archive");
        let inner = fs("/data/archive/export");
        assert_eq!(
            drop_verdict(&end(1, Some(&outer)), &end(2, Some(&inner)), false),
            DropVerdict::Refuse("Folder is inside the source folder")
        );
        assert_eq!(
            drop_verdict(&end(1, Some(&inner)), &end(2, Some(&outer)), false),
            DropVerdict::Refuse("The source folder is inside this folder")
        );
        // A sibling whose name merely starts the same is not nested.
        let sibling = fs("/data/archive2");
        assert_eq!(
            drop_verdict(&end(1, Some(&outer)), &end(2, Some(&sibling)), false),
            DropVerdict::Accept
        );
    }

    #[test]
    fn fhir_and_zip_targets_refuse() {
        let a = fs("/data/a");
        let fhir = Connection::Fhir(FhirConfig::new("http://fhir.example/r4"));
        assert_eq!(
            drop_verdict(&end(1, Some(&a)), &end(2, Some(&fhir)), false),
            DropVerdict::Refuse("This connection cannot receive DICOM")
        );
        let b = fs("/tmp/extract");
        let mut zip = end(2, Some(&b));
        zip.zip = true;
        assert_eq!(
            drop_verdict(&end(1, Some(&a)), &zip, false),
            DropVerdict::Refuse("Read-only: a temporary extract")
        );
    }

    #[test]
    fn a_running_transfer_refuses_an_otherwise_valid_drop() {
        let a = fs("/data/a");
        let web = Connection::DicomWeb(DicomWebConfig::new("http://pacs.example/dicom-web"));
        assert_eq!(
            drop_verdict(&end(1, Some(&a)), &end(2, Some(&web)), false),
            DropVerdict::Accept
        );
        assert_eq!(
            drop_verdict(&end(1, Some(&a)), &end(2, Some(&web)), true),
            DropVerdict::Refuse("A transfer is running")
        );
    }

    #[test]
    fn the_target_refresh_follows_the_connection_kind() {
        let watched = fs("/data/a");
        assert_eq!(
            drop_refresh(Some(&watched), true, false),
            DropRefresh::Nothing
        );
        assert_eq!(
            drop_refresh(Some(&watched), false, false),
            DropRefresh::MarkFolderChanged
        );
        let mut off = FileSystemConfig::new("/data/b");
        off.watch = WatchMode::Off;
        assert_eq!(
            drop_refresh(Some(&Connection::FileSystem(off)), true, false),
            DropRefresh::MarkFolderChanged
        );

        let web = DicomWebConfig::new("http://pacs.example/dicom-web");
        let polled = Connection::DicomWeb(web.clone());
        assert_eq!(
            drop_refresh(Some(&polled), false, true),
            DropRefresh::Nothing
        );
        assert_eq!(
            drop_refresh(Some(&polled), false, false),
            DropRefresh::Requery
        );
        let mut unpolled = web;
        unpolled.change_poll_secs = 0;
        assert_eq!(
            drop_refresh(Some(&Connection::DicomWeb(unpolled)), false, true),
            DropRefresh::Requery
        );

        let dimse = Connection::Dimse(DimseConfig::new("PACS@host:104"));
        assert_eq!(
            drop_refresh(Some(&dimse), false, false),
            DropRefresh::Requery
        );
    }
}
