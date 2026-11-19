use super::AttributeEditorDialog;
use super::detail_dialog::{AttributeDetailState, ViewMode};
use super::edit::{EditAction, edit_menu, modified_color, touched_paths};
use super::helpers::{
    SELECTED_TEXT_COLOR, VALUE_PREVIEW_MAX_CHARS, collect_visible_rows, copy_attr_selection,
    enclosing_item_attrs, highlighted_label, prim_val, row_context_menu,
    toggle_expanded_by_visible_row, truncate_preview, vr_hover,
};
use crate::dicomhelper::dicom_edit::AttrPath;
use crate::dicomhelper::dicom_file::{AttrNode, NodeValue};
use crate::ui::attribute_renderers::RenderContext;
use crate::ui::table_selection::{SELECTION_BG, handle_cell, in_selection};
use dicom_core::Tag;
use egui_extras::{Column, TableBuilder};

const TAG_SPECIFIC_CHARACTER_SET: Tag = Tag(0x0008, 0x0005);

/// Height of every tree row.
const ROW_HEIGHT: f32 = 20.0;

/// Rows the table actually laid out this frame. A row outside the view is
/// culled and its response rect is `Rect::NOTHING` (`min = +inf, max = -inf`):
/// centring on that gives a NaN scroll offset, which egui can never clamp
/// back and eframe persists to `app.ron` — the tree then stays blank for good.
#[derive(Default)]
pub(super) struct LaidOutRows {
    /// The first laid-out row: index and rect.
    first: Option<(usize, egui::Rect)>,
    /// Distance between two consecutive laid-out rows.
    pitch: Option<f32>,
}

impl LaidOutRows {
    pub(super) fn note(&mut self, idx: usize, rect: egui::Rect) {
        if !rect.is_finite() {
            return;
        }
        match self.first {
            None => self.first = Some((idx, rect)),
            Some((first, first_rect)) if self.pitch.is_none() && idx > first => {
                self.pitch = Some((rect.min.y - first_rect.min.y) / (idx - first) as f32);
            }
            _ => {}
        }
    }
}

/// Where visible row `idx` is: its own rect when it was laid out, else one
/// row pitch per row away from a row that was. `None` when nothing was laid
/// out, so a scroll is never asked for a non-finite rect.
pub(super) fn row_scroll_target(
    idx: usize,
    own: Option<egui::Rect>,
    laid_out: &LaidOutRows,
    fallback_pitch: f32,
) -> Option<egui::Rect> {
    if let Some(rect) = own.filter(|r| r.is_finite()) {
        return Some(rect);
    }
    let (first, first_rect) = laid_out.first?;
    let pitch = laid_out.pitch.unwrap_or(fallback_pitch);
    let dy = (idx as f32 - first as f32) * pitch;
    Some(first_rect.translate(egui::vec2(0.0, dy))).filter(|r| r.is_finite())
}

