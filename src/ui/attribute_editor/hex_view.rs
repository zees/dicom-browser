//! The *Hex* tab of the Attribute Detail dialog: the bytes of one element
//! exactly as stored — tag, VR, length and value, nothing decoded. The bytes
//! and their layout are the viewer's own ([`super::hex_pane`]): the file,
//! mapped, or what the archive sent. The in-memory object is never
//! re-encoded for this view.
//!
//! The grid itself is [`crate::ui::hex_grid`], shared with the hex pane.

use std::sync::Arc;

use egui::{Color32, RichText};

use super::hex_pane::{cut_label, part_lookup};
use crate::dicomhelper::dicom_edit::AttrPath;
use crate::dicomhelper::raw_bytes::RawInstance;
use crate::dicomhelper::raw_layout::{Part, RawSpan};
use crate::ui::hex_grid::{self, COPY_LIMIT, HexGrid, HexGridState};

#[derive(Default)]
pub(super) enum HexState {
    /// Not requested yet: the bytes are only read once the tab is opened.
    #[default]
    Idle,
    /// Waiting for the viewer's bytes to be mapped and scanned.
    Waiting,
    Ready(HexData),
    Failed(String),
}

pub(super) struct HexData {
    span: RawSpan,
    raw: Arc<RawInstance>,
    /// The in-memory object has edits the bytes do not have yet.
    unsaved_edits: bool,
    parts: Vec<Part>,
    grid: HexGridState,
}

/// The tab's state once the viewer's bytes are ready: the element's span,
/// or why it has none.
pub(super) fn load(raw: Arc<RawInstance>, path: &AttrPath, unsaved_edits: bool) -> HexState {
    let Some(layout) = raw.layout.clone() else {
        return HexState::Failed("The bytes have not been scanned.".to_owned());
    };
    let Some(span) = layout.span(path).cloned() else {
        return HexState::Failed(match &layout.error {
            Some((offset, msg)) => format!(
                "The attribute was not reached: reading the file's structure stopped at \
                 offset 0x{offset:X} ({offset}).\n\n{msg}"
            ),
            None if unsaved_edits => "The attribute is not in the file on disk. It was \
                 probably added by an edit that has not been saved yet."
                .to_owned(),
            None => "The attribute was not found in the instance's bytes.".to_owned(),
        });
    };
    let parts = layout.headers.parts_in(span.offset..span.end);
    HexState::Ready(HexData {
        span,
        raw,
        unsaved_edits,
        parts,
        grid: HexGridState::default(),
    })
}

pub(super) fn show(ui: &mut egui::Ui, state: &mut HexState, id: u64) {
    match state {
        HexState::Idle | HexState::Waiting => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Reading the instance's bytes…");
            });
        }
        HexState::Failed(msg) => {
            ui.label(RichText::new(msg.as_str()).color(Color32::from_rgb(200, 60, 60)));
        }
        HexState::Ready(data) => show_data(ui, data, id),
    }
}

fn show_data(ui: &mut egui::Ui, data: &mut HexData, id: u64) {
    show_summary(ui, data);
    show_toolbar(ui, data);
    hex_grid::selection_line(ui, &data.raw.bytes, &data.grid);
    ui.separator();
    let layout = data.raw.layout.clone().unwrap_or_default();
    let part_at = part_lookup(&layout);
    let gap_label = |range: std::ops::Range<usize>| cut_label(&layout, range);
    let salt = format!("attr_hex_scroll_{id}");
    HexGrid {
        id_salt: &salt,
        bytes: &data.raw.bytes,
        range: data.span.offset..data.span.end,
        part_at: &part_at,
        gap_label: &gap_label,
    }
    .show(ui, &mut data.grid);
}

fn show_summary(ui: &mut egui::Ui, data: &HexData) {
    let span = &data.span;
    let value_len = span.len() - span.header_len;

    egui::Grid::new("attr_hex_meta")
        .num_columns(2)
        .spacing([16.0, 2.0])
        .show(ui, |ui| {
            ui.strong("File offset:");
            let offset = ui.label(
                RichText::new(format!("0x{:08X}  ({})", span.offset, span.offset)).monospace(),
            );
            if let Some(path) = data.raw.bytes.path() {
                offset.on_hover_text(path.display().to_string());
            }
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
        hex_grid::legend(ui, &data.parts);
        ui.separator();
        // Only an element whose bytes are all kept can be dumped.
        let whole = data.raw.bytes.slice(span.offset..span.end);
        let btn = ui
            .add_enabled(
                span.len() <= COPY_LIMIT && whole.is_some(),
                egui::Button::new("📋 Copy hex dump"),
            )
            .on_hover_text("Copy the whole element: offsets, hex bytes and ASCII")
            .on_disabled_hover_text(if whole.is_none() {
                "Part of the element's value was not kept".to_owned()
            } else {
                hex_grid::too_large()
            });
        if btn.clicked()
            && let Some(bytes) = whole
        {
            ui.ctx().copy_text(hex_grid::dump_text(span.offset, bytes));
        }
    });
}
