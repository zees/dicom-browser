//! The instance hex pane (plan-74 §6): the whole instance's bytes, docked
//! below the attribute tree and linked to it both ways.
//!
//! - Tree → hex: selecting rows selects their bytes, first element's first
//!   byte to last element's last, and scrolls there.
//! - Hex → tree: a click on a byte selects the row of the element it belongs
//!   to, expanding the sequences above it.
//!
//! The bytes are the viewer's [`RawInstance`]: the file (mapped once the pane
//! or a detail *Hex* tab first needs it, on a worker that also scans it) or
//! what the archive sent, already cut and scanned. The viewer drops its
//! mapping before its own save, so the save can replace the file.

use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;

use egui::{Color32, RichText};

use super::AttributeEditorDialog;
use super::helpers::{collect_visible_rows, expand_to_path};
use crate::dicomhelper::dicom_edit::AttrPath;
use crate::dicomhelper::dicom_file::{AttrNode, NodeValue};
use crate::dicomhelper::raw_bytes::{RawInstance, RawOrigin};
use crate::dicomhelper::raw_layout::{Part, RawLayout};
use crate::ui::hex_grid::{self, HexGrid, HexGridState, Selection};

type Prepared = Result<RawInstance, (RawInstance, String)>;

const WARN: Color32 = Color32::from_rgb(220, 150, 60);
const ERROR: Color32 = Color32::from_rgb(200, 60, 60);

/// Why an instance view has no bytes, as the disabled *Hex* button says.
pub(super) const NO_BYTES: &str = "This connection delivers the instance without its DICOM \
     encoding (DICOM JSON): there are no bytes to show.";

#[derive(Default)]
enum Source {
    /// Not an instance view (trace, diff, …): no *Hex* button.
    #[default]
    None,
    /// An instance view without bytes: the button is disabled, saying why.
    Unavailable(String),
    /// Bytes not mapped or scanned yet.
    Idle(RawInstance),
    Preparing(mpsc::Receiver<Prepared>),
    Ready(Arc<RawInstance>),
    Failed(String),
}

/// What a detail *Hex* tab learns from the pane's bytes.
pub(super) enum BytesStatus<'a> {
    None(&'a str),
    Pending,
    Ready(&'a Arc<RawInstance>),
    Failed(&'a str),
}

#[derive(Default)]
pub(super) struct HexPaneState {
    pub(super) open: bool,
    source: Source,
    /// Set for a file source: what to map again after a save.
    file: Option<(PathBuf, RawOrigin, String)>,
    grid: HexGridState,
    /// The tree selection last pushed to the grid (or set by a click in it).
    synced: Option<SelPair>,
    /// Why the last linking step did nothing.
    note: Option<String>,
    /// Legend of the whole file, computed once.
    parts: Option<Vec<Part>>,
    /// The info panel (origin, warnings, legend) is folded away.
    info_folded: bool,
}

type SelPair = (Option<(usize, usize)>, Option<(usize, usize)>);

impl HexPaneState {
    fn reset_view(&mut self) {
        self.grid = HexGridState::default();
        self.synced = None;
        self.note = None;
        self.parts = None;
    }

    /// Bytes for an instance view, or why there are none.
    pub(super) fn set_source(&mut self, raw: Option<RawInstance>) {
        self.reset_view();
        match raw {
            Some(raw) => {
                self.file = raw
                    .bytes
                    .path()
                    .map(|p| (p.to_owned(), raw.origin, raw.transfer_syntax.clone()));
                self.source = if raw.is_ready() {
                    Source::Ready(Arc::new(raw))
                } else {
                    Source::Idle(raw)
                };
            }
            None => {
                self.file = None;
                self.source = Source::Unavailable(NO_BYTES.to_owned());
            }
        }
    }

    /// A file on disk: mapped when first needed.
    pub(super) fn set_file(&mut self, path: PathBuf, origin: RawOrigin, transfer_syntax: &str) {
        self.set_source(Some(RawInstance::file(path, origin, transfer_syntax)));
    }

    /// Not an instance view.
    pub(super) fn clear(&mut self) {
        self.reset_view();
        self.file = None;
        self.source = Source::None;
    }

    pub(super) fn has_source(&self) -> bool {
        !matches!(self.source, Source::None)
    }

    /// Whether any bytes source is there (the *Hex* tab is possible).
    pub(super) fn has_bytes(&self) -> bool {
        !matches!(self.source, Source::None | Source::Unavailable(_))
    }

    /// Drop the mapping (before the viewer's save replaces the file) but
    /// keep the file to map again. Received bytes are kept.
    pub(super) fn release_file(&mut self) {
        if let Some((path, origin, ts)) = self.file.clone() {
            self.reset_view();
            self.source = Source::Idle(RawInstance::file(path, origin, &ts));
        }
    }

    /// Start mapping and scanning on a worker, if that has not happened.
    pub(super) fn ensure_started(&mut self, ctx: &egui::Context) {
        if !matches!(self.source, Source::Idle(_)) {
            return;
        }
        let Source::Idle(raw) = std::mem::take(&mut self.source) else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(raw.prepare());
            ctx.request_repaint();
        });
        self.source = Source::Preparing(rx);
    }

    /// Take the worker's result once it has arrived.
    pub(super) fn poll(&mut self) {
        let Source::Preparing(rx) = &self.source else {
            return;
        };
        self.source = match rx.try_recv() {
            Ok(Ok(raw)) => Source::Ready(Arc::new(raw)),
            Ok(Err((_, msg))) => Source::Failed(msg),
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                Source::Failed("Reading the bytes failed unexpectedly.".to_owned())
            }
        };
    }

    pub(super) fn status(&self) -> BytesStatus<'_> {
        match &self.source {
            Source::None => BytesStatus::None(
                "The hex view needs the instance's encoded bytes; this object is held in \
                 memory.",
            ),
            Source::Unavailable(why) => BytesStatus::None(why),
            Source::Idle(_) | Source::Preparing(_) => BytesStatus::Pending,
            Source::Ready(raw) => BytesStatus::Ready(raw),
            Source::Failed(msg) => BytesStatus::Failed(msg),
        }
    }
}