impl AttributeEditorDialog {
    pub(super) fn show_tree(&mut self, ui: &mut egui::Ui, max_height: f32) {
        let tree_snapshot: Option<Vec<AttrNode>> = if self.file.is_some() {
            None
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

        // Edit mode (plan-55): the context menu's edit entries, the tint of
        // rows with pending edits, and double-click opening the edit panel.
        let edit_mode = self.edit.mode && !self.edit.saving;
        let touched = self
            .file
            .as_ref()
            .map(|f| touched_paths(f.pending_ops()))
            .unwrap_or_default();
        let mut edit_action: Option<EditAction> = None;

        {
            let mut toggle_row_idx: Option<usize> = None;
            let mut select_and_edit: Option<usize> = None;
            #[allow(clippy::type_complexity)]
            let mut detail_request: Option<(
                Tag,
                String,
                String,
                u32,
                String,
                RenderContext,
                AttrPath,
            )> = None;

            let instance_sop_class_uid = prim_val(tree_ref, 0x0008, 0x0016);
            let rows = collect_visible_rows(tree_ref, 0);
            let row_count = rows.len();
            let search_query = self.search_text.to_lowercase();

            let prev_anchor = self.sel_anchor;
            let prev_cursor = self.sel_cursor;
            let prev_drag_active = self.sel_drag_active;
            let mut new_anchor = prev_anchor;
            let mut new_cursor = prev_cursor;
            let mut new_drag_active = prev_drag_active;

            if ui.ctx().input(|i| i.pointer.primary_released()) {
                new_drag_active = false;
            }

            // Ctrl+C copies the cell selection — but never when a text field owns
            // the keyboard. The search bar and the detail dialog are drawn after the
            // tree, so swallowing `Event::Copy` here would leave their own selection
            // uncopyable and silently put the table selection on the clipboard
            // instead. Short-circuit: when a text edit has focus we must not even
            // look at the events, or we'd strip the event out from under it.
            // A hex grid clicked last owns Ctrl+C for its byte selection.
            let should_copy = !ui.ctx().text_edit_focused()
                && !crate::ui::hex_grid::grid_has_focus(ui.ctx())
                && ui.ctx().input_mut(|i| {
                    let via_event = i.events.iter().any(|e| matches!(e, egui::Event::Copy));
                    if via_event {
                        i.events.retain(|e| !matches!(e, egui::Event::Copy));
                    }
                    via_event || i.consume_key(egui::Modifiers::CTRL, egui::Key::C)
                });
            if should_copy && let (Some(a), Some(c)) = (prev_anchor, prev_cursor) {
                ui.ctx().copy_text(copy_attr_selection(&rows, a, c));
            }

            let tc = crate::ui::text_colors::resolved();

            let scroll_width = ui.available_width();
            let scroll_height = max_height;
            let scroll_area = egui::ScrollArea::both()
                .id_salt("attr_tree_scroll")
                .min_scrolled_width(0.0)
                .min_scrolled_height(scroll_height)
                .max_height(scroll_height)
                .auto_shrink([false, false]);
            // Scroll to the row's laid-out rect rather than a computed offset:
            // a row's pitch is its height plus the item spacing. The table's
            // own `scroll_to_row` can't be used — with `vscroll(false)` its
            // inner scroll area swallows the scroll target. A row the table
            // culled (outside the view) has no rect, so its place is derived
            // from one that was laid out (see `row_scroll_target`).
            let scroll_row = self.scroll_to_row.take();
            let mut scroll_rect: Option<egui::Rect> = None;
            let mut laid_out = LaidOutRows::default();
            let scroll_out = scroll_area.show(ui, |ui| {
                ui.set_max_width(scroll_width);
                TableBuilder::new(ui)
                    .id_salt("attr_tree_table")
                    .striped(true)
                    .resizable(true)
                    .vscroll(false)
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                    .column(Column::initial(160.0).at_least(120.0))
                    .column(Column::initial(200.0).at_least(100.0))
                    .column(Column::initial(50.0).at_least(30.0))
                    .column(Column::initial(50.0).at_least(30.0))
                    .column(Column::remainder().at_least(80.0))
                    .header(22.0, |mut h: egui_extras::TableRow<'_, '_>| {
                        let hdr_labels = ["Tag", "Keyword", "VM", "VR", "Value"];
                        for (col_idx, label) in hdr_labels.iter().enumerate() {
                            h.col(|ui| {
                                let resp = ui.interact(
                                    ui.max_rect(),
                                    egui::Id::unique("ah_hdr").with(col_idx),
                                    egui::Sense::click(),
                                );
                                let sel = in_selection(prev_anchor, prev_cursor, 0, col_idx);
                                if sel {
                                    ui.painter().rect_filled(resp.rect, 0.0, SELECTION_BG);
                                }
                                handle_cell(
                                    &resp,
                                    ui,
                                    0,
                                    col_idx,
                                    prev_drag_active,
                                    prev_anchor,
                                    &mut new_anchor,
                                    &mut new_cursor,
                                    &mut new_drag_active,
                                );
                                let mut label_rt = egui::RichText::new(*label).strong();
                                if sel {
                                    label_rt = label_rt.color(SELECTED_TEXT_COLOR);
                                }
                                ui.label(label_rt);
                            });
                        }
                    })
                    .body(|mut body: egui_extras::TableBody<'_>| {
                        for (row_idx, (node, depth)) in rows.iter().enumerate() {
                            let tag = node.tag;
                            let _is_selected = self.selected_tag == Some(tag)
                                && !matches!(
                                    node.value,
                                    NodeValue::SequenceItem { .. } | NodeValue::Embedded { .. }
                                );
                            let indent = *depth as f32 * 16.0;

                            body.row(ROW_HEIGHT, |mut row: egui_extras::TableRow<'_, '_>| {
                                let mut row_double_clicked = false;
                                let row_id = egui::Id::unique("attr_row_dbl").with(row_idx);
                                row.set_selected(_is_selected);

                                let tag_str = if matches!(node.value, NodeValue::Embedded { .. }) {
                                    // Embedded-document nodes have no DICOM tag; the
                                    // Keyword and Value columns carry the key/value.
                                    String::new()
                                } else {
                                    format!("({:04X},{:04X})", tag.group(), tag.element())
                                };
                                let val_for_search: Option<&str> = match &node.value {
                                    NodeValue::Primitive { display, .. } => Some(display.as_str()),
                                    _ => None,
                                };
                                let vm_str = match &node.value {
                                    NodeValue::Primitive { multiplicity, .. } => {
                                        multiplicity.to_string()
                                    }
                                    NodeValue::Sequence { item_count, .. } => {
                                        format!("{}", item_count)
                                    }
                                    NodeValue::SequenceItem { index } => {
                                        format!("Item {}", index + 1)
                                    }
                                    NodeValue::Other { .. } => "—".to_owned(),
                                    NodeValue::Embedded { .. } => "—".to_owned(),
                                };
                                let vr_str = match &node.value {
                                    NodeValue::Primitive { vr, .. } => vr.clone(),
                                    NodeValue::Sequence { .. } | NodeValue::SequenceItem { .. } => {
                                        "SQ".to_owned()
                                    }
                                    NodeValue::Other { vr } => vr.clone(),
                                    NodeValue::Embedded { format, .. } => {
                                        format.label().to_owned()
                                    }
                                };
                                let val_str = match &node.value {
                                    NodeValue::Primitive {
                                        vr,
                                        display,
                                        multiplicity,
                                    } => {
                                        if tag == TAG_SPECIFIC_CHARACTER_SET {
                                            truncate_preview(
                                                &crate::dicomhelper::character_set::format_specific_character_set(display),
                                                VALUE_PREVIEW_MAX_CHARS,
                                            )
                                        } else if *multiplicity > 1 || !node.children.is_empty() {
                                            truncate_preview(display, VALUE_PREVIEW_MAX_CHARS)
                                        } else if vr == "UI" {
                                            if let Some(name) =
                                                crate::config::resolve_uid_label(display)
                                            {
                                                format!("{display} ({name})")
                                            } else {
                                                display.clone()
                                            }
                                        } else {
                                            display.clone()
                                        }
                                    }
                                    NodeValue::Sequence { display, .. } => {
                                        truncate_preview(display, VALUE_PREVIEW_MAX_CHARS)
                                    }
                                    NodeValue::SequenceItem { .. } => String::new(),
                                    NodeValue::Other { .. } => "<binary>".to_owned(),
                                    NodeValue::Embedded { value, .. } => {
                                        truncate_preview(value, VALUE_PREVIEW_MAX_CHARS)
                                    }
                                };

                                let val_color = if !matches!(node.value, NodeValue::Embedded { .. })
                                    && touched.contains(&node.path)
                                {
                                    Some(modified_color())
                                } else {
                                    match &node.value {
                                        NodeValue::Primitive { vr, .. } | NodeValue::Other { vr } => {
                                            tc.for_vr(vr)
                                        }
                                        _ => None,
                                    }
                                };

                                let row_coord = row_idx + 1;

                                // Tag column
                                row.col(|ui| {
                                    let resp = ui.interact(
                                        ui.max_rect(),
                                        row_id.with(0u8),
                                        egui::Sense::click(),
                                    );
                                    row_double_clicked |= resp.double_clicked();
                                    if resp.clicked()
                                        && !matches!(
                                            node.value,
                                            NodeValue::SequenceItem { .. } | NodeValue::Embedded { .. }
                                        )
                                    {
                                        select_and_edit = Some(row_idx);
                                    }
                                    resp.context_menu(|ui| {
                                        row_context_menu(
                                            ui,
                                            &tag_str,
                                            &node.keyword,
                                            &vm_str,
                                            &vr_str,
                                            &val_str,
                                            val_for_search,
                                            instance_sop_class_uid.as_deref(),
                                            &rows,
                                            row_idx,
                                        );
                                        edit_menu(ui, node, edit_mode, &mut edit_action);
                                    });
                                    let sel = in_selection(prev_anchor, prev_cursor, row_coord, 0);
                                    if sel {
                                        ui.painter().rect_filled(resp.rect, 0.0, SELECTION_BG);
                                    }
                                    handle_cell(
                                        &resp,
                                        ui,
                                        row_coord,
                                        0,
                                        prev_drag_active,
                                        prev_anchor,
                                        &mut new_anchor,
                                        &mut new_cursor,
                                        &mut new_drag_active,
                                    );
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
                                        highlighted_label(ui, &tag_str, &search_query, sel, None);
                                    });
                                });

                                // Keyword column
                                row.col(|ui| {
                                    let resp = ui.interact(
                                        ui.max_rect(),
                                        row_id.with(1u8),
                                        egui::Sense::click(),
                                    );
                                    row_double_clicked |= resp.double_clicked();
                                    if resp.clicked()
                                        && !matches!(
                                            node.value,
                                            NodeValue::SequenceItem { .. } | NodeValue::Embedded { .. }
                                        )
                                    {
                                        select_and_edit = Some(row_idx);
                                    }
                                    resp.context_menu(|ui| {
                                        row_context_menu(
                                            ui,
                                            &tag_str,
                                            &node.keyword,
                                            &vm_str,
                                            &vr_str,
                                            &val_str,
                                            val_for_search,
                                            instance_sop_class_uid.as_deref(),
                                            &rows,
                                            row_idx,
                                        );
                                        edit_menu(ui, node, edit_mode, &mut edit_action);
                                    });
                                    let sel = in_selection(prev_anchor, prev_cursor, row_coord, 1);
                                    if sel {
                                        ui.painter().rect_filled(resp.rect, 0.0, SELECTION_BG);
                                    }
                                    handle_cell(
                                        &resp,
                                        ui,
                                        row_coord,
                                        1,
                                        prev_drag_active,
                                        prev_anchor,
                                        &mut new_anchor,
                                        &mut new_cursor,
                                        &mut new_drag_active,
                                    );
                                    highlighted_label(ui, &node.keyword, &search_query, sel, None);
                                });

                                // VM column
                                row.col(|ui| {
                                    let resp = ui.interact(
                                        ui.max_rect(),
                                        row_id.with(2u8),
                                        egui::Sense::click(),
                                    );
                                    row_double_clicked |= resp.double_clicked();
                                    if resp.clicked()
                                        && !matches!(
                                            node.value,
                                            NodeValue::SequenceItem { .. } | NodeValue::Embedded { .. }
                                        )
                                    {
                                        select_and_edit = Some(row_idx);
                                    }
                                    resp.context_menu(|ui| {
                                        row_context_menu(
                                            ui,
                                            &tag_str,
                                            &node.keyword,
                                            &vm_str,
                                            &vr_str,
                                            &val_str,
                                            val_for_search,
                                            instance_sop_class_uid.as_deref(),
                                            &rows,
                                            row_idx,
                                        );
                                        edit_menu(ui, node, edit_mode, &mut edit_action);
                                    });
                                    let sel = in_selection(prev_anchor, prev_cursor, row_coord, 2);
                                    if sel {
                                        ui.painter().rect_filled(resp.rect, 0.0, SELECTION_BG);
                                    }
                                    handle_cell(
                                        &resp,
                                        ui,
                                        row_coord,
                                        2,
                                        prev_drag_active,
                                        prev_anchor,
                                        &mut new_anchor,
                                        &mut new_cursor,
                                        &mut new_drag_active,
                                    );
                                    highlighted_label(ui, &vm_str, &search_query, sel, None);
                                });

                                // VR column
                                row.col(|ui| {
                                    let resp = ui.interact(
                                        ui.max_rect(),
                                        row_id.with(3u8),
                                        egui::Sense::click(),
                                    );
                                    row_double_clicked |= resp.double_clicked();
                                    if resp.clicked()
                                        && !matches!(
                                            node.value,
                                            NodeValue::SequenceItem { .. } | NodeValue::Embedded { .. }
                                        )
                                    {
                                        select_and_edit = Some(row_idx);
                                    }
                                    resp.context_menu(|ui| {
                                        row_context_menu(
                                            ui,
                                            &tag_str,
                                            &node.keyword,
                                            &vm_str,
                                            &vr_str,
                                            &val_str,
                                            val_for_search,
                                            instance_sop_class_uid.as_deref(),
                                            &rows,
                                            row_idx,
                                        );
                                        edit_menu(ui, node, edit_mode, &mut edit_action);
                                    });
                                    let sel = in_selection(prev_anchor, prev_cursor, row_coord, 3);
                                    if sel {
                                        ui.painter().rect_filled(resp.rect, 0.0, SELECTION_BG);
                                    }
                                    handle_cell(
                                        &resp,
                                        ui,
                                        row_coord,
                                        3,
                                        prev_drag_active,
                                        prev_anchor,
                                        &mut new_anchor,
                                        &mut new_cursor,
                                        &mut new_drag_active,
                                    );
                                    // On the label, not the cell: the label is drawn
                                    // over the cell's click area and takes the hover.
                                    vr_hover(
                                        highlighted_label(ui, &vr_str, &search_query, sel, None),
                                        &vr_str,
                                    );
                                });

                                // Value column
                                row.col(|ui| {
                                    let resp = ui.interact(
                                        ui.max_rect(),
                                        row_id.with(4u8),
                                        egui::Sense::click(),
                                    );
                                    row_double_clicked |= resp.double_clicked();
                                    if resp.clicked()
                                        && !matches!(
                                            node.value,
                                            NodeValue::SequenceItem { .. } | NodeValue::Embedded { .. }
                                        )
                                    {
                                        select_and_edit = Some(row_idx);
                                    }
                                    resp.context_menu(|ui| {
                                        row_context_menu(
                                            ui,
                                            &tag_str,
                                            &node.keyword,
                                            &vm_str,
                                            &vr_str,
                                            &val_str,
                                            val_for_search,
                                            instance_sop_class_uid.as_deref(),
                                            &rows,
                                            row_idx,
                                        );
                                        edit_menu(ui, node, edit_mode, &mut edit_action);
                                    });
                                    let sel = in_selection(prev_anchor, prev_cursor, row_coord, 4);
                                    if sel {
                                        ui.painter().rect_filled(resp.rect, 0.0, SELECTION_BG);
                                    }
                                    handle_cell(
                                        &resp,
                                        ui,
                                        row_coord,
                                        4,
                                        prev_drag_active,
                                        prev_anchor,
                                        &mut new_anchor,
                                        &mut new_cursor,
                                        &mut new_drag_active,
                                    );
                                    highlighted_label(ui, &val_str, &search_query, sel, val_color);
                                });
                                let row_rect = row.response().rect;
                                laid_out.note(row_idx, row_rect);
                                if scroll_row == Some(row_idx) {
                                    scroll_rect = Some(row_rect);
                                }

                                if row_double_clicked
                                    && edit_mode
                                    && matches!(node.value, NodeValue::Primitive { .. })
                                {
                                    edit_action = Some(EditAction::EditValue(node.path.clone()));
                                } else if row_double_clicked {
                                    match &node.value {
                                        NodeValue::Primitive {
                                            vr,
                                            multiplicity,
                                            display,
                                        } => {
                                            detail_request = Some((
                                                tag,
                                                node.keyword.clone(),
                                                vr.clone(),
                                                *multiplicity,
                                                display.clone(),
                                                RenderContext {
                                                    enclosing_items: enclosing_item_attrs(
                                                        &rows, row_idx,
                                                    ),
                                                },
                                                node.path.clone(),
                                            ));
                                        }
                                        NodeValue::Other { vr } => {
                                            detail_request = Some((
                                                tag,
                                                node.keyword.clone(),
                                                vr.clone(),
                                                0,
                                                String::new(),
                                                RenderContext::default(),
                                                node.path.clone(),
                                            ));
                                        }
                                        _ => {}
                                    }
                                }
                            });
                        }
                    });
                if let Some(rect) = scroll_row
                    .and_then(|idx| {
                        let fallback_pitch = ROW_HEIGHT + ui.spacing().item_spacing.y;
                        row_scroll_target(idx, scroll_rect, &laid_out, fallback_pitch)
                    })
                {
                    // Vertical only: the alignment applies to both axes, and a
                    // row is wider than the view, so centring its full rect
                    // would scroll sideways. The visible x range keeps the
                    // horizontal offset where it is.
                    let rect = egui::Rect::from_x_y_ranges(ui.clip_rect().x_range(), rect.y_range());
                    ui.scroll_to_rect(rect, Some(egui::Align::Center));
                }
            });
            // An offset saved as NaN by an earlier version (in `app.ron`)
            // never clears by itself: egui clamps NaN to NaN.
            if !scroll_out.state.clamped_offset().is_finite() {
                log::warn!(
                    "[attr] tree scroll offset {:?} is not finite, reset",
                    scroll_out.state.clamped_offset()
                );
                egui::scroll_area::State::default().store(ui.ctx(), scroll_out.id);
                ui.ctx().request_repaint();
            }
            #[cfg(test)]
            {
                self.last_tree_offset = Some(scroll_out.state.clamped_offset());
            }

