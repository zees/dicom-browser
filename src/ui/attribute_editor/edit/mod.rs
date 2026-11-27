//! Edit mode of the attribute viewer (plan-55).
//!
//! The viewer edits its own [`DicomFileState`](crate::dicomhelper::dicom_file::DicomFileState)
//! in memory; writing the file and updating everything that depends on it is
//! the app's job. The viewer only *asks* for that through
//! [`AttributeEditorDialog::take_edit_request`].

use std::path::PathBuf;

use dicom_core::header::Header;
use dicom_core::value::{PrimitiveValue, Value};
use dicom_core::{DataElement, Tag, VR};
use dicom_object::InMemDicomObject;
use egui::{Color32, RichText};

use super::AttributeEditorDialog;
use crate::dicomhelper::dicom_edit::{
    AttrPath, EditOp, ItemChain, NumberBase, dataset_at, dictionary_keyword, element_at,
    is_binary_vr, strip_item, value_text,
};
use crate::dicomhelper::dicom_file::{AttrNode, NodeValue};
use dicom_dictionary_std::tags;

mod binary;
mod panel;

/// Values above this many bytes are not edited as text (they are exported
/// and imported instead) — the same limit that decides the tree's summary.
const MAX_TEXT_EDIT_BYTES: usize = 64 * 1024;

const MODIFIED_COLOR: Color32 = Color32::from_rgb(230, 150, 40);
const ERROR_COLOR: Color32 = Color32::from_rgb(210, 70, 70);
const WARNING_COLOR: Color32 = Color32::from_rgb(200, 150, 40);

/// Whether this viewer may edit what it shows.
#[derive(Debug, Clone)]
pub enum EditCapability {
    /// Read-only, with the reason shown to the user (empty: say nothing).
    ReadOnly(String),
    Editable,
}

impl Default for EditCapability {
    fn default() -> Self {
        Self::ReadOnly(String::new())
    }
}

/// Something the app has to do for the viewer.
#[derive(Debug, Clone)]
pub enum EditRequest {
    /// Write the edited object back to the file it came from.
    Save,
    /// Write it back even though the file changed on disk since it was loaded.
    SaveOverwrite,
    /// Write it to a new file; the original is not touched.
    SaveAs(PathBuf),
    /// Re-read the file, discarding the edits.
    Reload,
    /// Close the tab; the user chose to discard the edits.
    CloseTab,
}

