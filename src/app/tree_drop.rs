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
//!
//! Holding Shift at the drop copies the dragged instance (or picks) *and
//! everything it references* (§5.4): the reference closure of *Select with
//! references…* (plan-78), collected from the source folder's index while
//! the confirmation is up.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use egui::{Color32, RichText};

use crate::backend::reference_closure::ResolvedClosure;
use crate::backend::trans_move::{
    LocalTransMoveSeries, TransMoveSource, TransMoveSpec, TransMoveTransport, TransMoveUpdate,
};
use crate::backend::watch::ChangedScope;
use crate::config::{AppSettings, Connection, WatchMode};
use crate::ui::scope_tree::RowNote;

use super::DicomBrowserApp;
use super::TempDirGuard;
use super::browser_tab::BrowserTab;
use super::reference_selection_worker::{ClosureTarget, spawn_reference_closure};
use super::search_results::{picked_tree, reference_tree};
use super::spawn::spawn_stream;
use super::trans_move::{TRANSFER_BUSY, scope_label_of, trans_move_spec_of};
use super::trans_move_worker::spawn_trans_move_worker;
use super::types::TaskResult;

/// Id salt of the trees built for a Shift-drop's references.
const REFS_TREE_SALT: &str = "tree_drag_refs";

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
    /// SOP Instance UIDs a Shift-drop collects the references of (§5.4): the
    /// dragged instance or the picks. Empty for a patient, study or series.
    pub ref_seeds: Vec<String>,
}

/// Where a copy into a tab reads from (plan-85 §5.2).
pub(super) enum CopySource {
    /// Another browser tab (plan-81), by `BrowserTab::id`, resolved at start.
    Tab(u64),
    /// Files dropped from the OS, scanned into series (plan-85).
    Files {
        series: Vec<LocalTransMoveSeries>,
        /// The dropped paths read in place, for the verdict's nesting checks.
        in_place: Vec<PathBuf>,
        /// Temporary extracts the files live in: held until the copy ends.
        keep: Vec<Arc<TempDirGuard>>,
    },
}

/// A copy into a tab, as [`DicomBrowserApp::start_copy`] takes it.
pub(super) struct CopyJob {
    pub source: CopySource,
    /// Studies to copy from a tab; empty for files (they are in the source).
    pub spec: TransMoveSpec,
    /// The studies the copy touches, for refreshing the target (§6).
    pub scopes: Vec<ChangedScope>,
    /// What the status line calls it.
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
    /// A Shift-drop: the references being collected for it (§5.4).
    refs: Option<DropRefs>,
}

/// The reference closure of a Shift-drop, as the confirmation shows it.
pub(super) struct DropRefs {
    /// Names this collection; a result for an older one is dropped.
    id: u64,
    complete_image_series: bool,
    state: RefsState,
}

enum RefsState {
    Collecting,
    /// The closure as a copy of its own: what *Copy* sends.
    Ready {
        payload: Arc<TreeDragPayload>,
        summary: String,
        warnings: Vec<RowNote>,
    },
    Failed(String),
}

/// Ids for [`DropRefs`] collections.
static NEXT_REFS_ID: AtomicU64 = AtomicU64::new(1);

/// Whether a drag is to take the references along (Shift held), and whether
/// it can: only an instance or the picks name instances to start from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WithRefs {
    No,
    /// Shift held over an instance or picks drag.
    Seeded,
    /// Shift held over a patient, study or series drag.
    Unseeded,
}

impl WithRefs {
    fn of(shift: bool, payload: &TreeDragPayload) -> Self {
        match (shift, payload.ref_seeds.is_empty()) {
            (false, _) => Self::No,
            (true, false) => Self::Seeded,
            (true, true) => Self::Unseeded,
        }
    }
}

/// The verdict last computed for the hovered pane, with what it depends on.
pub(super) struct DropHover {
    source: u64,
    target: u64,
    running: bool,
    refs: WithRefs,
    verdict: DropVerdict,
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
    /// A local reference index to collect a Shift-drop's references from.
    pub references: bool,
}

