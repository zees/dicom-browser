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
    /// Perceptually uniform dark blue → green → yellow. Preferred wherever
    /// gradients are being read by eye (fluence, modulation): unlike `Jet` it has
    /// no false banding and stays monotone in lightness.
    Viridis,
}

/// Viridis anchors at 16 evenly spaced stops, interpolated linearly. Accurate to
/// about one 8-bit step, which is finer than the eye resolves in a colour ramp.
const VIRIDIS: [[u8; 3]; 16] = [
    [68, 1, 84],
    [72, 26, 108],
    [71, 47, 125],
    [65, 68, 135],
    [57, 86, 140],
    [49, 104, 142],
    [42, 120, 142],
    [35, 136, 142],
    [31, 152, 139],
    [34, 168, 132],
    [53, 183, 121],
    [84, 197, 104],
    [122, 209, 81],
    [165, 219, 54],
    [207, 226, 32],
    [253, 231, 37],
];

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
            Colormap::Viridis => {
                let last = VIRIDIS.len() - 1;
                let pos = t * last as f32;
                let i = (pos.floor() as usize).min(last);
                let j = (i + 1).min(last);
                let f = pos - i as f32;
                let lerp = |k: usize| {
                    (VIRIDIS[i][k] as f32 + (VIRIDIS[j][k] as f32 - VIRIDIS[i][k] as f32) * f) as u8
                };
                Color32::from_rgba_unmultiplied(lerp(0), lerp(1), lerp(2), a)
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

/// Marker colours for the dynamic top-of-scale extension appended by
/// [`extend_dose_stops`]: doses above the base palette render red → magenta →
/// white. Stops carrying exactly these colours are treated as the dynamic
/// extension (recomputed on the next extension) — a user who edits their
/// colour takes ownership and they become permanent base stops.
pub const DOSE_EXT_MAGENTA: Color32 = Color32::from_rgb(255, 0, 255);
pub const DOSE_EXT_WHITE: Color32 = Color32::from_rgb(255, 255, 255);

/// The standard dose-wash palette: fractions of `max_gy` from dark blue up to
/// dark red.
pub fn default_dose_stops(max_gy: f32) -> Vec<DoseColorStop> {
    [
        (0.10, Color32::from_rgb(0, 0, 139)),     // dark blue
        (0.28, Color32::from_rgb(0, 128, 0)),     // dark green
        (0.46, Color32::from_rgb(144, 238, 144)), // light green
        (0.64, Color32::from_rgb(255, 255, 0)),   // yellow
        (0.82, Color32::from_rgb(255, 140, 0)),   // orange
        (1.00, Color32::from_rgb(139, 0, 0)),     // dark red
    ]
    .iter()
    .map(|&(frac, color)| DoseColorStop {
        dose_gy: frac * max_gy,
        color,
    })
    .collect()
}

/// Adapt an existing dose-wash palette to a new displayed maximum **without
/// re-anchoring the base stops** — a colour, once assigned to an absolute Gy
/// value, keeps that meaning. When `new_max_gy` exceeds the base palette's top
/// stop (e.g. a dose sum is displayed), a magenta stop at the midpoint and a
/// white stop at the new maximum are appended, so doses beyond the base scale
/// show in colours that could not occur before. A previous dynamic extension
/// (identified by the marker colours) is recomputed; when the new maximum
/// falls back inside the base scale the extension disappears entirely.
///
/// Returns `true` when the palette now carries an extension.
pub fn extend_dose_stops(stops: &mut Vec<DoseColorStop>, new_max_gy: f32) -> bool {
    stops.retain(|s| s.color != DOSE_EXT_MAGENTA && s.color != DOSE_EXT_WHITE);
    if stops.is_empty() {
        return false;
    }
    let base_top = stops.iter().map(|s| s.dose_gy).fold(0.0_f32, f32::max);
    if new_max_gy <= base_top * 1.001 {
        return false;
    }
    stops.push(DoseColorStop {
        dose_gy: (base_top + new_max_gy) / 2.0,
        color: DOSE_EXT_MAGENTA,
    });
    stops.push(DoseColorStop {
        dose_gy: new_max_gy,
        color: DOSE_EXT_WHITE,
    });
    true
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A larger maximum appends magenta + white above the untouched base stops.
    #[test]
    fn extend_appends_markers_above_base() {
        let mut stops = default_dose_stops(20.0);
        let base = stops.clone();
        assert!(extend_dose_stops(&mut stops, 60.0));
        assert_eq!(stops.len(), base.len() + 2);
        for (a, b) in stops.iter().zip(&base) {
            assert_eq!(a.dose_gy, b.dose_gy);
            assert_eq!(a.color, b.color);
        }
        assert_eq!(stops[base.len()].color, DOSE_EXT_MAGENTA);
        assert!((stops[base.len()].dose_gy - 40.0).abs() < 1e-4);
        assert_eq!(stops[base.len() + 1].color, DOSE_EXT_WHITE);
        assert!((stops[base.len() + 1].dose_gy - 60.0).abs() < 1e-4);
    }

    /// A second extension recomputes the markers instead of stacking them.
    #[test]
    fn re_extension_replaces_previous_markers() {
        let mut stops = default_dose_stops(20.0);
        assert!(extend_dose_stops(&mut stops, 40.0));
        assert!(extend_dose_stops(&mut stops, 80.0));
        let markers: Vec<&DoseColorStop> = stops
            .iter()
            .filter(|s| s.color == DOSE_EXT_MAGENTA || s.color == DOSE_EXT_WHITE)
            .collect();
        assert_eq!(markers.len(), 2);
        assert!((markers[0].dose_gy - 50.0).abs() < 1e-4);
        assert!((markers[1].dose_gy - 80.0).abs() < 1e-4);
    }

    /// Falling back inside the base scale removes the extension and restores
    /// the base palette exactly.
    #[test]
    fn extension_disappears_when_max_shrinks() {
        let mut stops = default_dose_stops(20.0);
        let base = stops.clone();
        assert!(extend_dose_stops(&mut stops, 60.0));
        assert!(!extend_dose_stops(&mut stops, 20.0));
        assert_eq!(stops.len(), base.len());
        for (a, b) in stops.iter().zip(&base) {
            assert_eq!(a.dose_gy, b.dose_gy);
            assert_eq!(a.color, b.color);
        }
    }

    /// An empty palette is left alone.
    #[test]
    fn empty_stops_are_not_extended() {
        let mut stops = Vec::new();
        assert!(!extend_dose_stops(&mut stops, 60.0));
        assert!(stops.is_empty());
    }
}