/// `part_at` for a grid over `layout`.
pub(super) fn part_lookup(layout: &RawLayout) -> impl Fn(usize) -> Option<Part> + '_ {
    |off| layout.headers.part_at(off)
}

/// The placeholder text of a cut range: its size and the element it is in.
pub(super) fn cut_label(layout: &RawLayout, range: Range<usize>) -> String {
    let size = fmt_size(range.len());
    match layout.element_at(range.start).and_then(|(p, _)| p.leaf) {
        Some(tag) => format!(
            "{size} of ({:04X},{:04X}) not kept",
            tag.group(),
            tag.element()
        ),
        None => format!("{size} not kept"),
    }
}

fn fmt_size(n: usize) -> String {
    const KIB: f64 = 1024.0;
    let f = n as f64;
    if f >= KIB * KIB * KIB {
        format!("{:.1} GB", f / (KIB * KIB * KIB))
    } else if f >= KIB * KIB {
        format!("{:.1} MB", f / (KIB * KIB))
    } else if f >= KIB {
        format!("{:.1} KB", f / KIB)
    } else {
        format!("{n} bytes")
    }
}

fn path_label(path: &AttrPath) -> String {
    let mut s = String::new();
    for (seq, index) in &path.items {
        s.push_str(&format!(
            "({:04X},{:04X})[{}] > ",
            seq.group(),
            seq.element(),
            index + 1
        ));
    }
    match path.leaf {
        Some(tag) => s.push_str(&format!("({:04X},{:04X})", tag.group(), tag.element())),
        None => s.push_str("item"),
    }
    s
}

impl AttributeEditorDialog {
    /// Give an instance view its bytes, or `None` when the backend had none
    /// (DICOM JSON). A file the view was opened from is kept.
    pub fn set_raw(&mut self, raw: Option<RawInstance>) {
        if raw.is_none() && self.hex_pane.has_bytes() {
            return;
        }
        self.hex_pane.set_source(raw);
        for d in &mut self.detail_dialogs {
            d.hex = Default::default();
        }
    }

    /// Drop every mapping of the file (pane and detail tabs) before a save.
    pub(super) fn release_hex_bytes(&mut self) {
        self.hex_pane.release_file();
        for d in &mut self.detail_dialogs {
            d.hex = Default::default();
        }
    }

    /// The *Hex* toggle, for instance views.
    pub(super) fn show_hex_toggle(&mut self, ui: &mut egui::Ui) {
        if !self.hex_pane.has_source() {
            return;
        }
        let available = self.hex_pane.has_bytes();
        let resp = ui
            .add_enabled(
                available,
                egui::Button::selectable(self.hex_pane.open, "🔢 Hex"),
            )
            .on_hover_text("The instance's bytes as stored, linked to the tree")
            .on_disabled_hover_text(match self.hex_pane.status() {
                BytesStatus::None(why) => why.to_owned(),
                _ => String::new(),
            });
        if resp.clicked() {
            self.hex_pane.open = !self.hex_pane.open;
            // Opening shows the current tree selection at once.
            self.hex_pane.synced = None;
        }
    }

    /// Whether the pane is shown below the tree.
    pub(super) fn hex_pane_visible(&self) -> bool {
        self.hex_pane.open && self.hex_pane.has_bytes()
    }