impl<'a> DropEnd<'a> {
    pub(super) fn of(tab: &'a BrowserTab) -> Self {
        Self {
            id: tab.id,
            connection: tab.connection.as_ref(),
            connected: tab.backend.is_some(),
            zip: tab.backend_zip_guard.is_some(),
            references: tab.reference_backend.is_some(),
        }
    }
}

/// Whether `target` can receive a copy at all (plan-85 §4): connected, not
/// FHIR, not a zip / `.dwz` extract — and, last, no transfer running.
/// The target half of [`drop_verdict`] and [`import_verdict`].
pub(super) fn target_verdict(target: &DropEnd<'_>, transfer_running: bool) -> DropVerdict {
    match target_connection(target) {
        Err(reason) => DropVerdict::Refuse(reason),
        Ok(_) if transfer_running => DropVerdict::Refuse("A transfer is running"),
        Ok(_) => DropVerdict::Accept,
    }
}

/// The target checks without the transfer slot: the target's connection, or
/// why it can't receive. The running transfer is checked last by every
/// verdict, so a more specific reason wins.
fn target_connection<'a>(target: &DropEnd<'a>) -> Result<&'a Connection, &'static str> {
    let (Some(target_conn), true) = (target.connection, target.connected) else {
        return Err("Connect this tab first");
    };
    if matches!(target_conn, Connection::Fhir(_)) {
        return Err("This connection cannot receive DICOM");
    }
    if target.zip {
        return Err("Read-only: a temporary extract");
    }
    Ok(target_conn)
}

/// OS paths dropped onto a tab, to import (plan-85 §4): the target half,
/// then — into a folder — the dropped paths against its root. `paths` are
/// the ones read in place (folders and files; a zip is read from its
/// temporary extract, so it isn't nested in anything).
pub(super) fn import_verdict(
    paths: &[PathBuf],
    target: &DropEnd<'_>,
    transfer_running: bool,
) -> DropVerdict {
    let target_conn = match target_connection(target) {
        Ok(conn) => conn,
        Err(reason) => return DropVerdict::Refuse(reason),
    };
    if let Some(root) = fs_root(target_conn) {
        let dropped: Vec<PathBuf> = paths.iter().map(|p| canonical(p)).collect();
        if dropped
            .iter()
            .any(|p| crate::backend::watch::is_within_root(p, &root))
        {
            return DropVerdict::Refuse("Already in this folder");
        }
        // The copy would write into the tree being read, and the target's
        // watcher would index half-written files.
        if dropped
            .iter()
            .any(|p| crate::backend::watch::is_within_root(&root, p))
        {
            return DropVerdict::Refuse("This folder is inside what was dropped");
        }
    }
    if transfer_running {
        return DropVerdict::Refuse("A transfer is running");
    }
    DropVerdict::Accept
}

