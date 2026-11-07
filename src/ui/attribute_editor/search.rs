use super::AttributeEditorDialog;
use super::helpers::{
    collect_all_rows, expand_path_to_flat_idx, node_matches_query, vis_row_for_flat_idx,
};
use crate::dicomhelper::dicom_file::AttrNode;
use egui::RichText;

impl AttributeEditorDialog {
    pub(super) fn rebuild_search(&mut self) {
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

    pub(super) fn navigate_search(&mut self, delta: i32) {
        if self.search_matches.is_empty() {
            return;
        }
        let len = self.search_matches.len();
        self.search_cursor =
            ((self.search_cursor as i64 + delta as i64).rem_euclid(len as i64)) as usize;
        self.apply_current_match();
    }

    fn apply_current_match(&mut self) {
        let Some(&flat_idx) = self.search_matches.get(self.search_cursor) else {
            return;
        };
        if let Some(ref mut f) = self.file {
            let mut idx = 0;
            expand_path_to_flat_idx(&mut f.tree, flat_idx, &mut idx);
        } else if let Some(ref mut vt) = self.view_tree {
            let mut idx = 0;
            expand_path_to_flat_idx(vt, flat_idx, &mut idx);
        }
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

    pub(super) fn show_search_bar(&mut self, ui: &mut egui::Ui) {
        let (f3_next, f3_prev, ctrl_f) = ui.input(|i| {
            (
                i.key_pressed(egui::Key::F3) && !i.modifiers.shift,
                i.key_pressed(egui::Key::F3) && i.modifiers.shift,
                i.key_pressed(egui::Key::F) && i.modifiers.command,
            )
        });
        let search_id = egui::Id::new("attr_search_edit");
        if ctrl_f {
            ui.ctx().memory_mut(|m| m.request_focus(search_id));
        }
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
                    ui.label(RichText::new(format!("{} / {}", cursor + 1, match_count)).small());
                } else {
                    ui.label(
                        RichText::new("No matches")
                            .color(egui::Color32::from_rgb(200, 60, 60))
                            .small(),
                    );
                }
            }
            if self.file.is_some() {
                ui.separator();
            }
            self.show_edit_toggle(ui);
            self.show_hex_toggle(ui);
            self.show_edit_toolbar(ui);
            self.show_source_name(ui);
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
