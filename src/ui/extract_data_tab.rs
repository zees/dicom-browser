use std::sync::mpsc::Receiver;

use egui::{ScrollArea, TextEdit};
use egui_extras::{Column, TableBuilder};
use serde::{Deserialize, Serialize};

use super::table_selection::{handle_cell, in_selection};

// ---------------------------------------------------------------------------
// Persisted types (moved from extract_data_dialog.rs)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SelectedTag {
    pub tag: String,  // "(GGGG,EEEE)"
    pub name: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExtractPreset {
    pub name: String,
    pub tags: Vec<SelectedTag>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ExtractPresets {
    pub presets: Vec<ExtractPreset>,
}

impl ExtractPresets {
    fn path() -> std::path::PathBuf {
        crate::config::config_dir().join("extract_presets.json")
    }

    pub fn load_or_default() -> Self {
        let path = Self::path();
        if path.exists() {
            std::fs::read_to_string(&path)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default()
        } else {
            Self::default()
        }
    }

    pub fn save(&self) {
        let path = Self::path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(s) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(path, s);
        }
    }
}

// ---------------------------------------------------------------------------
// Scope (moved from extract_data_dialog.rs)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub enum ExtractionScope {
    Study { pi: usize, si: usize },
    Series { pi: usize, si: usize, ri: usize },
}

// ---------------------------------------------------------------------------
// Row type produced by the worker (moved from extract_data_results.rs)
// ---------------------------------------------------------------------------

pub struct ExtractRow {
    pub filename: String,
    pub values: Vec<String>,
}

// ---------------------------------------------------------------------------
// Action returned to the caller when the user clicks Extract
// ---------------------------------------------------------------------------

pub struct ExtractionRequest {
    pub scope: ExtractionScope,
    pub tags: Vec<SelectedTag>,
}

// ---------------------------------------------------------------------------
// Internal result state
// ---------------------------------------------------------------------------

enum ResultState {
    Loading(Receiver<Result<Vec<ExtractRow>, String>>),
    Done(Vec<ExtractRow>),
    Error(String),
}

// ---------------------------------------------------------------------------
// Combined tab
// ---------------------------------------------------------------------------

/// Row / column addressing for block selection:
///   row 0        = header  ("File", tag names)
///   row 1 .. n   = body rows (index = row - 1)
///   col 0        = "File" / filename
///   col 1 .. m   = tag value columns
pub struct ExtractDataTab {
    // ── Tag selection ────────────────────────────────────────────────────────
    scope: ExtractionScope,
    pub context_label: String,
    selected_tags: Vec<SelectedTag>,
    search_query: String,
    search_results: Vec<(String, String, String)>, // (name, tag, vr)
    presets: ExtractPresets,
    preset_name_input: String,
    // ── Results ──────────────────────────────────────────────────────────────
    tag_names: Vec<String>,
    tag_strings: Vec<String>,
    result_state: Option<ResultState>,
    // ── Block selection ──────────────────────────────────────────────────────
    sel_anchor: Option<(usize, usize)>,
    sel_cursor: Option<(usize, usize)>,
    sel_drag_active: bool,
}

impl ExtractDataTab {
    pub fn new(scope: ExtractionScope, context_label: String) -> Self {
        Self {
            scope,
            context_label,
            selected_tags: Vec::new(),
            search_query: String::new(),
            search_results: Vec::new(),
            presets: ExtractPresets::load_or_default(),
            preset_name_input: String::new(),
            tag_names: Vec::new(),
            tag_strings: Vec::new(),
            result_state: None,
            sel_anchor: None,
            sel_cursor: None,
            sel_drag_active: false,
        }
    }

    /// Called by the app after spawning the extraction worker.
    pub fn receive_results(&mut self, rx: Receiver<Result<Vec<ExtractRow>, String>>) {
        self.tag_names = self.selected_tags.iter().map(|t| t.name.clone()).collect();
        self.tag_strings = self.selected_tags.iter().map(|t| t.tag.clone()).collect();
        self.result_state = Some(ResultState::Loading(rx));
        self.sel_anchor = None;
        self.sel_cursor = None;
        self.sel_drag_active = false;
    }

    // ── Search ───────────────────────────────────────────────────────────────

    fn update_search(&mut self) {
        let q = self.search_query.trim();
        if q.len() < 2 {
            self.search_results.clear();
            return;
        }
        let q_upper = q.to_uppercase();
        let q_lower = q.to_lowercase();
        let lookup = crate::dicom_attribute_lookup::global_lookup();
        let mut results: Vec<(String, String, String)> = lookup
            .entries
            .iter()
            .filter(|(tag, (name, _))| {
                tag.contains(&*q_upper) || name.to_lowercase().contains(&*q_lower)
            })
            .map(|(tag, (name, vr))| (name.clone(), tag.clone(), vr.clone()))
            .collect();
        results.sort_by(|a, b| a.0.cmp(&b.0));
        results.truncate(100);
        self.search_results = results;
    }