/// The refusal table of plan-81 §5.2 (and §5.4 for Shift), in order.
/// `transfer_running`: the one transfer slot is taken (Phase 2 runs one
/// transfer at a time).
pub(super) fn drop_verdict(
    source: &DropEnd<'_>,
    target: &DropEnd<'_>,
    refs: WithRefs,
    transfer_running: bool,
) -> DropVerdict {
    if source.id == target.id {
        return DropVerdict::Ignore;
    }
    let target_conn = match target_connection(target) {
        Ok(conn) => conn,
        Err(reason) => return DropVerdict::Refuse(reason),
    };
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
    // Shift asks for more than the drag carries: refuse rather than quietly
    // copy without the references.
    match refs {
        WithRefs::No => {}
        WithRefs::Unseeded => {
            return DropVerdict::Refuse("References: drag an instance or the picks");
        }
        WithRefs::Seeded if !source.references => {
            return DropVerdict::Refuse("References need a folder source");
        }
        WithRefs::Seeded => {}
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
    Some(canonical(std::path::Path::new(cfg.address.trim())))
}

/// `path` canonical when it exists, lowercase on Windows: the spelling
/// [`fs_root`] compares in.
fn canonical(path: &std::path::Path) -> PathBuf {
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    #[cfg(windows)]
    let path = PathBuf::from(path.to_string_lossy().to_lowercase());
    path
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

/// A Shift-drop's collected closure as a payload of its own: the copy spec
/// of the same selection tree *Select with references…* shows (whole series
/// where the closure holds all of one, single instances otherwise), plus the
/// confirmation's summary line and warnings.
fn refs_payload(
    dragged: &TreeDragPayload,
    closure: &ResolvedClosure,
    source_name: &str,
) -> (TreeDragPayload, String, Vec<RowNote>) {
    let rt = reference_tree(closure, ("", ""), REFS_TREE_SALT);
    let label = format!("{} + references", dragged.label);
    let spec = rt
        .tree
        .to_trans_move_spec(format!("{source_name} — {label}"));
    let scopes = scopes_of(&spec, rt.tree.patient_id());
    let summary = format!(
        "{} instance{} in {} series",
        rt.instances,
        if rt.instances == 1 { "" } else { "s" },
        rt.series
    );
    let payload = TreeDragPayload {
        browser_id: dragged.browser_id,
        spec,
        scopes,
        label,
        ref_seeds: Vec::new(),
    };
    (payload, summary, rt.warnings)
}

/// The references part of a Shift-drop's confirmation.
fn show_refs_state(ui: &mut egui::Ui, state: &RefsState) {
    match state {
        RefsState::Collecting => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Collecting references…");
            });
        }
        RefsState::Ready {
            payload,
            summary,
            warnings,
        } => {
            let scope = payload.spec.scope_summary();
            if scope.is_empty() {
                ui.label(RichText::new(format!("({summary})")).weak());
            } else {
                ui.label(RichText::new(format!("({summary}: {scope})")).weak());
            }
            for w in warnings {
                ui.label(RichText::new(format!("⚠ {}", w.text)).color(ui.visuals().warn_fg_color))
                    .on_hover_text(&w.hover);
            }
        }
        RefsState::Failed(e) => {
            ui.label(
                RichText::new(format!("Collecting the references failed: {e}"))
                    .color(ui.visuals().error_fg_color),
            );
        }
    }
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
                    let seeds = picks
                        .iter()
                        .filter_map(|&(si, ri, ii)| tab.instance(ppi, si, ri, ii))
                        .map(|inst| inst.sop_instance_uid.clone())
                        .collect();
                    Some((spec, label, patient.patient_id.clone(), seeds))
                })
        } else {
            trans_move_spec_of(tab, pi, si, ri, ii).and_then(|spec| {
                let scope = scope_label_of(tab, pi, si, ri, ii)?;
                let label = if si.is_none() {
                    patient_name.clone()
                } else {
                    format!("{patient_name} — {scope}")
                };
                let seeds = match (si, ri, ii) {
                    (Some(si), Some(ri), Some(ii)) => tab
                        .instance(pi, si, ri, ii)
                        .map(|inst| vec![inst.sop_instance_uid.clone()])
                        .unwrap_or_default(),
                    _ => Vec::new(),
                };
                Some((spec, label, patient.patient_id.clone(), seeds))
            })
        };
        let Some((spec, label, patient_id, ref_seeds)) = built else {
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
            ref_seeds,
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
        let (pos, released, shift) = ctx.input(|i| {
            (
                i.pointer.latest_pos(),
                i.pointer.any_released(),
                i.modifiers.shift,
            )
        });
        let Some(pos) = pos else {
            return;
        };
        // Shift is read every frame, release included (§5.4): it can be
        // pressed or let go mid-drag, and the label follows it.
        let refs = WithRefs::of(shift, &payload);
        let source_has_refs = self
            .browser_idx_by_id(payload.browser_id)
            .is_some_and(|i| self.browser_tabs[i].reference_backend.is_some());
        // Over a window or popup lying on the pane, the pane is not the target.
        let on_tree_layer = ctx.layer_id_at(pos).is_none_or(|l| l == ui.layer_id());
        let hovered = panes
            .iter()
            .find(|(_, rect)| on_tree_layer && rect.contains(pos))
            .copied();

        let verdict =
            hovered.map(|(bi, rect)| (bi, rect, self.cached_drop_verdict(&payload, bi, refs)));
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
                    if refs == WithRefs::Seeded {
                        ui.label(RichText::new(format!("{} + references", payload.label)).strong());
                    } else {
                        ui.label(RichText::new(&payload.label).strong());
                    }
                    match &verdict {
                        Some((bi, _, DropVerdict::Accept)) => {
                            let target = self.browser_tabs[*bi].label();
                            if refs == WithRefs::Seeded {
                                ui.label(format!("Copy with references to {target}"));
                            } else {
                                ui.label(format!("Copy to {target}"));
                            }
                            if refs == WithRefs::No
                                && source_has_refs
                                && !payload.ref_seeds.is_empty()
                            {
                                ui.label(
                                    RichText::new("Hold Shift to include its references").weak(),
                                );
                            }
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
        // A Shift-drop always asks: what it copies is only known once the
        // references are collected, and some may be missing (§5.4).
        if refs == WithRefs::No
            && folder_target
            && !AppSettings::load_or_default().confirm_folder_drops
        {
            self.start_drop_copy(&payload, target_id, &ctx);
            return;
        }
        let drop_refs =
            (refs == WithRefs::Seeded).then(|| self.collect_drop_references(&payload, true));
        self.pending_drop = Some(PendingDrop {
            payload,
            target_id,
            pos,
            folder_target,
            dont_ask: false,
            armed: false,
            refs: drop_refs,
        });
    }

    /// Start collecting the references of a Shift-drop's seeds from the
    /// source tab's index. The result comes back to
    /// [`Self::on_drop_closure_ready`] under the returned collection's id.
    fn collect_drop_references(
        &self,
        payload: &TreeDragPayload,
        complete_image_series: bool,
    ) -> DropRefs {
        let id = NEXT_REFS_ID.fetch_add(1, Ordering::Relaxed);
        let references = self
            .browser_idx_by_id(payload.browser_id)
            .and_then(|i| self.browser_tabs[i].reference_backend.clone());
        let state = match references {
            Some(references) => {
                spawn_reference_closure(
                    references,
                    payload.ref_seeds.clone(),
                    complete_image_series,
                    ClosureTarget::Drop(id),
                    self.worker(),
                );
                RefsState::Collecting
            }
            None => RefsState::Failed("The source tab has no reference index".to_owned()),
        };
        DropRefs {
            id,
            complete_image_series,
            state,
        }
    }

    /// The references of a Shift-drop were collected: turn the closure into
    /// the copy the confirmation's *Copy* starts. A result for a drop that
    /// was cancelled, or for a *Complete image series* setting toggled away
    /// from since, is dropped.
    pub(super) fn on_drop_closure_ready(
        &mut self,
        id: u64,
        complete_image_series: bool,
        result: Result<ResolvedClosure, String>,
    ) {
        let Some(pending) = self.pending_drop.as_ref() else {
            return;
        };
        let source_name = self
            .browser_idx_by_id(pending.payload.browser_id)
            .and_then(|i| self.browser_tabs[i].backend.as_ref())
            .map(|b| b.name().to_string())
            .unwrap_or_default();
        let pending = self.pending_drop.as_mut().expect("checked above");
        let payload = Arc::clone(&pending.payload);
        let Some(refs) = pending
            .refs
            .as_mut()
            .filter(|r| r.id == id && r.complete_image_series == complete_image_series)
        else {
            log::debug!("[APP] drop references: stale result dropped");
            return;
        };
        refs.state = match result {
            Ok(closure) => {
                let (payload, summary, warnings) = refs_payload(&payload, &closure, &source_name);
                RefsState::Ready {
                    payload: Arc::new(payload),
                    summary,
                    warnings,
                }
            }
            Err(e) => RefsState::Failed(e),
        };
    }

    /// [`drop_verdict`] for dropping `payload` onto tab `bi`, computed once
    /// per (source, target, Shift) while it is hovered: the archive keys of
    /// filesystem connections canonicalise paths, which is disk access.
    fn cached_drop_verdict(
        &mut self,
        payload: &TreeDragPayload,
        bi: usize,
        refs: WithRefs,
    ) -> DropVerdict {
        let target_id = self.browser_tabs[bi].id;
        let running = self.trans_move_dialog.is_running();
        if let Some(h) = &self.drop_hover
            && h.source == payload.browser_id
            && h.target == target_id
            && h.running == running
            && h.refs == refs
        {
            return h.verdict.clone();
        }
        let verdict = match self.browser_idx_by_id(payload.browser_id) {
            Some(si) => drop_verdict(
                &DropEnd::of(&self.browser_tabs[si]),
                &DropEnd::of(&self.browser_tabs[bi]),
                refs,
                running,
            ),
            None => DropVerdict::Refuse("The tab dragged from was closed"),
        };
        self.drop_hover = Some(DropHover {
            source: payload.browser_id,
            target: target_id,
            running,
            refs,
            verdict: verdict.clone(),
        });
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
        // A Shift-drop copies its closure, and only once it is collected.
        let can_copy = match &pending.refs {
            None => true,
            Some(r) => matches!(&r.state, RefsState::Ready { payload, .. }
                if !payload.spec.studies.is_empty()),
        };
        let scope = pending.payload.spec.scope_summary();
        let mut recollect = None;
        let area = egui::Area::new(egui::Id::unique("tree_drop_confirm"))
            .order(egui::Order::Foreground)
            .fixed_pos(pending.pos)
            .constrain(true)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_max_width(420.0);
                    match &mut pending.refs {
                        None => {
                            ui.label(
                                RichText::new(format!("Copy {}", pending.payload.label)).strong(),
                            );
                            if !scope.is_empty() {
                                ui.label(RichText::new(format!("({scope})")).weak());
                            }
                        }
                        Some(refs) => {
                            ui.label(
                                RichText::new(format!(
                                    "Copy {} and {} references",
                                    pending.payload.label,
                                    if pending.payload.ref_seeds.len() == 1 {
                                        "its"
                                    } else {
                                        "their"
                                    }
                                ))
                                .strong(),
                            );
                            show_refs_state(ui, &refs.state);
                            let mut complete = refs.complete_image_series;
                            let collecting = matches!(refs.state, RefsState::Collecting);
                            if ui
                                .add_enabled(
                                    !collecting,
                                    egui::Checkbox::new(&mut complete, "Complete image series"),
                                )
                                .on_hover_text(
                                    "A referenced image brings its whole series along \
                                     (as in Select with references).",
                                )
                                .changed()
                            {
                                recollect = Some(complete);
                            }
                        }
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
                        if ui
                            .add_enabled(
                                can_copy,
                                egui::Button::new(RichText::new("Copy").strong()),
                            )
                            .clicked()
                        {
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

        if copy && can_copy {
            let pending = self.pending_drop.take().expect("checked above");
            if pending.dont_ask {
                AppSettings::stop_confirming_folder_drops();
            }
            let payload = match &pending.refs {
                Some(DropRefs {
                    state: RefsState::Ready { payload, .. },
                    ..
                }) => Arc::clone(payload),
                _ => pending.payload,
            };
            self.start_drop_copy(&payload, pending.target_id, ctx);
        } else if cancel || clicked_away {
            self.pending_drop = None;
        } else if let Some(complete) = recollect {
            let payload = Arc::clone(&pending.payload);
            let refs = self.collect_drop_references(&payload, complete);
            if let Some(p) = self.pending_drop.as_mut() {
                p.refs = Some(refs);
            }
        }
    }

    /// Start the copy of a confirmed drop: both tabs resolved by id (either
    /// gone aborts), the refusal table checked again (the tabs may have
    /// changed while the confirmation was up), then the Trans-Move worker on
    /// the two live backends, Direct, with the dialog as progress view.
    fn start_drop_copy(&mut self, payload: &TreeDragPayload, target_id: u64, ctx: &egui::Context) {
        self.start_copy(
            CopyJob {
                source: CopySource::Tab(payload.browser_id),
                spec: payload.spec.clone(),
                scopes: payload.scopes.clone(),
                label: payload.label.clone(),
            },
            target_id,
            ctx,
        );
    }

    /// Start a copy into tab `target_id` (plan-81 §7, plan-85 §5.2): from a
    /// tab or from dropped files, the verdict re-checked, then the Trans-Move
    /// worker (Direct) with the dialog as progress view, and the relay that
    /// refreshes the target when it ends.
    pub(super) fn start_copy(&mut self, job: CopyJob, target_id: u64, ctx: &egui::Context) {
        let CopyJob {
            source,
            spec,
            scopes,
            label,
        } = job;
        let Some(ti) = self.browser_idx_by_id(target_id) else {
            self.status = match source {
                CopySource::Tab(_) => "Copy cancelled: the tab dropped on was closed.",
                CopySource::Files { .. } => "Import cancelled: the tab to import into was closed.",
            }
            .to_owned();
            return;
        };
        let running = self.trans_move_dialog.is_running();
        let target_end = DropEnd::of(&self.browser_tabs[ti]);
        let (verdict, trans_source, keep) = match source {
            CopySource::Tab(source_id) => {
                let Some(si) = self.browser_idx_by_id(source_id) else {
                    self.status = "Copy cancelled: the tab dragged from was closed.".to_owned();
                    return;
                };
                // The references, if any, are already collected into `spec`.
                let verdict = drop_verdict(
                    &DropEnd::of(&self.browser_tabs[si]),
                    &target_end,
                    WithRefs::No,
                    running,
                );
                let source = self.browser_tabs[si]
                    .backend
                    .clone()
                    .map(TransMoveSource::Backend);
                (verdict, source, Vec::new())
            }
            CopySource::Files {
                series,
                in_place,
                keep,
            } => (
                import_verdict(&in_place, &target_end, running),
                Some(TransMoveSource::LocalFiles(series)),
                keep,
            ),
        };
        match verdict {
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
        let (Some(source), Some(target)) = (trans_source, self.browser_tabs[ti].backend.clone())
        else {
            return;
        };
        let target_label = self.browser_tabs[ti].label();

        if !self
            .trans_move_dialog
            .open_for_copy(spec.clone(), source.clone(), target_label.clone())
        {
            self.status = TRANSFER_BUSY.to_owned();
            return;
        }
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (worker_tx, worker_rx) = std::sync::mpsc::channel::<TransMoveUpdate>();
        let (dialog_tx, dialog_rx) = std::sync::mpsc::channel::<TransMoveUpdate>();
        self.trans_move_dialog
            .mark_running(dialog_rx, Arc::clone(&cancel));

        spawn_trans_move_worker(
            source,
            Some(target),
            spec,
            TransMoveTransport::Direct,
            cancel,
            worker_tx,
            ctx.clone(),
        );

        // The relay (§7): progress goes on to the dialog; the outcome, to the
        // task handler, which refreshes the target tree. It ends when the
        // worker drops its sender — and only then drops `keep`, so a zip's
        // temporary extract outlives the transfer and no longer.
        spawn_stream("drop-copy-relay", self.worker(), move |w| {
            let _keep = keep;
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

        self.status = format!("Copying {label} to {target_label}…");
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
            // Folder connections carry the reference index.
            references: matches!(connection, Some(Connection::FileSystem(_))),
        }
    }

    fn payload(ref_seeds: &[&str]) -> TreeDragPayload {
        TreeDragPayload {
            browser_id: 1,
            spec: TransMoveSpec {
                studies: Vec::new(),
                source_label: String::new(),
            },
            scopes: Vec::new(),
            label: "X".to_owned(),
            ref_seeds: ref_seeds.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    #[test]
    fn shift_takes_references_only_with_seeds() {
        let seeded = payload(&["1.2.3"]);
        let unseeded = payload(&[]);
        assert_eq!(WithRefs::of(false, &seeded), WithRefs::No);
        assert_eq!(WithRefs::of(false, &unseeded), WithRefs::No);
        assert_eq!(WithRefs::of(true, &seeded), WithRefs::Seeded);
        assert_eq!(WithRefs::of(true, &unseeded), WithRefs::Unseeded);
    }

    #[test]
    fn a_shift_drop_needs_seeds_and_a_folder_source() {
        let folder = fs("/data/a");
        let other = fs("/data/b");
        let web = Connection::DicomWeb(DicomWebConfig::new("http://pacs.example/dicom-web"));
        assert_eq!(
            drop_verdict(
                &end(1, Some(&folder)),
                &end(2, Some(&web)),
                WithRefs::Seeded,
                false
            ),
            DropVerdict::Accept
        );
        assert_eq!(
            drop_verdict(
                &end(1, Some(&folder)),
                &end(2, Some(&other)),
                WithRefs::Unseeded,
                false
            ),
            DropVerdict::Refuse("References: drag an instance or the picks")
        );
        assert_eq!(
            drop_verdict(
                &end(1, Some(&web)),
                &end(2, Some(&folder)),
                WithRefs::Seeded,
                false
            ),
            DropVerdict::Refuse("References need a folder source")
        );
        // Without Shift, the same remote source copies as before.
        assert_eq!(
            drop_verdict(
                &end(1, Some(&web)),
                &end(2, Some(&folder)),
                WithRefs::No,
                false
            ),
            DropVerdict::Accept
        );
    }

    #[test]
    fn a_pane_ignores_a_drag_from_itself() {
        let a = fs("/data/a");
        assert_eq!(
            drop_verdict(&end(1, Some(&a)), &end(1, Some(&a)), WithRefs::No, false),
            DropVerdict::Ignore
        );
    }

    #[test]
    fn a_blank_or_disconnected_tab_refuses() {
        let a = fs("/data/a");
        let b = fs("/data/b");
        assert_eq!(
            drop_verdict(&end(1, Some(&a)), &end(2, None), WithRefs::No, false),
            DropVerdict::Refuse("Connect this tab first")
        );
        let mut disconnected = end(2, Some(&b));
        disconnected.connected = false;
        assert_eq!(
            drop_verdict(&end(1, Some(&a)), &disconnected, WithRefs::No, false),
            DropVerdict::Refuse("Connect this tab first")
        );
    }

    #[test]
    fn the_same_archive_in_both_panes_refuses_whatever_the_spelling() {
        let a = fs("/data/a");
        let a2 = fs("/data/a/");
        assert_eq!(
            drop_verdict(&end(1, Some(&a)), &end(2, Some(&a2)), WithRefs::No, false),
            DropVerdict::Refuse("Same archive")
        );
        let d1 = Connection::Dimse(DimseConfig::new("PACS@host:104"));
        let d2 = Connection::Dimse(DimseConfig::new("PACS@HOST:104"));
        assert_eq!(
            drop_verdict(&end(1, Some(&d1)), &end(2, Some(&d2)), WithRefs::No, false),
            DropVerdict::Refuse("Same archive")
        );
    }

    #[test]
    fn nested_folders_refuse_both_ways() {
        let outer = fs("/data/archive");
        let inner = fs("/data/archive/export");
        assert_eq!(
            drop_verdict(
                &end(1, Some(&outer)),
                &end(2, Some(&inner)),
                WithRefs::No,
                false
            ),
            DropVerdict::Refuse("Folder is inside the source folder")
        );
        assert_eq!(
            drop_verdict(
                &end(1, Some(&inner)),
                &end(2, Some(&outer)),
                WithRefs::No,
                false
            ),
            DropVerdict::Refuse("The source folder is inside this folder")
        );
        // A sibling whose name merely starts the same is not nested.
        let sibling = fs("/data/archive2");
        assert_eq!(
            drop_verdict(
                &end(1, Some(&outer)),
                &end(2, Some(&sibling)),
                WithRefs::No,
                false
            ),
            DropVerdict::Accept
        );
    }

    #[test]
    fn fhir_and_zip_targets_refuse() {
        let a = fs("/data/a");
        let fhir = Connection::Fhir(FhirConfig::new("http://fhir.example/r4"));
        assert_eq!(
            drop_verdict(&end(1, Some(&a)), &end(2, Some(&fhir)), WithRefs::No, false),
            DropVerdict::Refuse("This connection cannot receive DICOM")
        );
        let b = fs("/tmp/extract");
        let mut zip = end(2, Some(&b));
        zip.zip = true;
        assert_eq!(
            drop_verdict(&end(1, Some(&a)), &zip, WithRefs::No, false),
            DropVerdict::Refuse("Read-only: a temporary extract")
        );
    }

    #[test]
    fn a_running_transfer_refuses_an_otherwise_valid_drop() {
        let a = fs("/data/a");
        let web = Connection::DicomWeb(DicomWebConfig::new("http://pacs.example/dicom-web"));
        assert_eq!(
            drop_verdict(&end(1, Some(&a)), &end(2, Some(&web)), WithRefs::No, false),
            DropVerdict::Accept
        );
        assert_eq!(
            drop_verdict(&end(1, Some(&a)), &end(2, Some(&web)), WithRefs::No, true),
            DropVerdict::Refuse("A transfer is running")
        );
    }

    #[test]
    fn the_target_half_refuses_what_cannot_receive() {
        let a = fs("/data/a");
        let web = Connection::DicomWeb(DicomWebConfig::new("http://pacs.example/dicom-web"));
        let fhir = Connection::Fhir(FhirConfig::new("http://fhir.example/r4"));
        assert_eq!(
            target_verdict(&end(1, Some(&a)), false),
            DropVerdict::Accept
        );
        assert_eq!(
            target_verdict(&end(1, Some(&web)), false),
            DropVerdict::Accept
        );
        assert_eq!(
            target_verdict(&end(1, None), false),
            DropVerdict::Refuse("Connect this tab first")
        );
        let mut disconnected = end(1, Some(&a));
        disconnected.connected = false;
        assert_eq!(
            target_verdict(&disconnected, false),
            DropVerdict::Refuse("Connect this tab first")
        );
        assert_eq!(
            target_verdict(&end(1, Some(&fhir)), false),
            DropVerdict::Refuse("This connection cannot receive DICOM")
        );
        let mut zip = end(1, Some(&a));
        zip.zip = true;
        assert_eq!(
            target_verdict(&zip, false),
            DropVerdict::Refuse("Read-only: a temporary extract")
        );
        assert_eq!(
            target_verdict(&end(1, Some(&a)), true),
            DropVerdict::Refuse("A transfer is running")
        );
        // A more specific reason wins over the busy slot.
        assert_eq!(
            target_verdict(&end(1, Some(&fhir)), true),
            DropVerdict::Refuse("This connection cannot receive DICOM")
        );
    }

    #[test]
    fn an_import_refuses_paths_nested_with_the_target_folder() {
        let archive = fs("/data/archive");
        let target = end(2, Some(&archive));
        let inside = [PathBuf::from("/data/archive/new/case17")];
        assert_eq!(
            import_verdict(&inside, &target, false),
            DropVerdict::Refuse("Already in this folder")
        );
        let parent = [PathBuf::from("/data")];
        assert_eq!(
            import_verdict(&parent, &target, false),
            DropVerdict::Refuse("This folder is inside what was dropped")
        );
        let elsewhere = [
            PathBuf::from("/exports/case17"),
            PathBuf::from("/data/archive2/x.dcm"),
        ];
        assert_eq!(
            import_verdict(&elsewhere, &target, false),
            DropVerdict::Accept
        );
        assert_eq!(
            import_verdict(&elsewhere, &target, true),
            DropVerdict::Refuse("A transfer is running")
        );
        // Not a folder target: no path checks, only the target half.
        let web = Connection::DicomWeb(DicomWebConfig::new("http://pacs.example/dicom-web"));
        assert_eq!(
            import_verdict(&inside, &end(2, Some(&web)), false),
            DropVerdict::Accept
        );
        let fhir = Connection::Fhir(FhirConfig::new("http://fhir.example/r4"));
        assert_eq!(
            import_verdict(&elsewhere, &end(2, Some(&fhir)), false),
            DropVerdict::Refuse("This connection cannot receive DICOM")
        );
        let mut zip = end(2, Some(&archive));
        zip.zip = true;
        assert_eq!(
            import_verdict(&elsewhere, &zip, false),
            DropVerdict::Refuse("Read-only: a temporary extract")
        );
        assert_eq!(
            import_verdict(&elsewhere, &end(2, None), false),
            DropVerdict::Refuse("Connect this tab first")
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
