use std::sync::mpsc::Receiver;

use egui_extras::{Column, TableBuilder};

// ---------------------------------------------------------------------------
// Row type produced by the worker
// ---------------------------------------------------------------------------

pub struct ExtractRow {
    pub filename: String,
    pub values: Vec<String>, // one value per selected tag, same order
}

// ---------------------------------------------------------------------------
// Internal state machine
// ---------------------------------------------------------------------------

enum ResultState {
    Loading(Receiver<Result<Vec<ExtractRow>, String>>),
    Done(Vec<ExtractRow>),
    Error(String),
}

// ---------------------------------------------------------------------------
// Window
// ---------------------------------------------------------------------------

/// Row / column addressing used for selection:
///   row 0          = header row  ("File", tag names)
///   row 1 .. n     = body rows   (index into `rows` is `row - 1`)
///   col 0          = "File" / filename column
///   col 1 .. m     = tag value columns
#[derive(Default)]
pub struct ExtractDataResultsWindow {
    pub open: bool,
    title: String,
    tag_names: Vec<String>,
    tag_strings: Vec<String>,
    state: Option<ResultState>,
    /// First corner of the selection rectangle.
    anchor: Option<(usize, usize)>,
    /// Second corner (updated by shift+click or drag).
    cursor: Option<(usize, usize)>,
    /// True while the user holds the mouse button to drag-select.
    drag_active: bool,
}

impl ExtractDataResultsWindow {
    pub fn open_with_receiver(
        &mut self,
        title: String,
        tag_names: Vec<String>,
        tag_strings: Vec<String>,
        rx: Receiver<Result<Vec<ExtractRow>, String>>,
    ) {
        self.open = true;
        self.title = title;
        self.tag_names = tag_names;
        self.tag_strings = tag_strings;
        self.state = Some(ResultState::Loading(rx));
        self.anchor = None;
        self.cursor = None;
        self.drag_active = false;
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        if !self.open {
            return;
        }

        // Poll the background worker
        if let Some(ResultState::Loading(rx)) = &self.state {
            match rx.try_recv() {
                Ok(result) => {
                    self.state = Some(match result {
                        Ok(rows) => ResultState::Done(rows),
                        Err(e) => ResultState::Error(e),
                    });
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint();
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.state = Some(ResultState::Error(
                        "Worker thread terminated unexpectedly.".to_owned(),
                    ));
                }
            }
        }

        // Snapshot previous-frame selection as Copy values; avoids borrow
        // conflicts when `self.state` is borrowed inside the window closure.
        let prev_anchor = self.anchor;
        let prev_cursor = self.cursor;
        let prev_drag_active = self.drag_active;

        let mut open = self.open;

        egui::Window::new(&self.title)
            .id(egui::Id::new("extract_data_results"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size([900.0, 540.0])
            .show(ctx, |ui| match &self.state {
                None | Some(ResultState::Loading(_)) => {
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
                Some(ResultState::Done(rows)) => {
                    // Consume the copy event regardless of selection so it
                    // doesn't bubble to other handlers.  On Linux/X11/Wayland
                    // eframe/winit translates Ctrl+C into Event::Copy rather
                    // than a raw key event, so we must check both paths.
                    let should_copy = ctx.input_mut(|i| {
                        let via_event = i
                            .events
                            .iter()
                            .any(|e| matches!(e, egui::Event::Copy));
                        if via_event {
                            i.events.retain(|e| !matches!(e, egui::Event::Copy));
                        }
                        via_event
                            || i.consume_key(egui::Modifiers::CTRL, egui::Key::C)
                    });
                    if should_copy {
                        if let (Some(a), Some(c)) = (prev_anchor, prev_cursor) {
                            ctx.copy_text(copy_selection(
                                rows, &self.tag_names, a, c,
                            ));
                        }
                    }

                    // ── Toolbar ───────────────────────────────────────────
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
                                ctx.copy_text(copy_selection(
                                    rows, &self.tag_names, a, c,
                                ));
                            }
                            ui.weak("Ctrl+C");
                        } else {
                            ui.weak("Click · Shift+click · or drag to select");
                        }
                    });
                    ui.separator();

                    // ── Table ─────────────────────────────────────────────
                    // Accumulate selection changes; written back after render.
                    let mut new_anchor = prev_anchor;
                    let mut new_cursor = prev_cursor;
                    let mut new_drag_active = prev_drag_active;

                    // Release drag on mouse-up
                    if ctx.input(|i| i.pointer.primary_released()) {
                        new_drag_active = false;
                    }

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
                            // ── Header row (row index 0) ──────────────────
                            header.col(|ui| {
                                let is_sel =
                                    in_selection(prev_anchor, prev_cursor, 0, 0);
                                let resp = ui.selectable_label(is_sel, "File");
                                handle_cell(
                                    &resp, ui, 0, 0, prev_drag_active,
                                    prev_anchor,
                                    &mut new_anchor, &mut new_cursor,
                                    &mut new_drag_active,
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
                                    let is_sel = in_selection(
                                        prev_anchor, prev_cursor, 0, col,
                                    );
                                    let resp = ui
                                        .selectable_label(is_sel, name)
                                        .on_hover_text(tag.as_str());
                                    handle_cell(
                                        &resp, ui, 0, col, prev_drag_active,
                                        prev_anchor,
                                        &mut new_anchor, &mut new_cursor,
                                        &mut new_drag_active,
                                    );
                                });
                            }
                        })
                        .body(|mut body| {
                            // Body rows start at row index 1.
                            for (row_idx, row) in rows.iter().enumerate() {
                                let row_coord = row_idx + 1;
                                body.row(18.0, |mut table_row| {
                                    // filename (col 0)
                                    table_row.col(|ui| {
                                        let is_sel = in_selection(
                                            prev_anchor, prev_cursor,
                                            row_coord, 0,
                                        );
                                        let resp = ui.selectable_label(
                                            is_sel,
                                            egui::RichText::new(&row.filename)
                                                .monospace(),
                                        );
                                        handle_cell(
                                            &resp, ui, row_coord, 0,
                                            prev_drag_active, prev_anchor,
                                            &mut new_anchor, &mut new_cursor,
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

                                    // tag value columns (col 1..)
                                    for (col_idx, val) in
                                        row.values.iter().enumerate()
                                    {
                                        let col = col_idx + 1;
                                        table_row.col(|ui| {
                                            let is_sel = in_selection(
                                                prev_anchor, prev_cursor,
                                                row_coord, col,
                                            );
                                            let resp =
                                                ui.selectable_label(is_sel, val.as_str());
                                            handle_cell(
                                                &resp, ui, row_coord, col,
                                                prev_drag_active, prev_anchor,
                                                &mut new_anchor, &mut new_cursor,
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
                                                        ui.ctx().copy_text(
                                                            val_clone.clone(),
                                                        );
                                                    }
                                                    ui.close();
                                                }
                                            });
                                        });
                                    }
                                });
                            }
                        });

                    self.anchor = new_anchor;
                    self.cursor = new_cursor;
                    self.drag_active = new_drag_active;
                }
            });

        self.open = open;
    }
}