/// What a context-menu entry asked for. Applied after the tree is drawn
/// (snapshot + deferred-changes pattern).
#[derive(Debug, Clone)]
pub(super) enum EditAction {
    EditValue(AttrPath),
    InsertAttribute(ItemChain),
    AddSequence(ItemChain),
    Delete(AttrPath),
    EmptyValue(AttrPath),
    AddEmptyItem(AttrPath),
    InsertItem {
        item: AttrPath,
        source: ItemSource,
        after: bool,
    },
    MoveItem {
        item: AttrPath,
        up: bool,
    },
    DeleteItem(AttrPath),
    ExportValue(AttrPath),
    ImportValue(AttrPath),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ItemSource {
    CopyWithValues,
    CopyStripped,
    Empty,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextMode {
    Number(NumberBase),
    /// OB/UN bytes edited as UTF-8 text (embedded documents).
    Utf8,
}

#[derive(Debug, Clone)]
enum PanelTarget {
    /// An existing element.
    Value(AttrPath),
    /// A new element in the data set at the chain.
    NewAttribute(ItemChain),
    /// A new sequence in the data set at the chain.
    NewSequence(ItemChain),
}

#[derive(Debug, Clone)]
struct EditPanel {
    target: PanelTarget,
    tag_text: String,
    vr: VR,
    value: String,
    mode: TextMode,
    with_empty_item: bool,
    /// The value had a decoded XML/JSON/YAML document: a new value must still
    /// decode as one.
    embedded: bool,
}

#[derive(Debug, Clone)]
struct Review {
    request: EditRequest,
    changes: Vec<String>,
    warnings: Vec<String>,
}

pub(super) struct EditState {
    pub capability: EditCapability,
    pub mode: bool,
    panel: Option<EditPanel>,
    review: Option<Review>,
    request: Option<EditRequest>,
    pub saving: bool,
    /// Show the change list before writing (plan-55 §7.1 step 5).
    pub review_before_save: bool,
    /// The file changed on disk since it was loaded; the message to show.
    conflict: Option<String>,
    /// The tab is being closed with unsaved edits.
    confirm_close: bool,
    /// Close the tab once the save in flight succeeds.
    close_after_save: bool,
}

impl Default for EditState {
    fn default() -> Self {
        Self::fresh(true)
    }
}

impl EditState {
    /// A newly loaded object: read-only until its opener says otherwise.
    pub fn fresh(review_before_save: bool) -> Self {
        Self {
            capability: EditCapability::default(),
            mode: false,
            panel: None,
            review: None,
            request: None,
            saving: false,
            review_before_save,
            conflict: None,
            confirm_close: false,
            close_after_save: false,
        }
    }
}

/// Whether two paths name the same file (the *Save As* target is the
/// original).
fn same_file(a: &std::path::Path, b: &std::path::Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// `(gggg,eeee) Keyword`.
fn tag_label(tag: Tag) -> String {
    match dictionary_keyword(tag) {
        Some(k) => format!("({:04X},{:04X}) {k}", tag.group(), tag.element()),
        None => format!("({:04X},{:04X})", tag.group(), tag.element()),
    }
}

/// The edit entries of a tree row's context menu. `edit_mode == false` keeps
/// only *Export value…*, which is a read.
pub(super) fn edit_menu(
    ui: &mut egui::Ui,
    node: &AttrNode,
    edit_mode: bool,
    out: &mut Option<EditAction>,
) {
    if matches!(node.value, NodeValue::Embedded { .. }) {
        return;
    }
    let path = node.path.clone();
    let binary = match &node.value {
        NodeValue::Primitive { vr, .. } => vr.parse::<VR>().map(is_binary_vr).unwrap_or(false),
        NodeValue::Other { .. } => true,
        _ => false,
    };
    fn pick(out: &mut Option<EditAction>, ui: &mut egui::Ui, label: &str, action: EditAction) {
        if ui.button(label).clicked() {
            *out = Some(action);
            ui.close();
        }
    }

    if !edit_mode {
        if binary {
            ui.separator();
            pick(out, ui, "Export value…", EditAction::ExportValue(path));
        }
        return;
    }

    ui.separator();
    match &node.value {
        NodeValue::SequenceItem { .. } => {
            let chain = path.items.clone();
            pick(
                out,
                ui,
                "Insert attribute in this item…",
                EditAction::InsertAttribute(chain.clone()),
            );
            pick(
                out,
                ui,
                "Add sequence in this item…",
                EditAction::AddSequence(chain),
            );
            ui.separator();
            for (after, place) in [(true, "after"), (false, "before")] {
                ui.menu_button(format!("Insert item {place}"), |ui| {
                    let mut item_pick = |ui: &mut egui::Ui, label: &str, source: ItemSource| {
                        if ui.button(label).clicked() {
                            *out = Some(EditAction::InsertItem {
                                item: path.clone(),
                                source,
                                after,
                            });
                            ui.close();
                        }
                    };
                    item_pick(
                        ui,
                        "Copy of this item (with values)",
                        ItemSource::CopyWithValues,
                    );
                    item_pick(
                        ui,
                        "Copy of this item (values stripped)",
                        ItemSource::CopyStripped,
                    );
                    item_pick(ui, "Empty item", ItemSource::Empty);
                });
            }
            pick(
                out,
                ui,
                "Move item up",
                EditAction::MoveItem {
                    item: path.clone(),
                    up: true,
                },
            );
            pick(
                out,
                ui,
                "Move item down",
                EditAction::MoveItem {
                    item: path.clone(),
                    up: false,
                },
            );
            pick(out, ui, "Delete item", EditAction::DeleteItem(path));
        }
        NodeValue::Sequence { .. } => {
            pick(
                out,
                ui,
                "Add empty item",
                EditAction::AddEmptyItem(path.clone()),
            );
            ui.separator();
            pick(
                out,
                ui,
                "Insert attribute here…",
                EditAction::InsertAttribute(path.items.clone()),
            );
            pick(
                out,
                ui,
                "Add sequence here…",
                EditAction::AddSequence(path.items.clone()),
            );
            pick(out, ui, "Delete sequence", EditAction::Delete(path));
        }
        NodeValue::Primitive { .. } | NodeValue::Other { .. } => {
            if matches!(node.value, NodeValue::Primitive { .. }) {
                pick(out, ui, "Edit value…", EditAction::EditValue(path.clone()));
            }
            pick(
                out,
                ui,
                "Insert attribute here…",
                EditAction::InsertAttribute(path.items.clone()),
            );
            pick(
                out,
                ui,
                "Add sequence here…",
                EditAction::AddSequence(path.items.clone()),
            );
            if binary {
                ui.separator();
                pick(
                    out,
                    ui,
                    "Export value…",
                    EditAction::ExportValue(path.clone()),
                );
                pick(
                    out,
                    ui,
                    "Replace value from file…",
                    EditAction::ImportValue(path.clone()),
                );
            }
            ui.separator();
            pick(out, ui, "Empty value", EditAction::EmptyValue(path.clone()));
            pick(out, ui, "Delete attribute", EditAction::Delete(path));
        }
        NodeValue::Embedded { .. } => {}
    }
}

/// The element paths the pending edits touched, for the row tint. Item
/// operations mark their sequence. Approximate after items moved, which only
/// affects the colour.
pub(super) fn touched_paths(ops: &[EditOp]) -> std::collections::HashSet<AttrPath> {
    ops.iter()
        .map(|op| match op {
            EditOp::Put { dataset, element } => AttrPath::element(dataset, element.tag()),
            EditOp::Remove { dataset, tag } => AttrPath::element(dataset, *tag),
            EditOp::InsertItem { seq, .. }
            | EditOp::RemoveItem { seq, .. }
            | EditOp::MoveItem { seq, .. } => seq.clone(),
        })
        .collect()
}

pub(super) fn modified_color() -> Color32 {
    MODIFIED_COLOR
}

impl AttributeEditorDialog {
    /// Make this viewer editable (or say why it is not).
    pub fn set_edit_capability(&mut self, capability: EditCapability) {
        self.edit.capability = capability;
        if !matches!(self.edit.capability, EditCapability::Editable) {
            self.edit.mode = false;
            self.edit.panel = None;
        }
    }

    pub fn set_review_before_save(&mut self, on: bool) {
        self.edit.review_before_save = on;
    }

    /// The app's next job for this viewer, if any.
    pub fn take_edit_request(&mut self) -> Option<EditRequest> {
        let request = self.edit.request.take();
        // A save replaces the file: drop the hex view's mapping first, or
        // Windows refuses the replace (plan-74). It maps again afterwards.
        if matches!(
            request,
            Some(EditRequest::Save | EditRequest::SaveOverwrite)
        ) {
            self.release_hex_bytes();
        }
        request
    }

    pub fn is_dirty(&self) -> bool {
        self.file.as_ref().is_some_and(|f| f.is_dirty())
    }

    /// A copy of the edited object for the save worker.
    pub fn edited_object(&self) -> Option<dicom_object::DefaultDicomObject> {
        self.file.as_ref().map(|f| f.obj.clone())
    }

    pub fn file_path(&self) -> Option<PathBuf> {
        self.file.as_ref().map(|f| f.path.clone())
    }

    pub fn set_saving(&mut self, saving: bool) {
        self.edit.saving = saving;
    }

    /// The file changed on disk since it was loaded: ask what to do.
    pub fn report_conflict(&mut self, message: String) {
        self.edit.saving = false;
        self.edit.close_after_save = false;
        self.edit.conflict = Some(message);
    }

    /// The save was refused before anything was written.
    pub fn report_save_failure(&mut self, message: String) {
        self.edit.saving = false;
        self.edit.close_after_save = false;
        self.set_status(format!("Not saved: {message}"), true);
    }

    /// The tab is being closed: with unsaved edits, ask first. Returns whether
    /// it may close right away.
    pub fn request_close(&mut self) -> bool {
        if !self.is_dirty() {
            return true;
        }
        self.edit.confirm_close = true;
        false
    }

    /// The conflict and unsaved-changes dialogs.
    pub(super) fn show_edit_dialogs(&mut self, ctx: &egui::Context) {
        if let Some(message) = self.edit.conflict.clone() {
            let mut choice: Option<EditRequest> = None;
            let mut cancel = false;
            egui::Window::new("File changed on disk")
                .id(egui::Id::unique("attr_save_conflict"))
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.label(&message);
                    ui.label("Saving now would overwrite whatever changed it.");
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("Overwrite anyway").clicked() {
                            choice = Some(EditRequest::SaveOverwrite);
                        }
                        if ui.button("Reload (discard my edits)").clicked() {
                            choice = Some(EditRequest::Reload);
                        }
                        cancel = ui.button("Cancel").clicked();
                    });
                });
            if choice.is_some() || cancel {
                self.edit.conflict = None;
                self.edit.request = choice;
            }
        }

