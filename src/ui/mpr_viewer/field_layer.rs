// ---------------------------------------------------------------------------
// Deformation-field display for deformable registrations (plan-51 phase 2).
//
// The DVF Δ lives in the Registered frame. Both views sample it on one
// screen-space lattice, anchored in display mm so it stays put while panning,
// and draw immediately with the painter:
// - arrows: the in-plane part of Δ, from the lattice point x towards
//   x + Δ — where the Source is sampled for x (the pull-back direction);
// - a grid: the lattice lines with every point moved to x + Δ, i.e. the arrow
//   tips joined up, sampled between the nodes too so the lines bend smoothly.
// ---------------------------------------------------------------------------

use egui::{Color32, Pos2, Rect, Shape, Stroke, Vec2};

use super::MprViewer;
use super::dose_layer::PlaneFrame;
use super::geometry::dot3;
use super::viewport_render::ViewportTransform;
use crate::model::DeformationField;

/// Overlay-pane settings of the field display. Not persisted.
#[derive(Clone, Copy)]
pub(super) struct FieldOverlay {
    pub(super) arrows: bool,
    pub(super) grid: bool,
    /// Lattice pitch of the arrows and grid lines, in screen points.
    pub(super) spacing: f32,
    /// Displacement drawn per mm of Δ, relative to the image scale
    /// (1 = true length).
    pub(super) gain: f32,
}

impl Default for FieldOverlay {
    fn default() -> Self {
        Self {
            arrows: false,
            grid: false,
            spacing: 24.0,
            gain: 1.0,
        }
    }
}

/// Bounds for the spacing slider, in screen points.
pub(super) const SPACING_RANGE: std::ops::RangeInclusive<f32> = 8.0..=120.0;

/// Upper bound on lattice points per viewport, whatever the spacing and size.
const MAX_POINTS: f32 = 20_000.0;

/// Grid samples per lattice cell along a line.
const GRID_SUBDIV: usize = 4;

/// The lattice and how to displace a point on it, for one viewport.
struct Lattice<'a> {
    field: &'a DeformationField,
    frame: PlaneFrame,
    t: ViewportTransform,
    /// Screen-right and screen-down in patient space.
    axes: ([f32; 3], [f32; 3]),
    /// Lattice pitch in display mm.
    pitch: f32,
    /// Lattice index ranges `[i0, i1] × [j0, j1]` (display mm = index · pitch).
    i: (f32, f32),
    j: (f32, f32),
}

impl<'a> Lattice<'a> {
    fn new(viewer: &'a MprViewer, rect: Rect, vp_idx: usize, t: ViewportTransform) -> Option<Self> {
        let (mapping, _) = viewer.reg.deformable.as_ref()?;
        if t.scale <= 0.0 {
            return None;
        }
        let frame = PlaneFrame::of_viewport(viewer, vp_idx, t)?;
        let field = mapping.field.as_ref();
        let to_mm = |p: Pos2| ((p - t.origin) / t.scale).to_pos2();
        let view_mm = Rect::from_min_max(to_mm(rect.min), to_mm(rect.max));
        let area = frame
            .footprint(field.grid.corners())
            .map(|f| f.intersect(t.image_mm).intersect(view_mm))
            .filter(|r| r.is_positive())?;
        let pitch = viewer.reg.field.spacing.max(*SPACING_RANGE.start()) / t.scale;
        let i = ((area.min.x / pitch).ceil(), (area.max.x / pitch).floor());
        let j = ((area.min.y / pitch).ceil(), (area.max.y / pitch).floor());
        if i.1 < i.0 || j.1 < j.0 || (i.1 - i.0 + 1.0) * (j.1 - j.0 + 1.0) > MAX_POINTS {
            return None;
        }
        Some(Self {
            field,
            frame,
            t,
            axes: frame.screen_axes(),
            pitch,
            i,
            j,
        })
    }

    /// Screen position of display-mm `(u, v)`.
    fn screen(&self, u: f32, v: f32) -> Pos2 {
        self.t.origin + Vec2::new(u, v) * self.t.scale
    }

