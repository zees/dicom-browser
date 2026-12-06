//! Series grid ("lightbox") view: the second view mode of the MPR tab
//! (plan-82).
//!
//! Shows the acquired images of the series side by side in a 3×3 or 4×3
//! grid, read left to right and top to bottom, each labelled with its slice
//! coordinate in patient mm. The mouse wheel scrolls through the stack; a
//! stack indicator on the right edge shows which part of the series is on
//! screen. Ctrl+wheel zooms and left-drag pans — one view for every cell, so
//! the same region stays in view while scrolling; *Fit* in the header resets.
//!
//! The grid reads the tab's own [`ImageVolume`]: `data[z]` *is* the acquired
//! image (the volume keeps the acquisition grid; reformats are derived), so a
//! cell is one Z slot and nothing is loaded twice. Only slots that hold an
//! acquired instance become cells — a gap, or a neighbour's slice copied into
//! one, is not an image of this series. [`GridCells::slots`] is the only path
//! from a cell to the volume, so the "Z index is not a frame index" invariant
//! holds by construction.
//!
//! The cell list is the seam for a later frame-based source (mixed-orientation
//! series, a grid while the volume is still building): everything below it
//! addresses cells by position in that list, never by slot arithmetic.

use std::collections::HashMap;
use std::sync::{Arc, mpsc};

use egui::{
    Align2, Color32, FontId, Key, Pos2, Rect, RichText, Sense, Stroke, TextureHandle,
    TextureOptions, Vec2,
};

use crate::config::GridWheelStep;
use crate::model::{Cursor3D, ImageVolume, SliceOrigin};

use super::MprViewer;
use super::dose_layer::native_dose_layer;
use super::slice_extraction::{DoseOverlayParams, native_slice_image};
use super::structure_cache::draw_structure_overlays;
use super::types::{ContourViewSettings, Plane};
use super::viewport_render::labels::{
    AnatomicalPlane, TILT_OBLIQUE_DEG, anatomical_edge_labels, classify_plane, plane_title,
};

const TEXT_PRIMARY: Color32 = Color32::from_rgb(240, 240, 240);
const TEXT_MUTED: Color32 = Color32::from_rgb(170, 170, 170);
const COORD_COLOR: Color32 = Color32::from_rgb(255, 230, 140);
const LETTER_COLOR: Color32 = Color32::from_rgb(200, 220, 255);
const ACCENT: Color32 = Color32::from_rgb(120, 180, 255);
const GAP_TICK: Color32 = Color32::from_rgb(255, 150, 60);

/// How long the stack indicator stays fully visible after the last scroll
/// step, and how long it then takes to fade out.
const INDICATOR_HOLD_S: f64 = 1.5;
const INDICATOR_FADE_S: f64 = 0.3;
/// How long the W/L readout lingers after a right-drag, as in the MPR viewports.
const WL_READOUT_S: f64 = 3.0;
const HEADER_H: f32 = 28.0;
const TRACK_W: f32 = 10.0;
const CELL_GAP: f32 = 2.0;

// ---------------------------------------------------------------------------
// Mode, layout
// ---------------------------------------------------------------------------

/// Which view the series tab shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) enum ViewMode {
    /// The 2×2 MPR layout with the sidebar (default).
    #[default]
    Mpr,
    /// The image grid, covering the whole tab.
    Grid,
}

/// Grid size, columns × rows.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) enum GridLayout {
    #[default]
    ThreeByThree,
    FourByThree,
}

impl GridLayout {
    pub(super) fn cols(self) -> usize {
        match self {
            Self::ThreeByThree => 3,
            Self::FourByThree => 4,
        }
    }

    pub(super) fn rows(self) -> usize {
        3
    }

    pub(super) fn cells(self) -> usize {
        self.cols() * self.rows()
    }

    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::ThreeByThree => "3x3",
            Self::FourByThree => "4x3",
        }
    }

    pub(super) fn parse(s: &str) -> Option<Self> {
        match s {
            "3x3" => Some(Self::ThreeByThree),
            "4x3" => Some(Self::FourByThree),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::ThreeByThree => "3×3",
            Self::FourByThree => "4×3",
        }
    }
}

// ---------------------------------------------------------------------------
// The cell list
// ---------------------------------------------------------------------------

/// Which patient coordinate the cell label prints.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CoordAxis {
    X,
    Y,
    Z,
    /// Distance along the slice normal (oriented towards the reading start):
    /// a strongly oblique plane has no single patient axis that is honest.
    Normal,
}

impl CoordAxis {
    fn name(self) -> &'static str {
        match self {
            Self::X => "x",
            Self::Y => "y",
            Self::Z => "z",
            Self::Normal => "d",
        }
    }

    fn of(self, p: [f32; 3], normal: [f32; 3]) -> f32 {
        match self {
            Self::X => p[0],
            Self::Y => p[1],
            Self::Z => p[2],
            Self::Normal => dot(p, normal),
        }
    }
}

/// The patient direction (LPS) the reading order starts from: superior for a
/// transversal series, anterior for coronal, the patient's right for sagittal.
fn first_direction(plane: AnatomicalPlane) -> [f32; 3] {
    match plane {
        AnatomicalPlane::Transversal => [0.0, 0.0, 1.0],
        AnatomicalPlane::Coronal => [0.0, -1.0, 0.0],
        AnatomicalPlane::Sagittal => [-1.0, 0.0, 0.0],
    }
}

/// The labelled axis: the plane's own patient axis while the plane is at
/// most moderately tilted (a gantry-tilted CT still reads by `z`), the
/// distance along the normal once no single plane name is honest.
fn coord_axis(plane: AnatomicalPlane, tilt_deg: f32) -> CoordAxis {
    if tilt_deg > TILT_OBLIQUE_DEG {
        return CoordAxis::Normal;
    }
    match plane {
        AnatomicalPlane::Transversal => CoordAxis::Z,
        AnatomicalPlane::Coronal => CoordAxis::Y,
        AnatomicalPlane::Sagittal => CoordAxis::X,
    }
}

/// Z slots that hold an acquired instance. A `Blank` gap has no image, and a
/// `Copied` slot holds a neighbour's pixels, not an instance of its own — so
/// neither is a cell. `None` (a complete stack) is every slot.
fn acquired_slots(slice_source: Option<&[SliceOrigin]>, n_slots: usize) -> Vec<usize> {
    match slice_source {
        None => (0..n_slots).collect(),
        Some(src) => src
            .iter()
            .enumerate()
            .filter(|(_, o)| matches!(o, SliceOrigin::Instance(_)))
            .map(|(z, _)| z)
            .collect(),
    }
}

/// Reading order: slots by their position along `first`, largest first
/// (superior / anterior / right first), ties by slot. `reversed` flips the
/// whole list, so the reverse toggle mirrors it exactly.
fn order_slots(slots: &[(usize, [f32; 3])], first: [f32; 3], reversed: bool) -> Vec<usize> {
    let mut ordered: Vec<(usize, f32)> = slots.iter().map(|&(z, p)| (z, dot(p, first))).collect();
    ordered.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.0.cmp(&b.0))
    });
    let mut out: Vec<usize> = ordered.into_iter().map(|(z, _)| z).collect();
    if reversed {
        out.reverse();
    }
    out
}

/// `gap[k]`: a slot without an acquired image lies between cell `k` and
/// cell `k + 1`.
fn gaps_between(slots: &[usize]) -> Vec<bool> {
    slots.windows(2).map(|w| w[0].abs_diff(w[1]) > 1).collect()
}

fn format_coord(axis: CoordAxis, v: f32) -> String {
    format!("{} = {:.1} mm", axis.name(), v)
}

