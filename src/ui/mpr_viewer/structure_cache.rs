// ---------------------------------------------------------------------------
// RT structure mesh build pipeline and boundary rendering.
//
// Each visible structure is reconstructed as a smoothed 3D triangle mesh in
// `structure_mesh.rs`. This module orchestrates the parallel rayon build,
// streams progress via mpsc, and exposes the egui drawing bridges
// (`draw_structure_overlays`, `beam_plane_boundary_segments`).
// ---------------------------------------------------------------------------

use log::debug;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};

use egui::{Color32, FontId, Pos2, Rect, Stroke, Vec2};
use rayon::prelude::*;

use crate::config::ContourDisplay;
use crate::model::{ContourGeometry, Cursor3D, SamplingGeometry, Structure3D, StructureGeometry};

use super::geometry::{cross3, dot3, normalize3};
use super::structure_mesh::{
    self, StructureMesh, intersect_mesh_with_axis_plane, intersect_mesh_with_oblique_plane,
};
use super::types::{Plane, ResolvedContourSampling, StructureBuildMsg, StructureMaskCache};

// ── Screen coordinate helper ─────────────────────────────────────────────────

#[inline]
fn map_plane_mm_to_screen(
    u_mm: f32,
    v_mm_raw: f32,
    origin: Pos2,
    scale: f32,
    v_flip: bool,
    phys_h: f32,
) -> Pos2 {
    let v_mm = if v_flip { phys_h - v_mm_raw } else { v_mm_raw };
    Pos2::new(origin.x + u_mm * scale, origin.y + v_mm * scale)
}

// ── Structure overlay rendering ──────────────────────────────────────────────

