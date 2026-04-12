use egui::{Color32, ColorImage, RichText, TextureHandle, TextureOptions};
use rayon::prelude::*;

use crate::volume::ImageVolume;

// ---------------------------------------------------------------------------
// Public data types (shared with reg_worker)
// ---------------------------------------------------------------------------

/// An image volume with per-slice spatial metadata needed for coordinate
/// transforms during registration overlay rendering.
pub struct RegVolume {
    pub volume: ImageVolume,
    /// Image Position Patient (patient mm) for each slice.  Length == n_slices.
    pub slice_ipp: Vec<[f32; 3]>,
    /// Image Orientation Patient: [F_col_x, F_col_y, F_col_z,
    ///                              F_row_x, F_row_y, F_row_z]
    /// where F_col is the direction of increasing column index and
    /// F_row is the direction of increasing row index.
    pub iop: [f32; 6],
}

// ---------------------------------------------------------------------------
// RegistrationViewer
// ---------------------------------------------------------------------------

/// Axial overlay viewer for DICOM Spatial Registration objects.
///
/// Displays two image series on top of each other using a registration matrix
/// parsed from the REG DICOM instance:
/// - **Fixed** series rendered in blue.
/// - **Moving** series rendered in amber, resampled into fixed-image space.
///
/// A blend slider controls the relative contribution of each series.
pub struct RegistrationViewer {
    // ── Volumes ──────────────────────────────────────────────────────────────
    pub fixed:  Option<RegVolume>,
    pub moving: Option<RegVolume>,

    /// Registration matrix (moving patient space → fixed patient space).
    /// Stored for display / debugging.
    pub reg_matrix: Option<[[f32; 4]; 4]>,
    /// Pre-computed inverse: fixed patient space → moving patient space.
    pub reg_matrix_inv: Option<[[f32; 4]; 4]>,

    // ── Display state ─────────────────────────────────────────────────────────
    pub current_slice: usize,
    pub window_center: f64,
    pub window_width: f64,
    /// 0.0 = only fixed (blue), 1.0 = only moving (amber).
    pub blend: f32,

    // ── Texture cache ─────────────────────────────────────────────────────────
    composite_tex: Option<TextureHandle>,
    /// Set to `true` whenever any parameter that affects the rendered image changes.
    tex_dirty: bool,

    // ── Status ────────────────────────────────────────────────────────────────
    pub loading: bool,
    pub status_message: String,
    pub error: Option<String>,
}

impl RegistrationViewer {
    pub fn new() -> Self {
        Self {
            fixed:           None,
            moving:          None,
            reg_matrix:      None,
            reg_matrix_inv:  None,
            current_slice:   0,
            window_center:   128.0,
            window_width:    256.0,
            blend:           0.5,
            composite_tex:   None,
            tex_dirty:       true,
            loading:         true,
            status_message:  "Loading…".to_owned(),
            error:           None,
        }
    }

    /// Called by the task handler once loading completes.
    pub fn apply_volumes(
        &mut self,
        fixed:         RegVolume,
        moving:        RegVolume,
        reg_matrix:    [[f32; 4]; 4],
        reg_matrix_inv: [[f32; 4]; 4],
        window_center: f64,
        window_width:  f64,
    ) {
        self.current_slice = fixed.volume.n_slices() / 2;
        self.window_center = window_center;
        self.window_width  = window_width;
        self.reg_matrix     = Some(reg_matrix);
        self.reg_matrix_inv = Some(reg_matrix_inv);
        self.fixed   = Some(fixed);
        self.moving  = Some(moving);
        self.loading = false;
        self.tex_dirty = true;
    }

    // -----------------------------------------------------------------------
    // Main show entry point
    // -----------------------------------------------------------------------

    pub fn show(&mut self, ui: &mut egui::Ui) {
        if let Some(err) = &self.error.clone() {
            ui.add_space(8.0);
            ui.colored_label(Color32::RED, format!("Error: {err}"));
            return;
        }

        if self.loading {
            ui.centered_and_justified(|ui| {
                ui.vertical_centered(|ui| {
                    ui.add(egui::Spinner::new().size(32.0));
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(&self.status_message)
                            .italics()
                            .color(Color32::GRAY),
                    );
                });
            });
            return;
        }

        let Some(fixed) = &self.fixed else { return };

        let n = fixed.volume.n_slices();
        if n == 0 {
            ui.centered_and_justified(|ui| {
                ui.label(RichText::new("No frames loaded.").italics().color(Color32::GRAY));
            });
            return;
        }

        // ── Controls ─────────────────────────────────────────────────────────
        let mut dirty = false;

        // Window / Level
        ui.horizontal(|ui| {
            ui.label("WC:");
            let r = ui.add(egui::DragValue::new(&mut self.window_center).speed(1.0));
            if r.changed() { dirty = true; }
            ui.add_space(8.0);
            ui.label("WW:");
            let r = ui.add(
                egui::DragValue::new(&mut self.window_width).speed(1.0).range(1.0..=f64::MAX),
            );
            if r.changed() { dirty = true; }
        });