        if self.edit.confirm_close {
            let mut save = false;
            let mut discard = false;
            let mut cancel = false;
            let changes = self.file.as_ref().map_or(0, |f| f.change_count());
            egui::Window::new("Unsaved changes")
                .id(egui::Id::unique("attr_confirm_close"))
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.label(format!("This tab has {changes} unsaved change(s)."));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        save = ui.button("Save and close").clicked();
                        discard = ui.button("Discard and close").clicked();
                        cancel = ui.button("Cancel").clicked();
                    });
                });
            if save {
                self.edit.confirm_close = false;
                self.edit.close_after_save = true;
                self.begin_save(EditRequest::Save);
            } else if discard {
                self.edit.confirm_close = false;
                self.edit.request = Some(EditRequest::CloseTab);
            } else if cancel {
                self.edit.confirm_close = false;
            }
        }
    }

    /// The save finished: adopt what was written (re-read from disk), or keep
    /// the edits and say why it failed.
    pub fn finish_save(
        &mut self,
        result: Result<(PathBuf, dicom_object::DefaultDicomObject), String>,
        message: String,
    ) {
        self.edit.saving = false;
        match result {
            Ok((path, obj)) => {
                // The pane follows the file as written (or as re-read).
                self.hex_pane.set_file(
                    path.clone(),
                    crate::dicomhelper::raw_bytes::RawOrigin::File,
                    obj.meta().transfer_syntax(),
                );
                for d in &mut self.detail_dialogs {
                    d.hex = Default::default();
                }
                if let Some(f) = &mut self.file {
                    f.replace_saved(path, obj);
                }
                self.edit.panel = None;
                self.rt_cache = Default::default();
                self.roi_structures = None;
                self.status_msg = Some((message, false));
                if std::mem::take(&mut self.edit.close_after_save) {
                    self.edit.request = Some(EditRequest::CloseTab);
                }
            }
            Err(e) => {
                self.edit.close_after_save = false;
                self.status_msg = Some((format!("Save failed: {e}"), true));
            }
        }
    }

    fn set_status(&mut self, msg: impl Into<String>, is_error: bool) {
        self.status_msg = Some((msg.into(), is_error));
    }

    /// Apply an edit to the loaded file, reporting failure in the status line.
    fn do_edit(&mut self, op: EditOp, done: &str) -> bool {
        let Some(f) = &mut self.file else {
            return false;
        };
        match f.edit(op) {
            Ok(()) => {
                self.rt_cache = Default::default();
                self.roi_structures = None;
                self.set_status(done.to_owned(), false);
                true
            }
            Err(e) => {
                self.set_status(format!("Edit failed: {e}"), true);
                false
            }
        }
    }

    /// The Edit toggle of an instance view, in the search row: *✏ Edit*, or a
    /// disabled *Read-Only* saying why.
    pub(super) fn show_edit_toggle(&mut self, ui: &mut egui::Ui) {
        if self.file.is_none() {
            return;
        }
        if let EditCapability::ReadOnly(reason) = &self.edit.capability {
            let resp = ui.add_enabled(false, egui::Button::new("Read-Only"));
            if !reason.is_empty() {
                resp.on_disabled_hover_text(reason.as_str());
            }
            return;
        }
        let toggle = ui.selectable_label(self.edit.mode, "✏ Edit").on_hover_text(
            "Edit this file. Changes stay in memory until saved; \
                 nothing else in the file is changed for you.",
        );
        if toggle.clicked() && !self.edit.saving {
            self.edit.mode = !self.edit.mode;
            if !self.edit.mode {
                self.edit.panel = None;
            }
        }
    }

    /// The edit actions, inline in the search row after the toggles: in edit
    /// mode (or with unsaved changes) undo/redo, Save / Save As / Revert and
    /// the change count.
    pub(super) fn show_edit_toolbar(&mut self, ui: &mut egui::Ui) {
        if self.file.is_none() || matches!(self.edit.capability, EditCapability::ReadOnly(_)) {
            return;
        }

        let dirty = self.is_dirty();
        let changes = self.file.as_ref().map_or(0, |f| f.change_count());
        let can_undo = self.file.as_ref().is_some_and(|f| f.can_undo());
        let can_redo = self.file.as_ref().is_some_and(|f| f.can_redo());
        let saving = self.edit.saving;

        let mut undo = false;
        let mut redo = false;
        let mut save = false;
        let mut save_as = false;
        let mut revert = false;
        if self.edit.mode || dirty {
            ui.separator();
            ui.add_enabled_ui(!saving, |ui| {
                undo = ui
                    .add_enabled(can_undo, egui::Button::new("↶ Undo"))
                    .on_hover_text("Ctrl+Z")
                    .clicked();
                redo = ui
                    .add_enabled(can_redo, egui::Button::new("↷ Redo"))
                    .on_hover_text("Ctrl+Y")
                    .clicked();
                ui.separator();
                save = ui
                    .add_enabled(dirty, egui::Button::new("💾 Save"))
                    .on_hover_text("Ctrl+S — overwrite the file")
                    .clicked();
                save_as = ui
                    .button("Save As…")
                    .on_hover_text("Write to a new file; the original stays as it is")
                    .clicked();
                revert = ui.add_enabled(dirty, egui::Button::new("Revert")).clicked();
            });
            if saving {
                ui.spinner();
                ui.label("Saving…");
            } else if dirty {
                let text = if changes == 1 {
                    "● 1 change".to_owned()
                } else {
                    format!("● {changes} changes")
                };
                ui.label(RichText::new(text).color(MODIFIED_COLOR));
            }
        }

        // Keyboard shortcuts, only while no text field owns the keyboard.
        if self.edit.mode && !saving && !ui.ctx().text_edit_focused() {
            ui.ctx().input_mut(|i| {
                undo |= i.consume_key(egui::Modifiers::COMMAND, egui::Key::Z);
                redo |= i.consume_key(egui::Modifiers::COMMAND, egui::Key::Y);
                save |= dirty && i.consume_key(egui::Modifiers::COMMAND, egui::Key::S);
            });
        }

        if undo && let Some(f) = &mut self.file {
            match f.undo() {
                Ok(()) => self.set_status("Undone.", false),
                Err(e) => self.set_status(format!("Undo failed: {e}"), true),
            }
            self.rt_cache = Default::default();
            self.roi_structures = None;
        }
        if redo && let Some(f) = &mut self.file {
            match f.redo() {
                Ok(()) => self.set_status("Redone.", false),
                Err(e) => self.set_status(format!("Redo failed: {e}"), true),
            }
            self.rt_cache = Default::default();
            self.roi_structures = None;
        }
        if revert && let Some(f) = &mut self.file {
            while f.can_undo() {
                if let Err(e) = f.undo() {
                    self.status_msg = Some((format!("Revert stopped: {e}"), true));
                    break;
                }
            }
            self.rt_cache = Default::default();
            self.roi_structures = None;
            self.edit.panel = None;
        }
        if save {
            self.begin_save(EditRequest::Save);
        }
        if save_as {
            let original = self
                .file
                .as_ref()
                .map(|f| f.path.clone())
                .unwrap_or_default();
            let stem = original
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "instance".to_owned());
            let mut dialog = rfd::FileDialog::new()
                .set_title("Save As")
                .set_file_name(format!("{stem}-edited.dcm"))
                .add_filter("DICOM", &["dcm", "DCM", "dicom"])
                .add_filter("All files", &["*"]);
            if let Some(dir) = original.parent() {
                dialog = dialog.set_directory(dir);
            }
            if let Some(path) = dialog.save_file() {
                if same_file(&path, &original) {
                    self.set_status(
                        "That is the original file — use Save to overwrite it.",
                        true,
                    );
                } else {
                    self.begin_save(EditRequest::SaveAs(path));
                }
            }
        }
    }

    /// Show the change review first, or hand the request straight to the app.
    fn begin_save(&mut self, request: EditRequest) {
        if !self.edit.review_before_save {
            self.edit.request = Some(request);
            return;
        }
        let (changes, warnings) = self.change_review(&request);
        self.edit.review = Some(Review {
            request,
            changes,
            warnings,
        });
    }

    /// The change list (tree as loaded vs. tree now) and the warnings a save
    /// should show.
    fn change_review(&self, request: &EditRequest) -> (Vec<String>, Vec<String>) {
        let Some(f) = &self.file else {
            return (Vec::new(), Vec::new());
        };
        let changes = crate::dicomhelper::diff::change_lines(f.baseline(), &f.tree);
        let mut warnings = Vec::new();
        let sop = f
            .obj
            .get(tags::SOP_INSTANCE_UID)
            .and_then(|e| {
                e.value()
                    .to_str()
                    .ok()
                    .map(|s| s.trim_end_matches('\0').trim().to_owned())
            })
            .unwrap_or_default();
        let meta_sop = f
            .obj
            .meta()
            .media_storage_sop_instance_uid()
            .trim_end_matches('\0')
            .trim()
            .to_owned();
        if !sop.is_empty() && sop != meta_sop {
            warnings.push(format!(
                "SOP Instance UID ({sop}) differs from the file meta's \
                 Media Storage SOP Instance UID ({meta_sop}). The file meta is written as read."
            ));
        }
        if let EditRequest::SaveAs(_) = request
            && sop == f.baseline_sop_uid()
        {
            warnings.push(format!(
                "The copy keeps SOP Instance UID {sop}. If it is saved into a folder that \
                 already holds the original, the tree shows one entry for both: the most \
                 recently written file, i.e. this copy. The original stays on disk but can no \
                 longer be opened from the tree. Change SOPInstanceUID before saving if both \
                 must be reachable."
            ));
        }
        (changes, warnings)
    }

    /// The modal change review.
    pub(super) fn show_save_review(&mut self, ctx: &egui::Context) {
        let Some(review) = &self.edit.review else {
            return;
        };
        let mut confirm = false;
        let mut cancel = false;
        let title = match &review.request {
            EditRequest::SaveAs(p) => format!(
                "Save as {}",
                p.file_name().unwrap_or_default().to_string_lossy()
            ),
            _ => "Save changes".to_owned(),
        };
        egui::Window::new(title)
            .id(egui::Id::unique("attr_save_review"))
            .collapsible(false)
            .resizable(true)
            .default_width(560.0)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(RichText::new(format!("{} change(s):", review.changes.len())).strong());
                egui::ScrollArea::vertical()
                    .max_height(280.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        for line in &review.changes {
                            ui.label(RichText::new(line).monospace().small());
                        }
                        if review.changes.is_empty() {
                            ui.label(RichText::new("No differences to the loaded file.").italics());
                        }
                    });
                for w in &review.warnings {
                    ui.add_space(4.0);
                    ui.label(RichText::new(format!("⚠ {w}")).color(WARNING_COLOR));
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    confirm = ui.button("Write file").clicked();
                    cancel = ui.button("Cancel").clicked();
                });
            });
        if confirm {
            let review = self.edit.review.take().expect("review shown");
            self.edit.request = Some(review.request);
        } else if cancel {
            self.edit.review = None;
            self.edit.close_after_save = false;
        }
    }

    /// Carry out a context-menu action.
    pub(super) fn apply_edit_action(&mut self, action: EditAction) {
        let Some(f) = &self.file else {
            return;
        };
        // An edit made while a save is in flight would be overwritten by the
        // re-read file the save hands back; only the read (export) may run.
        if self.edit.saving && !matches!(action, EditAction::ExportValue(_)) {
            return;
        }
        match action {
            EditAction::EditValue(path) => {
                let Some(elem) = element_at(&f.obj, &path) else {
                    return;
                };
                let vr = elem.vr();
                let Value::Primitive(pv) = elem.value() else {
                    self.set_status("Only primitive values can be edited as text.", true);
                    return;
                };
                if pv.calculate_byte_len() > MAX_TEXT_EDIT_BYTES {
                    self.set_status(
                        "This value is too large to edit as text — use Export value / \
                         Replace value from file.",
                        true,
                    );
                    return;
                }
                let embedded = f.tree_node(&path).is_some_and(|n| {
                    !n.children.is_empty() && matches!(n.value, NodeValue::Primitive { .. })
                });
                let mode = if embedded && matches!(vr, VR::OB | VR::UN) {
                    TextMode::Utf8
                } else {
                    TextMode::Number(NumberBase::Dec)
                };
                let value = match mode {
                    TextMode::Utf8 => String::from_utf8_lossy(&pv.to_bytes())
                        .trim_end_matches(['\0', ' '])
                        .to_owned(),
                    TextMode::Number(base) => value_text(vr, pv, base),
                };
                self.edit.panel = Some(EditPanel {
                    target: PanelTarget::Value(path.clone()),
                    tag_text: tag_label(path.leaf.unwrap_or(Tag(0, 0))),
                    vr,
                    value,
                    mode,
                    with_empty_item: false,
                    embedded,
                });
            }
            EditAction::InsertAttribute(chain) => {
                self.edit.panel = Some(EditPanel {
                    target: PanelTarget::NewAttribute(chain),
                    tag_text: String::new(),
                    vr: VR::LO,
                    value: String::new(),
                    mode: TextMode::Number(NumberBase::Dec),
                    with_empty_item: false,
                    embedded: false,
                });
            }
            EditAction::AddSequence(chain) => {
                self.edit.panel = Some(EditPanel {
                    target: PanelTarget::NewSequence(chain),
                    tag_text: String::new(),
                    vr: VR::SQ,
                    value: String::new(),
                    mode: TextMode::Number(NumberBase::Dec),
                    with_empty_item: true,
                    embedded: false,
                });
            }
            EditAction::Delete(path) => {
                let Some(tag) = path.leaf else { return };
                self.edit.panel = None;
                self.do_edit(
                    EditOp::Remove {
                        dataset: path.items.clone(),
                        tag,
                    },
                    &format!("Deleted {}.", tag_label(tag)),
                );
            }
            EditAction::EmptyValue(path) => {
                let Some(elem) = element_at(&f.obj, &path) else {
                    return;
                };
                let tag = elem.tag();
                let element = DataElement::new(tag, elem.vr(), PrimitiveValue::Empty);
                self.do_edit(
                    EditOp::Put {
                        dataset: path.items.clone(),
                        element,
                    },
                    &format!("Emptied {}.", tag_label(tag)),
                );
            }
            EditAction::AddEmptyItem(seq) => {
                let count = element_at(&f.obj, &seq)
                    .and_then(|e| e.items().map(|i| i.len()))
                    .unwrap_or(0);
                self.do_edit(
                    EditOp::InsertItem {
                        seq,
                        index: count,
                        item: InMemDicomObject::new_empty(),
                    },
                    "Added an empty item.",
                );
            }
            EditAction::InsertItem {
                item,
                source,
                after,
            } => {
                let Some((seq, index)) = item.as_item() else {
                    return;
                };
                let new_item = match source {
                    ItemSource::Empty => InMemDicomObject::new_empty(),
                    ItemSource::CopyWithValues | ItemSource::CopyStripped => {
                        let Some(original) = dataset_at(&f.obj, &item.items) else {
                            return;
                        };
                        if source == ItemSource::CopyStripped {
                            strip_item(original)
                        } else {
                            original.clone()
                        }
                    }
                };
                let at = if after { index + 1 } else { index };
                let what = match source {
                    ItemSource::CopyWithValues => "a copy of the item",
                    ItemSource::CopyStripped => "a stripped copy of the item",
                    ItemSource::Empty => "an empty item",
                };
                self.do_edit(
                    EditOp::InsertItem {
                        seq,
                        index: at,
                        item: new_item,
                    },
                    &format!("Inserted {what} as item {}.", at + 1),
                );
            }
            EditAction::MoveItem { item, up } => {
                let Some((seq, index)) = item.as_item() else {
                    return;
                };
                let count = element_at(&f.obj, &seq)
                    .and_then(|e| e.items().map(|i| i.len()))
                    .unwrap_or(0);
                let to = if up {
                    index.checked_sub(1)
                } else {
                    (index + 1 < count).then_some(index + 1)
                };
                let Some(to) = to else { return };
                self.do_edit(
                    EditOp::MoveItem {
                        seq,
                        from: index,
                        to,
                    },
                    &format!("Moved item {} to position {}.", index + 1, to + 1),
                );
            }
            EditAction::DeleteItem(item) => {
                let Some((seq, index)) = item.as_item() else {
                    return;
                };
                self.edit.panel = None;
                self.do_edit(
                    EditOp::RemoveItem { seq, index },
                    &format!("Deleted item {}.", index + 1),
                );
            }
            EditAction::ExportValue(path) => self.export_value(&path),
            EditAction::ImportValue(path) => self.import_value(&path),
        }
    }
}
