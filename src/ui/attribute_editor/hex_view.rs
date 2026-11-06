//! The *Hex* tab of the Attribute Detail dialog: the bytes of one element
//! exactly as stored in the file — tag, VR, length and value, nothing
//! decoded. The span comes from [`raw_layout::scan`], which walks the file on
//! disk; the in-memory object is never re-encoded for this view.
//!
//! Bytes can be selected by dragging over either the hex or the ASCII
//! column (shift+click extends); the selection is marked in both.

use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::sync::mpsc;

use egui::text::LayoutJob;
use egui::{Color32, RichText, TextFormat};

use crate::dicomhelper::dicom_edit::AttrPath;
use crate::dicomhelper::raw_layout::{self, RawSpan};

const BYTES_PER_ROW: usize = 16;
/// Largest element / selection the copy actions copy (as text, ~3–4.5× the
/// bytes).
const COPY_LIMIT: usize = 1 << 20;

/// Row layout in characters: `OOOOOOOO  XX XX … XX  XX … XX  AAAA…`.
const HEX_START: f32 = 10.0;
const ASCII_START: f32 = 60.0;

const TAG_COLOR: Color32 = Color32::from_rgb(90, 150, 230);
const VR_COLOR: Color32 = Color32::from_rgb(220, 150, 60);
const RESERVED_COLOR: Color32 = Color32::from_gray(130);
const LENGTH_COLOR: Color32 = Color32::from_rgb(80, 180, 110);

#[derive(Default)]
pub(super) enum HexState {
    /// Not requested yet: the file is only read once the tab is opened.
    #[default]
    Idle,
    Loading(mpsc::Receiver<Result<HexData, String>>),
    Ready(HexData),
    Failed(String),
}

pub(super) struct HexData {
    span: RawSpan,
    /// The element's bytes, `span.offset..span.end` of the file.
    bytes: Vec<u8>,
    file: PathBuf,
    /// The in-memory object has edits the file does not have yet.
    unsaved_edits: bool,
    selection: Option<Selection>,
}

/// Which column a selection was made in — decides what Ctrl+C copies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Hex,
    Ascii,
}

/// A byte range, as indices into [`HexData::bytes`].
#[derive(Debug, Clone, Copy)]
struct Selection {
    anchor: usize,
    cursor: usize,
    side: Side,
    /// The primary button went down on a byte and is still held.
    dragging: bool,
}

impl Selection {
    fn range(&self) -> RangeInclusive<usize> {
        self.anchor.min(self.cursor)..=self.anchor.max(self.cursor)
    }
}

/// What the hex view reads: the file the object was loaded from.
pub(super) struct HexSource {
    pub file: PathBuf,
    pub transfer_syntax: String,
    pub unsaved_edits: bool,
}

/// Read and walk the file on a worker thread; the dialog polls the result.
pub(super) fn start(ctx: &egui::Context, source: HexSource, path: AttrPath) -> HexState {
    let (tx, rx) = mpsc::channel();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let _ = tx.send(load(source, &path));
        ctx.request_repaint();
    });
    HexState::Loading(rx)
}

fn load(source: HexSource, path: &AttrPath) -> Result<HexData, String> {
    let bytes = std::fs::read(&source.file)
        .map_err(|e| format!("Could not read {}: {e}", source.file.display()))?;
    let layout = raw_layout::scan(&bytes, &source.transfer_syntax);
    let Some(span) = layout.span(path).cloned() else {
        return Err(match layout.error {
            Some((offset, msg)) => format!(
                "The attribute was not reached: reading the file's structure stopped at \
                 offset 0x{offset:X} ({offset}).\n\n{msg}"
            ),
            None if source.unsaved_edits => "The attribute is not in the file on disk. It was \
                 probably added by an edit that has not been saved yet."
                .to_owned(),
            None => "The attribute was not found in the file on disk.".to_owned(),
        });
    };
    Ok(HexData {
        bytes: bytes[span.offset..span.end].to_vec(),
        span,
        file: source.file,
        unsaved_edits: source.unsaved_edits,
        selection: None,
    })
}