    // ── Main render ──────────────────────────────────────────────────────────

    /// Render the full tab inline. Returns `Some(ExtractionRequest)` when the
    /// user clicks the Extract button.
    pub fn show_inline(&mut self, ui: &mut egui::Ui) -> Option<ExtractionRequest> {
        // Poll background worker every frame while loading.
        if let Some(ResultState::Loading(rx)) = &self.result_state {
            match rx.try_recv() {
                Ok(result) => {
                    self.result_state = Some(match result {
                        Ok(rows) => ResultState::Done(rows),
                        Err(e) => ResultState::Error(e),
                    });
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    ui.ctx().request_repaint();
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.result_state = Some(ResultState::Error(
                        "Worker thread terminated unexpectedly.".to_owned(),
                    ));
                }
            }
        }

        let mut action = None;

        // ── Tag selection section ─────────────────────────────────────────────
        ui.columns(2, |cols| {
            // Left: search
            let ui = &mut cols[0];
            ui.strong("Search DICOM Tags");
            ui.add_space(4.0);
            let resp = ui.add(
                TextEdit::singleline(&mut self.search_query)
                    .hint_text("e.g. PatientName  or  0010")
                    .desired_width(f32::INFINITY),
            );
            if resp.changed() {
                self.update_search();
            }
            ui.add_space(4.0);
            ScrollArea::vertical()
                .id_salt("et_search_scroll")
                .max_height(160.0)
                .show(ui, |ui| {
                    if self.search_results.is_empty()
                        && self.search_query.trim().len() >= 2
                    {
                        ui.label("No results.");
                        return;
                    }
                    for (name, tag, vr) in self.search_results.clone() {
                        let already = self.selected_tags.iter().any(|t| t.tag == tag);
                        ui.horizontal(|ui| {
                            if already {
                                ui.label("✓");
                            } else if ui.small_button("+").clicked() {
                                self.selected_tags
                                    .push(SelectedTag { tag, name: name.clone() });
                            }
                            ui.label(&name).on_hover_text(format!("{vr}"));
                        });
                    }
                });

            // Right: selected tags
            let ui = &mut cols[1];
            ui.strong(format!("Selected Tags ({})", self.selected_tags.len()));
            ui.add_space(4.0);
            let mut remove_idx = None;
            ScrollArea::vertical()
                .id_salt("et_selected_scroll")
                .max_height(160.0)
                .show(ui, |ui| {
                    for (i, sel) in self.selected_tags.iter().enumerate() {
                        ui.horizontal(|ui| {
                            if ui.small_button("×").clicked() {
                                remove_idx = Some(i);
                            }
                            ui.label(&sel.name);
                            ui.weak(&sel.tag);
                        });
                    }
                });
            if let Some(i) = remove_idx {
                self.selected_tags.remove(i);
            }
        });

        ui.separator();

        // ── Preset management ─────────────────────────────────────────────────
        ui.horizontal(|ui| {
            ui.strong("Presets:");
            ui.add(
                TextEdit::singleline(&mut self.preset_name_input)
                    .hint_text("preset name")
                    .desired_width(120.0),
            );
            if ui
                .button("Save")
                .on_hover_text("Save current tags as a preset")
                .clicked()
                && !self.preset_name_input.trim().is_empty()
            {
                let name = self.preset_name_input.trim().to_owned();
                let tags = self.selected_tags.clone();
                if let Some(existing) =
                    self.presets.presets.iter_mut().find(|p| p.name == name)
                {
                    existing.tags = tags;
                } else {
                    self.presets.presets.push(ExtractPreset { name, tags });
                }
                self.presets.save();
                self.preset_name_input.clear();
            }
            if !self.presets.presets.is_empty() {
                let mut delete_idx = None;
                for (i, preset) in self.presets.presets.iter().enumerate() {
                    if ui
                        .button(&preset.name)
                        .on_hover_text("Click to load")
                        .clicked()
                    {
                        self.selected_tags = preset.tags.clone();
                    }
                    if ui.small_button("×").on_hover_text("Delete preset").clicked() {
                        delete_idx = Some(i);
                    }
                }
                if let Some(i) = delete_idx {
                    self.presets.presets.remove(i);
                    self.presets.save();
                }
            }
        });

        ui.separator();

        // ── Action toolbar ────────────────────────────────────────────────────
        ui.horizontal(|ui| {
            let can_extract = !self.selected_tags.is_empty();
            if ui
                .add_enabled(can_extract, egui::Button::new("Extract"))
                .on_disabled_hover_text("Add at least one tag first")
                .clicked()
            {
                action = Some(ExtractionRequest {
                    scope: self.scope.clone(),
                    tags: self.selected_tags.clone(),
                });
            }
            if ui
                .button("Clear Results")
                .on_hover_text("Clear the results table")
                .clicked()
            {
                self.result_state = None;
                self.sel_anchor = None;
                self.sel_cursor = None;
            }
        });

        ui.separator();

        // ── Results section ───────────────────────────────────────────────────
        self.show_results(ui);

        action
    }