/// Draw all visible RT structure overlays onto a viewport painter.
///
/// Falls back to direct geometric contour intersection while the mesh cache
/// is still building or for structures whose mesh isn't ready.
/// Returns `Some(detected_hover)` when the cursor lies inside this viewport's
/// painter clip rect, where the inner option is `Some(structure_index)` for a
/// hit or `None` if no contour is under the cursor. Returns the outer `None`
/// when the cursor is not in this viewport at all (the caller should keep its
/// existing cross-viewport hover state in that case).
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_structure_overlays(
    painter: &egui::Painter,
    structures: &[Structure3D],
    structure_masks: Option<&StructureMaskCache>,
    plane: Plane,
    cursor: Cursor3D,
    _target_dims: (usize, usize, usize),
    (dz, dy, dx): (f32, f32, f32),
    _target_iop: Option<[f32; 6]>,
    origin: Pos2,
    scale: f32,
    v_flip: bool,
    phys_h: f32,
    contour_display: ContourDisplay,
    show_contour_vertices: bool,
    ct_origin: [f32; 3],
    prev_hovered: Option<usize>,
    structure_volume_mm3: &[Option<f32>],
) -> Option<Option<usize>> {
    if structures.is_empty() {
        return None;
    }

    let plane_mm = match plane {
        Plane::Axial => cursor.z * dz,
        Plane::Coronal => cursor.y * dy,
        Plane::Sagittal => cursor.x * dx,
    };

    let to_screen =
        |a: [f32; 2]| -> Pos2 { map_plane_mm_to_screen(a[0], a[1], origin, scale, v_flip, phys_h) };

    // ── 1. Collect screen-space segments per visible structure ─────────────
    //
    // Pre-collecting is what lets us hit-test the cursor before painting and
    // then apply the highlight stroke to whichever structure the cursor is
    // actually closest to. The cost is one extra Vec allocation per visible
    // structure per frame, which is negligible compared to the mesh slicing.
    let mut per_structure: Vec<(usize, Color32, Vec<[Pos2; 2]>)> = Vec::new();
    for (si, structure) in structures.iter().enumerate() {
        if !structure.visible {
            continue;
        }

        // Raw mode and the geometric fallback are contour-only. SEG voxel-mask
        // structures always render through their reconstructed mesh; until it
        // is ready they simply draw nothing.
        let segments_mm: Vec<([f32; 2], [f32; 2])> =
            if matches!(contour_display, ContourDisplay::Raw) {
                structure
                    .contour_geometry()
                    .map(|cg| raw_contour_segments(cg, plane, plane_mm, (dz, dy, dx)))
                    .unwrap_or_default()
            } else if let Some(mesh) = structure_masks
                .and_then(|cache| cache.per_structure.get(si))
                .and_then(|c| c.as_ref())
            {
                intersect_mesh_with_axis_plane(mesh, plane, plane_mm)
            } else if let Some(cg) = structure.contour_geometry() {
                fallback_intersect_segments(cg, plane, cursor, (dz, dy, dx))
            } else {
                Vec::new()
            };

        let screen_segments: Vec<[Pos2; 2]> = segments_mm
            .into_iter()
            .map(|(a, b)| [to_screen(a), to_screen(b)])
            .collect();
        if !screen_segments.is_empty() {
            per_structure.push((si, structure.color, screen_segments));
        }
    }

    // ── 2. Hit-test cursor against pre-collected segments ──────────────────
    let clip = painter.clip_rect();
    let hover_pos = painter.ctx().input(|i| i.pointer.hover_pos());
    let cursor_in_viewport = hover_pos.is_some_and(|p| clip.contains(p));

    let detected: Option<usize> = if cursor_in_viewport {
        const HIT_RADIUS_PX: f32 = 5.0;
        let hp = hover_pos.unwrap();
        let mut best: Option<(f32, usize)> = None;
        for (si, _, segs) in &per_structure {
            for seg in segs {
                let d2 = point_to_segment_dist_sq(hp, seg[0], seg[1]);
                if d2 < HIT_RADIUS_PX * HIT_RADIUS_PX && best.is_none_or(|(prev, _)| d2 < prev) {
                    best = Some((d2, *si));
                }
            }
        }
        best.map(|(_, si)| si)
    } else {
        None
    };

    // The structure that should be drawn thick: the freshly-detected hit in
    // this viewport (so the cursor's own viewport gives instant feedback),
    // OR the previously-hovered index (so the other two viewports show the
    // same highlight one frame later).
    let highlight: Option<usize> = detected.or(prev_hovered);

    // ── 3. Paint segments with optional highlight ──────────────────────────
    for (si, color, segs) in &per_structure {
        let stroke = if Some(*si) == highlight {
            Stroke::new(2.5, *color)
        } else {
            Stroke::new(1.25, *color)
        };
        for seg in segs {
            painter.line_segment(*seg, stroke);
        }
    }

    // ── 4. Raw-mode vertex dots + per-vertex tooltip ───────────────────────
    // The raw-vertex routine draws a *combined* tooltip (color + name +
    // volume + mm coordinates) when the cursor is on a vertex dot, so we
    // must suppress the separate ROI tooltip below for the same structure.
    let vertex_tooltip_drawn_for: Option<usize> =
        if matches!(contour_display, ContourDisplay::Raw) && show_contour_vertices {
            draw_raw_vertex_dots_and_tooltip(
                painter,
                structures,
                plane,
                plane_mm,
                (dz, dy, dx),
                origin,
                scale,
                v_flip,
                phys_h,
                ct_origin,
                structure_volume_mm3,
            )
        } else {
            None
        };

    // ── 5. ROI hover tooltip (only in the viewport with the cursor) ────────
    if cursor_in_viewport
        && vertex_tooltip_drawn_for.is_none()
        && let (Some(idx), Some(hp)) = (detected, hover_pos)
        && let Some(structure) = structures.get(idx)
    {
        let volume_mm3 = structure_volume_mm3.get(idx).copied().flatten();
        draw_roi_hover_tooltip(painter, hp, &structure.name, structure.color, volume_mm3);
    }

    if cursor_in_viewport {
        Some(detected)
    } else {
        None
    }
}

fn fallback_intersect_segments(
    cg: &ContourGeometry,
    plane: Plane,
    cursor: Cursor3D,
    (dz, dy, dx): (f32, f32, f32),
) -> Vec<([f32; 2], [f32; 2])> {
    let (slice_mm, tolerance_mm) = match plane {
        Plane::Axial => (cursor.z * dz, dz.max(0.5)),
        Plane::Coronal => (cursor.y * dy, dy.max(0.5)),
        Plane::Sagittal => (cursor.x * dx, dx.max(0.5)),
    };
    let polylines_mm = match plane {
        Plane::Axial => cg.intersect_axial(slice_mm, tolerance_mm),
        Plane::Coronal => cg.intersect_coronal(slice_mm, tolerance_mm),
        Plane::Sagittal => cg.intersect_sagittal(slice_mm, tolerance_mm),
    };
    let mut out = Vec::new();
    for poly in polylines_mm {
        if poly.len() < 2 {
            continue;
        }
        for i in 0..poly.len() {
            let a = poly[i];
            let b = poly[(i + 1) % poly.len()];
            out.push((a, b));
        }
    }
    out
}