/// The images the grid shows, in reading order, with what is printed on them.
pub(super) struct GridCells {
    /// Z slot of each cell.
    slots: Vec<usize>,
    /// Patient mm (LPS) of each cell's image position (its first pixel).
    positions: Vec<[f32; 3]>,
    /// The printed coordinate of each cell, mm.
    coords: Vec<f32>,
    gap_after: Vec<bool>,
    axis: CoordAxis,
    plane_full: String,
    plane_detail: String,
    edge_letters: [&'static str; 4],
    /// Physical image size `(width, height)` in mm, for the aspect ratio.
    phys_mm: (f32, f32),
}

impl GridCells {
    fn build(vol: &ImageVolume, reversed: bool) -> Self {
        let iop = vol.iop_or_identity();
        let o = classify_plane(Plane::Axial, iop);
        let first = first_direction(o.nearest);
        let axis = coord_axis(o.nearest, o.tilt_deg);
        let normal = slice_normal(iop);
        // Orient the normal towards the reading start, so `d` falls along
        // the grid like `z` does on a transversal series.
        let normal = if dot(normal, first) < 0.0 {
            normal.map(|c| -c)
        } else {
            normal
        };

        let with_pos: Vec<(usize, [f32; 3])> =
            acquired_slots(vol.slice_source.as_deref(), vol.n_slices())
                .into_iter()
                .map(|z| (z, slot_position(vol, z)))
                .collect();
        let pos_of: HashMap<usize, [f32; 3]> = with_pos.iter().copied().collect();
        let slots = order_slots(&with_pos, first, reversed);
        let positions: Vec<[f32; 3]> = slots.iter().map(|z| pos_of[z]).collect();
        let coords = positions.iter().map(|&p| axis.of(p, normal)).collect();
        let title = plane_title(Plane::Axial, vol.iop);

        Self {
            gap_after: gaps_between(&slots),
            slots,
            positions,
            coords,
            axis,
            plane_full: title.full,
            plane_detail: title.detail,
            edge_letters: anatomical_edge_labels(iop),
            phys_mm: (
                vol.cols() as f32 * vol.geometry.col_mm(),
                vol.rows() as f32 * vol.geometry.row_mm(),
            ),
        }
    }

    fn len(&self) -> usize {
        self.slots.len()
    }

