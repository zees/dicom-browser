// ---------------------------------------------------------------------------
// Image-grid lines: the voxel boundaries of another image grid (a phantom
// preview's export grid), cut by each viewport's plane.
//
// The grid may be rotated or sheared against the displayed volume. Its
// fractional voxel index is affine in patient space, so on a display plane it
// is `a + u·b + v·c` in display mm, and every boundary `index_k = m + ½` is a
// straight line there. Each line is clipped to the grid's extent along the
// other two indices and to the view.
// ---------------------------------------------------------------------------

use egui::{Color32, Pos2, Rect, Shape, Stroke, Vec2};

use super::MprViewer;
use super::dose_layer::PlaneFrame;
use super::viewport_render::ViewportTransform;

/// An image grid to outline, in patient mm.
#[derive(Clone, Debug, PartialEq)]
pub struct ImageGrid {
    /// Centre of voxel `(0, 0, 0)`.
    pub origin: [f64; 3],
    /// Step from one voxel to the next along columns, rows and slices (the
    /// slice step includes any shear).
    pub steps: [[f64; 3]; 3],
    /// `(columns, rows, slices)`.
    pub dims: [u32; 3],
    /// What the sidebar says about the grid.
    pub label: String,
}

impl MprViewer {
    /// Outline `grid` over the slices, or stop outlining when `None`.
    /// Paint-time only, like the value readout.
    pub fn set_image_grid(&mut self, grid: Option<ImageGrid>) {
        self.image_grid = grid;
    }

    /// The sidebar's *Image Grid* section: the toggle and what the grid is.
    pub(super) fn show_image_grid_controls(&mut self, ui: &mut egui::Ui) {
        let Some(grid) = &self.image_grid else {
            return;
        };
        let label = grid.label.clone();
        ui.checkbox(&mut self.image_grid_visible, "Show voxel boundaries")
            .on_hover_text(
                "Lines between the voxels of the grid the export is rendered on, \
                 cut by each slice. Lines closer than a few pixels fade out: zoom \
                 in to see them; the grid's outline always shows.",
            );
        ui.weak(label);
    }
}

/// Interior lines fade in between these screen spacings (points), so a grid
/// too fine to resolve shows only its outline instead of a solid wash.
const FADE_PX: (f32, f32) = (3.0, 8.0);

const LINE_RGB: (u8, u8, u8) = (80, 210, 255);

/// Draw the image grid's boundaries over viewport `vp_idx`, if it has one
/// and it is switched on.
pub(super) fn draw_image_grid(
    painter: &egui::Painter,
    rect: Rect,
    viewer: &MprViewer,
    vp_idx: usize,
    transform: Option<ViewportTransform>,
) {
    if !viewer.image_grid_visible {
        return;
    }
    let (Some(grid), Some(t)) = (viewer.image_grid.as_ref(), transform) else {
        return;
    };
    if t.scale <= 0.0 {
        return;
    }
    let Some(frame) = PlaneFrame::of_viewport(viewer, vp_idx, t) else {
        return;
    };
    let Some(inv) = invert3(grid.steps) else {
        return;
    };
    // Fractional voxel index at display mm (u, v) = a + u·b + v·c.
    let index_at = |u: f32, v: f32| -> [f64; 3] {
        let p = frame.display_to_patient(u, v);
        let d: [f64; 3] = std::array::from_fn(|k| p[k] as f64 - grid.origin[k]);
        std::array::from_fn(|r| (0..3).map(|k| inv[r][k] * d[k]).sum())
    };
    let a = index_at(0.0, 0.0);
    let (pu, pv) = (index_at(1.0, 0.0), index_at(0.0, 1.0));
    let b: [f64; 3] = std::array::from_fn(|k| pu[k] - a[k]);
    let c: [f64; 3] = std::array::from_fn(|k| pv[k] - a[k]);
    let dims = grid.dims.map(|n| n as f64);

    let to_mm = |p: Pos2| ((p - t.origin) / t.scale).to_pos2();
    let view = Rect::from_min_max(to_mm(rect.min), to_mm(rect.max));
    let corners = [
        view.left_top(),
        view.right_top(),
        view.left_bottom(),
        view.right_bottom(),
    ];

    let mut inner = Vec::new();
    let mut outline = Vec::new();
    for k in 0..3 {
        let g2 = b[k] * b[k] + c[k] * c[k];
        // Planes parallel to the display plane cut it nowhere.
        if g2 < 1e-12 {
            continue;
        }
        let g = g2.sqrt();
        let spacing_px = t.scale / g as f32;
        let fade = ((spacing_px - FADE_PX.0) / (FADE_PX.1 - FADE_PX.0)).clamp(0.0, 1.0);

        // Boundaries m + ½ for m in -1..n: the ones crossing the view.
        let along = corners.map(|p| a[k] + b[k] * p.x as f64 + c[k] * p.y as f64);
        let lo = along.iter().copied().fold(f64::INFINITY, f64::min);
        let hi = along.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let first = ((lo - 0.5).ceil() as i64).max(-1);
        let last = ((hi - 0.5).floor() as i64).min(dims[k] as i64 - 1);

        // Unit direction along the lines and the foot point of each.
        let dir = [-c[k] / g, b[k] / g];
        for m in first..=last {
            let edge = m == -1 || m == dims[k] as i64 - 1;
            if !edge && fade == 0.0 {
                continue;
            }
            let s = (m as f64 + 0.5 - a[k]) / g2;
            let foot = [s * b[k], s * c[k]];
            let Some((s0, s1)) = clip(foot, dir, k, [a, b, c], dims, view) else {
                continue;
            };
            let screen = |s: f64| {
                let mm = Vec2::new((foot[0] + s * dir[0]) as f32, (foot[1] + s * dir[1]) as f32);
                t.origin + mm * t.scale
            };
            let seg = [screen(s0), screen(s1)];
            if edge {
                outline.push(seg);
            } else {
                inner.push((seg, fade));
            }
        }
    }

    let (r, g, bl) = LINE_RGB;
    painter.extend(inner.into_iter().map(|(seg, fade)| {
        let alpha = (fade * 110.0) as u8;
        Shape::line_segment(
            seg,
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(r, g, bl, alpha)),
        )
    }));
    let stroke = Stroke::new(1.5, Color32::from_rgba_unmultiplied(r, g, bl, 230));
    painter.extend(
        outline
            .into_iter()
            .map(|seg| Shape::line_segment(seg, stroke)),
    );
}