        // Blend slider
        ui.horizontal(|ui| {
            ui.label(RichText::new("■").color(BLUE_COLOR));
            ui.label("Fixed");
            ui.add_space(4.0);
            let r = ui.add(
                egui::Slider::new(&mut self.blend, 0.0..=1.0)
                    .show_value(false)
                    .clamping(egui::SliderClamping::Always),
            );
            if r.changed() { dirty = true; }
            ui.add_space(4.0);
            ui.label("Moving");
            ui.label(RichText::new("■").color(AMBER_COLOR));
        });

        // Slice navigation
        if self.current_slice >= n { self.current_slice = n - 1; }
        let scroll_delta = ui.input(|i| i.smooth_scroll_delta.y);
        if ui.rect_contains_pointer(ui.max_rect()) && scroll_delta != 0.0 {
            if scroll_delta < 0.0 && self.current_slice + 1 < n {
                self.current_slice += 1;
                dirty = true;
            } else if scroll_delta > 0.0 && self.current_slice > 0 {
                self.current_slice -= 1;
                dirty = true;
            }
        }

        ui.horizontal(|ui| {
            if ui.button("◀").clicked() && self.current_slice > 0 {
                self.current_slice -= 1;
                dirty = true;
            }
            ui.label(format!("{} / {}", self.current_slice + 1, n));
            if ui.button("▶").clicked() && self.current_slice + 1 < n {
                self.current_slice += 1;
                dirty = true;
            }
        });
        ui.separator();

        if dirty { self.tex_dirty = true; }

        // ── Rebuild composite texture if needed ──────────────────────────────
        if self.tex_dirty {
            if let Some(img) = self.build_composite(ui.ctx()) {
                self.composite_tex = Some(
                    ui.ctx().load_texture("reg_composite", img, TextureOptions::default()),
                );
                self.tex_dirty = false;
            }
        }

        // ── Render ───────────────────────────────────────────────────────────
        if let Some(tex) = &self.composite_tex {
            let tex_size = tex.size_vec2();
            let available = ui.available_size();
            let scale = if tex_size.x > 0.0 && tex_size.y > 0.0 {
                (available.x / tex_size.x)
                    .min(available.y / tex_size.y)
                    .min(4.0)
            } else {
                1.0
            };
            let display_size = tex_size * scale;
            let (rect, _) = ui.allocate_exact_size(display_size, egui::Sense::hover());
            ui.painter().image(
                tex.id(),
                rect,
                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
        }
    }

    // -----------------------------------------------------------------------
    // Composite image construction
    // -----------------------------------------------------------------------