#[inline]
fn point_to_segment_dist_sq(p: Pos2, a: Pos2, b: Pos2) -> f32 {
    let abx = b.x - a.x;
    let aby = b.y - a.y;
    let l2 = abx * abx + aby * aby;
    let t = if l2 > 1e-6 {
        ((p.x - a.x) * abx + (p.y - a.y) * aby) / l2
    } else {
        0.0
    };
    let t = t.clamp(0.0, 1.0);
    let qx = a.x + t * abx;
    let qy = a.y + t * aby;
    let dx = p.x - qx;
    let dy = p.y - qy;
    dx * dx + dy * dy
}

fn draw_roi_hover_tooltip(
    painter: &egui::Painter,
    anchor: Pos2,
    name: &str,
    color: Color32,
    volume_mm3: Option<f32>,
) {
    const PAD: f32 = 6.0;
    const LINE_GAP: f32 = 2.0;
    const SWATCH: f32 = 10.0;
    const BG: Color32 = Color32::from_rgba_premultiplied(20, 20, 20, 230);
    const FG: Color32 = Color32::from_rgb(240, 240, 240);
    const STROKE_COL: Color32 = Color32::from_gray(90);

    let name_font = FontId::proportional(11.0);
    let body_font = FontId::monospace(10.0);

    let name_galley = painter.layout_no_wrap(name.to_owned(), name_font, FG);
    let volume_text = match volume_mm3 {
        Some(v) if v >= 1_000.0 => format!("{:.2} cm³", v / 1_000.0),
        Some(v) => format!("{:.1} mm³", v),
        None => "volume: pending…".to_owned(),
    };
    let vol_galley = painter.layout_no_wrap(volume_text, body_font, FG);

    let header_h = name_galley.size().y.max(SWATCH);
    let content_w = (SWATCH + 6.0 + name_galley.size().x).max(vol_galley.size().x);
    let content_h = header_h + LINE_GAP + vol_galley.size().y;
    let size = Vec2::new(content_w + PAD * 2.0, content_h + PAD * 2.0);

    let clip = painter.clip_rect();
    let mut tl = Pos2::new(anchor.x + 14.0, anchor.y + 14.0);
    if tl.x + size.x > clip.max.x {
        tl.x = anchor.x - 14.0 - size.x;
    }
    if tl.y + size.y > clip.max.y {
        tl.y = anchor.y - 14.0 - size.y;
    }
    tl.x = tl.x.max(clip.min.x + 2.0);
    tl.y = tl.y.max(clip.min.y + 2.0);

    let bg = Rect::from_min_size(tl, size);
    painter.rect_filled(bg, 3.0, BG);
    painter.rect_stroke(
        bg,
        3.0,
        Stroke::new(0.5, STROKE_COL),
        egui::StrokeKind::Outside,
    );

    // Header row: colored swatch + name.
    let row_y = tl.y + PAD;
    let swatch_rect = Rect::from_min_size(
        Pos2::new(tl.x + PAD, row_y + (header_h - SWATCH) * 0.5),
        Vec2::splat(SWATCH),
    );
    painter.rect_filled(swatch_rect, 1.0, color);
    painter.rect_stroke(
        swatch_rect,
        1.0,
        Stroke::new(0.5, STROKE_COL),
        egui::StrokeKind::Outside,
    );

    painter.galley(
        Pos2::new(
            swatch_rect.right() + 6.0,
            row_y + (header_h - name_galley.size().y) * 0.5,
        ),
        name_galley,
        FG,
    );

    // Volume line.
    painter.galley(
        Pos2::new(tl.x + PAD, row_y + header_h + LINE_GAP),
        vol_galley,
        FG,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_raw_vertex_dots_and_tooltip(
    painter: &egui::Painter,
    structures: &[Structure3D],
    plane: Plane,
    plane_mm: f32,
    spacing: (f32, f32, f32),
    origin: Pos2,
    scale: f32,
    v_flip: bool,
    phys_h: f32,
    ct_origin: [f32; 3],
    structure_volume_mm3: &[Option<f32>],
) -> Option<usize> {
    const DOT_RADIUS: f32 = 2.5;
    const HIT_RADIUS_SQ: f32 = 8.0 * 8.0;

    let hover_pos = painter.ctx().input(|i| i.pointer.hover_pos());

    // (squared_distance, vertex_mm, structure_index)
    let mut best_hit: Option<(f32, [f32; 3], usize)> = None;

    for (si, structure) in structures.iter().enumerate() {
        if !structure.visible {
            continue;
        }
        let Some(cg) = structure.contour_geometry() else {
            continue;
        };
        for vertex in raw_contour_vertices(cg, plane, plane_mm, spacing) {
            let in_plane = project_3d_to_view_plane(vertex, plane);
            let screen =
                map_plane_mm_to_screen(in_plane[0], in_plane[1], origin, scale, v_flip, phys_h);
            painter.circle_filled(screen, DOT_RADIUS, structure.color);

            if let Some(hp) = hover_pos {
                let dx = hp.x - screen.x;
                let dy = hp.y - screen.y;
                let d2 = dx * dx + dy * dy;
                if d2 < HIT_RADIUS_SQ && best_hit.as_ref().is_none_or(|(prev, _, _)| d2 < *prev) {
                    best_hit = Some((d2, vertex, si));
                }
            }
        }
    }

    let (_, vertex, si) = best_hit?;
    let structure = structures.get(si)?;
    let hp = hover_pos?;

    // Highlight the hovered vertex.
    let in_plane = project_3d_to_view_plane(vertex, plane);
    let dot_screen =
        map_plane_mm_to_screen(in_plane[0], in_plane[1], origin, scale, v_flip, phys_h);
    painter.circle_stroke(
        dot_screen,
        DOT_RADIUS + 2.5,
        Stroke::new(1.5, structure.color),
    );

    // Combined tooltip: ROI swatch + name + volume + absolute patient-mm
    // coordinates. Contour data is stored relative to the CT origin (see
    // rtstruct_worker), so add it back for display.
    let abs = [
        vertex[0] + ct_origin[0],
        vertex[1] + ct_origin[1],
        vertex[2] + ct_origin[2],
    ];
    let volume_mm3 = structure_volume_mm3.get(si).copied().flatten();
    draw_vertex_with_roi_tooltip(
        painter,
        hp,
        &structure.name,
        structure.color,
        volume_mm3,
        abs,
    );
    Some(si)
}

/// Combined ROI + raw-vertex tooltip: color swatch + name + volume + absolute
/// patient-mm coordinates of the hovered contour vertex.
fn draw_vertex_with_roi_tooltip(
    painter: &egui::Painter,
    anchor: Pos2,
    name: &str,
    color: Color32,
    volume_mm3: Option<f32>,
    mm: [f32; 3],
) {
    const PAD: f32 = 6.0;
    const LINE_GAP: f32 = 2.0;
    const SWATCH: f32 = 10.0;
    const BG: Color32 = Color32::from_rgba_premultiplied(20, 20, 20, 230);
    const FG: Color32 = Color32::from_rgb(240, 240, 240);
    const STROKE_COL: Color32 = Color32::from_gray(90);

    let title_font = FontId::proportional(11.0);
    let body_font = FontId::monospace(10.0);

    let name_galley = painter.layout_no_wrap(name.to_owned(), title_font, FG);
    let volume_text = match volume_mm3 {
        Some(v) if v >= 1_000.0 => format!("{:.2} cm³", v / 1_000.0),
        Some(v) => format!("{:.1} mm³", v),
        None => "volume: pending…".to_owned(),
    };
    let body_galleys = [
        painter.layout_no_wrap(volume_text, body_font.clone(), FG),
        painter.layout_no_wrap(format!("x = {:>9.3} mm", mm[0]), body_font.clone(), FG),
        painter.layout_no_wrap(format!("y = {:>9.3} mm", mm[1]), body_font.clone(), FG),
        painter.layout_no_wrap(format!("z = {:>9.3} mm", mm[2]), body_font, FG),
    ];

    let header_h = name_galley.size().y.max(SWATCH);
    let body_w = body_galleys
        .iter()
        .map(|g| g.size().x)
        .fold(0.0_f32, f32::max);
    let content_w = (SWATCH + 6.0 + name_galley.size().x).max(body_w);
    let body_h: f32 = body_galleys.iter().map(|g| g.size().y).sum::<f32>()
        + LINE_GAP * (body_galleys.len() as f32 - 1.0);
    let content_h = header_h + LINE_GAP + body_h;
    let size = Vec2::new(content_w + PAD * 2.0, content_h + PAD * 2.0);

    let clip = painter.clip_rect();
    let mut tl = Pos2::new(anchor.x + 14.0, anchor.y + 14.0);
    if tl.x + size.x > clip.max.x {
        tl.x = anchor.x - 14.0 - size.x;
    }
    if tl.y + size.y > clip.max.y {
        tl.y = anchor.y - 14.0 - size.y;
    }
    tl.x = tl.x.max(clip.min.x + 2.0);
    tl.y = tl.y.max(clip.min.y + 2.0);

    let bg = Rect::from_min_size(tl, size);
    painter.rect_filled(bg, 3.0, BG);
    painter.rect_stroke(
        bg,
        3.0,
        Stroke::new(0.5, STROKE_COL),
        egui::StrokeKind::Outside,
    );

    // Header row: swatch + ROI name.
    let row_y = tl.y + PAD;
    let swatch_rect = Rect::from_min_size(
        Pos2::new(tl.x + PAD, row_y + (header_h - SWATCH) * 0.5),
        Vec2::splat(SWATCH),
    );
    painter.rect_filled(swatch_rect, 1.0, color);
    painter.rect_stroke(
        swatch_rect,
        1.0,
        Stroke::new(0.5, STROKE_COL),
        egui::StrokeKind::Outside,
    );
    let name_y = row_y + (header_h - name_galley.size().y) * 0.5;
    painter.galley(
        Pos2::new(swatch_rect.right() + 6.0, name_y),
        name_galley,
        FG,
    );

    // Body lines (volume + x/y/z).
    let mut y = row_y + header_h + LINE_GAP;
    for galley in body_galleys {
        let h = galley.size().y;
        painter.galley(Pos2::new(tl.x + PAD, y), galley, FG);
        y += h + LINE_GAP;
    }
}

#[inline]
fn project_3d_to_view_plane(p: [f32; 3], plane: Plane) -> [f32; 2] {
    match plane {
        Plane::Axial => [p[0], p[1]],
        Plane::Coronal => [p[0], p[2]],
        Plane::Sagittal => [p[1], p[2]],
    }
}

fn raw_contour_vertices(
    cg: &ContourGeometry,
    plane: Plane,
    plane_mm: f32,
    (dz, _dy, _dx): (f32, f32, f32),
) -> Vec<[f32; 3]> {
    match plane {
        Plane::Axial => raw_axial_vertices(cg, plane_mm, dz),
        Plane::Coronal => raw_perpendicular_vertices(cg, plane_mm, 1),
        Plane::Sagittal => raw_perpendicular_vertices(cg, plane_mm, 0),
    }
}

fn raw_axial_vertices(cg: &ContourGeometry, z_mm: f32, slice_spacing_mm: f32) -> Vec<[f32; 3]> {
    let tolerance = (slice_spacing_mm * 0.5).max(0.1);
    let mut best_contour: Option<&Vec<[f32; 3]>> = None;
    let mut best_dist = f32::INFINITY;
    for contour in &cg.contours {
        if contour.len() < 3 {
            continue;
        }
        let z = contour_mean_z(contour);
        let d = (z - z_mm).abs();
        if d < best_dist && d <= tolerance {
            best_dist = d;
            best_contour = Some(contour);
        }
    }
    match best_contour {
        Some(c) => c.clone(),
        None => Vec::new(),
    }
}

fn raw_perpendicular_vertices(
    cg: &ContourGeometry,
    plane_mm: f32,
    fixed_axis: usize,
) -> Vec<[f32; 3]> {
    let mut out = Vec::new();
    for contour in &cg.contours {
        if contour.len() < 3 {
            continue;
        }
        out.extend(contour_crossings_at(contour, fixed_axis, plane_mm));
    }
    out
}

// ── Raw RTSS contour rendering ───────────────────────────────────────────────
//
// Smoothing is bypassed. In axial we snap to the nearest contour z (within ½
// CT slice spacing) and draw the recorded polygon edges; outside that
// tolerance we draw nothing. In coronal / sagittal we intersect each contour
// polygon with the cutting plane and bridge adjacent contour planes with
// straight line segments, plus a "rib" between paired crossings at each
// contour plane itself.

fn raw_contour_segments(
    cg: &ContourGeometry,
    plane: Plane,
    plane_mm: f32,
    (dz, _dy, _dx): (f32, f32, f32),
) -> Vec<([f32; 2], [f32; 2])> {
    match plane {
        // Axial uses dz to size the snap tolerance. Coronal / sagittal pull
        // their in-plane coordinates straight from the contour data, so they
        // don't need dy / dx.
        Plane::Axial => raw_axial_segments(cg, plane_mm, dz),
        Plane::Coronal => raw_perpendicular_segments(cg, plane_mm, 1),
        Plane::Sagittal => raw_perpendicular_segments(cg, plane_mm, 0),
    }
}

fn raw_axial_segments(
    cg: &ContourGeometry,
    z_mm: f32,
    slice_spacing_mm: f32,
) -> Vec<([f32; 2], [f32; 2])> {
    let tolerance = (slice_spacing_mm * 0.5).max(0.1);
    let mut best_contour: Option<&Vec<[f32; 3]>> = None;
    let mut best_dist = f32::INFINITY;
    for contour in &cg.contours {
        if contour.len() < 3 {
            continue;
        }
        let z = contour_mean_z(contour);
        let d = (z - z_mm).abs();
        if d < best_dist && d <= tolerance {
            best_dist = d;
            best_contour = Some(contour);
        }
    }

    let Some(contour) = best_contour else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(contour.len());
    let n = contour.len();
    for i in 0..n {
        let a = contour[i];
        let b = contour[(i + 1) % n];
        out.push(([a[0], a[1]], [b[0], b[1]]));
    }
    out
}

/// For coronal (`fixed_axis = 1`) or sagittal (`fixed_axis = 0`) slices, find
/// each contour's polygon crossings with the cutting plane, draw a "rib" at
/// the contour plane between paired crossings, and bridge adjacent contour
/// planes with straight lines.
fn raw_perpendicular_segments(
    cg: &ContourGeometry,
    plane_mm: f32,
    fixed_axis: usize,
) -> Vec<([f32; 2], [f32; 2])> {
    let in_plane_axis = if fixed_axis == 0 { 1 } else { 0 };

    // Per contour plane: (z, sorted_in_plane_coords).
    let mut per_contour: Vec<(f32, Vec<f32>)> = Vec::new();
    for contour in &cg.contours {
        if contour.len() < 3 {
            continue;
        }
        let crossings = contour_crossings_at(contour, fixed_axis, plane_mm);
        if crossings.is_empty() {
            continue;
        }
        let z = contour_mean_z(contour);
        let mut xs: Vec<f32> = crossings.into_iter().map(|p| p[in_plane_axis]).collect();
        xs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        per_contour.push((z, xs));
    }
    per_contour.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));

    let mut out = Vec::new();

    // Ribs at each contour plane: pair consecutive crossings (entry/exit).
    for (z, xs) in &per_contour {
        for pair in xs.chunks(2) {
            if pair.len() == 2 {
                out.push(([pair[0], *z], [pair[1], *z]));
            }
        }
    }

    // Ladders between adjacent contour planes.
    for i in 0..per_contour.len().saturating_sub(1) {
        let (z_a, xs_a) = &per_contour[i];
        let (z_b, xs_b) = &per_contour[i + 1];
        let n = xs_a.len().min(xs_b.len());
        for k in 0..n {
            out.push(([xs_a[k], *z_a], [xs_b[k], *z_b]));
        }
    }

    out
}

