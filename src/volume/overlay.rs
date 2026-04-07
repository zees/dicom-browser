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
// Overlay layer
// ---------------------------------------------------------------------------

/// A secondary volumetric overlay (dose grid, PET volume, etc.) displayed
/// on top of the primary image in all MPR viewports.
///
/// Not yet rendered — this struct exists so the data model is in place and
/// the MPR viewer can hold `Vec<OverlayLayer>` without a later refactor.
pub struct OverlayLayer {
    pub label:         String,
    /// The overlay data, potentially at a different grid/spacing than the image.
    pub volume:        ImageVolume,
    pub colormap:      Colormap,
    /// Opacity in `[0, 1]`.
    pub alpha:         f32,
    /// The value range mapped to `[0, 1]` by the colormap.
    pub display_range: (f32, f32),
    pub visible:       bool,
}
