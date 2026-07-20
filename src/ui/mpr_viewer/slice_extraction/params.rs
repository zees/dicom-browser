use std::sync::Arc;

use crate::model::overlay::Colormap;
use crate::model::{DoseColorStop, ImageVolume};

// ── Dose overlay parameters ───────────────────────────────────────────────────

/// Parameters for per-pixel dose-wash compositing.
/// Built from an `OverlayLayer` each render frame; all fields must be `Send`.
pub(in crate::ui::mpr_viewer) struct DoseOverlayParams {
    pub(in crate::ui::mpr_viewer) volume: Arc<ImageVolume>,
    pub(in crate::ui::mpr_viewer) iop: [f32; 6],
    pub(in crate::ui::mpr_viewer) alpha: f32,
    pub(in crate::ui::mpr_viewer) display_range: (f32, f32),
    pub(in crate::ui::mpr_viewer) colormap: Colormap,
    /// Colour stops for the dose-wash gradient (sorted ascending by dose_gy).
    /// When non-empty, the renderer interpolates between stops instead of
    /// using `colormap.map()`.
    pub(in crate::ui::mpr_viewer) dose_stops: Arc<Vec<DoseColorStop>>,
}

// ── Registration overlay parameters ─────────────────────────────────────────

/// Parameters for the per-pixel registration overlay compositing.
/// All fields must be `Send` so they can be moved into the rayon closure.
pub(in crate::ui::mpr_viewer) struct RegOverlayParams {
    pub(in crate::ui::mpr_viewer) secondary_vol: Arc<ImageVolume>,
    pub(in crate::ui::mpr_viewer) secondary_iop: [f32; 6],
    /// Primary-space → secondary-space transform (inverse of the REG matrix).
    pub(in crate::ui::mpr_viewer) matrix_inv: [[f32; 4]; 4],
    pub(in crate::ui::mpr_viewer) secondary_wc: f64,
    pub(in crate::ui::mpr_viewer) secondary_ww: f64,
    pub(in crate::ui::mpr_viewer) blend: f32,
    pub(in crate::ui::mpr_viewer) show_primary: bool,
    pub(in crate::ui::mpr_viewer) show_secondary: bool,
}

// ── Base-image override (registration swap) ──────────────────────────────────

/// Parameters for rendering an alternate image set as the *background* base,
/// resampled onto the reference (canvas) grid through a 4×4 transform. Unlike
/// `RegOverlayParams` this replaces the base pixels (mono windowed) rather than
/// fusing — the reference grid, overlays, and cursor are unchanged.
pub(in crate::ui::mpr_viewer) struct BaseOverrideParams {
    pub(in crate::ui::mpr_viewer) volume: Arc<ImageVolume>,
    pub(in crate::ui::mpr_viewer) iop: [f32; 6],
    /// Reference-patient → base-patient transform (row-major, per-pixel lookup).
    pub(in crate::ui::mpr_viewer) matrix_inv: [[f32; 4]; 4],
}

// ── Dose sampling mode ────────────────────────────────────────────────────────

/// Sampling quality used when compositing the dose overlay onto a slice image.
///
/// `NearestNeighbor` is used for interactive display (1 lookup per pixel).
/// `Trilinear` is reserved for point measurements where accuracy matters.
#[derive(Clone, Copy)]
pub(in crate::ui::mpr_viewer) enum DoseSamplingMode {
    NearestNeighbor,
    Trilinear,
}