    fn show_results(&mut self, ui: &mut egui::Ui) {
        match &self.result_state {
            None => {
                ui.centered_and_justified(|ui| {
                    ui.label(
                        egui::RichText::new(
                            "Select tags above and click Extract to see results.",
                        )
                        .italics()
                        .color(egui::Color32::GRAY),
                    );
                });
            }
            Some(ResultState::Loading(_)) => {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new());
                    ui.label("Extracting DICOM tag data…");
                });
            }
            Some(ResultState::Error(e)) => {
                ui.label(
                    egui::RichText::new(format!("Error: {e}"))
                        .color(egui::Color32::RED),
                );
            }
            Some(ResultState::Done(_)) => {
                self.show_results_table(ui);
            }
        }
    }

    fn show_results_table(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();

        // Snapshot selection for this frame
        let prev_anchor = self.sel_anchor;
        let prev_cursor = self.sel_cursor;
        let prev_drag_active = self.sel_drag_active;
        let mut new_anchor = prev_anchor;
        let mut new_cursor = prev_cursor;
        let mut new_drag_active = prev_drag_active;

        if ctx.input(|i| i.pointer.primary_released()) {
            new_drag_active = false;
        }

        // Ctrl+C / Event::Copy — dual-path for Linux and Windows
        let should_copy = ctx.input_mut(|i| {
            let via_event = i.events.iter().any(|e| matches!(e, egui::Event::Copy));
            if via_event {
                i.events.retain(|e| !matches!(e, egui::Event::Copy));
            }
            via_event || i.consume_key(egui::Modifiers::CTRL, egui::Key::C)
        });

        // We need rows in scope to pass to copy_selection; borrow Done arm.
        let rows = match &self.result_state {
            Some(ResultState::Done(rows)) => rows,
            _ => return,
        };

        if should_copy {
            if let (Some(a), Some(c)) = (prev_anchor, prev_cursor) {
                ctx.copy_text(copy_selection(rows, &self.tag_names, a, c));
            }
        }

        // ── Toolbar ───────────────────────────────────────────────────────────
        ui.horizontal(|ui| {
            ui.label(format!("{} file(s)", rows.len()));
            ui.separator();
            if ui.button("Export CSV…").clicked() {
                export_csv(&self.tag_names, rows);
            }
            ui.separator();
            if let (Some(a), Some(c)) = (prev_anchor, prev_cursor) {
                let n_rows = a.0.abs_diff(c.0) + 1;
                let n_cols = a.1.abs_diff(c.1) + 1;
                let label = if n_rows == 1 && n_cols == 1 {
                    "Copy cell".to_owned()
                } else {
                    format!("Copy {n_rows}×{n_cols}")
                };
                if ui.button(label).clicked() {
                    ctx.copy_text(copy_selection(rows, &self.tag_names, a, c));
                }
                ui.weak("Ctrl+C");
            } else {
                ui.weak("Click · Shift+click · or drag to select");
            }
        });
        ui.separator();

        // ── Table ─────────────────────────────────────────────────────────────
        let n_tags = self.tag_names.len();
        let available_height = ui.available_height();

        TableBuilder::new(ui)
            .striped(true)
            .resizable(true)
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .column(Column::initial(220.0).resizable(true).clip(true))
            .columns(Column::initial(120.0).resizable(true).clip(true), n_tags)
            .min_scrolled_height(available_height.max(80.0))
            .header(20.0, |mut header| {
                header.col(|ui| {
                    let is_sel = in_selection(prev_anchor, prev_cursor, 0, 0);
                    let resp = ui.selectable_label(is_sel, "File");
                    handle_cell(
                        &resp, ui, 0, 0, prev_drag_active, prev_anchor,
                        &mut new_anchor, &mut new_cursor, &mut new_drag_active,
                    );
                });
                for (col_idx, (name, tag)) in self
                    .tag_names
                    .iter()
                    .zip(self.tag_strings.iter())
                    .enumerate()
                {
                    let col = col_idx + 1;
                    header.col(|ui| {
                        let is_sel = in_selection(prev_anchor, prev_cursor, 0, col);
                        let resp = ui
                            .selectable_label(is_sel, name)
                            .on_hover_text(tag.as_str());
                        handle_cell(
                            &resp, ui, 0, col, prev_drag_active, prev_anchor,
                            &mut new_anchor, &mut new_cursor, &mut new_drag_active,
                        );
                    });
                }
            })
            .body(|mut body| {
                let rows = match &self.result_state {
                    Some(ResultState::Done(rows)) => rows,
                    _ => return,
                };
                for (row_idx, row) in rows.iter().enumerate() {
                    let row_coord = row_idx + 1;
                    body.row(18.0, |mut table_row| {
                        table_row.col(|ui| {
                            let is_sel =
                                in_selection(prev_anchor, prev_cursor, row_coord, 0);
                            let resp = ui.selectable_label(
                                is_sel,
                                egui::RichText::new(&row.filename).monospace(),
                            );
                            handle_cell(
                                &resp, ui, row_coord, 0, prev_drag_active,
                                prev_anchor, &mut new_anchor, &mut new_cursor,
                                &mut new_drag_active,
                            );
                            resp.context_menu(|ui| {
                                if ui.button("Copy selection").clicked() {
                                    if let (Some(a), Some(c)) =
                                        (prev_anchor, prev_cursor)
                                    {
                                        ui.ctx().copy_text(copy_selection(
                                            rows, &self.tag_names, a, c,
                                        ));
                                    }
                                    ui.close();
                                }
                            });
                        });
                        for (col_idx, val) in row.values.iter().enumerate() {
                            let col = col_idx + 1;
                            table_row.col(|ui| {
                                let is_sel = in_selection(
                                    prev_anchor, prev_cursor, row_coord, col,
                                );
                                let resp = ui.selectable_label(is_sel, val.as_str());
                                handle_cell(
                                    &resp, ui, row_coord, col, prev_drag_active,
                                    prev_anchor, &mut new_anchor, &mut new_cursor,
                                    &mut new_drag_active,
                                );
                                let val_clone = val.clone();
                                resp.context_menu(|ui| {
                                    if ui.button("Copy selection").clicked() {
                                        if let (Some(a), Some(c)) =
                                            (prev_anchor, prev_cursor)
                                        {
                                            ui.ctx().copy_text(copy_selection(
                                                rows, &self.tag_names, a, c,
                                            ));
                                        } else {
                                            ui.ctx().copy_text(val_clone.clone());
                                        }
                                        ui.close();
                                    }
                                });
                            });
                        }
                    });
                }
            });

        self.sel_anchor = new_anchor;
        self.sel_cursor = new_cursor;
        self.sel_drag_active = new_drag_active;
    }
}