/// Take the worker's result once it has arrived.
pub(super) fn poll(state: &mut HexState) {
    let HexState::Loading(rx) = state else {
        return;
    };
    match rx.try_recv() {
        Ok(Ok(data)) => *state = HexState::Ready(data),
        Ok(Err(e)) => *state = HexState::Failed(e),
        Err(mpsc::TryRecvError::Empty) => {}
        Err(mpsc::TryRecvError::Disconnected) => {
            *state = HexState::Failed("Reading the file failed unexpectedly.".to_owned());
        }
    }
}

pub(super) fn show(ui: &mut egui::Ui, state: &mut HexState) {
    match state {
        HexState::Idle | HexState::Loading(_) => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Reading file…");
            });
        }
        HexState::Failed(msg) => {
            ui.label(RichText::new(msg.as_str()).color(Color32::from_rgb(200, 60, 60)));
        }
        HexState::Ready(data) => show_data(ui, data),
    }
}

fn show_data(ui: &mut egui::Ui, data: &mut HexData) {
    show_summary(ui, data);
    show_toolbar(ui, data);
    ui.separator();
    show_rows(ui, data);
}

fn show_summary(ui: &mut egui::Ui, data: &HexData) {
    let span = &data.span;
    let value_len = span.len() - span.header_len;

    egui::Grid::new("attr_hex_meta")
        .num_columns(2)
        .spacing([16.0, 2.0])
        .show(ui, |ui| {
            ui.strong("File offset:");
            ui.label(
                RichText::new(format!("0x{:08X}  ({})", span.offset, span.offset)).monospace(),
            )
            .on_hover_text(data.file.display().to_string());
            ui.end_row();
            ui.strong("Encoding:");
            ui.label(span.encoding.label());
            ui.end_row();
            if let Some(vr) = span.vr {
                ui.strong("VR in file:");
                ui.label(RichText::new(String::from_utf8_lossy(&vr)).monospace());
                ui.end_row();
            }
            ui.strong("Length field:");
            ui.label(
                RichText::new(if span.undefined_length() {
                    "0xFFFFFFFF  (undefined length)".to_owned()
                } else {
                    format!("0x{:X}  ({})", span.length_field, span.length_field)
                })
                .monospace(),
            );
            ui.end_row();
            ui.strong("Bytes:");
            ui.label(format!(
                "{} header + {} value = {} total",
                span.header_len,
                value_len,
                span.len()
            ));
            ui.end_row();
        });

    if !span.undefined_length() && span.length_field % 2 == 1 {
        ui.label(
            RichText::new("⚠ Odd value length — PS3.5 7.1.1 requires an even length.")
                .color(Color32::from_rgb(220, 150, 60)),
        );
    }
    if data.unsaved_edits {
        ui.label(
            RichText::new("⚠ Bytes from the file on disk: unsaved edits are not reflected here.")
                .color(Color32::from_rgb(220, 150, 60)),
        );
    }
}