            let _ = row_count;

            self.sel_anchor = new_anchor;
            self.sel_cursor = new_cursor;
            self.sel_drag_active = new_drag_active;

            if let Some(row_idx) = toggle_row_idx {
                if let Some(ref mut file) = self.file {
                    toggle_expanded_by_visible_row(&mut file.tree, row_idx);
                } else if let Some(ref mut vt) = self.view_tree {
                    toggle_expanded_by_visible_row(vt, row_idx);
                }
            }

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
                }
            }

            if let Some((tag, keyword, vr, multiplicity, raw_value, render_context, path)) =
                detail_request
            {
                let has_adapted = self
                    .renderer_registry
                    .has_adapted_renderer(&tag, &keyword, &vr);
                let state = AttributeDetailState {
                    id: 0,
                    tag,
                    path,
                    hex: Default::default(),
                    keyword,
                    vr,
                    multiplicity,
                    raw_value,
                    render_context,
                    view_mode: if has_adapted {
                        ViewMode::Adapted
                    } else {
                        ViewMode::Raw
                    },
                    pixel_preview: None,
                    pixel_frame_count: 0,
                    pixel_frame: 0,
                    pixel_zoom: 1.0,
                    pixel_pan: egui::Vec2::ZERO,
                    pixel_error: None,
                    pixel_decode_attempted: false,
                };
                self.open_detail_dialog(ui.ctx(), state);
            }
        }
        if let Some(action) = edit_action {
            self.apply_edit_action(action);
        }
    }
}