    /// In-plane Δ at display-mm `(u, v)` in screen points, scaled by `gain`;
    /// `None` outside the grid or where Δ is undefined.
    fn offset(&self, u: f32, v: f32, gain: f32) -> Option<Vec2> {
        let d = self
            .field
            .displacement(self.frame.display_to_patient(u, v))?;
        let (e_u, e_v) = self.axes;
        Some(Vec2::new(dot3(d, e_u), dot3(d, e_v)) * self.t.scale * gain)
    }
}

fn shadow(width: f32) -> Stroke {
    Stroke::new(width + 1.8, Color32::from_black_alpha(150))
}

/// Draw the enabled field views (arrows, grid) over viewport `vp_idx`.
pub(super) fn draw_field_overlay(
    painter: &egui::Painter,
    rect: Rect,
    viewer: &MprViewer,
    vp_idx: usize,
    transform: Option<ViewportTransform>,
) {
    let s = viewer.reg.field;
    if !(s.arrows || s.grid) {
        return;
    }
    let Some(lat) = transform.and_then(|t| Lattice::new(viewer, rect, vp_idx, t)) else {
        return;
    };
    if s.grid {
        draw_grid(painter, &lat, s.gain);
    }
    if s.arrows {
        draw_arrows(painter, &lat, s.gain);
    }
}

/// Arrows from each lattice point along its in-plane Δ.
fn draw_arrows(painter: &egui::Painter, lat: &Lattice, gain: f32) {
    let line = Stroke::new(1.3, Color32::WHITE);
    let mut j = lat.j.0;
    while j <= lat.j.1 {
        let mut i = lat.i.0;
        while i <= lat.i.1 {
            let (u, v) = (i * lat.pitch, j * lat.pitch);
            if let Some(vec) = lat.offset(u, v, gain) {
                let origin = lat.screen(u, v);
                if vec.length() >= 2.0 {
                    painter.arrow(origin, vec, shadow(line.width));
                    painter.arrow(origin, vec, line);
                } else {
                    // Below arrow size (or straight through the plane): a dot,
                    // so "no in-plane motion" reads differently from "no data".
                    painter.circle_filled(origin, 1.2, Color32::from_white_alpha(170));
                }
            }
            i += 1.0;
        }
        j += 1.0;
    }
}

/// The lattice lines, each point moved by its in-plane Δ. A line breaks where
/// Δ is undefined.
fn draw_grid(painter: &egui::Painter, lat: &Lattice, gain: f32) {
    let line = Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 230, 120, 220));
    let step = lat.pitch / GRID_SUBDIV as f32;
    let n_i = ((lat.i.1 - lat.i.0) as usize) * GRID_SUBDIV;
    let n_j = ((lat.j.1 - lat.j.0) as usize) * GRID_SUBDIV;
    let (u0, v0) = (lat.i.0 * lat.pitch, lat.j.0 * lat.pitch);

    let mut polylines: Vec<Vec<Pos2>> = Vec::new();
    let mut trace = |points: &mut dyn Iterator<Item = (f32, f32)>| {
        let mut run = Vec::new();
        for (u, v) in points {
            match lat.offset(u, v, gain) {
                Some(off) => run.push(lat.screen(u, v) + off),
                None if run.len() >= 2 => polylines.push(std::mem::take(&mut run)),
                None => run.clear(),
            }
        }
        if run.len() >= 2 {
            polylines.push(run);
        }
    };
    // Rows (constant v), then columns (constant u).
    let mut j = lat.j.0;
    while j <= lat.j.1 {
        let v = j * lat.pitch;
        trace(&mut (0..=n_i).map(|k| (u0 + k as f32 * step, v)));
        j += 1.0;
    }
    let mut i = lat.i.0;
    while i <= lat.i.1 {
        let u = i * lat.pitch;
        trace(&mut (0..=n_j).map(|k| (u, v0 + k as f32 * step)));
        i += 1.0;
    }
    // All shadows first, so no shadow covers a line drawn before it.
    let shadows = polylines
        .iter()
        .map(|p| Shape::line(p.clone(), shadow(line.width)))
        .collect::<Vec<_>>();
    painter.extend(shadows);
    painter.extend(polylines.into_iter().map(|p| Shape::line(p, line)));
}