fn contour_mean_z(contour: &[[f32; 3]]) -> f32 {
    let sum: f32 = contour.iter().map(|p| p[2]).sum();
    sum / contour.len() as f32
}

/// Edges of `contour` crossing `axis == plane_mm`. For an axial contour each
/// crossing is a 3D point on the polygon boundary at the slice plane.
fn contour_crossings_at(contour: &[[f32; 3]], axis: usize, plane_mm: f32) -> Vec<[f32; 3]> {
    let n = contour.len();
    let mut out = Vec::new();
    for i in 0..n {
        let a = contour[i];
        let b = contour[(i + 1) % n];
        let da = a[axis] - plane_mm;
        let db = b[axis] - plane_mm;
        // Skip edges that lie fully on the same side or fully on the plane.
        if da * db > 0.0 {
            continue;
        }
        let denom = a[axis] - b[axis];
        if denom.abs() < 1e-6 {
            continue;
        }
        let t = da / denom;
        out.push([
            a[0] + t * (b[0] - a[0]),
            a[1] + t * (b[1] - a[1]),
            a[2] + t * (b[2] - a[2]),
        ]);
    }
    out
}

// ── Structure mesh build pipeline ────────────────────────────────────────────

pub(super) fn build_structure_slice_cache_with_progress(
    structures: &[Structure3D],
    build_flags: &[bool],
    dims: (usize, usize, usize),
    spacing: (f32, f32, f32),
    generation: u64,
    tx: &mpsc::Sender<StructureBuildMsg>,
) {
    let (nz, ny, nx) = dims;
    let (dz, dy, dx) = spacing;
    let total = structures.len();
    let done = Arc::new(AtomicUsize::new(0));
    let tx_progress = tx.clone();

    let _: Vec<()> = structures
        .par_iter()
        .enumerate()
        .map_init(
            || tx_progress.clone(),
            |tx_local, (idx, structure)| {
                if !build_flags.get(idx).copied().unwrap_or(false) {
                    return;
                }
                if dz <= 0.0 || dy <= 0.0 || dx <= 0.0 || nz == 0 || ny == 0 || nx == 0 {
                    return;
                }

                let mesh = match &structure.geometry {
                    StructureGeometry::Contours(cg) => {
                        let resolved = resolve_contour_sampling(cg);
                        if resolved.is_empty() {
                            None
                        } else {
                            structure_mesh::build_structure_mesh(&resolved, spacing)
                        }
                    }
                    StructureGeometry::VoxelMask(mask) => {
                        structure_mesh::build_structure_mesh_from_mask(mask)
                    }
                };

                if let Some(mesh) = mesh {
                    let _ = tx_local.send(StructureBuildMsg::RoiReady {
                        generation,
                        index: idx,
                        mesh,
                    });
                }

                let completed = done.fetch_add(1, Ordering::Relaxed) + 1;
                let _ = tx_local.send(StructureBuildMsg::Progress {
                    generation,
                    done: completed,
                    total,
                });
            },
        )
        .collect();
}

