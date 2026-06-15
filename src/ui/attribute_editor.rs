use egui::{Color32, Context, RichText, Window};
use egui_extras::{Column, TableBuilder};

use super::table_selection::{handle_cell, in_selection, SELECTION_BG};

use dicom_core::Tag;
use dicom_object::{DefaultDicomObject, InMemDicomObject};

use crate::dicomhelper::dicom_file::{AttrNode, DicomFileState, NodeValue, build_tree};
use crate::ui::attribute_renderers::RendererRegistry;
use crate::model::{RawFrame, compute_auto_window, frame_to_color_image};

// ---------------------------------------------------------------------------
// VR list for "add attribute" dropdown (primitive VRs only for now)
// ---------------------------------------------------------------------------

const PRIMITIVE_VRS: &[&str] = &[
    "AE", "AS", "AT", "CS", "DA", "DS", "DT", "FL", "FD",
    "IS", "LO", "LT", "OB", "OD", "OF", "OL", "OW", "PN",
    "SH", "SL", "SS", "ST", "SV", "TM", "UC", "UI", "UL",
    "UN", "UR", "US", "UT", "UV",
];

const VALUE_PREVIEW_MAX_CHARS: usize = 100;

// VRs whose values must match specific formats for validation
#[allow(dead_code)]
fn validate_vr(vr: &str, value: &str) -> Option<String> {
    if value.is_empty() {
        return None; // empty is always accepted
    }
    match vr {
        "US" | "UL" | "UV" | "SL" | "SS" | "SV" => {
            if value.parse::<i64>().is_err() {
                Some(format!("VR {vr} requires an integer"))
            } else {
                None
            }
        }
        "FL" | "FD" => {
            if value.parse::<f64>().is_err() {
                Some(format!("VR {vr} requires a decimal number"))
            } else {
                None
            }
        }
        "DS" => {
            if value.parse::<f64>().is_err() {
                Some("VR DS requires a decimal string".to_string())
            } else {
                None
            }
        }
        "IS" => {
            if value.parse::<i64>().is_err() {
                Some("VR IS requires an integer string".to_string())
            } else {
                None
            }
        }
        "DA" => {
            if value.len() != 8 || value.chars().any(|c| !c.is_ascii_digit()) {
                Some("VR DA requires YYYYMMDD (8 digits)".to_owned())
            } else {
                None
            }
        }
        "TM" => {
            if value.chars().any(|c| !c.is_ascii_digit() && c != '.') {
                Some("VR TM requires digits and optional '.' (HHMMSS.FFFFFF)".to_owned())
            } else {
                None
            }
        }
        "UI" => {
            if value.chars().any(|c| c != '.' && !c.is_ascii_digit()) {
                Some("VR UI requires digits and '.' only".to_owned())
            } else {
                None
            }
        }
        _ => None,
    }
}

fn truncate_preview(value: &str, max_chars: usize) -> String {
    let mut iter = value.chars();
    let preview: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{preview}...")
    } else {
        preview
    }
}

// ---------------------------------------------------------------------------
// Edit / Add state
// ---------------------------------------------------------------------------

#[allow(dead_code)]
#[derive(Default)]
struct EditState {
    /// The tag being edited, as "(gggg,eeee)" hex string.
    tag_str: String,
    /// Selected VR index into PRIMITIVE_VRS.
    vr_idx: usize,
    /// Value text.
    value_str: String,
    /// Validation error message.
    error: Option<String>,
}

