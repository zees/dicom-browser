//! A hex/ASCII grid over an instance's encoded bytes (plan-74 §5): rows of 16
//! bytes with their file offset, header parts coloured, drag/shift selection
//! in either column, edge scrolling and copy.
//!
//! Shared by the Attribute Detail *Hex* tab (one element) and the instance
//! hex pane (the whole file). Selections are **file offsets**, so both speak
//! the same coordinate. Rows are virtual: only the visible ones are laid out,
//! and bytes cut from received data ([`RawBytes::gaps`]) are one placeholder
//! row each.

use std::ops::{Range, RangeInclusive};

use egui::text::LayoutJob;
use egui::{Color32, RichText, TextFormat};

use crate::dicomhelper::raw_bytes::RawBytes;
use crate::dicomhelper::raw_layout::Part;

pub const BYTES_PER_ROW: usize = 16;
/// Largest selection the copy actions copy (as text, ~3–4.5× the bytes).
pub const COPY_LIMIT: usize = 1 << 20;

/// Row layout in characters: `OOOOOOOO  XX XX … XX  XX … XX  AAAA…`.
const HEX_START: f32 = 10.0;
const ASCII_START: f32 = 60.0;

/// The colour of a header part, shared by the grid and every legend.
pub fn part_color(part: Part) -> Color32 {
    match part {
        Part::Tag => Color32::from_rgb(90, 150, 230),
        Part::Vr => Color32::from_rgb(220, 150, 60),
        Part::Reserved => Color32::from_gray(130),
        Part::Length => Color32::from_rgb(80, 180, 110),
        Part::Preamble => Color32::from_gray(105),
        Part::Magic => Color32::from_rgb(210, 110, 200),
        Part::ItemHeader => Color32::from_rgb(60, 175, 175),
        Part::Delimiter => Color32::from_rgb(215, 95, 95),
        Part::FragmentHeader => Color32::from_rgb(160, 125, 225),
    }
}

pub fn part_label(part: Part) -> &'static str {
    match part {
        Part::Tag => "Tag",
        Part::Vr => "VR",
        Part::Reserved => "Reserved",
        Part::Length => "Length",
        Part::Preamble => "Preamble",
        Part::Magic => "DICM",
        Part::ItemHeader => "Item",
        Part::Delimiter => "Delimiter",
        Part::FragmentHeader => "Fragment",
    }
}

/// `■ Tag ■ VR …` for `parts`, then *Value* in the text colour.
pub fn legend(ui: &mut egui::Ui, parts: &[Part]) {
    for &part in parts {
        legend_entry(ui, part_label(part), part_color(part));
    }
    legend_entry(ui, "Value", ui.visuals().text_color());
}

fn legend_entry(ui: &mut egui::Ui, label: &str, color: Color32) {
    ui.label(RichText::new(format!("■ {label}")).color(color).small());
}

/// Which column a selection was made in — decides what Ctrl+C copies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Hex,
    Ascii,
}

/// A byte range in file offsets.
#[derive(Debug, Clone, Copy)]
pub struct Selection {
    pub anchor: usize,
    pub cursor: usize,
    pub side: Side,
    /// The primary button went down on a byte and is still held.
    dragging: bool,
}

impl Selection {
    /// `first..=last`, selected from outside the grid.
    pub fn of(range: RangeInclusive<usize>) -> Self {
        Self {
            anchor: *range.start(),
            cursor: *range.end(),
            side: Side::Hex,
            dragging: false,
        }
    }

    pub fn range(&self) -> RangeInclusive<usize> {
        self.anchor.min(self.cursor)..=self.anchor.max(self.cursor)
    }
}

/// What the grid keeps across frames.
#[derive(Debug, Default)]
pub struct HexGridState {
    pub selection: Option<Selection>,
    /// Scroll this file offset's row to the top on the next frame.
    pub scroll_to: Option<usize>,
}

/// One frame's grid.
pub struct HexGrid<'a> {
    pub id_salt: &'a str,
    pub bytes: &'a RawBytes,
    /// The file offsets shown: the whole file, or one element.
    pub range: Range<usize>,
    pub part_at: &'a dyn Fn(usize) -> Option<Part>,
    /// The text of a cut range's placeholder row.
    pub gap_label: &'a dyn Fn(Range<usize>) -> String,
}

#[derive(Debug, Default)]
pub struct HexGridResponse {
    /// The primary button went down on this byte (no shift): a click, not
    /// yet a drag.
    pub clicked: Option<usize>,
}