// ── Contour resolution (geometry-aware sampling) ─────────────────────────────

fn resolve_contour_sampling(cg: &ContourGeometry) -> Vec<ResolvedContourSampling> {
    let mut resolved = Vec::new();

    for (contour_index, points_mm) in cg.contours.iter().enumerate() {
        let Some(geometry) = cg.effective_sampling_geometry(contour_index).cloned() else {
            continue;
        };
        if points_mm.len() < 3 {
            continue;
        }

        let Some(plane_offset_mm) = cg
            .contour_sampling
            .get(contour_index)
            .and_then(|meta| meta.plane_offset_mm)
            .or_else(|| compute_contour_plane_offset_mm(points_mm, &geometry))
        else {
            debug!(
                "RTSTRUCT: contour resolution skipped for contour={} due to incomplete sampling geometry",
                contour_index,
            );
            continue;
        };

        if let Some(normal_span_mm) = contour_normal_span_mm(points_mm, &geometry)
            && normal_span_mm > 0.5
        {
            debug!(
                "RTSTRUCT: contour plane residual for contour={} is {:.6} mm",
                contour_index, normal_span_mm,
            );
        }

        resolved.push(ResolvedContourSampling {
            contour_index,
            points_mm: points_mm.clone(),
            geometry,
            plane_offset_mm,
        });
    }

    resolved
}