/// The parameter range of the line `foot + s·dir` (display mm) on which the
/// indices other than `k` stay within the grid and the point within `view`;
/// `None` when that is empty.
fn clip(
    foot: [f64; 2],
    dir: [f64; 2],
    k: usize,
    [a, b, c]: [[f64; 3]; 3],
    dims: [f64; 3],
    view: Rect,
) -> Option<(f64, f64)> {
    let (mut s0, mut s1) = (f64::NEG_INFINITY, f64::INFINITY);
    // Keep lo ≤ x0 + s·dx ≤ hi.
    let mut keep = |x0: f64, dx: f64, lo: f64, hi: f64| {
        if dx.abs() < 1e-12 {
            if x0 < lo || x0 > hi {
                s0 = f64::INFINITY;
            }
            return;
        }
        let (e0, e1) = ((lo - x0) / dx, (hi - x0) / dx);
        s0 = s0.max(e0.min(e1));
        s1 = s1.min(e0.max(e1));
    };
    // A hair of slack, so a plane lying on a boundary still counts as in.
    const EPS: f64 = 1e-6;
    for o in (0..3).filter(|&o| o != k) {
        let x0 = a[o] + b[o] * foot[0] + c[o] * foot[1];
        let dx = b[o] * dir[0] + c[o] * dir[1];
        keep(x0, dx, -0.5 - EPS, dims[o] - 0.5 + EPS);
    }
    keep(foot[0], dir[0], view.min.x as f64, view.max.x as f64);
    keep(foot[1], dir[1], view.min.y as f64, view.max.y as f64);
    (s0 < s1).then_some((s0, s1))
}

/// Inverse of the matrix whose *columns* are `cols`, as rows; `None` when it
/// is singular.
fn invert3(cols: [[f64; 3]; 3]) -> Option<[[f64; 3]; 3]> {
    let [x, y, z] = cols;
    let cross = |p: [f64; 3], q: [f64; 3]| {
        [
            p[1] * q[2] - p[2] * q[1],
            p[2] * q[0] - p[0] * q[2],
            p[0] * q[1] - p[1] * q[0],
        ]
    };
    let dot = |p: [f64; 3], q: [f64; 3]| p[0] * q[0] + p[1] * q[1] + p[2] * q[2];
    let (yz, zx, xy) = (cross(y, z), cross(z, x), cross(x, y));
    let det = dot(x, yz);
    if det.abs() < 1e-12 {
        return None;
    }
    Some([yz, zx, xy].map(|r| r.map(|v| v / det)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invert3_undoes_a_sheared_grid() {
        let cols = [[0.5, 0.0, 0.0], [0.0, 0.5, 0.0], [0.3, 0.0, 2.0]];
        let inv = invert3(cols).unwrap();
        for (j, col) in cols.iter().enumerate() {
            for (i, row) in inv.iter().enumerate() {
                let v: f64 = (0..3).map(|k| row[k] * col[k]).sum();
                assert!((v - f64::from(u8::from(i == j))).abs() < 1e-12);
            }
        }
    }

    #[test]
    fn clip_keeps_line_inside_grid_and_view() {
        // Identity index map: index = (u, v, 0) on a 4 × 3 × 1 grid.
        let map = [[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        let view = Rect::from_min_max(Pos2::new(-10.0, -10.0), Pos2::new(10.0, 1.0));
        // The column boundary u = 1.5 runs along v.
        let (s0, s1) = clip([1.5, 0.0], [0.0, 1.0], 0, map, [4.0, 3.0, 1.0], view).unwrap();
        assert!((s0 + 0.5).abs() < 1e-5 && (s1 - 1.0).abs() < 1e-9);
        // The displayed plane is off the grid's single slice.
        let off = [[0.0, 0.0, 2.0], map[1], map[2]];
        assert!(clip([1.5, 0.0], [0.0, 1.0], 0, off, [4.0, 3.0, 1.0], view).is_none());
    }
}