// ---------------------------------------------------------------------------
// Cell interaction
// ---------------------------------------------------------------------------

/// Handles selection start (click / drag-start) and drag extension for one
/// table cell using raw pointer position.
///
/// Using `resp.rect` + the current pointer position is more reliable than
/// `resp.hovered()` for drag selection because egui can "capture" the pointer
/// to the widget where a drag started, which prevents hover from firing on the
/// cells the pointer subsequently crosses.
#[allow(clippy::too_many_arguments)]
fn handle_cell(
    resp: &egui::Response,
    ui: &egui::Ui,
    row: usize,
    col: usize,
    prev_drag_active: bool,
    prev_anchor: Option<(usize, usize)>,
    new_anchor: &mut Option<(usize, usize)>,
    new_cursor: &mut Option<(usize, usize)>,
    new_drag_active: &mut bool,
) {
    let ctx = ui.ctx();
    let is_over = ctx
        .pointer_latest_pos()
        .map(|p| resp.rect.contains(p))
        .unwrap_or(false);

    if !is_over {
        return;
    }

    let cell = Some((row, col));

    // Button just pressed over this cell → start a new selection (or extend
    // with Shift).
    if ctx.input(|i| i.pointer.primary_pressed()) {
        if ctx.input(|i| i.modifiers.shift) && prev_anchor.is_some() {
            *new_cursor = cell;
        } else {
            *new_anchor = cell;
            *new_cursor = cell;
        }
        *new_drag_active = true;
    }

    // Button held and pointer has moved onto this cell → extend selection.
    // Use the *previous* frame's drag_active so the selection doesn't jump
    // forward before the first frame is committed.
    if prev_drag_active && ctx.input(|i| i.pointer.primary_down()) {
        *new_cursor = cell;
    }
}

// ---------------------------------------------------------------------------
// Selection helpers
// ---------------------------------------------------------------------------

fn in_selection(
    anchor: Option<(usize, usize)>,
    cursor: Option<(usize, usize)>,
    row: usize,
    col: usize,
) -> bool {
    match (anchor, cursor) {
        (Some((ar, ac)), Some((cr, cc))) => {
            row >= ar.min(cr)
                && row <= ar.max(cr)
                && col >= ac.min(cc)
                && col <= ac.max(cc)
        }
        _ => false,
    }
}

/// Build a tab-separated / newline-separated string (standard spreadsheet
/// clipboard format).  Row 0 is the header; body rows are 1-based.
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
                // header row
                out.push_str(if c == 0 {
                    "File"
                } else {
                    tag_names.get(c - 1).map(|s| s.as_str()).unwrap_or("")
                });
            } else {
                // body row (1-based → 0-based index)
                if let Some(row) = rows.get(r - 1) {
                    out.push_str(if c == 0 {
                        &row.filename
                    } else {
                        row.values.get(c - 1).map(|s| s.as_str()).unwrap_or("")
                    });
                }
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