fn compute_contour_plane_offset_mm(
    points_mm: &[[f32; 3]],
    geometry: &SamplingGeometry,
) -> Option<f32> {
    let ipp = geometry.image_position?;
    let normal = sampling_geometry_normal(geometry)?;
    let sum = points_mm.iter().fold(0.0f32, |acc, point| {
        acc + dot3(
            [point[0] - ipp[0], point[1] - ipp[1], point[2] - ipp[2]],
            normal,
        )
    });
    Some(sum / points_mm.len() as f32)
}

fn contour_normal_span_mm(points_mm: &[[f32; 3]], geometry: &SamplingGeometry) -> Option<f32> {
    let ipp = geometry.image_position?;
    let normal = sampling_geometry_normal(geometry)?;
    let mut min_offset = f32::INFINITY;
    let mut max_offset = f32::NEG_INFINITY;
    for point in points_mm {
        let offset = dot3(
            [point[0] - ipp[0], point[1] - ipp[1], point[2] - ipp[2]],
            normal,
        );
        min_offset = min_offset.min(offset);
        max_offset = max_offset.max(offset);
    }
    Some(max_offset - min_offset)
}

fn sampling_geometry_normal(geometry: &SamplingGeometry) -> Option<[f32; 3]> {
    let iop = geometry.image_orientation?;
    Some(normalize3(cross3(
        [iop[0], iop[1], iop[2]],
        [iop[3], iop[4], iop[5]],
    )))
}