    /// The pane as the bottom-most panel, when open.
    pub(super) fn show_hex_pane(&mut self, ui: &mut egui::Ui) {
        if !self.hex_pane_visible() {
            return;
        }
        let default = (ui.available_height() * 0.4).max(160.0);
        egui::Panel::bottom("attr_hex_pane")
            .resizable(true)
            .min_size(120.0)
            .default_size(default)
            .show(ui, |ui| self.show_hex_pane_contents(ui));
    }

    /// Whether the tree selection moved since the pane last followed it —
    /// the pane then needs one more frame.
    pub(super) fn hex_pane_needs_sync(&self) -> bool {
        self.hex_pane.open
            && matches!(self.hex_pane.source, Source::Ready(_))
            && self.hex_pane.synced != Some((self.sel_anchor, self.sel_cursor))
    }

    fn show_hex_pane_contents(&mut self, ui: &mut egui::Ui) {
        if self.edit.saving {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Saving — the bytes are shown again once the file is written.");
            });
            return;
        }
        self.hex_pane.ensure_started(ui.ctx());
        self.hex_pane.poll();
        let raw = match &self.hex_pane.source {
            Source::Ready(raw) => Arc::clone(raw),
            Source::Failed(msg) => {
                ui.label(RichText::new(msg.as_str()).color(ERROR));
                return;
            }
            _ => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Reading the instance's bytes…");
                });
                return;
            }
        };
        let layout = raw.layout.clone().unwrap_or_default();

        self.sync_tree_to_hex(&layout);

        let parts = self
            .hex_pane
            .parts
            .get_or_insert_with(|| layout.headers.parts_in(0..raw.bytes.len()))
            .clone();
        let mut folded = self.hex_pane.info_folded;
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(egui::Button::selectable(!folded, "☰"))
                    .on_hover_text(if folded {
                        "Show the bytes' origin, warnings and legend"
                    } else {
                        "Hide the bytes' origin, warnings and legend"
                    })
                    .clicked()
                {
                    folded = !folded;
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    hex_grid::selection_line(ui, &raw.bytes, &self.hex_pane.grid);
                });
            });
        });
        self.hex_pane.info_folded = folded;
        ui.separator();
        if !folded {
            egui::Panel::right("attr_hex_pane_info")
                .resizable(true)
                .min_size(160.0)
                .default_size(240.0)
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("attr_hex_pane_info_scroll")
                        .show(ui, |ui| {
                            self.show_hex_info(ui, &raw, &layout);
                            ui.separator();
                            ui.strong("Legend");
                            hex_grid::legend(ui, &parts);
                        });
                });
        }

        let part_at = part_lookup(&layout);
        let gap_label = |range: Range<usize>| cut_label(&layout, range);
        let response = HexGrid {
            id_salt: "attr_hex_pane_grid",
            bytes: &raw.bytes,
            range: 0..raw.bytes.len(),
            part_at: &part_at,
            gap_label: &gap_label,
        }
        .show(ui, &mut self.hex_pane.grid);

        if let Some(off) = response.clicked {
            self.select_tree_at(&layout, off);
        }
    }

    /// The info panel's top: where the bytes come from, and any warnings.
    fn show_hex_info(&self, ui: &mut egui::Ui, raw: &RawInstance, layout: &RawLayout) {
        let path = raw.bytes.path().map(|p| p.display().to_string());
        let (origin, banner) = match raw.origin {
            RawOrigin::File => (format!("File: {}", path.unwrap_or_default()), None),
            RawOrigin::Received { via } => (
                format!("Received via {}", via.label()),
                via.has_local_meta().then_some(
                    "DIMSE carries no file meta group: the one shown was built locally; the \
                     data set after it is exactly as received.",
                ),
            ),
            RawOrigin::Cached { as_received: true } => ("Cached, as received".to_owned(), None),
            RawOrigin::Cached { as_received: false } => (
                "Cached, re-encoded".to_owned(),
                Some(
                    "Cached before byte-exact caching: dicom-browser re-encoded this copy, so \
                     its bytes may differ from what the archive sent. It ages out normally.",
                ),
            ),
        };
        let ts = raw.transfer_syntax.trim_end_matches('\0').trim();
        let ts_label = crate::config::resolve_uid_label(ts).unwrap_or_else(|| ts.to_owned());
        let gaps = raw.bytes.gaps();
        let o = ui.label(RichText::new(origin).small());
        if let Some(p) = raw.bytes.path() {
            o.on_hover_text(p.display().to_string());
        }
        ui.label(RichText::new(ts_label).small()).on_hover_text(ts);
        ui.label(RichText::new(fmt_size(raw.bytes.len())).small());
        if !gaps.is_empty() {
            let cut: usize = gaps.iter().map(|g| g.len()).sum();
            ui.label(
                RichText::new(format!(
                    "{} of {} large value(s) not kept",
                    fmt_size(cut),
                    gaps.len()
                ))
                .small()
                .color(WARN),
            )
            .on_hover_text(format!(
                "Received bytes are kept with every value over {} cut to its first {}; \
                 all headers and offsets are exact.",
                fmt_size(crate::dicomhelper::raw_bytes::CUT_ABOVE),
                fmt_size(crate::dicomhelper::raw_bytes::KEEP)
            ));
        }
        if let Some(banner) = banner {
            ui.label(RichText::new(format!("ⓘ {banner}")).small().color(WARN));
        }
        if let Some((offset, msg)) = &layout.error {
            ui.label(
                RichText::new(format!(
                    "⚠ Structure unreadable from offset 0x{offset:X}: {msg} Bytes after it are \
                     not coloured."
                ))
                .small()
                .color(ERROR),
            );
        }
        if self
            .file
            .as_ref()
            .is_some_and(|f| !f.pending_ops().is_empty())
        {
            ui.label(
                RichText::new(
                    "⚠ Bytes from the file on disk: unsaved edits are not reflected here.",
                )
                .small()
                .color(WARN),
            );
        }
        if let Some(note) = &self.hex_pane.note {
            ui.label(RichText::new(note.as_str()).small().color(WARN));
        }
    }

    fn tree(&self) -> Option<&[AttrNode]> {
        match (&self.file, &self.view_tree) {
            (Some(f), _) => Some(&f.tree),
            (None, Some(t)) => Some(t),
            (None, None) => None,
        }
    }

    /// Tree → hex: when the row selection changed, select its bytes.
    fn sync_tree_to_hex(&mut self, layout: &RawLayout) {
        let current = (self.sel_anchor, self.sel_cursor);
        if self.hex_pane.synced == Some(current) {
            return;
        }
        self.hex_pane.synced = Some(current);
        let (Some(a), Some(c)) = current else {
            return;
        };
        // Row 0 is the header row; rows are 1-based.
        let (lo, hi) = (a.0.min(c.0).max(1), a.0.max(c.0));
        if hi < lo {
            return;
        }
        let Some(tree) = self.tree() else {
            return;
        };
        let rows = collect_visible_rows(tree, 0);
        let path_of = |r: usize| rows.get(r - 1).map(|(n, _)| n.path.clone());
        let (Some(first), Some(last)) = (path_of(lo), path_of(hi)) else {
            return;
        };
        match (layout.span(&first), layout.span(&last)) {
            (Some(f), Some(l)) => {
                let start = f.offset.min(l.offset);
                let end = f.end.max(l.end);
                if end > start {
                    self.hex_pane.grid.selection = Some(Selection::of(start..=end - 1));
                    self.hex_pane.grid.scroll_to = Some(f.offset);
                }
                self.hex_pane.note = None;
            }
            _ => {
                self.hex_pane.note = Some(
                    "The selected attribute is not in these bytes (added by an unsaved \
                     edit, or past a structure error)."
                        .to_owned(),
                );
            }
        }
    }

    /// Hex → tree: select the row of the element byte `off` belongs to.
    fn select_tree_at(&mut self, layout: &RawLayout, off: usize) {
        let Some(path) = layout.innermost_at(off).cloned() else {
            self.hex_pane.note = None;
            return;
        };
        let tree = match (&mut self.file, &mut self.view_tree) {
            (Some(f), _) => &mut f.tree,
            (None, Some(t)) => t,
            (None, None) => return,
        };
        if !expand_to_path(tree, &path) {
            self.hex_pane.note = Some(
                if path.items.is_empty() && path.leaf.is_some_and(|t| t.group() == 0x0002) {
                    format!(
                        "{} is in the file meta group, which the tree does not show.",
                        path_label(&path)
                    )
                } else {
                    format!("{} is not in the attribute tree.", path_label(&path))
                },
            );
            return;
        }
        let rows = collect_visible_rows(tree, 0);
        let Some((idx, node)) = rows
            .iter()
            .enumerate()
            .find(|(_, (n, _))| n.path == path && !matches!(n.value, NodeValue::Embedded { .. }))
            .map(|(i, (n, _))| (i, n.tag))
        else {
            return;
        };
        let cell = Some((idx + 1, 0));
        self.sel_anchor = cell;
        self.sel_cursor = cell;
        self.selected_tag = Some(node);
        // The byte selection stays as clicked: the tree now matches it.
        self.hex_pane.synced = Some((cell, cell));
        self.hex_pane.note = None;
        // Header = 22 px, rows = 20 px each (as the search does).
        self.search_scroll_to = Some((22.0 + idx as f32 * 20.0 - 150.0).max(0.0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_naturally() {
        assert_eq!(fmt_size(512), "512 bytes");
        assert_eq!(fmt_size(2048), "2.0 KB");
        assert_eq!(fmt_size(50_540_000), "48.2 MB");
    }
}
