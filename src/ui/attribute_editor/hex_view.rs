//! The *Hex* tab of the Attribute Detail dialog: the bytes of one element
//! exactly as stored in the file — tag, VR, length and value, nothing
//! decoded. The span comes from [`raw_layout::scan`], which walks the file on
//! disk; the in-memory object is never re-encoded for this view.

use std::path::PathBuf;
use std::sync::mpsc;

use egui::text::LayoutJob;
use egui::{Color32, RichText, TextFormat};

use crate::dicomhelper::dicom_edit::AttrPath;
use crate::dicomhelper::raw_layout::{self, RawSpan};

const BYTES_PER_ROW: usize = 16;
/// Largest element the *Copy hex dump* button copies (as text, ~4.5× the
/// bytes).
const COPY_LIMIT: usize = 1 << 20;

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

pub(super) fn show(ui: &mut egui::Ui, state: &HexState) {
    match state {
        HexState::Idle | HexState::Loading(_) => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Reading file…");
            });
        }
        HexState::Failed(msg) => {
            ui.label(RichText::new(msg).color(Color32::from_rgb(200, 60, 60)));
        }
        HexState::Ready(data) => show_data(ui, data),
    }
}

fn show_data(ui: &mut egui::Ui, data: &HexData) {
    let span = &data.span;
    let value_len = span.len() - span.header_len;

    egui::Grid::new("attr_hex_meta")
        .num_columns(2)
        .spacing([16.0, 2.0])
        .show(ui, |ui| {
            ui.strong("File offset:");
            ui.label(RichText::new(format!("0x{:08X}  ({})", span.offset, span.offset)).monospace())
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
            RichText::new(
                "⚠ Bytes from the file on disk: unsaved edits are not reflected here.",
            )
            .color(Color32::from_rgb(220, 150, 60)),
        );
    }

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
        let can_copy = span.len() <= COPY_LIMIT;
        let btn = ui
            .add_enabled(can_copy, egui::Button::new("📋 Copy hex dump"))
            .on_hover_text("Copy offsets, hex bytes and ASCII as text")
            .on_disabled_hover_text(format!(
                "Element is larger than {} KiB",
                COPY_LIMIT / 1024
            ));
        if btn.clicked() {
            ui.ctx().copy_text(dump_text(span.offset, &data.bytes));
        }
    });
    ui.separator();

    let font = egui::TextStyle::Monospace.resolve(ui.style());
    let dim = ui.visuals().weak_text_color();
    let text = ui.visuals().text_color();
    ui.label(RichText::new(header_line()).monospace().color(dim));

    let base = span.offset - span.offset % BYTES_PER_ROW;
    let rows = (span.end - base).div_ceil(BYTES_PER_ROW);
    let row_height = ui.text_style_height(&egui::TextStyle::Monospace);
    egui::ScrollArea::both()
        .id_salt("attr_hex_scroll")
        .auto_shrink([false, false])
        .show_rows(ui, row_height, rows, |ui, range| {
            for r in range {
                let row_offset = base + r * BYTES_PER_ROW;
                let mut job = LayoutJob::default();
                let mut push = |s: &str, color: Color32| {
                    job.append(s, 0.0, TextFormat::simple(font.clone(), color));
                };
                push(&format!("{row_offset:08X}  "), dim);
                let mut ascii = String::with_capacity(BYTES_PER_ROW);
                for col in 0..BYTES_PER_ROW {
                    if col == 8 {
                        push(" ", text);
                    }
                    let abs = row_offset + col;
                    match abs.checked_sub(span.offset).and_then(|i| data.bytes.get(i)) {
                        Some(&b) => {
                            let rel = abs - span.offset;
                            let color = byte_color(span, rel).unwrap_or(text);
                            push(&format!("{b:02X} "), color);
                            ascii.push(printable(b));
                        }
                        None => {
                            push("   ", text);
                            ascii.push(' ');
                        }
                    }
                }
                push(" ", text);
                push(&ascii, text);
                ui.label(job);
            }
        });
}

fn legend(ui: &mut egui::Ui, label: &str, color: Color32) {
    ui.label(RichText::new(format!("■ {label}")).color(color).small());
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
}