/// Which grid last had a press inside it, and the frame it was last drawn:
/// that grid owns Ctrl+C. The attribute tree asks [`grid_has_focus`] so its
/// own Ctrl+C does not take the event away.
const FOCUS_KEY: &str = "hex_grid_focus";

fn focus_id() -> egui::Id {
    egui::Id::unique(FOCUS_KEY)
}

/// A hex grid owns the keyboard's copy: it was clicked last and is still
/// on screen.
pub fn grid_has_focus(ctx: &egui::Context) -> bool {
    let now = ctx.cumulative_frame_nr();
    ctx.data(|d| d.get_temp::<(egui::Id, u64)>(focus_id()))
        .is_some_and(|(_, seen)| now.saturating_sub(seen) <= 1)
}

/// One row of the grid.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RowKind {
    /// Bytes from this (16-aligned) offset.
    Bytes(usize),
    /// A cut range: one placeholder row.
    Gap(Range<usize>),
}

#[derive(Debug, Clone)]
enum Run {
    /// Rows of bytes: aligned `base`, up to `end`.
    Bytes {
        first_row: usize,
        base: usize,
        end: usize,
    },
    Gap {
        first_row: usize,
        range: Range<usize>,
    },
}

impl Run {
    fn first_row(&self) -> usize {
        match self {
            Run::Bytes { first_row, .. } | Run::Gap { first_row, .. } => *first_row,
        }
    }
}

/// Row index ↔ file offset, for a range with cuts. A handful of runs, not a
/// table per row: a 1 GB file is 64 M rows.
#[derive(Debug)]
struct RowTable {
    runs: Vec<Run>,
    rows: usize,
}

impl RowTable {
    fn new(range: Range<usize>, gaps: &[Range<usize>]) -> Self {
        let mut runs = Vec::new();
        let mut rows = 0;
        let mut pos = range.start;
        let push_bytes = |runs: &mut Vec<Run>, rows: &mut usize, start: usize, end: usize| {
            if start >= end {
                return;
            }
            let base = start - start % BYTES_PER_ROW;
            runs.push(Run::Bytes {
                first_row: *rows,
                base,
                end,
            });
            *rows += (end - base).div_ceil(BYTES_PER_ROW);
        };
        for gap in gaps {
            let lo = gap.start.max(range.start);
            let hi = gap.end.min(range.end);
            if lo >= hi {
                continue;
            }
            push_bytes(&mut runs, &mut rows, pos, lo);
            runs.push(Run::Gap {
                first_row: rows,
                range: lo..hi,
            });
            rows += 1;
            pos = hi;
        }
        push_bytes(&mut runs, &mut rows, pos, range.end);
        Self { runs, rows }
    }

    fn row(&self, row: usize) -> Option<RowKind> {
        let i = self.runs.partition_point(|r| r.first_row() <= row);
        Some(match self.runs.get(i.checked_sub(1)?)? {
            Run::Bytes {
                first_row, base, ..
            } => RowKind::Bytes(base + (row - first_row) * BYTES_PER_ROW),
            Run::Gap { range, .. } => RowKind::Gap(range.clone()),
        })
    }

    /// The row showing `off` (the nearest one for an offset outside).
    fn row_of(&self, off: usize) -> usize {
        for run in &self.runs {
            match run {
                Run::Bytes {
                    first_row,
                    base,
                    end,
                } => {
                    if off < *end {
                        return first_row + off.saturating_sub(*base) / BYTES_PER_ROW;
                    }
                }
                Run::Gap { first_row, range } => {
                    if off < range.end {
                        return *first_row;
                    }
                }
            }
        }
        self.rows.saturating_sub(1)
    }

    /// The first file offset a row covers.
    fn row_start(&self, row: usize) -> Option<usize> {
        Some(match self.row(row)? {
            RowKind::Bytes(off) => off,
            RowKind::Gap(range) => range.start,
        })
    }
}