fn show_toolbar(ui: &mut egui::Ui, data: &HexData) {
    let span = &data.span;
    ui.horizontal(|ui| {
        legend(ui, "Tag", TAG_COLOR);
        if span.vr.is_some() {
            legend(ui, "VR", VR_COLOR);
            if span.header_len == 12 {
                legend(ui, "Reserved", RESERVED_COLOR);
            }
        }
        legend(ui, "Length", LENGTH_COLOR);
        legend(ui, "Value", ui.visuals().text_color());
        ui.separator();
        let btn = ui
            .add_enabled(
                span.len() <= COPY_LIMIT,
                egui::Button::new("📋 Copy hex dump"),
            )
            .on_hover_text("Copy the whole element: offsets, hex bytes and ASCII")
            .on_disabled_hover_text(too_large());
        if btn.clicked() {
            ui.ctx().copy_text(dump_text(span.offset, &data.bytes));
        }
    });

    // The selection line is always there, so the rows do not jump when a
    // selection appears.
    ui.horizontal(|ui| match data.selection {
        Some(sel) => {
            let range = sel.range();
            let n = range.end() - range.start() + 1;
            ui.label(
                RichText::new(format!(
                    "Selected: 0x{:08X}–0x{:08X}  ({n} byte{})",
                    span.offset + range.start(),
                    span.offset + range.end(),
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
                        .copy_text(selection_text(&data.bytes, range.clone(), side));
                }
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

fn too_large() -> String {
    format!("Larger than {} KiB", COPY_LIMIT / 1024)
}

/// The byte rows, with pointer selection. Only visible rows are laid out.
fn show_rows(ui: &mut egui::Ui, data: &mut HexData) {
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
    // The pointer only acts on this dialog when it is on top there.
    let layer = ui.layer_id();
    let pointer = pointer.filter(|&p| ui.ctx().layer_id_at(p) == Some(layer));

    let span = data.span.clone();
    let last = data.bytes.len().saturating_sub(1);
    let base = span.offset - span.offset % BYTES_PER_ROW;
    let rows = (span.end - base).div_ceil(BYTES_PER_ROW);

    let sel_bg = ui.visuals().selection.bg_fill;
    let sel_fg = ui.visuals().selection.stroke.color;
    let hover_bg = ui.visuals().widgets.hovered.weak_bg_fill;

    ui.scope(|ui| {
        // Contiguous rows: a drag between two rows never falls in a gap.
        ui.spacing_mut().item_spacing.y = 0.0;
        egui::ScrollArea::both()
            .id_salt("attr_hex_scroll")
            .auto_shrink([false, false])
            .show_rows(ui, row_height, rows, |ui, range| {
                let clip = ui.clip_rect();
                let first_row = range.start;
                let last_row = range.end.saturating_sub(1);
                let mut hovered: Option<usize> = None;

                for r in range {
                    let row_offset = base + r * BYTES_PER_ROW;
                    let origin = ui.cursor().min;

                    // Hit-test before drawing, so this frame shows the result.
                    if let Some(p) = pointer.filter(|p| {
                        clip.contains(*p) && p.y >= origin.y && p.y < origin.y + row_height
                    }) {
                        let (col, side) = hit_column((p.x - origin.x) / char_w);
                        let rel = (row_offset + col).saturating_sub(span.offset).min(last);
                        hovered = Some(rel);
                        match &mut data.selection {
                            Some(sel) if pressed && shift => sel.cursor = rel,
                            _ if pressed => {
                                data.selection = Some(Selection {
                                    anchor: rel,
                                    cursor: rel,
                                    side,
                                    dragging: true,
                                });
                            }
                            Some(sel) if sel.dragging && down => sel.cursor = rel,
                            _ => {}
                        }
                    }

                    let selected = data.selection.map(|s| s.range());
                    let is_sel = |rel: usize| selected.as_ref().is_some_and(|s| s.contains(&rel));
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

                    let byte_at = |col: usize| {
                        (row_offset + col)
                            .checked_sub(span.offset)
                            .filter(|&rel| rel < data.bytes.len())
                    };
                    let mut prev_sel = false;
                    for col in 0..BYTES_PER_ROW {
                        let rel = byte_at(col);
                        let sel = rel.is_some_and(is_sel);
                        if col > 0 {
                            let gap = if col == 8 { "  " } else { " " };
                            let bg = if prev_sel && sel {
                                sel_bg
                            } else {
                                Color32::TRANSPARENT
                            };
                            push(gap, text, bg);
                        }
                        match rel {
                            Some(rel) => {
                                let b = data.bytes[rel];
                                let (fg, bg) = if sel {
                                    (sel_fg, sel_bg)
                                } else if hovered == Some(rel) {
                                    (byte_color(&span, rel).unwrap_or(text), hover_bg)
                                } else {
                                    (byte_color(&span, rel).unwrap_or(text), Color32::TRANSPARENT)
                                };
                                push(&format!("{b:02X}"), fg, bg);
                            }
                            None => push("  ", text, Color32::TRANSPARENT),
                        }
                        prev_sel = sel;
                    }
                    push("  ", text, Color32::TRANSPARENT);
                    for col in 0..BYTES_PER_ROW {
                        match byte_at(col) {
                            Some(rel) => {
                                let (fg, bg) = if is_sel(rel) {
                                    (sel_fg, sel_bg)
                                } else if hovered == Some(rel) {
                                    (text, hover_bg)
                                } else {
                                    (text, Color32::TRANSPARENT)
                                };
                                push(&printable(data.bytes[rel]).to_string(), fg, bg);
                            }
                            None => push(" ", text, Color32::TRANSPARENT),
                        }
                    }
                    ui.add(egui::Label::new(job).selectable(false).extend());
                }

                // Dragging past the top or bottom edge scrolls and extends.
                if let (Some(sel), Some(p)) = (
                    data.selection.as_mut(),
                    pointer.or(ui.input(|i| i.pointer.interact_pos())),
                ) && sel.dragging
                    && down
                {
                    if p.y < clip.top() {
                        sel.cursor = (base + first_row * BYTES_PER_ROW).saturating_sub(span.offset);
                        ui.scroll_with_delta(egui::vec2(0.0, row_height));
                        ui.ctx().request_repaint();
                    } else if p.y > clip.bottom() {
                        sel.cursor = (base + (last_row + 1) * BYTES_PER_ROW)
                            .saturating_sub(span.offset + 1)
                            .min(last);
                        ui.scroll_with_delta(egui::vec2(0.0, -row_height));
                        ui.ctx().request_repaint();
                    }
                }
            });
    });

    if let Some(sel) = data.selection.as_mut()
        && !down
    {
        sel.dragging = false;
    }

    // Ctrl+C copies the selection, as hex or text depending on the column it
    // was made in — only from the dialog on top.
    if let Some(sel) = data.selection
        && ui.ctx().top_layer_id() == Some(layer)
        && ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Copy)))
    {
        let range = sel.range();
        if range.end() - range.start() < COPY_LIMIT {
            ui.ctx()
                .copy_text(selection_text(&data.bytes, range, sel.side));
        }
    }
}

fn legend(ui: &mut egui::Ui, label: &str, color: Color32) {
    ui.label(RichText::new(format!("■ {label}")).color(color).small());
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

/// The header part a byte belongs to, by its position in the element;
/// `None` for value bytes.
fn byte_color(span: &RawSpan, rel: usize) -> Option<Color32> {
    if rel >= span.header_len {
        return None;
    }
    Some(match (rel, span.vr.is_some(), span.header_len) {
        (0..4, _, _) => TAG_COLOR,
        (4..6, true, _) => VR_COLOR,
        (6..8, true, 12) => RESERVED_COLOR,
        _ => LENGTH_COLOR,
    })
}

fn printable(b: u8) -> char {
    if (0x20..0x7F).contains(&b) {
        b as char
    } else {
        '.'
    }
}

/// The selected bytes as space-separated hex, or as their ASCII column
/// (non-printable bytes as `.`).
fn selection_text(bytes: &[u8], range: RangeInclusive<usize>, side: Side) -> String {
    let Some(sel) = bytes.get(range) else {
        return String::new();
    };
    match side {
        Side::Hex => sel
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(" "),
        Side::Ascii => sel.iter().map(|&b| printable(b)).collect(),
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
fn dump_text(offset: usize, bytes: &[u8]) -> String {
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

    /// The hit columns must agree with where the dump (and the view, which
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

    #[test]
    fn a_selection_copies_as_hex_or_text() {
        let bytes = b"\x10\x00PAT\x01";
        assert_eq!(selection_text(bytes, 1..=4, Side::Hex), "00 50 41 54");
        assert_eq!(selection_text(bytes, 0..=5, Side::Ascii), "..PAT.");
        assert_eq!(selection_text(bytes, 4..=9, Side::Hex), "");
    }
}
