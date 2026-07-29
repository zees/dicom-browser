//! Shared Ctrl+scroll zoom bounds for the 2D image views (MPR viewports, BEV,
//! MLC aperture views). Each of those keeps its own `zoom` factor with its own
//! meaning — the MPR factor multiplies a fit-to-viewport scale, the BEV/MLC
//! factors divide a fixed field extent in mm — but the interaction limits are
//! the same everywhere, so they live here instead of being repeated per view.
//!
//! The 3D orbit camera is deliberately not a client: it clamps a camera radius
//! against the initial fit distance, which is a different quantity.

/// Smallest allowed zoom factor (most zoomed out).
pub const ZOOM_MIN: f32 = 0.5;

/// Largest allowed zoom factor (most zoomed in). Generous enough to inspect
/// individual contour points against the underlying voxel grid.
pub const ZOOM_MAX: f32 = 50.0;

/// Fraction of the current zoom added per unit of scroll delta.
pub const ZOOM_STEP: f32 = 0.1;

/// Apply a Ctrl+scroll `delta` to `zoom` and clamp it to
/// [`ZOOM_MIN`]..=[`ZOOM_MAX`].
///
/// Callers pass either the raw wheel delta (continuous, trackpad-friendly) or
/// its `signum()` (one fixed notch per event) depending on the view.
#[inline]
pub fn zoom_by_scroll(zoom: f32, delta: f32) -> f32 {
    (zoom * (1.0 + delta * ZOOM_STEP)).clamp(ZOOM_MIN, ZOOM_MAX)
}