impl HexGrid<'_> {
    /// The column header, then the rows.
    pub fn show(self, ui: &mut egui::Ui, state: &mut HexGridState) -> HexGridResponse {
        let mut response = HexGridResponse::default();
        if self.range.is_empty() {
            return response;
        }
        let font = egui::TextStyle::Monospace.resolve(ui.style());
        let dim = ui.visuals().weak_text_color();
        let text = ui.visuals().text_color();
        let char_w = ui
            .painter()
            .layout_no_wrap("0".to_owned(), font.clone(), text)
            .size()
            .x;
        let row_height = ui.text_style_height(&egui::TextStyle::Monospace);
        ui.label(RichText::new(header_line()).monospace().color(dim));

        let (pointer, pressed, down, shift) = ui.input(|i| {
            (
                i.pointer.interact_pos(),
                i.pointer.primary_pressed(),
                i.pointer.primary_down(),
                i.modifiers.shift,
            )
        });
        // The pointer only acts on this grid when its layer is on top there.
        let layer = ui.layer_id();
        let pointer = pointer.filter(|&p| ui.ctx().layer_id_at(p) == Some(layer));

        let table = RowTable::new(self.range.clone(), &self.bytes.gaps());
        let first = self.range.start;
        let last = self.range.end - 1;
        let clamp = |off: usize| off.clamp(first, last);
        let byte_at = |off: usize| {
            self.range
                .contains(&off)
                .then(|| self.bytes.byte(off))
                .flatten()
        };

        let sel_bg = ui.visuals().selection.bg_fill;
        let sel_fg = ui.visuals().selection.stroke.color;
        let hover_bg = ui.visuals().widgets.hovered.weak_bg_fill;
        let id = ui.make_persistent_id(self.id_salt);
        let mut grid_rect = egui::Rect::NOTHING;

        ui.scope(|ui| {
            // Contiguous rows: a drag between two rows never falls in a gap.
            ui.spacing_mut().item_spacing.y = 0.0;
            let mut area = egui::ScrollArea::both()
                .id_salt(self.id_salt)
                .auto_shrink([false, false]);
            if let Some(off) = state.scroll_to.take() {
                area = area.vertical_scroll_offset(table.row_of(off) as f32 * row_height);
            }
            area.show_rows(ui, row_height, table.rows, |ui, rows| {
                let clip = ui.clip_rect();
                grid_rect = clip;
                let first_row = rows.start;
                let last_row = rows.end.saturating_sub(1);
                let mut hovered: Option<usize> = None;

                for r in rows {
                    let Some(kind) = table.row(r) else {
                        continue;
                    };
                    let origin = ui.cursor().min;

                    // Hit-test before drawing, so this frame shows the result.
                    if let Some(p) = pointer.filter(|p| {
                        clip.contains(*p) && p.y >= origin.y && p.y < origin.y + row_height
                    }) {
                        let (off, side) = match &kind {
                            RowKind::Bytes(row_offset) => {
                                let (col, side) = hit_column((p.x - origin.x) / char_w);
                                (clamp(row_offset + col), side)
                            }
                            RowKind::Gap(range) => (range.start, Side::Hex),
                        };
                        hovered = Some(off);
                        match &mut state.selection {
                            Some(sel) if pressed && shift => sel.cursor = off,
                            _ if pressed => {
                                state.selection = Some(Selection {
                                    anchor: off,
                                    cursor: off,
                                    side,
                                    dragging: true,
                                });
                                response.clicked = Some(off);
                            }
                            Some(sel) if sel.dragging && down => sel.cursor = off,
                            _ => {}
                        }
                    }

                    let selected = state.selection.map(|s| s.range());
                    let is_sel = |off: usize| selected.as_ref().is_some_and(|s| s.contains(&off));

                    let row_offset = match kind {
                        RowKind::Gap(range) => {
                            let sel = is_sel(range.start);
                            let start = range.start;
                            let label = format!("{start:08X}  … {}", (self.gap_label)(range));
                            let mut rt = RichText::new(label).monospace().italics();
                            rt = if sel {
                                rt.color(sel_fg).background_color(sel_bg)
                            } else {
                                rt.color(dim)
                            };
                            ui.add(egui::Label::new(rt).selectable(false).extend());
                            continue;
                        }
                        RowKind::Bytes(off) => off,
                    };

                    let mut job = LayoutJob::default();
                    let mut push = |s: &str, fg: Color32, bg: Color32| {
                        job.append(
                            s,
                            0.0,
                            TextFormat {
                                background: bg,
                                ..TextFormat::simple(font.clone(), fg)
                            },
                        );
                    };
                    push(&format!("{row_offset:08X}  "), dim, Color32::TRANSPARENT);

                    let mut prev_sel = false;
                    for col in 0..BYTES_PER_ROW {
                        let off = row_offset + col;
                        let b = byte_at(off);
                        let sel = b.is_some() && is_sel(off);
                        if col > 0 {
                            let gap = if col == 8 { "  " } else { " " };
                            let bg = if prev_sel && sel {
                                sel_bg
                            } else {
                                Color32::TRANSPARENT
                            };
                            push(gap, text, bg);
                        }
                        match b {
                            Some(b) => {
                                let part = (self.part_at)(off).map(part_color);
                                let (fg, bg) = if sel {
                                    (sel_fg, sel_bg)
                                } else if hovered == Some(off) {
                                    (part.unwrap_or(text), hover_bg)
                                } else {
                                    (part.unwrap_or(text), Color32::TRANSPARENT)
                                };
                                push(&format!("{b:02X}"), fg, bg);
                            }
                            None => push("  ", text, Color32::TRANSPARENT),
                        }
                        prev_sel = sel;
                    }
                    push("  ", text, Color32::TRANSPARENT);
                    for col in 0..BYTES_PER_ROW {
                        let off = row_offset + col;
                        match byte_at(off) {
                            Some(b) => {
                                let (fg, bg) = if is_sel(off) {
                                    (sel_fg, sel_bg)
                                } else if hovered == Some(off) {
                                    (text, hover_bg)
                                } else {
                                    (text, Color32::TRANSPARENT)
                                };
                                push(&printable(b).to_string(), fg, bg);
                            }
                            None => push(" ", text, Color32::TRANSPARENT),
                        }
                    }
                    ui.add(egui::Label::new(job).selectable(false).extend());
                }

                // Dragging past the top or bottom edge scrolls and extends.
                if let (Some(sel), Some(p)) = (
                    state.selection.as_mut(),
                    pointer.or(ui.input(|i| i.pointer.interact_pos())),
                ) && sel.dragging
                    && down
                {
                    if p.y < clip.top() {
                        if let Some(off) = table.row_start(first_row) {
                            sel.cursor = clamp(off);
                        }
                        ui.scroll_with_delta(egui::vec2(0.0, row_height));
                        ui.ctx().request_repaint();
                    } else if p.y > clip.bottom() {
                        if let Some(off) = table.row_start(last_row + 1) {
                            sel.cursor = clamp(off.saturating_sub(1));
                        } else {
                            sel.cursor = last;
                        }
                        ui.scroll_with_delta(egui::vec2(0.0, -row_height));
                        ui.ctx().request_repaint();
                    }
                }
            });
        });

        if let Some(sel) = state.selection.as_mut()
            && !down
        {
            sel.dragging = false;
        }

        // Focus: a press inside takes it, a press elsewhere gives it up;
        // drawn while focused keeps it fresh.
        let now = ui.ctx().cumulative_frame_nr();
        let inside = pointer.is_some_and(|p| grid_rect.contains(p));
        ui.ctx().data_mut(|d| {
            let owner = d.get_temp::<(egui::Id, u64)>(focus_id()).map(|(o, _)| o);
            if pressed && inside {
                d.insert_temp(focus_id(), (id, now));
            } else if owner == Some(id) {
                if pressed {
                    d.remove::<(egui::Id, u64)>(focus_id());
                } else {
                    d.insert_temp(focus_id(), (id, now));
                }
            }
        });
        let focused = ui
            .ctx()
            .data(|d| d.get_temp::<(egui::Id, u64)>(focus_id()))
            .is_some_and(|(owner, _)| owner == id);

        // Ctrl+C copies the selection, as hex or text depending on the column
        // it was made in — only from the grid clicked last.
        if focused
            && let Some(sel) = state.selection
            && !ui.ctx().text_edit_focused()
        {
            let copy = ui.ctx().input_mut(|i| {
                let via_event = i.events.iter().any(|e| matches!(e, egui::Event::Copy));
                i.events.retain(|e| !matches!(e, egui::Event::Copy));
                via_event || i.consume_key(egui::Modifiers::COMMAND, egui::Key::C)
            });
            let range = sel.range();
            if copy && range.end() - range.start() < COPY_LIMIT {
                ui.ctx()
                    .copy_text(selection_text(self.bytes, range, sel.side));
            }
        }
        response
    }
}

