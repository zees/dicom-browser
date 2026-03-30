use egui::{Color32, Context, RichText, Window};
use egui_extras::{Column, TableBuilder};

use crate::backend::Instance;
use crate::dicom_file::{AttrNode, DicomFileState, NodeValue};

// ---------------------------------------------------------------------------
// VR list for "add attribute" dropdown (primitive VRs only for now)
// ---------------------------------------------------------------------------

const PRIMITIVE_VRS: &[&str] = &[
    "AE", "AS", "AT", "CS", "DA", "DS", "DT", "FL", "FD",
    "IS", "LO", "LT", "OB", "OD", "OF", "OL", "OW", "PN",
    "SH", "SL", "SS", "ST", "SV", "TM", "UC", "UI", "UL",
    "UN", "UR", "US", "UT", "UV",
];

const VALUE_PREVIEW_MAX_CHARS: usize = 30;

// VRs whose values must match specific formats for validation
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
                Some(format!("VR DS requires a decimal string"))
            } else {
                None
            }
        }
        "IS" => {
            if value.parse::<i64>().is_err() {
                Some(format!("VR IS requires an integer string"))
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

enum PendingOp {
    Delete(dicom_core::Tag),
    Save,
    SaveAs,
}

// ---------------------------------------------------------------------------
// Main dialog struct
// ---------------------------------------------------------------------------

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
    confirm_close: bool,

    // Status / error banner
    status_msg: Option<(String, bool)>, // (message, is_error)
}

impl Default for AttributeEditorDialog {
    fn default() -> Self {
        Self {
            open: false,
            file: None,
            view_tree: None,
            view_title: None,
            read_only: false,
            selected_tag: None,
            editing: None,
            adding: false,
            confirm_close: false,
            status_msg: None,
        }
    }
}

impl AttributeEditorDialog {
    /// Open in read-only mode from the browser (no file backing, no editing).
    pub fn open_for_instance(&mut self, instance: &Instance, title: impl Into<String>) {
        use crate::dicom_file::NodeValue;
        let nodes: Vec<AttrNode> = instance.attributes.iter().filter_map(|a| {
            // Parse tag string "(gggg,eeee)"
            let tag = parse_tag(&a.tag).ok()?;
            Some(AttrNode {
                tag,
                keyword: a.name.clone(),
                value: NodeValue::Primitive {
                    vr: String::new(), // VR not stored in the browser model
                    multiplicity: 1,
                    display: a.value.clone(),
                },
                children: vec![],
                expanded: false,
            })
        }).collect();

        self.file = None;
        self.view_tree = Some(nodes);
        self.view_title = Some(title.into());
        self.read_only = true;
        self.open = true;
        self.selected_tag = None;
        self.editing = None;
        self.adding = false;
        self.status_msg = None;
    }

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
            }
            Err(e) => {
                self.status_msg = Some((format!("Failed to open: {e}"), true));
                self.open = true;
            }
        }
    }

    fn set_status(&mut self, msg: impl Into<String>, is_error: bool) {
        self.status_msg = Some((msg.into(), is_error));
    }

    pub fn show(&mut self, ctx: &Context) {
        if !self.open {
            return;
        }

        // --- Unsaved changes close confirmation ---
        if self.confirm_close {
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

        let mut close_requested = false;
        let mut pending: Option<PendingOp> = None;

        let mut window_open = true;
        Window::new(&title)
            .open(&mut window_open)
            .resizable(true)
            .default_size([900.0, 650.0])
            .min_size([600.0, 400.0])
            .show(ctx, |ui| {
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

                // ---- Attribute tree fills remaining space ----
                self.show_tree(ui);
            });

        if !window_open {
            close_requested = true;
        }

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
            }
        }
    }

    // -----------------------------------------------------------------------
    // Tree view
    // -----------------------------------------------------------------------

    fn show_tree(&mut self, ui: &mut egui::Ui) {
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

                    let rows = collect_visible_rows(tree_ref, 0);
                    let row_count = rows.len();

                    egui::ScrollArea::both()
                        .id_salt("attr_tree_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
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
                                    h.col(|ui| { ui.strong("Tag"); });
                                    h.col(|ui| { ui.strong("Keyword"); });
                                    h.col(|ui| { ui.strong("VM"); });
                                    h.col(|ui| { ui.strong("VR"); });
                                    h.col(|ui| { ui.strong("Value"); });
                                })
                                .body(|mut body: egui_extras::TableBody<'_>| {
                                    for (row_idx, (node, depth)) in rows.iter().enumerate() {
                                        let tag = node.tag;
                                        let is_selected = self.selected_tag == Some(tag)
                                            && !matches!(node.value, NodeValue::SequenceItem { .. });
                                        let indent = *depth as f32 * 16.0;

                                        body.row(20.0, |mut row: egui_extras::TableRow<'_, '_>| {
                                            // Tag column
                                            row.col(|ui| {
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
                                                    let tag_str = format!(
                                                        "({:04X},{:04X})",
                                                        tag.group(),
                                                        tag.element()
                                                    );
                                                    let tag_label = RichText::new(&tag_str)
                                                        .monospace()
                                                        .small()
                                                        .color(Color32::from_rgb(0x88, 0x78, 0x00));
                                                    if ui
                                                        .add(egui::Button::selectable(is_selected, tag_label))
                                                        .clicked()
                                                    {
                                                        if !matches!(node.value, NodeValue::SequenceItem { .. }) {
                                                            select_and_edit = Some(row_idx);
                                                        }
                                                    }
                                                });
                                            });

                                            // Keyword column
                                            row.col(|ui| { ui.label(&node.keyword); });

                                            // VM column
                                            let vm_str = match &node.value {
                                                NodeValue::Primitive { multiplicity, .. } => multiplicity.to_string(),
                                                NodeValue::Sequence { item_count } => format!("{} item(s)", item_count),
                                                NodeValue::SequenceItem { index } => format!("Item {}", index + 1),
                                                NodeValue::Other { .. } => "—".to_owned(),
                                            };
                                            row.col(|ui| {
                                                ui.label(RichText::new(&vm_str).small());
                                            });

                                            // VR column
                                            let vr_str = match &node.value {
                                                NodeValue::Primitive { vr, .. } => vr.clone(),
                                                NodeValue::Sequence { .. } | NodeValue::SequenceItem { .. } => "SQ".to_owned(),
                                                NodeValue::Other { vr } => vr.clone(),
                                            };
                                            row.col(|ui| {
                                                ui.label(RichText::new(&vr_str).small());
                                            });

                                            // Value column
                                            let val_str = match &node.value {
                                                NodeValue::Primitive { display, multiplicity, .. } => {
                                                    if *multiplicity > 1 {
                                                        truncate_preview(display, VALUE_PREVIEW_MAX_CHARS)
                                                    } else {
                                                        display.clone()
                                                    }
                                                }
                                                NodeValue::Sequence { .. } | NodeValue::SequenceItem { .. } => String::new(),
                                                NodeValue::Other { .. } => "<binary>".to_owned(),
                                            };
                                            row.col(|ui| {
                                                ui.label(RichText::new(&val_str).small());
                                            });
                                        });
                                    }
                                });
                        });
                    let _ = row_count; // suppress unused warning if rows is empty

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
                }
    }

    // -----------------------------------------------------------------------
    // Edit panel (right side)
    // -----------------------------------------------------------------------

    /// Returns a PendingOp if an operation should be applied.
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

            if node.expanded && !node.children.is_empty() {
                if visit(&mut node.children, target_row, idx) {
                    return true;
                }
            }
        }
        false
    }

    let mut idx = 0usize;
    let _ = visit(nodes.as_mut_slice(), target_row, &mut idx);
}

/// Parse "(GGGG,EEEE)" hex tag string.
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