impl EditState {
    fn from_node(node: &AttrNode) -> Self {
        let (vr, value) = match &node.value {
            NodeValue::Primitive { vr, display, .. } => (vr.as_str(), display.as_str()),
            _ => ("LO", ""),
        };
        let vr_idx = PRIMITIVE_VRS.iter().position(|&v| v == vr).unwrap_or(0);
        Self {
            tag_str: format!("({:04X},{:04X})", node.tag.group(), node.tag.element()),
            vr_idx,
            value_str: value.to_owned(),
            error: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Pending operation (deferred to avoid borrowing issues)
// ---------------------------------------------------------------------------

#[allow(dead_code)]
enum PendingOp {
    Delete(dicom_core::Tag),
    Save,
    SaveAs,
}

// ---------------------------------------------------------------------------
// Attribute detail dialog state
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum ViewMode {
    Raw,
    Adapted,
}

struct AttributeDetailState {
    tag: Tag,
    keyword: String,
    vr: String,
    multiplicity: u32,
    /// Full, untruncated raw DICOM value string.
    raw_value: String,
    view_mode: ViewMode,
    // ---- Pixel data rendering ----
    /// Decoded texture for the currently displayed frame.
    pixel_texture: Option<egui::TextureHandle>,
    /// Total number of frames in the pixel data (0 = unknown, set after decode).
    pixel_frame_count: u32,
    /// Index of the frame currently shown (0-based).
    pixel_frame: u32,
    /// Auto-computed or last-used (window_center, window_width).
    pixel_window: (f64, f64),
    /// Error message from the last decode attempt.
    pixel_error: Option<String>,
    /// Whether a decode has been attempted for `pixel_frame`.
    pixel_decode_attempted: bool,
}

// ---------------------------------------------------------------------------
// Main dialog struct
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct AttributeEditorDialog {
    pub open: bool,
    /// Set when opened from a file path — enables save/edit.
    pub file: Option<DicomFileState>,
    /// Set when opened from the browser in read-only mode.
    view_tree: Option<Vec<AttrNode>>,
    /// Window title override used in read-only mode.
    view_title: Option<String>,
    /// When true: no edit panel, no add/delete, no save.
    read_only: bool,

    // Which node is selected
    selected_tag: Option<dicom_core::Tag>,

    // Edit panel state
    editing: Option<EditState>,
    adding: bool,

    // Unsaved-changes confirmation
    #[allow(dead_code)]
    confirm_close: bool,

    // Status / error banner
    status_msg: Option<(String, bool)>, // (message, is_error)

    // Search
    search_text: String,
    /// Indices into `collect_all_rows` of nodes matching the current query.
    search_matches: Vec<usize>,
    search_cursor: usize,
    /// Y scroll offset requested for the next `show_tree` repaint.
    search_scroll_to: Option<f32>,
    /// Cached RT-specific summary data; rebuilt once per file load.
    rt_cache: RtCache,

    // Attribute detail dialog (opened by double-clicking a row)
    detail_dialog: Option<AttributeDetailState>,
    renderer_registry: RendererRegistry,

    // Block selection (row 0 = header; row 1..n = body; col 0-4 = Tag/Keyword/VM/VR/Value)
    sel_anchor: Option<(usize, usize)>,
    sel_cursor: Option<(usize, usize)>,
    sel_drag_active: bool,
}


impl AttributeEditorDialog {
    pub fn open_file(&mut self, path: impl AsRef<std::path::Path>) {
        match DicomFileState::load(path) {
            Ok(state) => {
                self.file = Some(state);
                self.view_tree = None;
                self.view_title = None;
                self.read_only = false;
                self.open = true;
                self.selected_tag = None;
                self.editing = None;
                self.adding = false;
                self.status_msg = None;
                self.search_text = String::new();
                self.search_matches.clear();
                self.search_cursor = 0;
                self.search_scroll_to = None;
                self.rt_cache = RtCache::default();
                self.detail_dialog = None;
            }
            Err(e) => {
                self.status_msg = Some((format!("Failed to open: {e}"), true));
                self.open = true;
            }
        }
    }

    #[allow(dead_code)]
    fn set_status(&mut self, msg: impl Into<String>, is_error: bool) {
        self.status_msg = Some((msg.into(), is_error));
    }

    /// Open a file for read-only inline viewing (no editing, no save).
    #[allow(dead_code)]
    pub fn view_file(&mut self, path: impl AsRef<std::path::Path>) {
        self.open_file(path);
        self.read_only = true;
        self.editing = None;
        self.adding = false;
    }

    /// Load an already-parsed DICOM object for editing (no disk read).
    pub fn open_object(&mut self, path: std::path::PathBuf, obj: DefaultDicomObject) {
        let state = DicomFileState::from_object(path, obj);
        self.file = Some(state);
        self.view_tree = None;
        self.view_title = None;
        self.read_only = false;
        self.open = true;
        self.selected_tag = None;
        self.editing = None;
        self.adding = false;
        self.status_msg = None;
        self.search_text = String::new();
        self.search_matches.clear();
        self.search_cursor = 0;
        self.search_scroll_to = None;
        self.rt_cache = RtCache::default();
    }

    /// Load an already-parsed DICOM object for read-only viewing (no disk read).
    pub fn view_object(&mut self, obj: DefaultDicomObject) {
        self.open_object(std::path::PathBuf::new(), obj);
        self.read_only = true;
        self.editing = None;
        self.adding = false;
    }

    /// Display an in-memory DICOM dataset for read-only viewing (no file involved).
    #[allow(dead_code)]
    pub fn view_dataset(&mut self, obj: InMemDicomObject) {
        self.view_tree = Some(build_tree(&obj));
        self.file = None;
        self.view_title = None;
        self.read_only = true;
        self.open = true;
        self.selected_tag = None;
        self.editing = None;
        self.adding = false;
        self.status_msg = None;
        self.search_text = String::new();
        self.search_matches.clear();
        self.search_cursor = 0;
        self.search_scroll_to = None;
        self.rt_cache = RtCache::default();
    }

    /// Whether any content is loaded and available to display.
    pub fn has_content(&self) -> bool {
        self.file.is_some() || self.view_tree.is_some()
    }

    /// Render the attribute table directly into `ui` without any window chrome.
    /// Intended for use inside an embedded panel in the main window.
    pub fn show_inline(&mut self, ui: &mut egui::Ui) {
        // Status banner
        if let Some((msg, is_err)) = self.status_msg.clone() {
            let color = if is_err {
                Color32::from_rgb(200, 60, 60)
            } else {
                Color32::from_rgb(60, 160, 60)
            };
            let mut clear = false;
            ui.horizontal(|ui| {
                ui.label(RichText::new(&msg).color(color).small());
                if ui.small_button("✕").clicked() {
                    clear = true;
                }
            });
            if clear {
                self.status_msg = None;
            }
            ui.separator();
        }

        if !self.has_content() {
            ui.centered_and_justified(|ui| {
                ui.label(
                    RichText::new("Double-click an instance in the tree to view it here.")
                        .italics()
                        .color(Color32::GRAY),
                );
            });
            return;
        }

        // File name as a subtle sub-heading
        if let Some(f) = &self.file {
            ui.label(
                RichText::new(
                    f.path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .as_ref(),
                )
                .small()
                .color(Color32::from_gray(160)),
            );
            ui.separator();
        }

        self.show_search_bar(ui);
        if self.has_rt_content() {
            egui::Panel::bottom("rt_summary_inline")
                .resizable(true)
                .min_size(80.0)
                .default_size(220.0)
                .show_inside(ui, |ui| {
                    self.show_rt_panel(ui);
                });
        }
        self.show_tree(ui, ui.available_height());
        self.show_detail_dialog(ui.ctx());
    }

    #[allow(dead_code)]
    pub fn show(&mut self, ctx: &Context) {
        if !self.open {
            return;
        }

        let title = if self.read_only {
            self.view_title.clone().unwrap_or_else(|| "DICOM Attribute Viewer".to_owned())
        } else if let Some(f) = &self.file {
            let dirty = if f.dirty { " *" } else { "" };
            format!(
                "DICOM Attribute Editor – {}{}",
                f.path.file_name().unwrap_or_default().to_string_lossy(),
                dirty
            )
        } else {
            "DICOM Attribute Editor".to_owned()
        };

        let viewport_id = egui::ViewportId::from_hash_of("attribute_editor");
        let viewport_builder = egui::ViewportBuilder::default()
            .with_title(&title)
            .with_inner_size([900.0, 650.0])
            .with_min_inner_size([600.0, 400.0]);

        ctx.show_viewport_immediate(viewport_id, viewport_builder, |ctx, _class| {
            let os_close = ctx.input(|i| i.viewport().close_requested());

            // --- Unsaved changes close confirmation ---
            if self.confirm_close {
                if os_close {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                }
                let mut still_open = true;
                Window::new("Unsaved Changes")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                    .open(&mut still_open)
                    .show(ctx, |ui| {
                        ui.label("There are unsaved changes. Close anyway?");
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if ui.button("Close without saving").clicked() {
                                self.open = false;
                                self.confirm_close = false;
                                self.file = None;
                                self.view_tree = None;
                                self.read_only = false;
                                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                            }
                            if ui.button("Cancel").clicked() {
                                self.confirm_close = false;
                            }
                        });
                    });
                if !still_open {
                    self.confirm_close = false;
                }
                return;
            }

            // Handle OS close button (user clicks the window's X)
            if os_close {
                if self.file.as_ref().map(|f| f.dirty).unwrap_or(false) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    self.confirm_close = true;
                } else {
                    self.open = false;
                    self.file = None;
                    self.view_tree = None;
                    self.read_only = false;
                }
                return;
            }

            let mut close_requested = false;
            let mut pending: Option<PendingOp> = None;

            #[allow(deprecated)]
            egui::CentralPanel::default().show(ctx, |ui| {
                // ---- Menu bar ----
                egui::MenuBar::new().ui(ui, |ui| {
                    ui.menu_button("File", |ui| {
                        if !self.read_only {
                            let has_file = self.file.is_some();
                            if ui
                                .add_enabled(has_file, egui::Button::new("Save"))
                                .clicked()
                            {
                                pending = Some(PendingOp::Save);
                                ui.close();
                            }
                            if ui
                                .add_enabled(has_file, egui::Button::new("Save As…"))
                                .clicked()
                            {
                                pending = Some(PendingOp::SaveAs);
                                ui.close();
                            }
                            ui.separator();
                        }
                        if ui.button("Close").clicked() {
                            close_requested = true;
                            ui.close();
                        }
                    });
                });

                ui.separator();

                // ---- Status banner ----
                if let Some((msg, is_err)) = self.status_msg.clone() {
                    let color = if is_err {
                        Color32::from_rgb(200, 60, 60)
                    } else {
                        Color32::from_rgb(60, 160, 60)
                    };
                    let mut clear = false;
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&msg).color(color).small());
                        if ui.small_button("✕").clicked() {
                            clear = true;
                        }
                    });
                    if clear {
                        self.status_msg = None;
                    }
                    ui.separator();
                }

                let has_content = self.file.is_some() || self.view_tree.is_some();
                if !has_content {
                    ui.centered_and_justified(|ui| {
                        ui.label(
                            RichText::new("No file loaded.")
                                .italics()
                                .color(Color32::GRAY),
                        );
                    });
                    return;
                }

                // ---- Toolbar (edit mode only) ----
                if !self.read_only {
                    ui.horizontal(|ui| {
                        if ui.button("➕ Add Attribute").clicked() {
                            self.adding = true;
                            self.editing = Some(EditState {
                                tag_str: "(0010,0010)".to_owned(),
                                vr_idx: PRIMITIVE_VRS.iter().position(|&v| v == "LO").unwrap_or(0),
                                value_str: String::new(),
                                error: None,
                            });
                        }
                        let can_delete = self.selected_tag.is_some();
                        if ui
                            .add_enabled(can_delete, egui::Button::new("🗑 Delete Selected"))
                            .clicked()
                        {
                            if let Some(tag) = self.selected_tag {
                                pending = Some(PendingOp::Delete(tag));
                            }
                        }
                    });
                    ui.separator();
                } else {
                    ui.label(RichText::new("Read-only — opened from browser").small().color(Color32::GRAY));
                    ui.separator();
                }

                self.show_search_bar(ui);

                // ---- Edit panel as right side panel (only when active) ----
                if self.editing.is_some() {
                    egui::Panel::right("attr_edit_panel")
                        .resizable(false)
                        .exact_size(320.0)
                        .show_inside(ui, |ui| {
                            if let Some(op) = self.show_edit_panel(ui) {
                                pending = Some(op);
                            }
                        });
                }

                // ---- Attribute tree + RT summary ----
                if self.has_rt_content() {
                    egui::Panel::bottom("rt_summary_panel")
                        .resizable(true)
                        .min_height(80.0)
                        .default_height(220.0)
                        .show_inside(ui, |ui| {
                            self.show_rt_panel(ui);
                        });
                }
                self.show_tree(ui, ui.available_height());
            });

            // Detail dialog floats above the viewport
            self.show_detail_dialog(ctx);

            // Process deferred operations
            if let Some(op) = pending {
                match op {
                    PendingOp::Delete(tag) => {
                        if let Some(f) = &mut self.file {
                            f.delete_attribute(tag);
                            self.selected_tag = None;
                            self.editing = None;
                            self.set_status("Attribute deleted.", false);
                        }
                    }
                    PendingOp::Save => {
                        if let Some(f) = &mut self.file {
                            match f.save() {
                                Ok(()) => self.set_status("Saved.", false),
                                Err(e) => self.set_status(format!("Save failed: {e}"), true),
                            }
                        }
                    }
                    PendingOp::SaveAs => {
                        if let Some(path) = rfd::FileDialog::new()
                            .set_title("Save As")
                            .add_filter("DICOM", &["dcm", "DCM", "dicom"])
                            .add_filter("All files", &["*"])
                            .save_file()
                        {
                            if let Some(f) = &mut self.file {
                                match f.save_as(&path) {
                                    Ok(()) => self.set_status(
                                        format!("Saved to {}", path.display()),
                                        false,
                                    ),
                                    Err(e) => {
                                        self.set_status(format!("Save failed: {e}"), true)
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if close_requested {
                if self.file.as_ref().map(|f| f.dirty).unwrap_or(false) {
                    self.confirm_close = true;
                } else {
                    self.open = false;
                    self.file = None;
                    self.view_tree = None;
                    self.read_only = false;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        });
    }

    // -----------------------------------------------------------------------
    // Tree view
    // -----------------------------------------------------------------------

    fn show_tree(&mut self, ui: &mut egui::Ui, max_height: f32) {
        // Borrow either the file tree or the read-only view tree.
        // We clone the read-only tree snapshot to avoid borrow conflicts.
        let tree_snapshot: Option<Vec<AttrNode>> = if self.file.is_some() {
            None // handled inline below via &mut self.file
        } else {
            self.view_tree.clone()
        };

        let tree_ref: &[AttrNode] = if let Some(ref snap) = tree_snapshot {
            snap
        } else if let Some(ref file) = self.file {
            &file.tree
        } else {
            return;
        };

        {
            let mut toggle_row_idx: Option<usize> = None;
            let mut select_and_edit: Option<usize> = None;
            // (tag, keyword, vr, multiplicity, raw_value) captured on double-click
            let mut detail_request: Option<(Tag, String, String, u32, String)> = None;

                    let instance_sop_class_uid = prim_val(tree_ref, 0x0008, 0x0016);
                    let rows = collect_visible_rows(tree_ref, 0);
                    let row_count = rows.len();
                    let search_query = self.search_text.to_lowercase();

                    // Block-selection state for this frame
                    let prev_anchor = self.sel_anchor;
                    let prev_cursor = self.sel_cursor;
                    let prev_drag_active = self.sel_drag_active;
                    let mut new_anchor = prev_anchor;
                    let mut new_cursor = prev_cursor;
                    let mut new_drag_active = prev_drag_active;

                    if ui.ctx().input(|i| i.pointer.primary_released()) {
                        new_drag_active = false;
                    }

                    // Ctrl+C / Event::Copy — copy selected rectangle as TSV
                    let should_copy = ui.ctx().input_mut(|i| {
                        let via_event =
                            i.events.iter().any(|e| matches!(e, egui::Event::Copy));
                        if via_event {
                            i.events.retain(|e| !matches!(e, egui::Event::Copy));
                        }
                        via_event
                            || i.consume_key(egui::Modifiers::CTRL, egui::Key::C)
                    });
                    if should_copy {
                        if let (Some(a), Some(c)) = (prev_anchor, prev_cursor) {
                            ui.ctx().copy_text(copy_attr_selection(&rows, a, c));
                        }
                    }

                    // Cap the scroll area's visible width to the allocated panel width so
                    // its min_rect never exceeds what was given to us — prevents resizable
                    // parent panels from growing on every spinner repaint.
                    let scroll_width = ui.available_width();
                    let scroll_height = max_height;
                    let mut scroll_area = egui::ScrollArea::both()
                        .id_salt("attr_tree_scroll")
                        .min_scrolled_width(0.0)
                        .min_scrolled_height(scroll_height)
                        .max_height(scroll_height)
                        .auto_shrink([false, false]);
                    if let Some(y) = self.search_scroll_to.take() {
                        scroll_area = scroll_area.vertical_scroll_offset(y);
                    }
                    scroll_area.show(ui, |ui| {
                            // Constrain the inner ui to exactly the allocated width so the
                            // table's remainder column never inflates the scroll content rect.
                            ui.set_max_width(scroll_width);
                            TableBuilder::new(ui)
                                .id_salt("attr_tree_table")
                                .striped(true)
                                .resizable(true)
                                .vscroll(false) // outer ScrollArea drives scrolling
                                .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                                .column(Column::initial(160.0).at_least(120.0))  // Tag
                                .column(Column::initial(200.0).at_least(100.0))  // Keyword
                                .column(Column::initial(50.0).at_least(30.0))    // VM
                                .column(Column::initial(50.0).at_least(30.0))    // VR
                                .column(Column::remainder().at_least(80.0))      // Value
                                .header(22.0, |mut h: egui_extras::TableRow<'_, '_>| {
                                    let hdr_labels = ["Tag", "Keyword", "VM", "VR", "Value"];
                                    for (col_idx, label) in hdr_labels.iter().enumerate() {
                                        h.col(|ui| {
                                            let resp = ui.interact(
                                                ui.max_rect(),
                                                egui::Id::new("ah_hdr").with(col_idx),
                                                egui::Sense::click(),
                                            );
                                            if in_selection(prev_anchor, prev_cursor, 0, col_idx) {
                                                ui.painter().rect_filled(resp.rect, 0.0, SELECTION_BG);
                                            }
                                            handle_cell(
                                                &resp, ui, 0, col_idx,
                                                prev_drag_active, prev_anchor,
                                                &mut new_anchor, &mut new_cursor,
                                                &mut new_drag_active,
                                            );
                                            ui.strong(*label);
                                        });
                                    }
                                })
                                .body(|mut body: egui_extras::TableBody<'_>| {
                                    for (row_idx, (node, depth)) in rows.iter().enumerate() {
                                        let tag = node.tag;
                                        let _is_selected = self.selected_tag == Some(tag)
                                            && !matches!(node.value, NodeValue::SequenceItem { .. });
                                        let indent = *depth as f32 * 16.0;

                                        body.row(20.0, |mut row: egui_extras::TableRow<'_, '_>| {
                                            // Helper: register a transparent click sense over the
                                            // full cell rect so any column detects double-click.
                                            let mut row_double_clicked = false;
                                            let row_id = egui::Id::new("attr_row_dbl").with(row_idx);
                                            row.set_selected(_is_selected);

                                            let tag_str = format!(
                                                "({:04X},{:04X})",
                                                tag.group(),
                                                tag.element()
                                            );
                                            let val_for_search: Option<String> = match &node.value {
                                                NodeValue::Primitive { display, .. } => Some(display.clone()),
                                                _ => None,
                                            };
                                            let vm_str = match &node.value {
                                                NodeValue::Primitive { multiplicity, .. } => multiplicity.to_string(),
                                                NodeValue::Sequence { item_count, .. } => format!("{}", item_count),
                                                NodeValue::SequenceItem { index } => format!("Item {}", index + 1),
                                                NodeValue::Other { .. } => "—".to_owned(),
                                            };
                                            let vr_str = match &node.value {
                                                NodeValue::Primitive { vr, .. } => vr.clone(),
                                                NodeValue::Sequence { .. } | NodeValue::SequenceItem { .. } => "SQ".to_owned(),
                                                NodeValue::Other { vr } => vr.clone(),
                                            };
                                            let val_str = match &node.value {
                                                NodeValue::Primitive { vr, display, multiplicity } => {
                                                    if *multiplicity > 1 {
                                                        truncate_preview(display, VALUE_PREVIEW_MAX_CHARS)
                                                    } else if vr == "UI" {
                                                        if let Some(name) = crate::config::resolve_uid_label(display) {
                                                            format!("{display} ({name})")
                                                        } else {
                                                            display.clone()
                                                        }
                                                    } else {
                                                        display.clone()
                                                    }
                                                }
                                                NodeValue::Sequence { display, .. } => truncate_preview(display, VALUE_PREVIEW_MAX_CHARS),
                                                NodeValue::SequenceItem { .. } => String::new(),
                                                NodeValue::Other { .. } => "<binary>".to_owned(),
                                            };

                                            let row_coord = row_idx + 1;

                                            // Tag column
                                            row.col(|ui| {
                                                let resp = ui.interact(ui.max_rect(), row_id.with(0u8), egui::Sense::click());
                                                row_double_clicked |= resp.double_clicked();
                                                if resp.clicked() && !matches!(node.value, NodeValue::SequenceItem { .. }) {
                                                    select_and_edit = Some(row_idx);
                                                }
                                                resp.context_menu(|ui| row_context_menu(
                                                    ui, &tag_str, &node.keyword, &vm_str, &vr_str,
                                                    &val_str, val_for_search.as_deref(),
                                                    instance_sop_class_uid.as_deref(),
                                                    &rows, row_idx,
                                                ));
                                                if in_selection(prev_anchor, prev_cursor, row_coord, 0) {
                                                    ui.painter().rect_filled(resp.rect, 0.0, SELECTION_BG);
                                                }
                                                handle_cell(&resp, ui, row_coord, 0, prev_drag_active, prev_anchor,
                                                    &mut new_anchor, &mut new_cursor, &mut new_drag_active);
                                                ui.horizontal(|ui| {
                                                    ui.add_space(indent);
                                                    let has_children = !node.children.is_empty();
                                                    if has_children {
                                                        let arrow = if node.expanded { "▾" } else { "▸" };
                                                        if ui.small_button(arrow).clicked() {
                                                            toggle_row_idx = Some(row_idx);
                                                        }
                                                    } else {
                                                        ui.add_space(18.0);
                                                    }
                                                    highlighted_label(ui, &tag_str, &search_query);
                                                });
                                            });

                                            // Keyword column
                                            row.col(|ui| {
                                                let resp = ui.interact(ui.max_rect(), row_id.with(1u8), egui::Sense::click());
                                                row_double_clicked |= resp.double_clicked();
                                                if resp.clicked() && !matches!(node.value, NodeValue::SequenceItem { .. }) {
                                                    select_and_edit = Some(row_idx);
                                                }
                                                resp.context_menu(|ui| row_context_menu(
                                                    ui, &tag_str, &node.keyword, &vm_str, &vr_str,
                                                    &val_str, val_for_search.as_deref(),
                                                    instance_sop_class_uid.as_deref(),
                                                    &rows, row_idx,
                                                ));
                                                if in_selection(prev_anchor, prev_cursor, row_coord, 1) {
                                                    ui.painter().rect_filled(resp.rect, 0.0, SELECTION_BG);
                                                }
                                                handle_cell(&resp, ui, row_coord, 1, prev_drag_active, prev_anchor,
                                                    &mut new_anchor, &mut new_cursor, &mut new_drag_active);
                                                highlighted_label(ui, &node.keyword, &search_query);
                                            });

                                            // VM column
                                            row.col(|ui| {
                                                let resp = ui.interact(ui.max_rect(), row_id.with(2u8), egui::Sense::click());
                                                row_double_clicked |= resp.double_clicked();
                                                if resp.clicked() && !matches!(node.value, NodeValue::SequenceItem { .. }) {
                                                    select_and_edit = Some(row_idx);
                                                }
                                                resp.context_menu(|ui| row_context_menu(
                                                    ui, &tag_str, &node.keyword, &vm_str, &vr_str,
                                                    &val_str, val_for_search.as_deref(),
                                                    instance_sop_class_uid.as_deref(),
                                                    &rows, row_idx,
                                                ));
                                                if in_selection(prev_anchor, prev_cursor, row_coord, 2) {
                                                    ui.painter().rect_filled(resp.rect, 0.0, SELECTION_BG);
                                                }
                                                handle_cell(&resp, ui, row_coord, 2, prev_drag_active, prev_anchor,
                                                    &mut new_anchor, &mut new_cursor, &mut new_drag_active);
                                                highlighted_label(ui, &vm_str, &search_query);
                                            });

                                            // VR column
                                            row.col(|ui| {
                                                let resp = ui.interact(ui.max_rect(), row_id.with(3u8), egui::Sense::click());
                                                row_double_clicked |= resp.double_clicked();
                                                if resp.clicked() && !matches!(node.value, NodeValue::SequenceItem { .. }) {
                                                    select_and_edit = Some(row_idx);
                                                }
                                                resp.context_menu(|ui| row_context_menu(
                                                    ui, &tag_str, &node.keyword, &vm_str, &vr_str,
                                                    &val_str, val_for_search.as_deref(),
                                                    instance_sop_class_uid.as_deref(),
                                                    &rows, row_idx,
                                                ));
                                                if in_selection(prev_anchor, prev_cursor, row_coord, 3) {
                                                    ui.painter().rect_filled(resp.rect, 0.0, SELECTION_BG);
                                                }
                                                handle_cell(&resp, ui, row_coord, 3, prev_drag_active, prev_anchor,
                                                    &mut new_anchor, &mut new_cursor, &mut new_drag_active);
                                                highlighted_label(ui, &vr_str, &search_query);
                                            });

                                            // Value column
                                            row.col(|ui| {
                                                let resp = ui.interact(ui.max_rect(), row_id.with(4u8), egui::Sense::click());
                                                row_double_clicked |= resp.double_clicked();
                                                if resp.clicked() && !matches!(node.value, NodeValue::SequenceItem { .. }) {
                                                    select_and_edit = Some(row_idx);
                                                }
                                                resp.context_menu(|ui| row_context_menu(
                                                    ui, &tag_str, &node.keyword, &vm_str, &vr_str,
                                                    &val_str, val_for_search.as_deref(),
                                                    instance_sop_class_uid.as_deref(),
                                                    &rows, row_idx,
                                                ));
                                                if in_selection(prev_anchor, prev_cursor, row_coord, 4) {
                                                    ui.painter().rect_filled(resp.rect, 0.0, SELECTION_BG);
                                                }
                                                handle_cell(&resp, ui, row_coord, 4, prev_drag_active, prev_anchor,
                                                    &mut new_anchor, &mut new_cursor, &mut new_drag_active);
                                                highlighted_label(ui, &val_str, &search_query);
                                            });

                                            // Open detail dialog after all columns are rendered
                                            if row_double_clicked {
                                                match &node.value {
                                                    NodeValue::Primitive { vr, multiplicity, display } => {
                                                        detail_request = Some((
                                                            tag,
                                                            node.keyword.clone(),
                                                            vr.clone(),
                                                            *multiplicity,
                                                            display.clone(),
                                                        ));
                                                    }
                                                    NodeValue::Other { vr } => {
                                                        detail_request = Some((
                                                            tag,
                                                            node.keyword.clone(),
                                                            vr.clone(),
                                                            0,
                                                            String::new(),
                                                        ));
                                                    }
                                                    _ => {}
                                                }
                                            }
                                        });
                                    }
                                });
                        });
                    let _ = row_count; // suppress unused warning if rows is empty

                    // Write back block-selection state
                    self.sel_anchor = new_anchor;
                    self.sel_cursor = new_cursor;
                    self.sel_drag_active = new_drag_active;

                    // Apply toggle — mutate the right tree
                    if let Some(row_idx) = toggle_row_idx {
                        if let Some(ref mut file) = self.file {
                            toggle_expanded_by_visible_row(&mut file.tree, row_idx);
                        } else if let Some(ref mut vt) = self.view_tree {
                            toggle_expanded_by_visible_row(vt, row_idx);
                        }
                    }

                    // Apply selection — open edit panel only in edit mode
                    if let Some(row_idx) = select_and_edit {
                        let tree_for_sel: Vec<AttrNode> = if let Some(ref file) = self.file {
                            file.tree.clone()
                        } else if let Some(ref vt) = self.view_tree {
                            vt.clone()
                        } else {
                            vec![]
                        };
                        let rows2 = collect_visible_rows(&tree_for_sel, 0);
                        if let Some((node, _)) = rows2.get(row_idx) {
                            self.selected_tag = Some(node.tag);
                            if !self.read_only {
                                if matches!(node.value, NodeValue::Primitive { .. }) {
                                    self.adding = false;
                                    self.editing = Some(EditState::from_node(node));
                                } else {
                                    self.editing = None;
                                }
                            }
                        }
                    }

                    // Open detail dialog on double-click
                    if let Some((tag, keyword, vr, multiplicity, raw_value)) = detail_request {
                        let has_adapted = self.renderer_registry
                            .has_adapted_renderer(&tag, &keyword, &vr);
                        self.detail_dialog = Some(AttributeDetailState {
                            tag,
                            keyword,
                            vr,
                            multiplicity,
                            raw_value,
                            view_mode: if has_adapted {
                                ViewMode::Adapted
                            } else {
                                ViewMode::Raw
                            },
                            pixel_texture: None,
                            pixel_frame_count: 0,
                            pixel_frame: 0,
                            pixel_window: (0.0, 0.0),
                            pixel_error: None,
                            pixel_decode_attempted: false,
                        });
                    }
                }
    }

    // -----------------------------------------------------------------------
    // Attribute detail dialog
    // -----------------------------------------------------------------------

    fn show_detail_dialog(&mut self, ctx: &egui::Context) {
        // ---- Pixel data: lazy decode before any borrow of self.detail_dialog ----
        // Sequence: read self.detail_dialog (immutable) → read self.file → write self.detail_dialog.
        // Using three separate accesses keeps the borrow checker happy.
        let pixel_needs_decode = self.detail_dialog
            .as_ref()
            .map(|s| s.tag == Tag(0x7FE0, 0x0010) && !s.pixel_decode_attempted)
            .unwrap_or(false);

        if pixel_needs_decode {
            let frame = self.detail_dialog.as_ref().unwrap().pixel_frame;
            let result = if let Some(file) = &self.file {
                decode_pixel_frame_from_obj(&file.obj, frame, ctx)
            } else {
                Err("Pixel data rendering requires a loaded file.".to_owned())
            };
            if let Some(s) = self.detail_dialog.as_mut() {
                s.pixel_decode_attempted = true;
                match result {
                    Ok((tex, nframes, window)) => {
                        s.pixel_texture = Some(tex);
                        s.pixel_frame_count = nframes;
                        s.pixel_window = window;
                    }
                    Err(e) => s.pixel_error = Some(e),
                }
            }
        }

        // ---- Render dialog ----
        let Some(state) = &mut self.detail_dialog else { return; };
        let mut open = true;

        let is_pixel_data = state.tag == Tag(0x7FE0, 0x0010);
        let tag_str = format!("({:04X},{:04X})", state.tag.group(), state.tag.element());
        let title = format!("Attribute Detail – {}", tag_str);

        Window::new(title)
            .id(egui::Id::new("attr_detail_dialog"))
            .open(&mut open)
            .resizable(true)
            .default_width(520.0)
            .default_height(if is_pixel_data { 600.0 } else { 400.0 })
            .min_width(320.0)
            .min_height(200.0)
            .show(ctx, |ui| {
                // --- Metadata grid ---
                egui::Grid::new("attr_detail_meta")
                    .num_columns(2)
                    .spacing([16.0, 4.0])
                    .show(ui, |ui| {
                        ui.strong("Tag:");
                        ui.label(RichText::new(&tag_str).monospace());
                        ui.end_row();
                        ui.strong("Keyword:");
                        ui.label(state.keyword.clone());
                        ui.end_row();
                        ui.strong("VR:");
                        ui.label(RichText::new(state.vr.clone()).monospace());
                        ui.end_row();
                        ui.strong("VM:");
                        ui.label(state.multiplicity.to_string());
                        ui.end_row();
                    });

                ui.separator();

                // --- View mode toggle ---
                let has_adapted = self.renderer_registry
                    .has_adapted_renderer(&state.tag, &state.keyword, &state.vr);

                ui.horizontal(|ui| {
                    ui.selectable_value(&mut state.view_mode, ViewMode::Raw, "Raw");
                    ui.add_enabled_ui(has_adapted, |ui| {
                        ui.selectable_value(&mut state.view_mode, ViewMode::Adapted, "Adapted");
                    });
                });

                ui.separator();

                // --- Content area ---
                egui::ScrollArea::both()
                    .id_salt("attr_detail_scroll")
                    .show(ui, |ui| {
                        match state.view_mode {
                            ViewMode::Raw => {
                                if state.raw_value.is_empty() {
                                    ui.label(
                                        RichText::new("Binary data — not representable as text.")
                                            .italics()
                                            .color(Color32::GRAY),
                                    );
                                } else {
                                    let mut v = state.raw_value.clone();
                                    ui.add(
                                        egui::TextEdit::multiline(&mut v)
                                            .desired_width(f32::INFINITY)
                                            .font(egui::TextStyle::Monospace),
                                    );
                                }
                            }
                            ViewMode::Adapted => {
                                if is_pixel_data {
                                    // --- Frame navigation ---
                                    if state.pixel_frame_count > 1 {
                                        ui.horizontal(|ui| {
                                            let can_prev = state.pixel_frame > 0;
                                            let can_next =
                                                state.pixel_frame + 1 < state.pixel_frame_count;
                                            if ui
                                                .add_enabled(can_prev, egui::Button::new("◀"))
                                                .clicked()
                                            {
                                                state.pixel_frame -= 1;
                                                state.pixel_decode_attempted = false;
                                                state.pixel_texture = None;
                                            }
                                            ui.label(format!(
                                                "Frame {} / {}",
                                                state.pixel_frame + 1,
                                                state.pixel_frame_count,
                                            ));
                                            if ui
                                                .add_enabled(can_next, egui::Button::new("▶"))
                                                .clicked()
                                            {
                                                state.pixel_frame += 1;
                                                state.pixel_decode_attempted = false;
                                                state.pixel_texture = None;
                                            }
                                        });
                                        ui.separator();
                                    }

                                    // --- Image or status ---
                                    if let Some(err) = &state.pixel_error {
                                        ui.label(
                                            RichText::new(err)
                                                .color(Color32::from_rgb(200, 60, 60)),
                                        );
                                    } else if let Some(tex) = &state.pixel_texture {
                                        // Scale to available width, never upscale
                                        let tex_size = egui::vec2(
                                            tex.size()[0] as f32,
                                            tex.size()[1] as f32,
                                        );
                                        let scale =
                                            (ui.available_width() / tex_size.x).min(1.0);
                                        let display_size = tex_size * scale;
                                        let (rect, _) = ui.allocate_exact_size(
                                            display_size,
                                            egui::Sense::hover(),
                                        );
                                        ui.painter().image(
                                            tex.id(),
                                            rect,
                                            egui::Rect::from_min_max(
                                                egui::Pos2::ZERO,
                                                egui::Pos2::new(1.0, 1.0),
                                            ),
                                            Color32::WHITE,
                                        );
                                        ui.add_space(4.0);
                                        let (wc, ww) = state.pixel_window;
                                        ui.label(
                                            RichText::new(format!(
                                                "{}×{} px   W: {:.0}  L: {:.0}",
                                                tex.size()[0],
                                                tex.size()[1],
                                                ww,
                                                wc,
                                            ))
                                            .small()
                                            .color(Color32::GRAY),
                                        );
                                    } else {
                                        ui.horizontal(|ui| {
                                            ui.spinner();
                                            ui.label("Decoding pixel data…");
                                        });
                                    }
                                } else {
                                    // --- Normal renderer path ---
                                    let tag = state.tag;
                                    let keyword = state.keyword.clone();
                                    let vr = state.vr.clone();
                                    let raw_value = state.raw_value.clone();
                                    let multiplicity = state.multiplicity;
                                    if let Some(renderer) =
                                        self.renderer_registry.find(&tag, &keyword, &vr)
                                    {
                                        renderer.render(ui, &raw_value, multiplicity);
                                    }
                                }
                            }
                        }
                    });
            });

        if !open {
            self.detail_dialog = None;
        }
    }

    // -----------------------------------------------------------------------
    // Edit panel (right side)
    // -----------------------------------------------------------------------

    /// Returns a PendingOp if an operation should be applied.
    #[allow(dead_code)]
    fn show_edit_panel(&mut self, ui: &mut egui::Ui) -> Option<PendingOp> {
        let Some(edit) = &mut self.editing else {
            return None;
        };
        let result: Option<PendingOp> = None;

        let heading = if self.adding {
            "Add Attribute"
        } else {
            "Edit Attribute"
        };
        ui.heading(heading);
        ui.separator();

        // Tag field (editable only when adding)
        ui.label("Tag (gggg,eeee):");
        if self.adding {
            ui.text_edit_singleline(&mut edit.tag_str);
        } else {
            ui.label(RichText::new(&edit.tag_str).monospace());
        }
        ui.add_space(4.0);

        // VR selector
        ui.label("VR:");
        egui::ComboBox::from_id_salt("edit_vr_combo")
            .selected_text(PRIMITIVE_VRS[edit.vr_idx])
            .show_ui(ui, |ui| {
                for (i, &vr) in PRIMITIVE_VRS.iter().enumerate() {
                    ui.selectable_value(&mut edit.vr_idx, i, vr);
                }
            });
        ui.add_space(4.0);

        // Value field
        ui.label("Value:");
        let vr = PRIMITIVE_VRS[edit.vr_idx];
        let resp = ui.add(
            egui::TextEdit::multiline(&mut edit.value_str)
                .desired_width(f32::INFINITY)
                .desired_rows(6),
        );
        if resp.changed() {
            edit.error = validate_vr(vr, &edit.value_str);
        }

        // Validation error
        if let Some(err) = &edit.error {
            ui.label(RichText::new(err).color(Color32::from_rgb(200, 60, 60)).small());
        }

        ui.add_space(8.0);

        // Buttons — extract what we need before borrowing ui in closure
        let has_error = edit.error.is_some();
        let tag_str = edit.tag_str.clone();
        let vr_str = vr.to_owned();
        let value_str = edit.value_str.clone();
        let adding = self.adding;

        let mut apply_clicked = false;
        let mut cancel_clicked = false;
        let mut parse_error: Option<String> = None;

        ui.horizontal(|ui| {
            let apply_label = if adding { "Add" } else { "Apply" };
            if ui
                .add_enabled(!has_error, egui::Button::new(apply_label))
                .clicked()
            {
                apply_clicked = true;
            }
            if ui.button("Cancel").clicked() {
                cancel_clicked = true;
            }
        });

        if apply_clicked {
            match parse_tag(&tag_str) {
                Err(e) => {
                    parse_error = Some(e);
                }
                Ok(tag) => {
                    let vr_val = vr_str.parse::<dicom_core::VR>().unwrap_or(dicom_core::VR::UN);
                    if let Some(f) = &mut self.file {
                        match f.set_attribute(tag, vr_val, &value_str) {
                            Ok(()) => {
                                self.selected_tag = Some(tag);
                                self.editing = None;
                                self.adding = false;
                                self.set_status("Attribute saved.", false);
                            }
                            Err(e) => self.set_status(format!("Error: {e}"), true),
                        }
                    }
                }
            }
            if let Some(e) = parse_error {
                if let Some(edit) = &mut self.editing {
                    edit.error = Some(e);
                }
            }
        }

        if cancel_clicked {
            self.editing = None;
            self.adding = false;
        }

        result
    }

    // -----------------------------------------------------------------------
    // RT-specific summary panels
    // -----------------------------------------------------------------------

    /// Ensure the RT cache is built and return true if this file has RT content.
    fn has_rt_content(&mut self) -> bool {
        if matches!(self.rt_cache, RtCache::NotComputed) {
            self.rt_cache = self.build_rt_cache();
        }
        !matches!(self.rt_cache, RtCache::NotRt | RtCache::NotComputed)
    }

    /// Parse the loaded tree once and cache typed summary rows.
    fn build_rt_cache(&self) -> RtCache {
        let tree: &[AttrNode] = if let Some(ref f) = self.file {
            &f.tree
        } else if let Some(ref vt) = self.view_tree {
            vt
        } else {
            return RtCache::NotRt;
        };
        let sop_class = prim_val(tree, 0x0008, 0x0016).unwrap_or_default();
        let modality  = prim_val(tree, 0x0008, 0x0060).unwrap_or_default();
        let is_rtstruct = sop_class.starts_with("1.2.840.10008.5.1.2.3.2")
            || modality.eq_ignore_ascii_case("RTSTRUCT");
        let is_rtplan = sop_class.starts_with("1.2.840.10008.5.1.2.5")
            || modality.eq_ignore_ascii_case("RTPLAN");
        if is_rtstruct {
            RtCache::RtStruct(build_rtstruct_rows(tree))
        } else if is_rtplan {
            RtCache::RtPlan(build_rtplan_rows(tree))
        } else {
            RtCache::NotRt
        }
    }

    fn show_rt_panel(&mut self, ui: &mut egui::Ui) {
        match &self.rt_cache {
            RtCache::NotRt | RtCache::NotComputed => {}
            RtCache::RtStruct(rows) => {
                egui::CollapsingHeader::new("RT Structure Set — ROI Overview")
                    .default_open(true)
                    .show(ui, |ui| self.show_rtstruct_table(ui, rows));
            }
            RtCache::RtPlan(beams) => {
                egui::CollapsingHeader::new("RT Plan — Beam Overview")
                    .default_open(true)
                    .show(ui, |ui| self.show_rtplan_table(ui, beams));
            }
        }
    }

    fn show_rtstruct_table(&self, ui: &mut egui::Ui, rows: &[RoiRow]) {
        if rows.is_empty() {
            ui.label(RichText::new("No ROI data found.").color(Color32::GRAY).small());
            return;
        }

        egui::ScrollArea::both().id_salt("rtstruct_scroll").show(ui, |ui| {
            TableBuilder::new(ui)
                .id_salt("rtstruct_table")
                .striped(true)
                .resizable(true)
                .vscroll(false)
                .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                .column(Column::initial(35.0).at_least(30.0))   // #
                .column(Column::initial(120.0).at_least(60.0))  // Name
                .column(Column::initial(70.0).at_least(40.0))   // Volume
                .column(Column::initial(100.0).at_least(60.0))  // Gen Algo
                .column(Column::initial(80.0).at_least(50.0))   // Color
                .column(Column::initial(50.0).at_least(30.0))   // Pixel Planes
                .column(Column::initial(55.0).at_least(30.0))   // # Contours
                .column(Column::initial(100.0).at_least(60.0))  // Geom Type
                .column(Column::initial(80.0).at_least(50.0))   // Interp. Type
                .column(Column::initial(100.0).at_least(60.0))  // Seg Cat
                .column(Column::initial(100.0).at_least(60.0))  // ROI ID Code
                .column(Column::initial(100.0).at_least(60.0))  // Ther. Role Cat
                .column(Column::remainder().at_least(60.0))     // Ther. Role Type
                .header(22.0, |mut h| {
                    h.col(|ui| { ui.strong("#"); });
                    h.col(|ui| { ui.strong("Name"); });
                    h.col(|ui| { ui.strong("Volume (cc)"); });
                    h.col(|ui| { ui.strong("Gen. Algo"); });
                    h.col(|ui| { ui.strong("Color (R/G/B)"); });
                    h.col(|ui| { ui.strong("Pixel Planes"); });
                    h.col(|ui| { ui.strong("# Contours"); });
                    h.col(|ui| { ui.strong("Geom. Types"); });
                    h.col(|ui| { ui.strong("Interpreted Type"); });
                    h.col(|ui| { ui.strong("Seg. Category"); });
                    h.col(|ui| { ui.strong("ROI ID Code"); });
                    h.col(|ui| { ui.strong("Ther. Role Cat."); });
                    h.col(|ui| { ui.strong("Ther. Role Type"); });
                })
                .body(|mut body| {
                    for row in rows {
                        body.row(20.0, |mut r| {
                            r.col(|ui| { ui.label(RichText::new(row.roi_number.to_string()).small()); });
                            r.col(|ui| { ui.label(RichText::new(&row.name).small()); });
                            r.col(|ui| { ui.label(RichText::new(&row.volume).small()); });
                            r.col(|ui| { ui.label(RichText::new(&row.gen_algo).small()); });
                            // Color swatch + text
                            r.col(|ui| {
                                let parts: Vec<u8> = row.color.split('/')
                                    .filter_map(|s| s.trim().parse::<u8>().ok())
                                    .collect();
                                if parts.len() == 3 {
                                    let c = Color32::from_rgb(parts[0], parts[1], parts[2]);
                                    let (rect, _) = ui.allocate_exact_size(
                                        egui::vec2(12.0, 12.0),
                                        egui::Sense::hover(),
                                    );
                                    ui.painter().rect_filled(rect, 2.0, c);
                                    ui.label(RichText::new(&row.color).small());
                                } else {
                                    ui.label(RichText::new(&row.color).small());
                                }
                            });
                            r.col(|ui| {
                                let s = if row.has_pixel_planes { "Yes" } else { "" };
                                ui.label(RichText::new(s).small());
                            });
                            r.col(|ui| {
                                let s = if row.num_contours > 0 { row.num_contours.to_string() } else { String::new() };
                                ui.label(RichText::new(s).small());
                            });
                            r.col(|ui| { ui.label(RichText::new(&row.geom_types).small()); });
                            r.col(|ui| { ui.label(RichText::new(&row.interpreted_type).small()); });
                            r.col(|ui| { ui.label(RichText::new(&row.segment_cat).small()); });
                            r.col(|ui| { ui.label(RichText::new(&row.roi_id_code).small()); });
                            r.col(|ui| { ui.label(RichText::new(&row.therapeutic_role_cat).small()); });
                            r.col(|ui| { ui.label(RichText::new(&row.therapeutic_role_type).small()); });
                        });
                    }
                });
        });
    }

    fn show_rtplan_table(&self, ui: &mut egui::Ui, beams: &[BeamRow]) {
        if beams.is_empty() {
            ui.label(RichText::new("No beams found.").color(Color32::GRAY).small());
            return;
        }

        egui::ScrollArea::both().id_salt("rtplan_scroll").show(ui, |ui| {
            TableBuilder::new(ui)
                .id_salt("rtplan_table")
                .striped(true)
                .resizable(true)
                .vscroll(false)
                .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                .column(Column::initial(40.0).at_least(30.0))   // #
                .column(Column::initial(120.0).at_least(60.0))  // Name
                .column(Column::initial(150.0).at_least(80.0))  // Delivery Type
                .column(Column::initial(130.0).at_least(80.0))  // Machine
                .column(Column::initial(80.0).at_least(50.0))   // Type
                .column(Column::initial(80.0).at_least(50.0))   // Gantry start
                .column(Column::initial(80.0).at_least(50.0))   // Gantry stop
                .column(Column::initial(80.0).at_least(50.0))   // PSA
                .column(Column::remainder().at_least(120.0))    // Isocenter
                .header(22.0, |mut h| {
                    h.col(|ui| { ui.strong("#"); });
                    h.col(|ui| { ui.strong("Beam Name"); });
                    h.col(|ui| { ui.strong("Delivery Type"); });
                    h.col(|ui| { ui.strong("Machine"); });
                    h.col(|ui| { ui.strong("Beam Type"); });
                    h.col(|ui| { ui.strong("Gantry Start°"); });
                    h.col(|ui| { ui.strong("Gantry Stop°"); });
                    h.col(|ui| { ui.strong("PSA°"); });
                    h.col(|ui| { ui.strong("Isocenter (x/y/z mm)"); });
                })
                .body(|mut body| {
                    for b in beams {
                        body.row(20.0, |mut r| {
                            r.col(|ui| { ui.label(RichText::new(&b.beam_number).small()); });
                            r.col(|ui| { ui.label(RichText::new(&b.beam_name).small()); });
                            r.col(|ui| { ui.label(RichText::new(&b.treatment_delivery_type).small()); });
                            r.col(|ui| { ui.label(RichText::new(&b.machine_name).small()); });
                            r.col(|ui| { ui.label(RichText::new(&b.beam_type).small()); });
                            r.col(|ui| { ui.label(RichText::new(&b.gantry_start).small()); });
                            r.col(|ui| { ui.label(RichText::new(&b.gantry_stop).small()); });
                            r.col(|ui| { ui.label(RichText::new(&b.patient_support_angle).small()); });
                            r.col(|ui| { ui.label(RichText::new(&b.isocenter).small()); });
                        });
                    }
                });
        });
    }

    // -----------------------------------------------------------------------
    // Search
    // -----------------------------------------------------------------------

    /// Recompute `search_matches` from the current query over all tree rows
    /// (ignoring expansion state). Navigates to the first match automatically.
    fn rebuild_search(&mut self) {
        if self.search_text.is_empty() {
            self.search_matches.clear();
            self.search_cursor = 0;
            return;
        }
        let query = self.search_text.to_lowercase();
        let matches: Vec<usize> = {
            let tree_ref: &[AttrNode] = if let Some(ref f) = self.file {
                &f.tree
            } else if let Some(ref vt) = self.view_tree {
                vt
            } else {
                self.search_matches.clear();
                self.search_cursor = 0;
                return;
            };
            collect_all_rows(tree_ref, 0)
                .iter()
                .enumerate()
                .filter(|(_, (node, _))| node_matches_query(node, &query))
                .map(|(i, _)| i)
                .collect()
        };
        self.search_matches = matches;
        self.search_cursor = 0;
        if !self.search_matches.is_empty() {
            self.apply_current_match();
        } else {
            self.selected_tag = None;
        }
    }

    fn navigate_search(&mut self, delta: i32) {
        if self.search_matches.is_empty() {
            return;
        }
        let len = self.search_matches.len();
        self.search_cursor =
            ((self.search_cursor as i64 + delta as i64).rem_euclid(len as i64)) as usize;
        self.apply_current_match();
    }

    /// Expand ancestors of the current search match, select its tag, and
    /// schedule a scroll to bring it into view.
    fn apply_current_match(&mut self) {
        let Some(&flat_idx) = self.search_matches.get(self.search_cursor) else {
            return;
        };
        // Expand ancestors so the match becomes visible.
        if let Some(ref mut f) = self.file {
            let mut idx = 0;
            expand_path_to_flat_idx(&mut f.tree, flat_idx, &mut idx);
        } else if let Some(ref mut vt) = self.view_tree {
            let mut idx = 0;
            expand_path_to_flat_idx(vt, flat_idx, &mut idx);
        }
        // Read back tree to get tag and visible-row position.
        let tag_opt: Option<dicom_core::Tag>;
        let vis_row_opt: Option<usize>;
        {
            let tree_ref: &[AttrNode] = if let Some(ref f) = self.file {
                &f.tree
            } else if let Some(ref vt) = self.view_tree {
                vt
            } else {
                return;
            };
            let all_rows = collect_all_rows(tree_ref, 0);
            tag_opt = all_rows.get(flat_idx).map(|(n, _)| n.tag);
            vis_row_opt = vis_row_for_flat_idx(tree_ref, flat_idx);
        }
        if let Some(tag) = tag_opt {
            self.selected_tag = Some(tag);
        }
        if let Some(vis_row) = vis_row_opt {
            // Header = 22 px, rows = 20 px each. Centre the match vertically.
            let y = (22.0 + vis_row as f32 * 20.0 - 150.0).max(0.0);
            self.search_scroll_to = Some(y);
        }
    }

    fn show_search_bar(&mut self, ui: &mut egui::Ui) {
        let (f3_next, f3_prev, ctrl_f) = ui.input(|i| (
            i.key_pressed(egui::Key::F3) && !i.modifiers.shift,
            i.key_pressed(egui::Key::F3) && i.modifiers.shift,
            i.key_pressed(egui::Key::F) && i.modifiers.command,
        ));
        let search_id = egui::Id::new("attr_search_edit");
        if ctrl_f {
            ui.ctx().memory_mut(|m| m.request_focus(search_id));
        }
        // Snapshot immutable state before closure borrows search_text.
        let has_matches = !self.search_matches.is_empty();
        let match_count = self.search_matches.len();
        let cursor = self.search_cursor;
        let search_empty = self.search_text.is_empty();
        let mut text_changed = false;
        let mut nav_next = false;
        let mut nav_prev = false;
        ui.horizontal(|ui| {
            let resp = ui.add(
                egui::TextEdit::singleline(&mut self.search_text)
                    .id(search_id)
                    .hint_text("🔍 Search… (Ctrl+F / F3)")
                    .desired_width(200.0),
            );
            if resp.changed() {
                text_changed = true;
            }
            if resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                nav_next = true;
            }
            if ui
                .add_enabled(has_matches, egui::Button::new("◀"))
                .on_hover_text("Previous match (Shift+F3)")
                .clicked()
            {
                nav_prev = true;
            }
            if ui
                .add_enabled(has_matches, egui::Button::new("▶"))
                .on_hover_text("Next match (F3 / Enter)")
                .clicked()
            {
                nav_next = true;
            }
            if !search_empty {
                if has_matches {
                    ui.label(
                        RichText::new(format!("{} / {}", cursor + 1, match_count)).small(),
                    );
                } else {
                    ui.label(
                        RichText::new("No matches")
                            .color(Color32::from_rgb(200, 60, 60))
                            .small(),
                    );
                }
            }
        });
        if text_changed {
            self.rebuild_search();
        } else if nav_next || f3_next {
            self.navigate_search(1);
        } else if nav_prev || f3_prev {
            self.navigate_search(-1);
        }
    }
}

// ---------------------------------------------------------------------------
// Pixel data decode helper (free function — needs no &self)
// ---------------------------------------------------------------------------

/// Decode a single frame from a DICOM object and upload it as an egui texture.
///
/// Returns `(texture, total_frames, (window_center, window_width))`.
fn decode_pixel_frame_from_obj(
    obj: &DefaultDicomObject,
    frame: u32,
    ctx: &egui::Context,
) -> Result<(egui::TextureHandle, u32, (f64, f64)), String> {
    use dicom_pixeldata::PixelDecoder as _;

    let slope = obj
        .element_opt(Tag(0x0028, 0x1053))
        .ok()
        .flatten()
        .and_then(|e| e.to_float64().ok())
        .unwrap_or(1.0);
    let intercept = obj
        .element_opt(Tag(0x0028, 0x1052))
        .ok()
        .flatten()
        .and_then(|e| e.to_float64().ok())
        .unwrap_or(0.0);

    let decoded = obj
        .decode_pixel_data()
        .map_err(|e| format!("Could not decode pixel data: {e}"))?;

    let nframes   = decoded.number_of_frames();
    let rows      = decoded.rows();
    let cols      = decoded.columns();
    let bits      = decoded.bits_allocated();
    let repr      = decoded.pixel_representation() as u16;
    let photometric = decoded.photometric_interpretation().to_string();
    let invert    = photometric.contains("MONOCHROME1");

    let frame_idx = frame.min(nframes.saturating_sub(1));
    let raw = decoded
        .frame_data(frame_idx)
        .map_err(|e| format!("Frame {frame_idx} decode error: {e}"))?
        .to_vec();

    let raw_frame = if photometric.contains("RGB") || photometric.contains("YBR") {
        let rgba: Vec<u8> = if bits == 8 {
            raw.chunks(3)
                .flat_map(|px| {
                    if photometric.contains("YBR") && px.len() >= 3 {
                        let y  = px[0] as f32;
                        let cb = px[1] as f32 - 128.0;
                        let cr = px[2] as f32 - 128.0;
                        let r = (y + 1.402 * cr).clamp(0.0, 255.0) as u8;
                        let g = (y - 0.344_136 * cb - 0.714_136 * cr).clamp(0.0, 255.0) as u8;
                        let b = (y + 1.772 * cb).clamp(0.0, 255.0) as u8;
                        [r, g, b, 255u8]
                    } else if px.len() >= 3 {
                        [px[0], px[1], px[2], 255u8]
                    } else {
                        [0, 0, 0, 255u8]
                    }
                })
                .collect()
        } else {
            vec![128u8; (rows * cols * 4) as usize]
        };
        RawFrame::Rgb { rgba, rows, cols }
    } else {
        RawFrame::Gray {
            bytes: raw,
            rows,
            cols,
            bits_allocated: bits,
            pixel_repr: repr,
            rescale_slope: slope,
            rescale_intercept: intercept,
            invert,
            image_position: None,
        }
    };

    let window = obj
        .element_opt(Tag(0x0028, 0x1050)).ok().flatten()
        .and_then(|e| e.to_float64().ok())
        .zip(
            obj.element_opt(Tag(0x0028, 0x1051)).ok().flatten()
               .and_then(|e| e.to_float64().ok())
        )
        .filter(|&(_, ww)| ww > 0.0)
        .unwrap_or_else(|| compute_auto_window(&raw_frame));

    let color_image = frame_to_color_image(&raw_frame, window.0, window.1);
    let tex = ctx.load_texture(
        format!("pixel_detail_{frame_idx}"),
        color_image,
        egui::TextureOptions::LINEAR,
    );
    Ok((tex, nframes, window))
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Collect all currently visible rows (respecting `expanded`) with depth.
fn collect_visible_rows(nodes: &[AttrNode], depth: usize) -> Vec<(&AttrNode, usize)> {
    let mut rows = Vec::new();
    for node in nodes {
        rows.push((node, depth));
        if node.expanded && !node.children.is_empty() {
            rows.extend(collect_visible_rows(&node.children, depth + 1));
        }
    }
    rows
}

/// Toggle expanded state by visible row index in the flattened tree.
fn toggle_expanded_by_visible_row(nodes: &mut Vec<AttrNode>, target_row: usize) {
    fn visit(nodes: &mut [AttrNode], target_row: usize, idx: &mut usize) -> bool {
        for node in nodes {
            let this_row = *idx;
            *idx += 1;

            if this_row == target_row {
                if !node.children.is_empty() {
                    node.expanded = !node.expanded;
                }
                return true;
            }

            if node.expanded && !node.children.is_empty()
                && visit(&mut node.children, target_row, idx) {
                    return true;
                }
        }
        false
    }

    let mut idx = 0usize;
    let _ = visit(nodes.as_mut_slice(), target_row, &mut idx);
}

#[allow(clippy::too_many_arguments)]
fn row_context_menu(
    ui: &mut egui::Ui,
    tag_str: &str,
    keyword: &str,
    vm_str: &str,
    vr_str: &str,
    val_str: &str,
    val_for_search: Option<&str>,
    instance_sop_class_uid: Option<&str>,
    rows: &[(&AttrNode, usize)],
    row_idx: usize,
) {
    ui.add_enabled_ui(val_for_search.is_some(), |ui| {
        if ui.button("Copy Value").clicked() {
            ui.ctx().copy_text(val_for_search.unwrap_or("").to_owned());
            ui.close();
        }
    });

    ui.menu_button("Copy Special", |ui| {
        if ui.button("Entire Attribute").clicked() {
            ui.ctx().copy_text(format!(
                "{}\t{}\t{}\t{}\t{}", tag_str, keyword, vm_str, vr_str, val_str
            ));
            ui.close();
        }
        if ui.button("Attribute Tag").clicked() {
            ui.ctx().copy_text(tag_str.to_owned());
            ui.close();
        }
        if ui.button("Sequence Tag Path").clicked() {
            ui.ctx().copy_text(compute_sequence_tag_path(rows, row_idx));
            ui.close();
        }
    });

    ui.separator();

    if let Some(uid) = instance_sop_class_uid {
        let url = crate::dicomhelper::sop_class_lookup::sop_class_part3_url(uid)
            .unwrap_or_else(|| {
                "https://dicom.nema.org/medical/dicom/current/output/chtml/part06/chapter_a.html"
                    .to_owned()
            });
        if ui.button("Lookup SOP Class").clicked() {
            ui.ctx().open_url(egui::OpenUrl::new_tab(url));
            ui.close();
        }
        ui.separator();
    }

    ui.menu_button("Search", |ui| {
        if ui.button("Search Standard for Attribute").clicked() {
            ui.ctx().open_url(egui::OpenUrl::new_tab(
                format!("https://dicom.nema.org/search/?q=%22{}%22", tag_str)
            ));
            ui.close();
        }
        ui.add_enabled_ui(val_for_search.is_some(), |ui| {
            if ui.button("Search Standard for Value").clicked() {
                if let Some(val) = val_for_search {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(
                        format!("https://dicom.nema.org/search/?q=%22{}%22", val)
                    ));
                }
                ui.close();
            }
        });
    });
}

fn compute_sequence_tag_path(rows: &[(&AttrNode, usize)], target_row: usize) -> String {
    let (target_node, target_depth) = rows[target_row];

    let mut path: Vec<String> = Vec::new();
    if !matches!(target_node.value, NodeValue::SequenceItem { .. }) {
        path.push(format!(
            "({:04X},{:04X})",
            target_node.tag.group(),
            target_node.tag.element()
        ));
    }

    let mut seek_depth = target_depth;
    for i in (0..target_row).rev() {
        let (node, depth) = rows[i];
        if depth < seek_depth {
            seek_depth = depth;
            if !matches!(node.value, NodeValue::SequenceItem { .. }) {
                path.push(format!(
                    "({:04X},{:04X})",
                    node.tag.group(),
                    node.tag.element()
                ));
            }
            if depth == 0 {
                break;
            }
        }
    }

    path.reverse();
    path.join("->")
}

/// Parse "(GGGG,EEEE)" hex tag string.
#[allow(dead_code)]
fn parse_tag(s: &str) -> Result<dicom_core::Tag, String> {
    let s = s.trim().trim_start_matches('(').trim_end_matches(')');
    let parts: Vec<&str> = s.split(',').collect();
    if parts.len() != 2 {
        return Err("Tag must be (GGGG,EEEE)".to_owned());
    }
    let group = u16::from_str_radix(parts[0].trim(), 16)
        .map_err(|_| "Invalid group hex".to_owned())?;
    let element = u16::from_str_radix(parts[1].trim(), 16)
        .map_err(|_| "Invalid element hex".to_owned())?;
    Ok(dicom_core::Tag(group, element))
}

// ---------------------------------------------------------------------------
// Search helpers
// ---------------------------------------------------------------------------

/// Render a small monospace label, highlighting case-insensitive occurrences
/// of `query` in `text`. Falls back to a plain label when `query` is empty,
/// doesn't match, or lowercasing changes byte length (non-ASCII text).
fn highlighted_label(ui: &mut egui::Ui, text: &str, query: &str) {
    let lower = text.to_lowercase();
    let can_highlight = !query.is_empty()
        && lower.len() == text.len()
        && lower.contains(query);
    if !can_highlight {
        ui.label(RichText::new(text).small().monospace());
        return;
    }

    let style = ui.style();
    // Match `RichText::new(...).small().monospace()` used elsewhere in the table:
    // in egui 0.34 the trailing `.monospace()` overrides the text_style to
    // `Monospace`, so the effective size is `TextStyle::Monospace`, not `Small`.
    let font_id = egui::TextStyle::Monospace.resolve(style);
    let text_color = style.visuals.text_color();
    let highlight_bg = if style.visuals.dark_mode {
        Color32::from_rgb(150, 120, 30)
    } else {
        Color32::from_rgb(255, 230, 100)
    };

    let normal_fmt = egui::text::TextFormat {
        font_id: font_id.clone(),
        color: text_color,
        ..Default::default()
    };
    let highlight_fmt = egui::text::TextFormat {
        font_id: font_id.clone(),
        color: Color32::BLACK,
        background: highlight_bg,
        ..Default::default()
    };

    let mut job = egui::text::LayoutJob::default();
    let mut cursor = 0;
    let qlen = query.len();
    while let Some(pos) = lower[cursor..].find(query) {
        let m_start = cursor + pos;
        let m_end = m_start + qlen;
        if m_start > cursor {
            job.append(&text[cursor..m_start], 0.0, normal_fmt.clone());
        }
        job.append(&text[m_start..m_end], 0.0, highlight_fmt.clone());
        cursor = m_end;
    }
    if cursor < text.len() {
        job.append(&text[cursor..], 0.0, normal_fmt.clone());
    }

    ui.label(job);
}

/// Collect all rows in the tree regardless of `expanded` state.
fn collect_all_rows(nodes: &[AttrNode], depth: usize) -> Vec<(&AttrNode, usize)> {
    let mut rows = Vec::new();
    for node in nodes {
        rows.push((node, depth));
        if !node.children.is_empty() {
            rows.extend(collect_all_rows(&node.children, depth + 1));
        }
    }
    rows
}

/// Walk the tree and expand all ancestors of the node at `target_flat_idx`
/// (index in `collect_all_rows`). Returns `true` when the target is found.
fn expand_path_to_flat_idx(nodes: &mut [AttrNode], target: usize, idx: &mut usize) -> bool {
    for node in nodes.iter_mut() {
        let this = *idx;
        *idx += 1;
        if this == target {
            return true;
        }
        if !node.children.is_empty()
            && expand_path_to_flat_idx(&mut node.children, target, idx)
        {
            node.expanded = true;
            return true;
        }
    }
    false
}

/// After ancestors are expanded, find which visible row corresponds to
/// `flat_target` (index in `collect_all_rows`).
fn vis_row_for_flat_idx(nodes: &[AttrNode], flat_target: usize) -> Option<usize> {
    let mut flat = 0usize;
    let mut vis = 0usize;
    vis_row_inner(nodes, flat_target, &mut flat, &mut vis)
}

fn vis_row_inner(
    nodes: &[AttrNode],
    flat_target: usize,
    flat: &mut usize,
    vis: &mut usize,
) -> Option<usize> {
    for node in nodes {
        let this_flat = *flat;
        *flat += 1;
        *vis += 1;
        if this_flat == flat_target {
            return Some(*vis - 1);
        }
        if !node.children.is_empty() {
            if node.expanded {
                if let Some(r) = vis_row_inner(&node.children, flat_target, flat, vis) {
                    return Some(r);
                }
            } else {
                count_all_flat(&node.children, flat);
            }
        }
    }
    None
}

/// Advance `counter` by the total number of nodes under `nodes` (all depths).
fn count_all_flat(nodes: &[AttrNode], counter: &mut usize) {
    for node in nodes {
        *counter += 1;
        if !node.children.is_empty() {
            count_all_flat(&node.children, counter);
        }
    }
}

// ---------------------------------------------------------------------------
// RT cache + data structs
// ---------------------------------------------------------------------------

#[derive(Default)]
enum RtCache {
    /// Not yet computed for the current file.
    #[default]
    NotComputed,
    /// The file is not an RT Structure Set or RT Plan.
    NotRt,
    RtStruct(Vec<RoiRow>),
    RtPlan(Vec<BeamRow>),
}


#[derive(Default)]
struct RoiRow {
    roi_number:           u32,
    name:                 String,
    volume:               String,
    gen_algo:             String,
    // from Contour seq
    color:                String,
    has_pixel_planes:     bool,
    num_contours:         usize,
    geom_types:           String,
    // from Observations seq
    interpreted_type:     String,
    segment_cat:          String,
    roi_id_code:          String,
    therapeutic_role_cat: String,
    therapeutic_role_type:String,
}

#[derive(Default)]
struct BeamRow {
    beam_number:          String,
    beam_name:            String,
    treatment_delivery_type: String,
    machine_name:         String,
    beam_type:            String,
    gantry_start:         String,
    gantry_stop:          String,
    patient_support_angle:String,
    isocenter:            String,
}

// ---------------------------------------------------------------------------
// Low-level tree-navigation helpers used by RT panels
// ---------------------------------------------------------------------------

/// Extract the display value of a Primitive node with the given (group, element).
fn prim_val(nodes: &[AttrNode], group: u16, element: u16) -> Option<String> {
    let tag = dicom_core::Tag(group, element);
    nodes.iter().find_map(|n| {
        if n.tag == tag {
            if let NodeValue::Primitive { display, .. } = &n.value {
                return Some(display.clone());
            }
        }
        None
    })
}

/// Borrow the SequenceItem nodes of a Sequence without cloning their children.
/// Returns a slice of SequenceItem AttrNodes; the actual item attributes are in
/// `item_node.children`.
fn seq_item_refs(nodes: &[AttrNode], group: u16, element: u16) -> &[AttrNode] {
    let tag = dicom_core::Tag(group, element);
    nodes
        .iter()
        .find(|n| n.tag == tag && matches!(n.value, NodeValue::Sequence { .. }))
        .map(|n| n.children.as_slice())
        .unwrap_or(&[])
}

/// Build per-ROI summary rows from an RT Structure Set tree (runs once at load).
fn build_rtstruct_rows(tree: &[AttrNode]) -> Vec<RoiRow> {
    let mut rois: std::collections::BTreeMap<u32, RoiRow> = std::collections::BTreeMap::new();

    // (3006,0020) Structure Set ROI Sequence
    for item_node in seq_item_refs(tree, 0x3006, 0x0020) {
        let attrs = &item_node.children;
        let num = prim_val(attrs, 0x3006, 0x0022)
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(0);
        let entry = rois.entry(num).or_default();
        entry.roi_number = num;
        entry.name        = prim_val(attrs, 0x3006, 0x0026).unwrap_or_default();
        entry.volume      = prim_val(attrs, 0x3006, 0x002c).unwrap_or_default();
        entry.gen_algo    = prim_val(attrs, 0x3006, 0x0036).unwrap_or_default();
    }

    // (3006,0039) ROI Contour Sequence
    for item_node in seq_item_refs(tree, 0x3006, 0x0039) {
        let attrs = &item_node.children;
        let num = prim_val(attrs, 0x3006, 0x0084)
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(0);
        let entry = rois.entry(num).or_default();
        entry.roi_number = num;
        entry.color = prim_val(attrs, 0x3006, 0x002a)
            .map(|s| s.trim().replace('\\', "/"))
            .unwrap_or_default();
        // (3006,0040) Contour Sequence — iterate by reference to avoid cloning geometry
        let contour_nodes = seq_item_refs(attrs, 0x3006, 0x0040);
        entry.num_contours = contour_nodes.len();
        entry.has_pixel_planes = contour_nodes.iter().any(|ci| {
            !seq_item_refs(&ci.children, 0x3006, 0x0016).is_empty()
        });
        let mut geom_types: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        for ci in contour_nodes {
            if let Some(gt) = prim_val(&ci.children, 0x3006, 0x0042) {
                geom_types.insert(gt);
            }
        }
        entry.geom_types = geom_types.into_iter().collect::<Vec<_>>().join(", ");
    }

    // (3006,0080) RT ROI Observations Sequence
    for item_node in seq_item_refs(tree, 0x3006, 0x0080) {
        let attrs = &item_node.children;
        let num = prim_val(attrs, 0x3006, 0x0084)
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(0);
        let entry = rois.entry(num).or_default();
        entry.roi_number = num;
        entry.interpreted_type = prim_val(attrs, 0x3006, 0x00a4).unwrap_or_default();
        // (0062,0009) Segment Identification Sequence
        entry.segment_cat = seq_item_refs(attrs, 0x0062, 0x0009)
            .first()
            .and_then(|si| prim_val(&si.children, 0x0062, 0x000f))
            .unwrap_or_default();
        // (3006,00A8) Therapeutic Role Category Code Sequence
        entry.therapeutic_role_cat = seq_item_refs(attrs, 0x3006, 0x00a8)
            .first()
            .and_then(|si| {
                prim_val(&si.children, 0x0008, 0x0104)
                    .or_else(|| prim_val(&si.children, 0x0008, 0x0100))
            })
            .unwrap_or_default();
        // (3006,00AA) Therapeutic Role Type Code Sequence
        entry.therapeutic_role_type = seq_item_refs(attrs, 0x3006, 0x00aa)
            .first()
            .and_then(|si| {
                prim_val(&si.children, 0x0008, 0x0104)
                    .or_else(|| prim_val(&si.children, 0x0008, 0x0100))
            })
            .unwrap_or_default();
        entry.roi_id_code = prim_val(attrs, 0x3006, 0x0085).unwrap_or_default();
    }

    rois.into_values().collect()
}

/// Build per-beam summary rows from an RT Plan tree (runs once at load).
#[allow(clippy::field_reassign_with_default)]
fn build_rtplan_rows(tree: &[AttrNode]) -> Vec<BeamRow> {
    let mut beams: Vec<BeamRow> = Vec::new();
    for item_node in seq_item_refs(tree, 0x300a, 0x00b0) {
        let attrs = &item_node.children;
        let mut b = BeamRow::default();
        b.beam_number       = prim_val(attrs, 0x300a, 0x00c0).unwrap_or_default();
        b.beam_name         = prim_val(attrs, 0x300a, 0x00c2).unwrap_or_default();
        b.treatment_delivery_type = prim_val(attrs, 0x300a, 0x00ce).unwrap_or_default();
        b.machine_name      = prim_val(attrs, 0x300a, 0x00b2).unwrap_or_default();
        b.beam_type         = prim_val(attrs, 0x300a, 0x00c4).unwrap_or_default();
        let cp_nodes = seq_item_refs(attrs, 0x300a, 0x0111);
        if let Some(first_cp) = cp_nodes.first() {
            let cp = &first_cp.children;
            b.gantry_start          = prim_val(cp, 0x300a, 0x011e).unwrap_or_default();
            b.patient_support_angle = prim_val(cp, 0x300a, 0x0122).unwrap_or_default();
            b.isocenter = prim_val(cp, 0x300a, 0x012c)
                .map(|s| s.replace('\\', " / "))
                .unwrap_or_default();
        }
        if cp_nodes.len() > 1 {
            if let Some(last_cp) = cp_nodes.last() {
                b.gantry_stop = prim_val(&last_cp.children, 0x300a, 0x011e).unwrap_or_default();
            }
        }
        beams.push(b);
    }
    beams.sort_by(|a, b| {
        a.beam_number.trim().parse::<i64>().unwrap_or(i64::MAX)
            .cmp(&b.beam_number.trim().parse::<i64>().unwrap_or(i64::MAX))
    });
    beams
}

/// Returns `true` if any searchable text in `node` contains `query`
/// (lower-case, caller must lower-case the query string).
fn node_matches_query(node: &AttrNode, query: &str) -> bool {
    let tag_str = format!("({:04x},{:04x})", node.tag.group(), node.tag.element());
    if tag_str.contains(query) {
        return true;
    }
    if node.keyword.to_lowercase().contains(query) {
        return true;
    }
    match &node.value {
        NodeValue::Primitive { vr, display, .. } => {
            if vr.to_lowercase().contains(query) {
                return true;
            }
            if display.to_lowercase().contains(query) {
                return true;
            }
            if vr == "UI" {
                if let Some(name) = crate::config::resolve_uid_manufacturer(display) {
                    if name.to_lowercase().contains(query) {
                        return true;
                    }
                }
            }
        }
        NodeValue::Sequence { .. } => {}
        NodeValue::SequenceItem { index } => {
            if format!("item {}", index + 1).contains(query) {
                return true;
            }
        }
        NodeValue::Other { vr } => {
            if vr.to_lowercase().contains(query) {
                return true;
            }
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Block-selection copy
// ---------------------------------------------------------------------------

/// Build a TSV string for the selected rectangle of the attribute table.
/// Row 0 is the header ("Tag", "Keyword", "VM", "VR", "Value").
/// Rows 1..n map to `rows[row-1]`.
fn copy_attr_selection(
    rows: &[(&AttrNode, usize)],
    anchor: (usize, usize),
    cursor: (usize, usize),
) -> String {
    const HEADERS: [&str; 5] = ["Tag", "Keyword", "VM", "VR", "Value"];

    let min_r = anchor.0.min(cursor.0);
    let max_r = anchor.0.max(cursor.0);
    let min_c = anchor.1.min(cursor.1);
    let max_c = anchor.1.max(cursor.1);

    let mut out = String::new();
    for r in min_r..=max_r {
        for c in min_c..=max_c {
            if c > min_c {
                out.push('\t');
            }
            if r == 0 {
                out.push_str(HEADERS.get(c).copied().unwrap_or(""));
            } else if let Some((node, _)) = rows.get(r - 1) {
                let cell = match c {
                    0 => format!(
                        "({:04X},{:04X})",
                        node.tag.group(),
                        node.tag.element()
                    ),
                    1 => node.keyword.clone(),
                    2 => match &node.value {
                        NodeValue::Primitive { multiplicity, .. } => {
                            multiplicity.to_string()
                        }
                        NodeValue::Sequence { item_count, .. } => {
                            item_count.to_string()
                        }
                        NodeValue::SequenceItem { index } => {
                            format!("Item {}", index + 1)
                        }
                        NodeValue::Other { .. } => "—".to_owned(),
                    },
                    3 => match &node.value {
                        NodeValue::Primitive { vr, .. } => vr.clone(),
                        NodeValue::Sequence { .. }
                        | NodeValue::SequenceItem { .. } => "SQ".to_owned(),
                        NodeValue::Other { vr } => vr.clone(),
                    },
                    4 => match &node.value {
                        NodeValue::Primitive { display, .. } => {
                            truncate_preview(display, VALUE_PREVIEW_MAX_CHARS)
                        }
                        NodeValue::Sequence { display, .. } => {
                            truncate_preview(display, VALUE_PREVIEW_MAX_CHARS)
                        }
                        NodeValue::SequenceItem { .. } => String::new(),
                        NodeValue::Other { .. } => "<binary>".to_owned(),
                    },
                    _ => String::new(),
                };
                out.push_str(&cell);
            }
        }
        out.push('\n');
    }
    out
}