/// The selection line under a grid's toolbar: the range, its size and the
/// copy buttons, or a hint. Always one line, so the rows do not jump.
pub fn selection_line(ui: &mut egui::Ui, bytes: &RawBytes, state: &HexGridState) {
    ui.horizontal(|ui| match state.selection {
        Some(sel) => {
            let range = sel.range();
            let n = range.end() - range.start() + 1;
            let missing = n - kept_count(bytes, range.clone());
            ui.label(
                RichText::new(format!(
                    "Selected: 0x{:08X}–0x{:08X}  ({n} byte{})",
                    range.start(),
                    range.end(),
                    if n == 1 { "" } else { "s" },
                ))
                .monospace(),
            );
            let can_copy = n <= COPY_LIMIT;
            for (label, side) in [("Copy hex", Side::Hex), ("Copy ASCII", Side::Ascii)] {
                if ui
                    .add_enabled(can_copy, egui::Button::new(label).small())
                    .on_disabled_hover_text(too_large())
                    .clicked()
                {
                    ui.ctx()
                        .copy_text(selection_text(bytes, range.clone(), side));
                }
            }
            if missing > 0 {
                ui.label(
                    RichText::new(format!("{missing} bytes not kept — copies the rest"))
                        .small()
                        .color(Color32::from_rgb(220, 150, 60)),
                );
            }
        }
        None => {
            ui.label(
                RichText::new(
                    "Drag over hex or ASCII to select · shift+click extends · Ctrl+C copies",
                )
                .small()
                .color(ui.visuals().weak_text_color()),
            );
        }
    });
}