// ---------------------------------------------------------------------------
// Copy helpers
// ---------------------------------------------------------------------------

fn copy_selection(
    rows: &[ExtractRow],
    tag_names: &[String],
    anchor: (usize, usize),
    cursor: (usize, usize),
) -> String {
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
                out.push_str(if c == 0 {
                    "File"
                } else {
                    tag_names.get(c - 1).map(|s| s.as_str()).unwrap_or("")
                });
            } else if let Some(row) = rows.get(r - 1) {
                out.push_str(if c == 0 {
                    &row.filename
                } else {
                    row.values.get(c - 1).map(|s| s.as_str()).unwrap_or("")
                });
            }
        }
        out.push('\n');
    }
    out
}

// ---------------------------------------------------------------------------
// CSV export
// ---------------------------------------------------------------------------

fn export_csv(tag_names: &[String], rows: &[ExtractRow]) {
    let Some(path) = rfd::FileDialog::new()
        .set_file_name("extract_data.csv")
        .add_filter("CSV files", &["csv"])
        .save_file()
    else {
        return;
    };

    let mut csv = String::new();
    csv.push_str("File");
    for name in tag_names {
        csv.push(',');
        csv.push_str(&csv_escape(name));
    }
    csv.push('\n');
    for row in rows {
        csv.push_str(&csv_escape(&row.filename));
        for val in &row.values {
            csv.push(',');
            csv.push_str(&csv_escape(val));
        }
        csv.push('\n');
    }
    let _ = std::fs::write(path, csv);
}

fn csv_escape(s: &str) -> String {
    if s.contains(',') || s.contains('"') || s.contains('\n') || s.contains('\r') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_owned()
    }
}