// ── Structure geometry estimates ─────────────────────────────────────────────

pub(super) fn estimate_structure_voxel_volume(
    structure: &Structure3D,
    (dz, dy, dx): (f32, f32, f32),
) -> usize {
    if dz <= 0.0 || dy <= 0.0 || dx <= 0.0 {
        return 0;
    }

    // Voxel-mask structures already carry a grid: its total voxel count is the
    // reconstruction cost proxy the contour path estimates from a bounding box.
    let cg = match &structure.geometry {
        StructureGeometry::Contours(cg) => cg,
        StructureGeometry::VoxelMask(mask) => {
            let (nz, ny, nx) = mask.dims;
            return nx.saturating_mul(ny).saturating_mul(nz);
        }
    };

    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut min_z = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    let mut max_z = f32::NEG_INFINITY;

    for contour in &cg.contours {
        for point in contour {
            min_x = min_x.min(point[0]);
            min_y = min_y.min(point[1]);
            min_z = min_z.min(point[2]);
            max_x = max_x.max(point[0]);
            max_y = max_y.max(point[1]);
            max_z = max_z.max(point[2]);
        }
    }

    if !min_x.is_finite()
        || !min_y.is_finite()
        || !min_z.is_finite()
        || !max_x.is_finite()
        || !max_y.is_finite()
        || !max_z.is_finite()
    {
        return 0;
    }

    let sx = ((max_x - min_x) / dx).abs().ceil().max(1.0) as usize;
    let sy = ((max_y - min_y) / dy).abs().ceil().max(1.0) as usize;
    let sz = ((max_z - min_z) / dz).abs().ceil().max(1.0) as usize;
    sx.saturating_mul(sy).saturating_mul(sz)
}

pub(super) fn structure_z_range_mm(structure: &Structure3D) -> Option<(f32, f32)> {
    match &structure.geometry {
        StructureGeometry::Contours(cg) => cg.z_range_mm(),
        StructureGeometry::VoxelMask(mask) => mask.z_range_mm(),
    }
}

// ── Beam's-eye-view oblique slice of a structure ─────────────────────────────

/// Slice the structure mesh with the beam's isocenter plane and return
/// boundary segments in beam (u, v) mm coordinates (u along `right`, v along
/// `up`, zero at `iso`).
pub(super) fn beam_plane_boundary_segments(
    mesh: &StructureMesh,
    iso: [f32; 3],
    right: [f32; 3],
    up: [f32; 3],
) -> Vec<([f32; 2], [f32; 2])> {
    intersect_mesh_with_oblique_plane(mesh, iso, right, up)
}