pub fn too_large() -> String {
    format!("Larger than {} KiB", COPY_LIMIT / 1024)
}

fn kept_count(bytes: &RawBytes, range: RangeInclusive<usize>) -> usize {
    bytes
        .kept(*range.start()..range.end() + 1)
        .iter()
        .map(|(_, b)| b.len())
        .sum()
}

/// The byte column under character position `cx` of a row, and whether it
/// is in the hex or the ASCII part. The offset column counts as the row's
/// first byte, the space between the parts as its last.
fn hit_column(cx: f32) -> (usize, Side) {
    if cx >= ASCII_START {
        return (
            ((cx - ASCII_START) as usize).min(BYTES_PER_ROW - 1),
            Side::Ascii,
        );
    }
    let t = (cx - HEX_START).max(0.0);
    // Each byte is "XX " (3 chars); one extra space before column 8.
    let col = if t < 24.0 {
        t / 3.0
    } else if t < 25.0 {
        7.0
    } else {
        8.0 + (t - 25.0) / 3.0
    };
    ((col as usize).min(BYTES_PER_ROW - 1), Side::Hex)
}

fn printable(b: u8) -> char {
    if (0x20..0x7F).contains(&b) {
        b as char
    } else {
        '.'
    }
}

/// The kept bytes of `range` (file offsets) as space-separated hex, or as
/// their ASCII column (non-printable bytes as `.`). Cut bytes are skipped.
pub fn selection_text(bytes: &RawBytes, range: RangeInclusive<usize>, side: Side) -> String {
    let pieces = bytes.kept(*range.start()..range.end().saturating_add(1));
    let all = pieces.iter().flat_map(|(_, b)| b.iter().copied());
    match side {
        Side::Hex => all
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(" "),
        Side::Ascii => all.map(printable).collect(),
    }
}

fn header_line() -> String {
    let mut s = String::from("Offset    ");
    for col in 0..BYTES_PER_ROW {
        if col == 8 {
            s.push(' ');
        }
        s.push_str(&format!("{col:02X} "));
    }
    s.push_str(" ASCII");
    s
}