    fn build_composite(&self, _ctx: &egui::Context) -> Option<ColorImage> {
        let fixed  = self.fixed.as_ref()?;
        let moving = self.moving.as_ref()?;
        let m_inv  = self.reg_matrix_inv.as_ref()?;

        let z   = self.current_slice.min(fixed.volume.n_slices().saturating_sub(1));
        let wc  = self.window_center;
        let ww  = self.window_width.max(1.0);
        let blend = self.blend.clamp(0.0, 1.0);

        let fixed_rows = fixed.volume.rows();
        let fixed_cols = fixed.volume.cols();

        // Extract the fixed axial slice.
        let fixed_slice = fixed.volume.axial_slice(z);

        // For each fixed pixel, resample the moving volume.
        let fixed_ipp = fixed.slice_ipp.get(z).copied().unwrap_or([0.0, 0.0, 0.0]);
        let fixed_iop = &fixed.iop;
        let fixed_dy = fixed.volume.spacing.1; // row spacing
        let fixed_dx = fixed.volume.spacing.2; // col spacing

        let moving_dy = moving.volume.spacing.1;
        let moving_dx = moving.volume.spacing.2;
        let moving_dz = moving.volume.spacing.0;
        let moving_iop = &moving.iop;

        // Precompute normal for the moving volume (cross product of F_col × F_row).
        let norm_m = cross3(
            [moving_iop[0], moving_iop[1], moving_iop[2]],
            [moving_iop[3], moving_iop[4], moving_iop[5]],
        );
        let moving_ipp0 = moving.slice_ipp.first().copied().unwrap_or([0.0, 0.0, 0.0]);

        // Build the composite row-major pixel buffer in parallel.
        let lower = wc - ww / 2.0;
        let range = ww;

        let pixels: Vec<Color32> = (0..(fixed_rows * fixed_cols))
            .into_par_iter()
            .map(|idx| {
                let row = idx / fixed_cols;
                let col = idx % fixed_cols;
                // ── Fixed pixel → patient coords ──────────────────────────────
                let px = fixed_ipp[0]
                    + col as f32 * fixed_dx * fixed_iop[0]
                    + row as f32 * fixed_dy * fixed_iop[3];
                let py = fixed_ipp[1]
                    + col as f32 * fixed_dx * fixed_iop[1]
                    + row as f32 * fixed_dy * fixed_iop[4];
                let pz = fixed_ipp[2]
                    + col as f32 * fixed_dx * fixed_iop[2]
                    + row as f32 * fixed_dy * fixed_iop[5];

                // ── Apply M_inv (fixed → moving patient coords) ───────────────
                let mx = m_inv[0][0]*px + m_inv[0][1]*py + m_inv[0][2]*pz + m_inv[0][3];
                let my = m_inv[1][0]*px + m_inv[1][1]*py + m_inv[1][2]*pz + m_inv[1][3];
                let mz = m_inv[2][0]*px + m_inv[2][1]*py + m_inv[2][2]*pz + m_inv[2][3];

                // ── Moving patient coords → voxel indices ─────────────────────
                let off = [mx - moving_ipp0[0], my - moving_ipp0[1], mz - moving_ipp0[2]];

                let z_m_float = dot3(off, norm_m) / moving_dz;
                let z_m = z_m_float.round() as isize;

                let moving_val_norm: f64 = if z_m < 0 || z_m >= moving.volume.n_slices() as isize {
                    0.0
                } else {
                    let z_m = z_m as usize;
                    let m_ipp = moving.slice_ipp.get(z_m).copied().unwrap_or(moving_ipp0);
                    let off2 = [mx - m_ipp[0], my - m_ipp[1], mz - m_ipp[2]];

                    let c_m = dot3(off2, [moving_iop[0], moving_iop[1], moving_iop[2]]) / moving_dx;
                    let r_m = dot3(off2, [moving_iop[3], moving_iop[4], moving_iop[5]]) / moving_dy;

                    let hu = sample_bilinear(&moving.volume, z_m, c_m, r_m);
                    ((hu - lower) / range).clamp(0.0, 1.0)
                };

                // ── Fixed pixel value ─────────────────────────────────────────
                let fixed_hu = fixed_slice[[row, col]];
                let fixed_norm = ((fixed_hu as f64 - lower) / range).clamp(0.0, 1.0);

                // ── Compose: blue for fixed, amber for moving ─────────────────
                //
                // Amber = (1.0, 0.75, 0.0) multiplied by moving intensity.
                // Blue  = (0.0, 0.35, 1.0) multiplied by fixed  intensity.
                //
                // The blend slider shifts the weight between them.
                let fw = (1.0 - blend) as f64;
                let mw = blend as f64;

                let r_f = 0.0;
                let g_f = 0.35 * fixed_norm * fw;
                let b_f = 1.0  * fixed_norm * fw;

                let r_m = 1.0  * moving_val_norm * mw;
                let g_m = 0.75 * moving_val_norm * mw;
                let b_m = 0.0;

                let r = ((r_f + r_m).clamp(0.0, 1.0) * 255.0) as u8;
                let g = ((g_f + g_m).clamp(0.0, 1.0) * 255.0) as u8;
                let b = ((b_f + b_m).clamp(0.0, 1.0) * 255.0) as u8;

                Color32::from_rgb(r, g, b)
            })
            .collect();

        Some(ColorImage {
            size:        [fixed_cols, fixed_rows],
            pixels,
            source_size: egui::epaint::vec2(fixed_cols as f32, fixed_rows as f32),
        })
    }
}

// ---------------------------------------------------------------------------
// Color constants for the legend
// ---------------------------------------------------------------------------

const BLUE_COLOR:  Color32 = Color32::from_rgb(0,   90, 255);
const AMBER_COLOR: Color32 = Color32::from_rgb(255, 191,   0);

// ---------------------------------------------------------------------------
// Spatial math helpers
// ---------------------------------------------------------------------------

#[inline]
fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Bilinear sample of the moving volume at fractional voxel position (c, r)
/// on slice z.  Out-of-bounds returns 0.0.  Result is normalised to [0, 1]
/// using the viewer's window/level (caller applies the normalisation via the
/// HU value returned here and the outer W/L).
fn sample_bilinear(vol: &ImageVolume, z: usize, c: f32, r: f32) -> f64 {
    let rows = vol.rows() as isize;
    let cols = vol.cols() as isize;

    let c0 = c.floor() as isize;
    let r0 = r.floor() as isize;
    let c1 = c0 + 1;
    let r1 = r0 + 1;

    let tc = (c - c.floor()) as f64;
    let tr = (r - r.floor()) as f64;

    let sample = |ri: isize, ci: isize| -> f64 {
        if ri < 0 || ri >= rows || ci < 0 || ci >= cols {
            return 0.0;
        }
        vol.axial_slice(z)[[ri as usize, ci as usize]] as f64
    };

    let v00 = sample(r0, c0);
    let v01 = sample(r0, c1);
    let v10 = sample(r1, c0);
    let v11 = sample(r1, c1);

    let v = v00 * (1.0 - tr) * (1.0 - tc)
          + v01 * (1.0 - tr) * tc
          + v10 * tr          * (1.0 - tc)
          + v11 * tr          * tc;
    v
}

// The windowing for the moving value is applied in `build_composite` using
// the same `lower` / `range` as the fixed volume so both are normalised on
// the same scale, which is the most common clinical expectation.  The caller
// can extend this to per-series W/L if needed.
