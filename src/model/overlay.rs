use std::sync::Arc;

use egui::Color32;

use super::image_volume::ImageVolume;

// ---------------------------------------------------------------------------
// Colormap
// ---------------------------------------------------------------------------

/// Simple colourmap for overlay rendering (dose wash, PET, etc.).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Colormap {
    /// Red → yellow → white (good for dose).
    Hot,
    /// Blue → cyan → green → yellow → red (general purpose).
    Jet,
    /// Green tint — default for dose wash in RT.
    Wash,
}

impl Colormap {
    /// Map a normalised value in `[0, 1]` to an RGBA colour.
    pub fn map(&self, t: f32, alpha: f32) -> Color32 {
        let t = t.clamp(0.0, 1.0);
        let a = (alpha.clamp(0.0, 1.0) * 255.0) as u8;
        match self {
            Colormap::Hot => {
                // black → red → yellow → white
                let r = (t * 3.0).clamp(0.0, 1.0);
                let g = ((t - 1.0 / 3.0) * 3.0).clamp(0.0, 1.0);
                let b = ((t - 2.0 / 3.0) * 3.0).clamp(0.0, 1.0);
                Color32::from_rgba_unmultiplied(
                    (r * 255.0) as u8,
                    (g * 255.0) as u8,
                    (b * 255.0) as u8,
                    a,
                )
            }
            Colormap::Jet => {
                // Piecewise approximation of matplotlib's jet.
                let r = (1.5 - (4.0 * t - 3.0).abs()).clamp(0.0, 1.0);
                let g = (1.5 - (4.0 * t - 2.0).abs()).clamp(0.0, 1.0);
                let b = (1.5 - (4.0 * t - 1.0).abs()).clamp(0.0, 1.0);
                Color32::from_rgba_unmultiplied(
                    (r * 255.0) as u8,
                    (g * 255.0) as u8,
                    (b * 255.0) as u8,
                    a,
                )
            }
            Colormap::Wash => {
                // Transparent green → opaque green
                Color32::from_rgba_unmultiplied(0, (t * 200.0) as u8, 0, a)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Dose color stop
// ---------------------------------------------------------------------------

/// One control point in the dose-wash colour gradient.
#[derive(Clone, Debug)]
pub struct DoseColorStop {
    /// Absolute dose value in Gray.
    pub dose_gy: f32,
    /// RGB colour at this stop (alpha is applied separately by the renderer).
    pub color: Color32,
}

// ---------------------------------------------------------------------------
// Decoded dose grid
// ---------------------------------------------------------------------------

/// A decoded RT Dose pixel grid plus the spatial metadata needed to place or
/// sum it. Cached per MPR tab so re-selecting doses never re-downloads.
#[derive(Clone)]
pub struct DecodedDose {
    pub volume: Arc<ImageVolume>,
    /// ImageOrientationPatient: `[row_x, row_y, row_z, col_x, col_y, col_z]`.
    pub iop: [f32; 6],
    /// Maximum dose value in the grid (Gy).
    pub max_gy: f32,
}

// ---------------------------------------------------------------------------
// Overlay layer
// ---------------------------------------------------------------------------

/// A secondary volumetric overlay (dose grid, PET volume, etc.) displayed
/// on top of the primary image in all MPR viewports.
pub struct OverlayLayer {
    pub label: String,
    /// The overlay voxel data, wrapped in `Arc` so per-frame snapshots are cheap.
    pub volume: Arc<ImageVolume>,
    /// ImageOrientationPatient: `[row_x, row_y, row_z, col_x, col_y, col_z]`.
    pub iop: [f32; 6],
    pub colormap: Colormap,
    /// Opacity in `[0, 1]`.
    pub alpha: f32,
    /// The value range mapped to `[0, 1]` by the colormap.
    /// `display_range.0` is the minimum dose to display (transparent below).
    pub display_range: (f32, f32),
    pub visible: bool,
    /// Configurable colour stops for the dose-wash gradient, sorted ascending
    /// by `dose_gy`.  When non-empty and `colormap == Wash`, the renderer
    /// interpolates between these stops instead of using the built-in wash.
    pub dose_stops: Vec<DoseColorStop>,
}