/// A classic hex dump of `bytes`, which start at file offset `offset`.
/// Rows are aligned to 16-byte file offsets, like a hex editor shows them.
pub fn dump_text(offset: usize, bytes: &[u8]) -> String {
    let end = offset + bytes.len();
    let base = offset - offset % BYTES_PER_ROW;
    let mut out = String::new();
    let mut row_offset = base;
    while row_offset < end {
        out.push_str(&format!("{row_offset:08X}  "));
        let mut ascii = String::new();
        for col in 0..BYTES_PER_ROW {
            if col == 8 {
                out.push(' ');
            }
            let abs = row_offset + col;
            match abs.checked_sub(offset).and_then(|i| bytes.get(i)) {
                Some(&b) => {
                    out.push_str(&format!("{b:02X} "));
                    ascii.push(printable(b));
                }
                None => {
                    out.push_str("   ");
                    ascii.push(' ');
                }
            }
        }
        out.push(' ');
        out.push_str(ascii.trim_end());
        out.push('\n');
        row_offset += BYTES_PER_ROW;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;

    #[test]
    fn the_dump_is_aligned_to_file_offsets() {
        // Three bytes at offset 0x1E straddle a row boundary.
        let dump = dump_text(0x1E, b"AB\x01");
        let lines: Vec<&str> = dump.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].starts_with("00000010  "), "{}", lines[0]);
        assert!(lines[0].contains("41 42 "), "{}", lines[0]);
        assert!(lines[0].ends_with(" AB"), "{}", lines[0]);
        assert!(lines[1].starts_with("00000020  01 "), "{}", lines[1]);
        assert!(lines[1].ends_with(" ."), "{}", lines[1]);
    }

    /// The hit columns must agree with where the dump (and the grid, which
    /// uses the same layout) puts each byte.
    #[test]
    fn hit_columns_match_the_row_layout() {
        let row = dump_text(0, &(0u8..16).collect::<Vec<_>>());
        let row = row.lines().next().unwrap();
        for col in 0..16 {
            let hex = format!("{col:02X}");
            let at = row[10..].find(&hex).unwrap() + 10;
            // Both characters of the byte, and the space after it.
            for cx in [at, at + 1] {
                assert_eq!(
                    hit_column(cx as f32 + 0.5),
                    (col, Side::Hex),
                    "hex {col} at {cx}"
                );
            }
            assert_eq!(
                hit_column(ASCII_START + col as f32 + 0.5),
                (col, Side::Ascii)
            );
        }
        // Left of the bytes: the row's first one; past the end: the last.
        assert_eq!(hit_column(2.0), (0, Side::Hex));
        assert_eq!(hit_column(ASCII_START + 40.0), (15, Side::Ascii));
    }

    fn sparse() -> RawBytes {
        RawBytes::Sparse {
            len: 0x30000,
            segments: vec![
                (0, Bytes::from(vec![0x41u8; 0x105])),
                (0x20005, Bytes::from(vec![0x42u8; 0x30000 - 0x20005])),
            ],
        }
    }

    #[test]
    fn a_selection_copies_kept_bytes_as_hex_or_text() {
        let bytes = RawBytes::Full(Bytes::from_static(b"\x10\x00PAT\x01"));
        assert_eq!(selection_text(&bytes, 1..=4, Side::Hex), "00 50 41 54");
        assert_eq!(selection_text(&bytes, 0..=5, Side::Ascii), "..PAT.");
        assert_eq!(selection_text(&bytes, 4..=9, Side::Hex), "54 01");
        // Across a cut: only the kept bytes.
        assert_eq!(
            selection_text(&sparse(), 0x103..=0x20006, Side::Ascii),
            "AABB"
        );
        assert_eq!(kept_count(&sparse(), 0x103..=0x20006), 4);
    }

    #[test]
    fn rows_and_offsets_round_trip_around_a_cut() {
        let bytes = sparse();
        let table = RowTable::new(0..bytes.len(), &bytes.gaps());
        // 0..0x105: 17 rows; the cut: 1; 0x20000..0x30000: 0x1000 rows.
        assert_eq!(table.rows, 17 + 1 + 0x1000);
        assert_eq!(table.row(0), Some(RowKind::Bytes(0)));
        assert_eq!(table.row(16), Some(RowKind::Bytes(0x100)));
        assert_eq!(table.row(17), Some(RowKind::Gap(0x105..0x20005)));
        assert_eq!(table.row(18), Some(RowKind::Bytes(0x20000)));
        for off in [0, 0x10, 0x104, 0x105, 0x1FFFF, 0x20005, 0x2FFFF] {
            let row = table.row_of(off);
            let start = table.row_start(row).unwrap();
            match table.row(row).unwrap() {
                RowKind::Bytes(o) => assert!(o <= off && off < o + 16, "{off:X}"),
                RowKind::Gap(r) => assert!(r.contains(&off) && start == r.start, "{off:X}"),
            }
        }
        // One element: rows aligned to the file, cut clipped to the range.
        let table = RowTable::new(0xF8..0x20010, &bytes.gaps());
        assert_eq!(table.row(0), Some(RowKind::Bytes(0xF0)));
        assert_eq!(table.row(2), Some(RowKind::Gap(0x105..0x20005)));
        assert_eq!(table.row(3), Some(RowKind::Bytes(0x20000)));
        assert_eq!(table.rows, 2 + 1 + 1);
    }
}