    /// `Images 37–48 / 120 · z 12.5 … −20.0 mm` for the visible window.
    fn window_readout(&self, first: usize, cells: usize) -> String {
        let n = self.len();
        if n == 0 {
            return String::new();
        }
        let last = (first + cells).min(n) - 1;
        format!(
            "Images {}–{} / {n} · {} {:.1} … {:.1} mm",
            first + 1,
            last + 1,
            self.axis.name(),
            self.coords[first],
            self.coords[last],
        )
    }
}

/// Patient mm of slot `z`'s image position: the plane the instance was
/// acquired in where the build measured it, else where the geometry puts the
/// slot. Always patient mm — never the MPR-local frame.
fn slot_position(vol: &ImageVolume, z: usize) -> [f32; 3] {
    let acquired = vol
        .slot_ipp_offsets_mm
        .as_ref()
        .and_then(|o| o.get(z).copied().flatten());
    match acquired {
        Some(offset) => {
            let n = slice_normal(vol.iop_or_identity());
            std::array::from_fn(|k| vol.origin[k] + offset * n[k])
        }
        None => vol.voxel_to_patient([0.0, 0.0, z as f32]),
    }
}

/// Unit slice normal (column cosines × row cosines) — the direction slot
/// index increases along.
fn slice_normal(iop: [f32; 6]) -> [f32; 3] {
    let n = super::geometry::cross3([iop[0], iop[1], iop[2]], [iop[3], iop[4], iop[5]]);
    let len = dot(n, n).sqrt();
    if len > 1e-6 {
        n.map(|c| c / len)
    } else {
        [0.0, 0.0, 1.0]
    }
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

// ---------------------------------------------------------------------------
// Window arithmetic (index of the upper-left cell)
// ---------------------------------------------------------------------------

/// Last valid upper-left index: the one that puts the last image in the
/// lower-right cell. Not row-aligned when `n` is not a multiple of `cols` —
/// that is the point.
fn max_first(n: usize, cells: usize) -> usize {
    n.saturating_sub(cells)
}

fn step_images(first: usize, delta: isize, n: usize, cells: usize) -> usize {
    let max = max_first(n, cells) as isize;
    (first as isize + delta).clamp(0, max) as usize
}

/// Step by whole rows. Stepping back from an unaligned position (the end of
/// a stack whose length is not a multiple of `cols`) lands on the row-aligned
/// position before it, so row stepping returns to its rhythm.
fn step_rows(first: usize, rows: isize, cols: usize, n: usize, cells: usize) -> usize {
    let max = max_first(n, cells);
    let mut f = first.min(max);
    if rows > 0 {
        f = (f + rows as usize * cols).min(max);
    } else {
        for _ in 0..rows.unsigned_abs() {
            f = if !f.is_multiple_of(cols) {
                f - f % cols
            } else {
                f.saturating_sub(cols)
            };
        }
    }
    f
}

/// The window showing the same images once the order is reversed.
fn mirrored_first(first: usize, n: usize, cells: usize) -> usize {
    n.saturating_sub(first + cells).min(max_first(n, cells))
}

/// The window that shows cell `k`, starting at `k`'s row.
fn first_showing(k: usize, cols: usize, n: usize, cells: usize) -> usize {
    (k - k % cols).min(max_first(n, cells))
}

/// The window centred on a stack-indicator position `frac` (0 = top).
fn first_from_track(frac: f32, n: usize, cells: usize) -> usize {
    let centre = frac.clamp(0.0, 1.0) * n as f32 - cells as f32 / 2.0;
    (centre.round().max(0.0) as usize).min(max_first(n, cells))
}

/// Longest a complete window is held on screen while the one scrolled to
/// renders; after that the new window shows with its missing cells empty, so
/// a slow render (or a long scrub) never freezes the grid.
const HOLD_MAX_S: f64 = 0.25;

/// Which window to draw this frame: the target once every one of its cells
/// has a texture, else the last complete window (`shown`) for up to
/// [`HOLD_MAX_S`]. A cell's texture only ever shows under its own label, so
/// holding the whole window, never single cells, is what keeps a scroll step
/// from blanking cells without showing an image as another.
fn window_to_draw(
    target: usize,
    target_ready: bool,
    shown: Option<usize>,
    held_for_s: f64,
) -> usize {
    match shown {
        Some(s) if !target_ready && held_for_s < HOLD_MAX_S => s,
        _ => target,
    }
}

/// Cell indices rendered ahead of a scroll: one page before and after the
/// visible window, so the next wheel or page step usually finds them ready.
fn prefetch_range(first: usize, n: usize, cells: usize) -> std::ops::Range<usize> {
    first.saturating_sub(cells)..(first + 2 * cells).min(n)
}

// ---------------------------------------------------------------------------
// Zoom and pan (one view shared by every cell)
// ---------------------------------------------------------------------------
//
// A cell draws its image at `fit · zoom` points per mm, centred at
// `cell.center() + pan_mm · fit · zoom`. The pan is in image mm, so it means
// the same thing in every cell and survives a layout change (which changes
// `fit`).

/// The pan after zooming from `zoom` to `new_zoom` with the pointer at
/// `offset` from the cell centre: the image point under the pointer stays put.
fn pan_after_zoom(pan_mm: Vec2, zoom: f32, new_zoom: f32, fit: f32, offset: Vec2) -> Vec2 {
    let under_pointer = offset / (fit * zoom) - pan_mm;
    offset / (fit * new_zoom) - under_pointer
}

/// Keep the image centre within the image's own half-extent of the cell
/// centre, so some of the image always stays in view.
fn clamp_pan(pan_mm: Vec2, phys_mm: (f32, f32)) -> Vec2 {
    let half = Vec2::new(phys_mm.0, phys_mm.1) / 2.0;
    Vec2::new(
        pan_mm.x.clamp(-half.x, half.x),
        pan_mm.y.clamp(-half.y, half.y),
    )
}

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

/// A cell texture, cached by slot so scrolling a row reuses the images that
/// stay on screen.
#[derive(Default)]
struct SlotTexture {
    tex: Option<TextureHandle>,
    /// `(wc, ww)` bits the texture was windowed with.
    wl: (u64, u64),
    pending: Option<(mpsc::Receiver<egui::ColorImage>, (u64, u64))>,
    /// The dose wash over this slot, once rendered for some dose state.
    dose: Option<DoseWash>,
    dose_pending: Option<(mpsc::Receiver<Option<DoseImage>>, u64)>,
}

/// A slot's rendered dose wash and the display-mm rectangle it covers.
type DoseImage = (egui::ColorImage, Rect);

/// A slot's dose wash, as last rendered.
struct DoseWash {
    /// [`DoseOverlayParams::signature`] it was rendered for.
    key: u64,
    /// The texture and its display-mm rectangle; `None` when the dose grid
    /// misses this slice (nothing to draw, nothing to re-render).
    layer: Option<(TextureHandle, Rect)>,
}

/// A window the grid drew complete, and what its index means.
#[derive(Clone, Copy, PartialEq, Eq)]
struct ShownWindow {
    first: usize,
    cells_key: (usize, bool),
    layout: GridLayout,
}

pub(super) struct GridViewState {
    pub(super) mode: ViewMode,
    pub(super) layout: GridLayout,
    pub(super) reversed: bool,
    pub(super) wheel_step: GridWheelStep,
    /// Zoom on top of fit-to-cell (1 = fit), shared by every cell.
    pub(super) zoom: f32,
    /// Offset of the image centre from the cell centre, image mm.
    pub(super) pan_mm: Vec2,
    /// Draw the RT structures / SEG segments on the cells (header toggle,
    /// offered only when the tab has structures).
    pub(super) show_contours: bool,
    /// Draw the dose wash on the cells (header toggle, offered only when the
    /// tab has a dose).
    pub(super) show_dose: bool,
    /// Index into the cell list of the upper-left cell.
    first: usize,
    cells: Option<GridCells>,
    /// Volume (by `Arc` address) and order the cells were built for.
    cells_key: Option<(usize, bool)>,
    /// Workspace restore target, resolved once the cells and the slice SOP
    /// UIDs both exist (the UIDs arrive after the volume).
    pending_first_uid: Option<String>,
    /// MPR slot to bring into view when the grid is entered.
    pending_focus_slot: Option<usize>,
    textures: HashMap<usize, SlotTexture>,
    /// The window drawn last frame, while it was complete — held on screen
    /// while the textures of a newly scrolled-to window render (see
    /// [`window_to_draw`]). Valid only for the cells and layout it names.
    shown: Option<ShownWindow>,
    /// `egui` time the current hold began.
    held_since: Option<f64>,
    /// `egui` time of the last scroll step — drives the indicator fade.
    last_scroll: Option<f64>,
    /// `egui` time of the last right-drag windowing step.
    last_windowing: Option<f64>,
}

impl GridViewState {
    pub(super) fn new(wheel_step: GridWheelStep) -> Self {
        Self {
            mode: ViewMode::Mpr,
            layout: GridLayout::default(),
            reversed: false,
            wheel_step,
            zoom: 1.0,
            pan_mm: Vec2::ZERO,
            show_contours: false,
            show_dose: false,
            first: 0,
            cells: None,
            cells_key: None,
            pending_first_uid: None,
            pending_focus_slot: None,
            textures: HashMap::new(),
            shown: None,
            held_since: None,
            last_scroll: None,
            last_windowing: None,
        }
    }

    /// Drop every cached texture (texture filter changed).
    pub(super) fn clear_textures(&mut self) {
        self.textures.clear();
    }

    /// Restore from a workspace. The first image is resolved lazily; the pan
    /// is clamped against the image size when it is drawn.
    pub(super) fn restore(
        &mut self,
        mode: ViewMode,
        layout: GridLayout,
        reversed: bool,
        first_uid: Option<String>,
        (zoom, pan_mm): (f32, Vec2),
    ) {
        self.mode = mode;
        self.layout = layout;
        self.reversed = reversed;
        self.zoom = if zoom.is_finite() {
            zoom.clamp(crate::ui::zoom::ZOOM_MIN, crate::ui::zoom::ZOOM_MAX)
        } else {
            1.0
        };
        self.pan_mm = if pan_mm.x.is_finite() && pan_mm.y.is_finite() {
            pan_mm
        } else {
            Vec2::ZERO
        };
        self.pending_first_uid = first_uid;
        self.pending_focus_slot = None;
    }

    /// SOP UID of the upper-left image, for a workspace save.
    pub(super) fn first_sop_uid(&self, slice_sop_uids: &[String]) -> Option<String> {
        if let Some(uid) = &self.pending_first_uid {
            return Some(uid.clone());
        }
        let cells = self.cells.as_ref()?;
        let slot = *cells.slots.get(self.first)?;
        slice_sop_uids.get(slot).filter(|u| !u.is_empty()).cloned()
    }

    /// Bring the cell list in line with the volume and the order, and resolve
    /// pending positioning requests.
    fn sync_cells(&mut self, vol: &Arc<ImageVolume>, slice_sop_uids: &[String]) {
        let key = (Arc::as_ptr(vol) as usize, self.reversed);
        if self.cells_key != Some(key) {
            if self.cells_key.map(|k| k.0) != Some(key.0) {
                self.textures.clear();
                self.first = 0;
            }
            self.cells = Some(GridCells::build(vol, self.reversed));
            self.cells_key = Some(key);
        }
        let Some(cells) = &self.cells else { return };
        let (n, cols, n_cells) = (cells.len(), self.layout.cols(), self.layout.cells());

        if let Some(slot) = self.pending_focus_slot.take()
            && let Some(k) = (0..n).min_by_key(|&k| cells.slots[k].abs_diff(slot))
        {
            self.first = first_showing(k, cols, n, n_cells);
        }
        if !slice_sop_uids.is_empty()
            && let Some(uid) = self.pending_first_uid.take()
            && let Some(k) = cells
                .slots
                .iter()
                .position(|&z| slice_sop_uids.get(z) == Some(&uid))
        {
            self.first = k;
        }
        self.first = self.first.min(max_first(n, n_cells));
    }

    /// The texture of `slot` at the current window, scheduling a render when
    /// it is missing or stale. A stale-W/L texture of the *same* slot is shown
    /// meanwhile; a texture of another slot never is.
    fn slot_texture(
        &mut self,
        ctx: &egui::Context,
        vol: &Arc<ImageVolume>,
        slot: usize,
        (wc, ww): (f64, f64),
        options: TextureOptions,
    ) -> Option<TextureHandle> {
        let want = (wc.to_bits(), ww.to_bits());
        let entry = self.textures.entry(slot).or_default();
        if let Some((rx, key)) = &entry.pending {
            match rx.try_recv() {
                Ok(img) => {
                    let key = *key;
                    match &mut entry.tex {
                        Some(tex) => tex.set(img, options),
                        None => {
                            entry.tex =
                                Some(ctx.load_texture(format!("mpr_grid_{slot}"), img, options))
                        }
                    }
                    entry.wl = key;
                    entry.pending = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => entry.pending = None,
            }
        }
        if entry.pending.is_none() && (entry.tex.is_none() || entry.wl != want) {
            let (tx, rx) = mpsc::channel();
            entry.pending = Some((rx, want));
            let vol = Arc::clone(vol);
            let ctx = ctx.clone();
            rayon::spawn(move || {
                let _ = tx.send(native_slice_image(&vol, slot, wc, ww));
                ctx.request_repaint();
            });
        }
        entry.tex.clone()
    }

    /// The dose wash of `slot` for the dose state `key`, scheduling a render
    /// when it is missing or stale. As with the image, a stale wash of the
    /// *same* slot stays meanwhile. `None` until a first render has landed.
    fn slot_dose(
        &mut self,
        ctx: &egui::Context,
        vol: &Arc<ImageVolume>,
        slot: usize,
        (dose, key): (&DoseOverlayParams, u64),
    ) -> Option<&DoseWash> {
        let entry = self.textures.entry(slot).or_default();
        if let Some((rx, pending_key)) = &entry.dose_pending {
            match rx.try_recv() {
                Ok(result) => {
                    let key = *pending_key;
                    let old = entry.dose.take().and_then(|w| w.layer);
                    let layer = result.map(|(img, rect_mm)| match old {
                        Some((mut tex, _)) => {
                            tex.set(img, TextureOptions::LINEAR);
                            (tex, rect_mm)
                        }
                        None => (
                            ctx.load_texture(
                                format!("mpr_grid_dose_{slot}"),
                                img,
                                TextureOptions::LINEAR,
                            ),
                            rect_mm,
                        ),
                    });
                    entry.dose = Some(DoseWash { key, layer });
                    entry.dose_pending = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => entry.dose_pending = None,
            }
        }
        let stale = entry.dose.as_ref().is_none_or(|w| w.key != key);
        if entry.dose_pending.is_none() && stale {
            let (tx, rx) = mpsc::channel();
            entry.dose_pending = Some((rx, key));
            let (vol, dose, ctx) = (Arc::clone(vol), dose.clone(), ctx.clone());
            rayon::spawn(move || {
                let _ = tx.send(native_dose_layer(&dose, &vol, vol.iop_or_identity(), slot));
                ctx.request_repaint();
            });
        }
        entry.dose.as_ref()
    }

    /// Make sure every cell in `range` has its image (and, with `dose`, its
    /// dose wash) or a render under way; `true` when all of them have
    /// something to draw (a stale one counts).
    fn request_cells(
        &mut self,
        ctx: &egui::Context,
        vol: &Arc<ImageVolume>,
        range: std::ops::Range<usize>,
        wl: (f64, f64),
        options: TextureOptions,
        dose: Option<(&DoseOverlayParams, u64)>,
    ) -> bool {
        if self.cells.is_none() {
            return false;
        }
        // Every cell gets its render requested — no short-circuit.
        let mut ready = true;
        for slot in self.slots_in(range) {
            ready &= self.slot_texture(ctx, vol, slot, wl, options).is_some();
            if let Some(dose) = dose {
                ready &= self.slot_dose(ctx, vol, slot, dose).is_some();
            }
        }
        ready
    }

    /// Slots of the cells in `range`, for the texture cache to keep.
    fn slots_in(&self, range: std::ops::Range<usize>) -> Vec<usize> {
        self.cells
            .as_ref()
            .map(|c| range.filter_map(|k| c.slots.get(k).copied()).collect())
            .unwrap_or_default()
    }

    fn mark_scrolled(&mut self, now: f64) {
        self.last_scroll = Some(now);
    }

    /// Whether the cells show the whole image (no zoom, no pan).
    fn is_fit(&self) -> bool {
        self.zoom == 1.0 && self.pan_mm == Vec2::ZERO
    }

    fn reset_view(&mut self) {
        self.zoom = 1.0;
        self.pan_mm = Vec2::ZERO;
    }
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

impl MprViewer {
    /// Whether the grid can be offered: a volume built from an acquired image
    /// series. A dose-only or synthesized volume has no instances to show.
    pub(super) fn grid_available(&self) -> bool {
        self.volume.is_some() && !self.slice_sop_uids.is_empty()
    }

    /// Switch to the grid, bringing the MPR's current transversal slice into
    /// view.
    pub(super) fn enter_grid(&mut self) {
        self.grid.mode = ViewMode::Grid;
        self.grid.pending_focus_slot = Some(self.cursor.axial_index());
    }

    /// Open a new tab in the grid (Settings → Image → Default series viewer).
    /// The grid shows once the volume and its SOP UIDs are in; until then, and
    /// for a volume with no acquired instances, the MPR layout stands in. The
    /// window starts at the first image in reading order.
    pub fn start_in_grid(&mut self) {
        self.grid.mode = ViewMode::Grid;
    }

    /// Show the MPR layout, for a caller that needs it (the defacing tool
    /// draws in the MPR viewports only). A no-op outside the grid.
    pub fn show_mpr_layout(&mut self) {
        if self.grid.mode == ViewMode::Grid {
            self.leave_grid(None);
        }
    }

    /// Back to the MPR layout. With `slot`, the cursor moves to that slice
    /// (in-plane position kept).
    fn leave_grid(&mut self, slot: Option<usize>) {
        self.grid.mode = ViewMode::Mpr;
        if let Some(z) = slot {
            self.cursor.z = z as f32;
        }
        for vp in &mut self.viewports {
            vp.invalidate();
        }
    }

    pub fn set_grid_wheel_step(&mut self, step: GridWheelStep) {
        self.grid.wheel_step = step;
    }

    /// Whether the tab has structures (RTSTRUCT ROIs, SEG segments) the grid
    /// can draw.
    fn grid_has_contours(&self) -> bool {
        !self.structures.is_empty()
    }

    fn grid_has_dose(&self) -> bool {
        !self.overlays.is_empty()
    }

    /// The dose the grid draws: the one the MPR shows, else the first loaded
    /// — the grid has no sidebar to switch one on, so its own toggle decides.
    fn grid_dose_params(&self) -> Option<DoseOverlayParams> {
        self.dose_overlay_params()
            .or_else(|| self.overlay_params(0))
    }

    /// Whether this frame should show the grid instead of the MPR layout.
    pub(super) fn grid_showing(&self) -> bool {
        self.grid.mode == ViewMode::Grid && self.grid_available()
    }

    /// The whole tab in grid mode: a header line and the grid.
    pub(super) fn show_grid(&mut self, ui: &mut egui::Ui) {
        let Some(vol) = self.volume.clone() else {
            return;
        };
        self.grid.sync_cells(&vol, &self.slice_sop_uids);
        if self.grid.show_contours && self.grid_has_contours() {
            // SEG segments draw through their mesh, which the MPR layout
            // would otherwise build; a grid opened first must ask too.
            self.ensure_structure_masks(
                (vol.n_slices(), vol.rows(), vol.cols()),
                vol.geometry.resolution_hint_mm(),
                ui.ctx(),
            );
            self.ensure_reference_check();
        }

        let avail = ui.available_rect_before_wrap();
        ui.allocate_rect(avail, Sense::hover());
        let header = Rect::from_min_size(avail.min, Vec2::new(avail.width(), HEADER_H));
        let body = Rect::from_min_max(Pos2::new(avail.min.x, header.max.y), avail.max);

        self.show_grid_header(ui, header);
        self.show_grid_body(ui, body, &vol);
    }

    fn show_grid_header(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let mut layout = self.grid.layout;
        let mut reverse = false;
        let mut reset_view = false;
        let mut back_to_mpr = false;
        let mut toggle_fullscreen = false;
        let (has_contours, has_dose) = (self.grid_has_contours(), self.grid_has_dose());
        let (mut show_contours, mut show_dose) = (self.grid.show_contours, self.grid.show_dose);
        let (plane_full, plane_detail) = self
            .grid
            .cells
            .as_ref()
            .map(|c| (c.plane_full.clone(), c.plane_detail.clone()))
            .unwrap_or_default();

        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect.shrink2(Vec2::new(6.0, 2.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        child.shrink_clip_rect(rect);
        let ui = &mut child;

        let who = match (self.patient.name.trim(), self.patient.id.trim()) {
            ("", "") => "Unknown patient".to_owned(),
            ("", id) => id.to_owned(),
            (name, "") => name.to_owned(),
            (name, id) => format!("{name} · {id}"),
        };
        ui.label(RichText::new(who).strong().color(TEXT_PRIMARY));
        if let Some(desc) = self.series_description.as_deref().filter(|d| !d.is_empty()) {
            ui.label(RichText::new(desc).color(TEXT_MUTED));
        }
        ui.label(RichText::new(plane_full).color(TEXT_MUTED))
            .on_hover_text(plane_detail);

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let (fs_label, fs_tip) = if self.app_fullscreen {
                ("⊟", "Exit full screen")
            } else {
                ("⛶", "Expand viewer to full screen")
            };
            if ui.button(fs_label).on_hover_text(fs_tip).clicked() {
                toggle_fullscreen = true;
            }
            if ui
                .button("MPR")
                .on_hover_text("Back to the MPR layout (double-click an image to open it there)")
                .clicked()
            {
                back_to_mpr = true;
            }
            ui.separator();
            if !self.grid.is_fit()
                && ui
                    .button(format!("Fit ({:.0}%)", self.grid.zoom * 100.0))
                    .on_hover_text(
                        "Show the whole image in every cell again \
                         (Ctrl+wheel zooms, left-drag pans)",
                    )
                    .clicked()
            {
                reset_view = true;
            }
            if ui
                .selectable_label(self.grid.reversed, "⇅")
                .on_hover_text("Reverse the order (default: superior / anterior / right first)")
                .clicked()
            {
                reverse = true;
            }
            for l in [GridLayout::FourByThree, GridLayout::ThreeByThree] {
                ui.selectable_value(&mut layout, l, l.label());
            }
            // Overlay toggles, offered only when there is something to show.
            if has_dose || has_contours {
                ui.separator();
            }
            if has_dose
                && ui
                    .selectable_label(show_dose, RichText::new("Dose").small())
                    .on_hover_text("Show the dose wash on the images")
                    .clicked()
            {
                show_dose = !show_dose;
            }
            if has_contours
                && ui
                    .selectable_label(show_contours, RichText::new("Contours").small())
                    .on_hover_text("Show the structure contours on the images")
                    .clicked()
            {
                show_contours = !show_contours;
            }
        });
        self.grid.show_dose = show_dose;
        self.grid.show_contours = show_contours;

        if layout != self.grid.layout {
            self.grid.layout = layout;
            // Keep the upper-left image; only the clamp may move it.
            if let Some(cells) = &self.grid.cells {
                self.grid.first = self.grid.first.min(max_first(cells.len(), layout.cells()));
            }
        }
        if reverse {
            // Same images in view, mirrored; the cells are rebuilt next frame.
            if let Some(cells) = &self.grid.cells {
                self.grid.first =
                    mirrored_first(self.grid.first, cells.len(), self.grid.layout.cells());
            }
            self.grid.reversed = !self.grid.reversed;
        }
        if reset_view {
            self.grid.reset_view();
        }
        if toggle_fullscreen {
            self.app_fullscreen = !self.app_fullscreen;
        }
        if back_to_mpr {
            self.leave_grid(None);
        }
    }

    fn show_grid_body(&mut self, ui: &mut egui::Ui, body: Rect, vol: &Arc<ImageVolume>) {
        let painter = ui.painter_at(body);
        painter.rect_filled(body, 0.0, Color32::BLACK);

        let Some(n) = self.grid.cells.as_ref().map(GridCells::len) else {
            return;
        };
        if n == 0 {
            painter.text(
                body.center(),
                Align2::CENTER_CENTER,
                "This series has no acquired images to show.",
                FontId::proportional(14.0),
                TEXT_MUTED,
            );
            return;
        }

        let layout = self.grid.layout;
        let (cols, rows, n_cells) = (layout.cols(), layout.rows(), layout.cells());
        let scrollable = n > n_cells;
        let now = ui.input(|i| i.time);

        let track_rect = Rect::from_min_max(
            Pos2::new(body.max.x - TRACK_W - 3.0, body.min.y + 4.0),
            Pos2::new(body.max.x - 3.0, body.max.y - 4.0),
        );
        let grid_rect = if scrollable {
            Rect::from_min_max(body.min, Pos2::new(track_rect.min.x - 4.0, body.max.y))
        } else {
            body
        };

        // ── Scrolling: wheel and keys ────────────────────────────────────────
        if ui.rect_contains_pointer(body) {
            self.handle_grid_scroll(ui, n, now);
        }

        // ── Cells ────────────────────────────────────────────────────────────
        let cell_size = Vec2::new(
            (grid_rect.width() - CELL_GAP * (cols - 1) as f32) / cols as f32,
            (grid_rect.height() - CELL_GAP * (rows - 1) as f32) / rows as f32,
        );
        if cell_size.x < 8.0 || cell_size.y < 8.0 {
            return;
        }
        let wl = (self.window_center, self.window_width);
        let options = self.slice_texture_options();
        let ctx = ui.ctx().clone();
        let mut open_in_mpr: Option<usize> = None;
        let mut wl_delta = Vec2::ZERO;
        let mut visible_slots = Vec::with_capacity(n_cells);
        let dose = self
            .grid
            .show_dose
            .then(|| self.grid_dose_params())
            .flatten();
        let dose_req = dose.as_ref().map(|d| (d, d.signature()));
        let show_contours = self.grid.show_contours && self.grid_has_contours();
        let (dy, dx) = (vol.geometry.row_mm(), vol.geometry.col_mm());
        // Structure under the pointer this frame, highlighted in every cell.
        let mut next_hover: Option<Option<usize>> = None;

        // Zoom and pan: one view for every cell. Every cell has the same size,
        // so they share one fit-to-cell scale.
        let phys = match self.grid.cells.as_ref() {
            Some(c) => c.phys_mm,
            None => return,
        };
        let fit = (cell_size.x / phys.0).min(cell_size.y / phys.1);
        if !(fit.is_finite() && fit > 0.0) {
            return;
        }
        self.grid.pan_mm = clamp_pan(self.grid.pan_mm, phys);
        let scale = fit * self.grid.zoom;
        let ctrl_scroll: f32 = if ui.rect_contains_pointer(grid_rect) {
            ui.input(|i| {
                i.events
                    .iter()
                    .filter_map(|e| match e {
                        egui::Event::MouseWheel {
                            delta, modifiers, ..
                        } if modifiers.ctrl || modifiers.command => Some(delta.y),
                        _ => None,
                    })
                    .sum()
            })
        } else {
            0.0
        };
        let pointer = ui.input(|i| i.pointer.hover_pos());
        // Cell under the pointer, for zooming about the pointer.
        let mut zoom_cell: Option<Rect> = None;
        let mut pan_delta = Vec2::ZERO;

        // ── Which window to draw: hold the last complete one while the
        //    scrolled-to window renders, instead of blanking its cells ───────
        let target = self.grid.first;
        let target_ready = self.grid.request_cells(
            &ctx,
            vol,
            target..(target + n_cells).min(n),
            wl,
            options,
            dose_req,
        );
        let cells_key = self.grid.cells_key;
        let shown = self
            .grid
            .shown
            .filter(|s| Some(s.cells_key) == cells_key && s.layout == layout && s.first < n)
            .map(|s| s.first);
        let held_for = self.grid.held_since.map_or(0.0, |t| now - t);
        let display = window_to_draw(target, target_ready, shown, held_for);
        if display == target {
            // Ready, nothing to hold, or the hold ran out — in the last case
            // nothing is held again until a complete window has been drawn,
            // so the grid never flips between the old window and the new one.
            self.grid.held_since = None;
            self.grid.shown = match (target_ready, cells_key) {
                (true, Some(cells_key)) => Some(ShownWindow {
                    first: target,
                    cells_key,
                    layout,
                }),
                _ => None,
            };
        } else {
            let since = *self.grid.held_since.get_or_insert(now);
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(
                (HOLD_MAX_S - (now - since)).max(0.0),
            ));
        }

        for i in 0..n_cells {
            let (r, c) = (i / cols, i % cols);
            let cell = Rect::from_min_size(
                grid_rect.min
                    + Vec2::new(
                        c as f32 * (cell_size.x + CELL_GAP),
                        r as f32 * (cell_size.y + CELL_GAP),
                    ),
                cell_size,
            );
            painter.rect_stroke(
                cell,
                0.0,
                Stroke::new(1.0, Color32::from_gray(45)),
                egui::StrokeKind::Inside,
            );
            let k = display + i;
            if k >= n {
                continue;
            }
            let (slot, position, coord, axis, letters) = {
                let cells = self.grid.cells.as_ref().expect("checked above");
                (
                    cells.slots[k],
                    cells.positions[k],
                    cells.coords[k],
                    cells.axis,
                    cells.edge_letters,
                )
            };
            if pointer.is_some_and(|p| cell.contains(p)) {
                zoom_cell = Some(cell);
            }
            visible_slots.push(slot);

            let response = ui.interact(
                cell,
                ui.make_persistent_id(("mpr_grid_cell", i)),
                Sense::click_and_drag(),
            );

            let cell_painter = painter.with_clip_rect(cell);
            let draw = Rect::from_center_size(
                cell.center() + self.grid.pan_mm * scale,
                Vec2::new(phys.0 * scale, phys.1 * scale),
            );
            // Screen position of display mm (0, 0): the centre of the image's
            // first pixel, half a pixel in from its corner.
            let origin = draw.min + Vec2::new(0.5 * dx, 0.5 * dy) * scale;
            let full_uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
            if let Some(tex) = self.grid.slot_texture(&ctx, vol, slot, wl, options) {
                cell_painter.image(tex.id(), draw, full_uv, Color32::WHITE);
            }
            // Dose wash over the image, below the contours.
            if let Some(req) = dose_req
                && let Some(DoseWash {
                    layer: Some((tex, rect_mm)),
                    ..
                }) = self.grid.slot_dose(&ctx, vol, slot, req)
            {
                let screen = Rect::from_min_max(
                    origin + rect_mm.min.to_vec2() * scale,
                    origin + rect_mm.max.to_vec2() * scale,
                );
                cell_painter.image(tex.id(), screen, full_uv, Color32::WHITE);
            }
            // Contours on the cell's own acquired plane: an axial slice at
            // this slot, drawn by the MPR's overlay renderer.
            let mut roi_hovered = false;
            if show_contours {
                let hover = draw_structure_overlays(
                    &cell_painter,
                    self.structures.items(),
                    self.structures.masks.as_ref(),
                    Plane::Axial,
                    Cursor3D::new(0.0, 0.0, slot as f32),
                    (vol.n_slices(), vol.rows(), vol.cols()),
                    &vol.geometry,
                    self.iop(),
                    origin,
                    scale,
                    false,
                    phys.1,
                    ContourViewSettings {
                        display: self.contour_display,
                        show_vertices: self.show_contour_vertices,
                        capture: self.contour_capture,
                        capture_mm: self.contour_capture_mm,
                    },
                    vol.origin,
                    self.hovered_structure,
                    None,
                    self.structures.states(),
                    None,
                    self.reference_check.as_ref(),
                    self.brto_flag_unreferenced,
                );
                if let Some(d) = hover.structure {
                    roi_hovered = d.is_some();
                    next_hover = Some(d);
                }
            }
            draw_cell_text(&painter, cell, k, n, &format_coord(axis, coord), letters);

            if response.hovered() {
                painter.rect_stroke(
                    cell,
                    0.0,
                    Stroke::new(1.0, ACCENT.gamma_multiply(0.7)),
                    egui::StrokeKind::Inside,
                );
            }
            if response.dragged_by(egui::PointerButton::Secondary) {
                wl_delta += response.drag_delta();
            }
            if response.dragged_by(egui::PointerButton::Primary) {
                pan_delta += response.drag_delta();
                ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
            }
            if response.double_clicked() {
                open_in_mpr = Some(slot);
            }
            if roi_hovered {
                // The contour's own name tooltip is showing.
                continue;
            }
            let sop = self.slice_sop_uids.get(slot).cloned().unwrap_or_default();
            response.on_hover_ui(|ui| {
                ui.label(format!(
                    "Image position (patient mm): ({:.1}, {:.1}, {:.1})",
                    position[0], position[1], position[2]
                ));
                if !sop.is_empty() {
                    ui.label(format!("SOP Instance UID: {sop}"));
                }
                ui.label(
                    RichText::new(
                        "Double-click to open this slice in the MPR layout · \
                         Ctrl+wheel zooms, left-drag pans, every cell alike",
                    )
                    .small()
                    .color(TEXT_MUTED),
                );
            });
        }

        if show_contours {
            // Over a cell: what it found (possibly nothing). Elsewhere, no
            // structure is hovered.
            self.hovered_structure = next_hover.flatten();
        }

        // ── Zoom / pan (applied next frame; the texture is unchanged) ────────
        if pan_delta != Vec2::ZERO {
            self.grid.pan_mm = clamp_pan(self.grid.pan_mm + pan_delta / scale, phys);
        }
        if ctrl_scroll != 0.0 {
            let new_zoom = crate::ui::zoom::zoom_by_scroll(self.grid.zoom, ctrl_scroll);
            // Zoom about the pointer when it is over a cell, else the centre.
            let offset = match (zoom_cell, pointer) {
                (Some(cell), Some(p)) => p - cell.center(),
                _ => Vec2::ZERO,
            };
            self.grid.pan_mm = clamp_pan(
                pan_after_zoom(self.grid.pan_mm, self.grid.zoom, new_zoom, fit, offset),
                phys,
            );
            self.grid.zoom = new_zoom;
        }
        if pan_delta != Vec2::ZERO || ctrl_scroll != 0.0 {
            ctx.request_repaint();
        }
        // Render a page ahead in both directions, and keep the cache to that
        // and what is on screen; dropping an entry also drops its result.
        // Only slots with nothing cached: a stale-W/L neighbour is re-rendered
        // once it scrolls into view, so windowing doesn't render three pages.
        let ahead = self.grid.slots_in(prefetch_range(target, n, n_cells));
        for &slot in &ahead {
            let cached = self.grid.textures.get(&slot);
            let no_dose = cached.is_none_or(|t| t.dose.is_none() && t.dose_pending.is_none());
            if cached.is_none() {
                self.grid.slot_texture(&ctx, vol, slot, wl, options);
            }
            if let Some(req) = dose_req
                && no_dose
            {
                self.grid.slot_dose(&ctx, vol, slot, req);
            }
        }
        let keep: std::collections::HashSet<usize> = ahead
            .into_iter()
            .chain(visible_slots.iter().copied())
            .collect();
        self.grid.textures.retain(|slot, _| keep.contains(slot));
        if self
            .grid
            .textures
            .values()
            .any(|t| t.pending.is_some() || t.dose_pending.is_some())
        {
            ctx.request_repaint();
        }

        // ── Window / level ───────────────────────────────────────────────────
        if wl_delta != Vec2::ZERO {
            self.window_width = (self.window_width + wl_delta.x as f64 * 2.0).max(1.0);
            self.window_center -= wl_delta.y as f64 * 2.0;
            self.grid.last_windowing = Some(now);
            // The MPR shares the window: its textures are stale now.
            for vp in &mut self.viewports {
                vp.invalidate();
            }
            self.invalidate_bev();
        }
        if let Some(t) = self.grid.last_windowing {
            let remaining = WL_READOUT_S - (now - t);
            if remaining > 0.0 {
                painter.text(
                    Pos2::new(body.min.x + 6.0, body.max.y - 4.0),
                    Align2::LEFT_BOTTOM,
                    format!("W: {:.0}  L: {:.0}", self.window_width, self.window_center),
                    FontId::proportional(12.0),
                    Color32::from_rgb(255, 220, 0),
                );
                ctx.request_repaint_after(std::time::Duration::from_secs_f64(remaining));
            } else {
                self.grid.last_windowing = None;
            }
        }

        // ── Stack indicator ──────────────────────────────────────────────────
        if scrollable {
            self.show_stack_indicator(ui, &painter, track_rect, n, now);
        }

        if let Some(slot) = open_in_mpr {
            self.leave_grid(Some(slot));
        }
    }

    /// Mouse wheel (raw events — the smoothed delta spreads one notch over
    /// several frames and would step several times) and keyboard paging.
    fn handle_grid_scroll(&mut self, ui: &egui::Ui, n: usize, now: f64) {
        let layout = self.grid.layout;
        let (cols, n_cells) = (layout.cols(), layout.cells());
        let (wheel, shift) = ui.input(|i| {
            let mut sum = 0.0_f32;
            let mut shift = false;
            for e in &i.events {
                if let egui::Event::MouseWheel {
                    delta, modifiers, ..
                } = e
                {
                    if modifiers.ctrl || modifiers.command {
                        continue;
                    }
                    shift |= modifiers.shift;
                    // Some platforms turn Shift+wheel into a horizontal delta.
                    sum += if delta.y != 0.0 { delta.y } else { delta.x };
                }
            }
            (sum, shift)
        });

        let first = self.grid.first;
        let mut next = first;
        if wheel != 0.0 {
            // Wheel down (negative delta) moves on through the stack.
            let dir: isize = if wheel < 0.0 { 1 } else { -1 };
            let by_row = (self.grid.wheel_step == GridWheelStep::Row) != shift;
            next = if by_row {
                step_rows(next, dir, cols, n, n_cells)
            } else {
                step_images(next, dir, n, n_cells)
            };
        }

        // Keys only when no widget holds the keyboard.
        if ui.ctx().memory(|m| m.focused().is_none()) {
            let pressed = |k: Key| ui.input(|i| i.key_pressed(k));
            if pressed(Key::PageDown) {
                next = step_images(next, n_cells as isize, n, n_cells);
            }
            if pressed(Key::PageUp) {
                next = step_images(next, -(n_cells as isize), n, n_cells);
            }
            if pressed(Key::Home) {
                next = 0;
            }
            if pressed(Key::End) {
                next = max_first(n, n_cells);
            }
            if pressed(Key::ArrowDown) {
                next = step_rows(next, 1, cols, n, n_cells);
            }
            if pressed(Key::ArrowUp) {
                next = step_rows(next, -1, cols, n, n_cells);
            }
            if pressed(Key::ArrowRight) {
                next = step_images(next, 1, n, n_cells);
            }
            if pressed(Key::ArrowLeft) {
                next = step_images(next, -1, n, n_cells);
            }
        }

        let attempted = wheel != 0.0 || next != first;
        self.grid.first = next;
        if attempted {
            self.grid.mark_scrolled(now);
        }
    }

    /// The track on the right edge: the whole stack, the visible window as a
    /// band, ticks where images are missing, and a readout of the window.
    /// Shown while scrolling and briefly after, or while hovered; drag the
    /// band to scrub, click the track to page.
    fn show_stack_indicator(
        &mut self,
        ui: &mut egui::Ui,
        painter: &egui::Painter,
        track: Rect,
        n: usize,
        now: f64,
    ) {
        let n_cells = self.grid.layout.cells();
        let response = ui.interact(
            track.expand2(Vec2::new(4.0, 0.0)),
            ui.make_persistent_id("mpr_grid_track"),
            Sense::click_and_drag(),
        );
        let frac_at = |y: f32| ((y - track.min.y) / track.height().max(1.0)).clamp(0.0, 1.0);

        if response.dragged_by(egui::PointerButton::Primary)
            && let Some(p) = response.interact_pointer_pos()
        {
            self.grid.first = first_from_track(frac_at(p.y), n, n_cells);
            self.grid.mark_scrolled(now);
        } else if response.clicked()
            && let Some(p) = response.interact_pointer_pos()
        {
            let band_mid = (self.grid.first as f32 + n_cells as f32 / 2.0) / n as f32;
            let page = if frac_at(p.y) < band_mid {
                -(n_cells as isize)
            } else {
                n_cells as isize
            };
            self.grid.first = step_images(self.grid.first, page, n, n_cells);
            self.grid.mark_scrolled(now);
        }

        let held = response.hovered() || response.dragged();
        let since = self.grid.last_scroll.map_or(f64::INFINITY, |t| now - t);
        let alpha = if held || since <= INDICATOR_HOLD_S {
            1.0
        } else if since < INDICATOR_HOLD_S + INDICATOR_FADE_S {
            (1.0 - (since - INDICATOR_HOLD_S) / INDICATOR_FADE_S) as f32
        } else {
            0.0
        };
        if !held && since < INDICATOR_HOLD_S + INDICATOR_FADE_S {
            let wait = if since < INDICATOR_HOLD_S {
                INDICATOR_HOLD_S - since
            } else {
                1.0 / 60.0
            };
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_secs_f64(wait));
        }
        if alpha <= 0.0 {
            return;
        }

        let Some(cells) = self.grid.cells.as_ref() else {
            return;
        };
        let first = self.grid.first;
        let y_at = |k: f32| track.min.y + track.height() * k / n as f32;

        painter.rect_filled(track, 3.0, Color32::from_gray(40).gamma_multiply(alpha));
        let band = Rect::from_min_max(
            Pos2::new(track.min.x, y_at(first as f32)),
            Pos2::new(track.max.x, y_at((first + n_cells).min(n) as f32)),
        );
        painter.rect_filled(band, 3.0, ACCENT.gamma_multiply(0.85 * alpha));
        for (k, _) in cells.gap_after.iter().enumerate().filter(|(_, g)| **g) {
            let y = y_at((k + 1) as f32);
            painter.line_segment(
                [
                    Pos2::new(track.min.x - 3.0, y),
                    Pos2::new(track.max.x + 1.0, y),
                ],
                Stroke::new(1.5, GAP_TICK.gamma_multiply(alpha)),
            );
        }

        let text = cells.window_readout(first, n_cells);
        let galley = painter.layout_no_wrap(
            text,
            FontId::proportional(12.0),
            TEXT_PRIMARY.gamma_multiply(alpha),
        );
        let size = galley.size();
        let y = band.center().y.clamp(
            track.min.y + size.y / 2.0 + 3.0,
            track.max.y - size.y / 2.0 - 3.0,
        );
        let text_rect = Rect::from_min_size(
            Pos2::new(track.min.x - 8.0 - size.x, y - size.y / 2.0),
            size,
        );
        painter.rect_filled(
            text_rect.expand(4.0),
            4.0,
            Color32::from_black_alpha((200.0 * alpha) as u8),
        );
        painter.galley(text_rect.min, galley, TEXT_PRIMARY);
    }
}

/// Position in the stack (top-left), the coordinate (bottom-left) and the
/// anatomical edge letters of one cell.
fn draw_cell_text(
    painter: &egui::Painter,
    cell: Rect,
    k: usize,
    n: usize,
    coord: &str,
    letters: [&'static str; 4],
) {
    let pad = 5.0;
    let painter = painter.with_clip_rect(cell);
    painter.text(
        cell.left_top() + Vec2::new(pad, pad),
        Align2::LEFT_TOP,
        format!("{}/{n}", k + 1),
        FontId::proportional(11.0),
        TEXT_MUTED,
    );
    painter.text(
        cell.left_bottom() + Vec2::new(pad, -pad),
        Align2::LEFT_BOTTOM,
        coord,
        FontId::proportional(13.0),
        COORD_COLOR,
    );
    let anchors = [
        (
            Pos2::new(cell.center().x, cell.top() + pad),
            Align2::CENTER_TOP,
        ),
        (
            Pos2::new(cell.center().x, cell.bottom() - pad),
            Align2::CENTER_BOTTOM,
        ),
        (
            Pos2::new(cell.left() + pad, cell.center().y),
            Align2::LEFT_CENTER,
        ),
        (
            Pos2::new(cell.right() - pad, cell.center().y),
            Align2::RIGHT_CENTER,
        ),
    ];
    for (label, (pos, align)) in letters.iter().zip(anchors) {
        painter.text(pos, align, *label, FontId::proportional(11.0), LETTER_COLOR);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── Order ───────────────────────────────────────────────────────────────

    fn slots_along(axis: usize, coords: &[f32]) -> Vec<(usize, [f32; 3])> {
        coords
            .iter()
            .enumerate()
            .map(|(z, &c)| {
                let mut p = [0.0; 3];
                p[axis] = c;
                (z, p)
            })
            .collect()
    }

    #[test]
    fn a_transversal_stack_reads_superior_first() {
        // Slot 0 most inferior (head-first supine, normal +z).
        let s = slots_along(2, &[-10.0, -5.0, 0.0, 5.0]);
        let first = first_direction(AnatomicalPlane::Transversal);
        assert_eq!(order_slots(&s, first, false), vec![3, 2, 1, 0]);
        // Feet-first / reversed IOP: slot 0 most superior.
        let s = slots_along(2, &[5.0, 0.0, -5.0, -10.0]);
        assert_eq!(order_slots(&s, first, false), vec![0, 1, 2, 3]);
    }

    #[test]
    fn coronal_reads_anterior_first_and_sagittal_right_first() {
        // LPS: anterior is −y, the patient's right is −x.
        let s = slots_along(1, &[20.0, 0.0, -20.0]);
        let first = first_direction(AnatomicalPlane::Coronal);
        assert_eq!(order_slots(&s, first, false), vec![2, 1, 0]);
        let s = slots_along(0, &[-30.0, 0.0, 30.0]);
        let first = first_direction(AnatomicalPlane::Sagittal);
        assert_eq!(order_slots(&s, first, false), vec![0, 1, 2]);
    }

    #[test]
    fn reversing_mirrors_the_order_exactly() {
        let s = slots_along(2, &[0.0, 2.0, 2.0, 4.0]);
        let first = first_direction(AnatomicalPlane::Transversal);
        let mut fwd = order_slots(&s, first, false);
        let rev = order_slots(&s, first, true);
        fwd.reverse();
        assert_eq!(fwd, rev);
    }

    // ── Which slots are cells ───────────────────────────────────────────────

    #[test]
    fn gaps_and_copied_slices_are_not_cells() {
        let src = [
            SliceOrigin::Instance(0),
            SliceOrigin::Blank,
            SliceOrigin::Copied(0),
            SliceOrigin::Instance(1),
        ];
        assert_eq!(acquired_slots(Some(&src), 4), vec![0, 3]);
        assert_eq!(acquired_slots(None, 3), vec![0, 1, 2]);
        assert_eq!(gaps_between(&[3, 2, 0]), vec![false, true]);
    }

    // ── Window arithmetic ───────────────────────────────────────────────────

    #[test]
    fn the_last_image_ends_in_the_lower_right_cell() {
        // 20 images, 3 columns, 9 cells: the last window starts at 11, which
        // is not row-aligned — image 20 sits in cell 9.
        let (n, cols, cells) = (20, 3, 9);
        let mut f = 0;
        for _ in 0..10 {
            f = step_rows(f, 1, cols, n, cells);
        }
        assert_eq!(f, 11);
        assert_eq!(f + cells, n);
        // Stepping back returns to the row rhythm.
        assert_eq!(step_rows(f, -1, cols, n, cells), 9);
        assert_eq!(step_rows(9, -1, cols, n, cells), 6);
        assert_eq!(step_images(f, 1, n, cells), 11);
        assert_eq!(step_images(0, -1, n, cells), 0);
    }

    #[test]
    fn a_short_series_does_not_scroll() {
        assert_eq!(max_first(9, 9), 0);
        assert_eq!(max_first(4, 12), 0);
        assert_eq!(step_rows(0, 1, 4, 4, 12), 0);
        assert_eq!(step_images(0, 5, 9, 9), 0);
        assert_eq!(mirrored_first(0, 4, 12), 0);
    }

    #[test]
    fn reversing_keeps_the_same_images_in_view() {
        // Window [3, 12) of 20 → reversed indices 19-k → [8, 17).
        assert_eq!(mirrored_first(3, 20, 9), 8);
        assert_eq!(mirrored_first(11, 20, 9), 0);
        assert_eq!(mirrored_first(0, 20, 9), 11);
    }

    #[test]
    fn entering_and_scrubbing_position_the_window() {
        assert_eq!(first_showing(7, 3, 20, 9), 6);
        assert_eq!(first_showing(19, 3, 20, 9), 11);
        assert_eq!(first_from_track(0.0, 120, 12), 0);
        assert_eq!(first_from_track(1.0, 120, 12), 108);
        assert_eq!(first_from_track(0.5, 120, 12), 54);
    }

    // ── Hold / prefetch ─────────────────────────────────────────────────────

    #[test]
    fn a_scroll_holds_the_complete_window_until_the_next_is_ready() {
        // Target not rendered yet: the last complete window stays.
        assert_eq!(window_to_draw(12, false, Some(9), 0.0), 9);
        // Ready: the target shows.
        assert_eq!(window_to_draw(12, true, Some(9), 0.0), 12);
        // Nothing complete to hold (first frame, or after a timed-out hold).
        assert_eq!(window_to_draw(12, false, None, 0.0), 12);
        // The hold is bounded, so a slow render never freezes the grid.
        assert_eq!(window_to_draw(12, false, Some(9), HOLD_MAX_S), 12);
    }

    #[test]
    fn prefetch_covers_a_page_each_way_within_the_stack() {
        assert_eq!(prefetch_range(0, 100, 12), 0..24);
        assert_eq!(prefetch_range(30, 100, 12), 18..54);
        assert_eq!(prefetch_range(88, 100, 12), 76..100);
        assert_eq!(prefetch_range(0, 5, 9), 0..5);
    }

    // ── Zoom / pan ──────────────────────────────────────────────────────────

    /// Screen offset from the cell centre of image point `m` (mm from the
    /// image centre), as the cell draws it.
    fn screen_of(m: Vec2, pan: Vec2, zoom: f32, fit: f32) -> Vec2 {
        (m + pan) * fit * zoom
    }

    #[test]
    fn zooming_keeps_the_image_point_under_the_pointer() {
        let (fit, pan, zoom) = (1.6, Vec2::new(5.0, -3.0), 1.5);
        let offset = Vec2::new(80.0, -40.0);
        let m = offset / (fit * zoom) - pan;
        for new_zoom in [0.5, 1.0, 4.0, 50.0] {
            let pan2 = pan_after_zoom(pan, zoom, new_zoom, fit, offset);
            let at = screen_of(m, pan2, new_zoom, fit);
            assert!((at - offset).length() < 1e-3, "zoom {new_zoom}: {at:?}");
        }
        // At the cell centre, zooming leaves a centred image centred.
        assert_eq!(
            pan_after_zoom(Vec2::ZERO, 1.0, 3.0, fit, Vec2::ZERO),
            Vec2::ZERO
        );
    }

    #[test]
    fn panning_stops_with_the_image_still_in_view() {
        let phys = (500.0, 300.0);
        assert_eq!(
            clamp_pan(Vec2::new(400.0, -400.0), phys),
            Vec2::new(250.0, -150.0)
        );
        assert_eq!(
            clamp_pan(Vec2::new(10.0, 20.0), phys),
            Vec2::new(10.0, 20.0)
        );
    }

    // ── Labels ──────────────────────────────────────────────────────────────

    #[test]
    fn the_label_names_the_planes_own_axis() {
        assert_eq!(coord_axis(AnatomicalPlane::Transversal, 0.0), CoordAxis::Z);
        assert_eq!(coord_axis(AnatomicalPlane::Coronal, 10.0), CoordAxis::Y);
        assert_eq!(coord_axis(AnatomicalPlane::Sagittal, 0.0), CoordAxis::X);
        assert_eq!(
            coord_axis(AnatomicalPlane::Transversal, TILT_OBLIQUE_DEG + 5.0),
            CoordAxis::Normal
        );
        assert_eq!(format_coord(CoordAxis::Z, -87.46), "z = -87.5 mm");
        let n = [0.0, 0.6, 0.8];
        assert!((CoordAxis::Normal.of([1.0, 10.0, 5.0], n) - 10.0).abs() < 1e-5);
    }

    fn transversal_volume(z_mm: &[f32], origin: [f32; 3]) -> ImageVolume {
        use crate::model::VolumeGeometry;
        let geometry = VolumeGeometry::from_positions(z_mm, 1.0, 1.0).expect("increasing");
        ImageVolume::with_geometry(
            ndarray::Array3::zeros((z_mm.len(), 2, 2)),
            geometry,
            origin,
            Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
            Some("CT".to_owned()),
        )
    }

    #[test]
    fn cells_carry_patient_coordinates_in_reading_order() {
        // Non-uniform axis, origin far from zero: labels are patient mm at
        // each slot's own position, superior first.
        let vol = transversal_volume(&[-100.0, -95.0, -92.0, -89.0], [-250.0, -250.0, -100.0]);
        let cells = GridCells::build(&vol, false);
        assert_eq!(cells.axis, CoordAxis::Z);
        assert_eq!(cells.slots, vec![3, 2, 1, 0]);
        let want = [-89.0, -92.0, -95.0, -100.0];
        for (got, want) in cells.coords.iter().zip(want) {
            assert!((got - want).abs() < 1e-3, "{got} vs {want}");
        }
        assert_eq!(
            cells.window_readout(0, 9),
            "Images 1–4 / 4 · z -89.0 … -100.0 mm"
        );
    }
}
