use egui::{Color32, FontId, Pos2, Rect, Stroke, Vec2};

use crate::config::{ContourCapture, ContourDisplay};
use crate::model::{Cursor3D, Structure3D, VolumeGeometry};

use super::super::geometry::{dot3, scale3};
use super::super::reference_check::{ContourPlacement, ReferenceCheck};
use super::super::structure_mesh::intersect_mesh_with_oblique_plane;
use super::super::structure_set::StructureState;
use super::super::types::{ContourViewSettings, HoveredVertex, Plane, StructureMaskCache};
use super::basis::{PlaneBasis, map_plane_mm_to_screen, project_uv};
use super::depth_shade::{depth_scale_mm, ghost_stroke, ghost_subdivisions, view_depth_sign};
use super::raw_contour::{
    AxialSlot, GhostSegment, RawVertexKind, axial_capture_tolerance_mm,
    fallback_intersect_segments, raw_contour_segments_on, raw_contour_vertices_on,
};

/// Colour of the BRTO reference-check mark on a flagged contour.
const FLAG_COLOR: Color32 = Color32::from_rgb(255, 150, 0);

/// Stroke width of a structure's contour lines, and the thicker width used for
/// the hovered structure. Raw-mode vertex end-circles use the same widths so a
/// ring reads as part of the contour it belongs to.
const CONTOUR_WIDTH: f32 = 1.25;
const CONTOUR_WIDTH_HIGHLIGHT: f32 = 2.5;

/// A list of 2D line segments in mm (either view-plane or screen space).
type SegmentsMm = Vec<([f32; 2], [f32; 2])>;
/// A ghost piece in screen space: the two endpoints plus their signed offsets
/// from the displayed plane (mm, patient-space sign).
type GhostDraw = ([Pos2; 2], f32, f32);

/// One structure's collected screen-space overlay.
struct StructureDraw {
    si: usize,
    color: Color32,
    /// In-slab raw edges / mesh slice / ribs — the recorded geometry.
    solid: Vec<[Pos2; 2]>,
    /// Raw out-of-slab remainder, drawn faint and depth-shaded.
    ghost: Vec<GhostDraw>,
    /// Dashed ladder connectors (raw tilted coronal / sagittal).
    dashed: Vec<[Pos2; 2]>,
    /// Depth scale (mm) for this ROI's ghost shading — per-ROI, because the
    /// capture slab it is floored against is per-ROI.
    depth_k: f32,
}

/// What `draw_structure_overlays` detected under the cursor this frame.
#[derive(Default, Clone, Copy)]
pub(in crate::ui::mpr_viewer) struct OverlayHover {
    /// `None` when the cursor is not in this viewport (caller keeps its state);
    /// `Some(idx_opt)` when it is, with the hovered structure index or `None`.
    pub(in crate::ui::mpr_viewer) structure: Option<Option<usize>>,
    /// The raw-mode contour vertex under the cursor this frame — `(structure
    /// index, patient-local mm)` — or `None`. Only the viewport holding the
    /// mouse yields `Some`.
    pub(in crate::ui::mpr_viewer) vertex: Option<HoveredVertex>,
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
pub(in crate::ui::mpr_viewer) fn draw_structure_overlays(
    painter: &egui::Painter,
    structures: &[Structure3D],
    structure_masks: Option<&StructureMaskCache>,
    plane: Plane,
    cursor: Cursor3D,
    _target_dims: (usize, usize, usize),
    geom: &VolumeGeometry,
    target_iop: Option<[f32; 6]>,
    origin: Pos2,
    scale: f32,
    v_flip: bool,
    phys_h: f32,
    settings: ContourViewSettings,
    ct_origin: [f32; 3],
    prev_hovered: Option<usize>,
    prev_hovered_vertex: Option<HoveredVertex>,
    structure_states: &[StructureState],
    // Display-mm predicate of the defacing preview (plan-57 §5.3): segments
    // whose midpoint it removes are not drawn. Display only.
    deface_clip: Option<&dyn Fn([f32; 3]) -> bool>,
    // BRTO reference check (plan-76 §3.4) and whether unreferenced contours
    // count as failures.
    reference: Option<&ReferenceCheck>,
    flag_unreferenced: bool,
) -> OverlayHover {
    if structures.is_empty() {
        return OverlayHover::default();
    }
    let (dy, dx) = (geom.row_mm(), geom.col_mm());
    let axial_slot = cursor.axial_index();
    // The displayed slot's distance to its nearer neighbour: the slab a slot
    // owns on a non-uniform axis, `dz` on a uniform one.
    let slot_gap = geom.slot_gap_mm(axial_slot);

    // Voxel-grid offset of the current slice along the viewport's fixed axis.
    // Axially that is the displayed acquired slice's own position.
    let plane_mm = match plane {
        Plane::Axial => geom.slot_to_mm(axial_slot as f32),
        Plane::Coronal => cursor.y * dy,
        Plane::Sagittal => cursor.x * dx,
    };
    let slot_for = |si: usize| {
        matches!(plane, Plane::Axial).then(|| AxialSlot {
            slot: axial_slot,
            placements: reference.and_then(|r| r.placements(si)),
        })
    };
    let basis = PlaneBasis::for_plane(plane, target_iop);

    let to_screen =
        |a: [f32; 2]| -> Pos2 { map_plane_mm_to_screen(a[0], a[1], origin, scale, v_flip, phys_h) };

    // ── 1. Collect screen-space segments per visible structure ─────────────
    //
    // Pre-collecting is what lets us hit-test the cursor before painting and
    // then apply the highlight stroke to whichever structure the cursor is
    // actually closest to. The cost is one extra Vec allocation per visible
    // structure per frame, which is negligible compared to the mesh slicing.
    let mut per_structure: Vec<StructureDraw> = Vec::new();
    for (si, structure) in structures.iter().enumerate() {
        if !structure.visible {
            continue;
        }

        // Raw mode and the geometric fallback are contour-only. SEG voxel-mask
        // structures (and generated phantom ROIs) have no raw contours, so
        // they render through their reconstructed mesh in either mode; until
        // it is ready they simply draw nothing. Only raw mode produces `ghost`
        // (axial out-of-slab) and `dashed` (tilted coronal/sagittal ladder)
        // segments.
        let raw_cg = structure
            .contour_geometry()
            .filter(|_| matches!(settings.display, ContourDisplay::Raw));
        let (solid_mm, ghost_mm, dashed_mm, depth_k): (
            SegmentsMm,
            Vec<GhostSegment>,
            SegmentsMm,
            f32,
        ) = if let Some(cg) = raw_cg {
            // Axial slab half-width adapts per ROI to the contour density;
            // the perpendicular path ignores it.
            let axial_tol = axial_capture_tolerance_mm(
                cg,
                slot_gap,
                basis.fixed,
                settings.capture,
                settings.capture_mm,
            );
            let raw = raw_contour_segments_on(cg, plane, plane_mm, axial_tol, &basis, slot_for(si));
            // The shading ramp is normalised to how far this ROI's ghost
            // actually reaches off-plane on this slice, so a gentle tilt gets
            // the same full dark→light spread as a steep one.
            let extent = raw
                .ghost
                .iter()
                .map(|g| g.wa.abs().max(g.wb.abs()))
                .fold(0.0_f32, f32::max);
            (
                raw.solid,
                raw.ghost,
                raw.dashed,
                depth_scale_mm(extent, axial_tol),
            )
        } else if let Some(mesh) = structure_masks
            .and_then(|cache| cache.per_structure.get(si))
            .and_then(|c| c.as_ref())
        {
            // The plane through `fixed·plane_mm` spanned by (u, v): its
            // returned coordinates are already voxel-grid mm, identical to
            // the axis-plane slice when the IOP is identity.
            (
                intersect_mesh_with_oblique_plane(
                    mesh,
                    scale3(basis.fixed, plane_mm),
                    basis.u,
                    basis.v,
                ),
                Vec::new(),
                Vec::new(),
                0.0,
            )
        } else if let Some(cg) = structure.contour_geometry() {
            (
                fallback_intersect_segments(cg, plane, cursor, geom, &basis),
                Vec::new(),
                Vec::new(),
                0.0,
            )
        } else {
            (Vec::new(), Vec::new(), Vec::new(), 0.0)
        };

        // The display-mm point of a plane coordinate on this slice.
        let kept = |a: [f32; 2], b: [f32; 2]| -> bool {
            let Some(clip) = deface_clip else {
                return true;
            };
            let (u, v) = ((a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5);
            let p = match plane {
                Plane::Axial => [u, v, plane_mm],
                Plane::Coronal => [u, plane_mm, v],
                Plane::Sagittal => [plane_mm, u, v],
            };
            !clip(p)
        };
        let to_screen_segs = |segs: SegmentsMm| -> Vec<[Pos2; 2]> {
            segs.into_iter()
                .filter(|(a, b)| kept(*a, *b))
                .map(|(a, b)| [to_screen(a), to_screen(b)])
                .collect()
        };
        let solid_segments = to_screen_segs(solid_mm);
        let ghost_segments: Vec<GhostDraw> = ghost_mm
            .into_iter()
            .filter(|g| kept(g.a, g.b))
            .map(|g| ([to_screen(g.a), to_screen(g.b)], g.wa, g.wb))
            .collect();
        let dashed_segments = to_screen_segs(dashed_mm);
        if !solid_segments.is_empty() || !ghost_segments.is_empty() || !dashed_segments.is_empty() {
            per_structure.push(StructureDraw {
                si,
                color: structure.color,
                solid: solid_segments,
                ghost: ghost_segments,
                dashed: dashed_segments,
                depth_k,
            });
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
        // Hit-test against solid segments only — ghost/dashed are context and
        // must not hover a structure whose real contour is on another slice.
        for d in &per_structure {
            for seg in &d.solid {
                let d2 = point_to_segment_dist_sq(hp, seg[0], seg[1]);
                if d2 < HIT_RADIUS_PX * HIT_RADIUS_PX && best.is_none_or(|(prev, _)| d2 < prev) {
                    best = Some((d2, d.si));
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
    // Which way "into the screen" points in this viewport, so ghost pieces
    // behind the plane can darken and those in front of it lighten.
    let depth_sign = view_depth_sign(&basis, v_flip);
    for d in &per_structure {
        // Context first, underneath, faint and never highlighted: ghost
        // (out-of-slab, depth-shaded) and dashed (invented ladder connectivity).
        for ([a, b], wa, wb) in &d.ghost {
            // Long pieces are split so the shading ramps along the edge; dense
            // contours, whose edges barely change depth, stay at one draw.
            let n = ghost_subdivisions(*wa, *wb, d.depth_k);
            for i in 0..n {
                let t0 = i as f32 / n as f32;
                let t1 = (i + 1) as f32 / n as f32;
                let depth = depth_sign * (wa + (wb - wa) * 0.5 * (t0 + t1));
                painter.line_segment(
                    [lerp_pos(*a, *b, t0), lerp_pos(*a, *b, t1)],
                    ghost_stroke(d.color, depth, d.depth_k),
                );
            }
        }
        if !d.dashed.is_empty() {
            let dashed_stroke = Stroke::new(1.0, d.color.gamma_multiply(0.6));
            for seg in &d.dashed {
                draw_dashed_segment(painter, seg[0], seg[1], dashed_stroke);
            }
        }
        let stroke = if Some(d.si) == highlight {
            Stroke::new(CONTOUR_WIDTH_HIGHLIGHT, d.color)
        } else {
            Stroke::new(CONTOUR_WIDTH, d.color)
        };
        for seg in &d.solid {
            painter.line_segment(*seg, stroke);
        }
    }

    // ── 3b. BRTO reference check: mark flagged contours on this slice ──────
    if matches!(settings.display, ContourDisplay::Raw)
        && matches!(plane, Plane::Axial)
        && let Some(reference) = reference
    {
        draw_reference_flags(
            painter,
            structures,
            reference,
            flag_unreferenced,
            axial_slot,
            plane_mm,
            |cg| {
                axial_capture_tolerance_mm(
                    cg,
                    slot_gap,
                    basis.fixed,
                    settings.capture,
                    settings.capture_mm,
                )
            },
            &basis,
            &to_screen,
        );
    }

    // ── 4. Raw-mode vertex dots + per-vertex tooltip ───────────────────────
    // The raw-vertex routine draws a *combined* tooltip (color + name +
    // volume + mm coordinates) when the cursor is on a vertex dot, so we
    // must suppress the separate ROI tooltip below for the same structure.
    // It also rings the vertex propagated from another viewport so the same
    // recorded point is highlighted across the ACS views.
    let (vertex_tooltip_drawn_for, hovered_vertex): (Option<usize>, Option<HoveredVertex>) =
        if matches!(settings.display, ContourDisplay::Raw) && settings.show_vertices {
            draw_raw_vertex_dots_and_tooltip(
                painter,
                structures,
                plane,
                plane_mm,
                (slot_gap, dy, dx),
                axial_slot,
                reference,
                &basis,
                origin,
                scale,
                v_flip,
                phys_h,
                ct_origin,
                structure_states,
                prev_hovered_vertex,
                settings.capture,
                settings.capture_mm,
                highlight,
            )
        } else {
            (None, None)
        };

    // ── 5. ROI hover tooltip (only in the viewport with the cursor) ────────
    if cursor_in_viewport
        && vertex_tooltip_drawn_for.is_none()
        && let (Some(idx), Some(hp)) = (detected, hover_pos)
        && let Some(structure) = structures.get(idx)
    {
        let volume_mm3 = structure_states.get(idx).and_then(|s| s.volume_mm3);
        draw_roi_hover_tooltip(painter, hp, &structure.name, structure.color, volume_mm3);
    }

    OverlayHover {
        structure: cursor_in_viewport.then_some(detected),
        vertex: hovered_vertex,
    }
}

/// Draw a dashed line between `a` and `b` (fixed dash/gap in screen px). Used
/// for the raw-mode "ladder" connectors, which are invented connectivity rather
/// than recorded geometry, so they read as a hint rather than a solid boundary.
fn draw_dashed_segment(painter: &egui::Painter, a: Pos2, b: Pos2, stroke: Stroke) {
    const DASH: f32 = 4.0;
    const GAP: f32 = 3.0;
    let delta = b - a;
    let len = delta.length();
    if len < 1.0 {
        return;
    }
    let dir = delta / len;
    let mut t = 0.0_f32;
    while t < len {
        let t_end = (t + DASH).min(len);
        painter.line_segment([a + dir * t, a + dir * t_end], stroke);
        t += DASH + GAP;
    }
}

#[inline]
fn lerp_pos(a: Pos2, b: Pos2, t: f32) -> Pos2 {
    a + (b - a) * t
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

/// Mark every flagged contour drawn on this axial slice with a warning glyph
/// at its first recorded point: contours placed here by reference that lie off
/// their image, and slab-captured ones whose reference is missing (or absent,
/// when the user asked to flag that).
#[allow(clippy::too_many_arguments)]
fn draw_reference_flags(
    painter: &egui::Painter,
    structures: &[Structure3D],
    reference: &ReferenceCheck,
    flag_unreferenced: bool,
    slot: usize,
    plane_mm: f32,
    slab_tol: impl Fn(&crate::model::ContourGeometry) -> f32,
    basis: &PlaneBasis,
    to_screen: &impl Fn([f32; 2]) -> Pos2,
) {
    for (si, structure) in structures.iter().enumerate() {
        let (Some(cg), Some(placements)) = (structure.contour_geometry(), reference.placements(si))
        else {
            continue;
        };
        if !structure.visible {
            continue;
        }
        let tol = slab_tol(cg);
        for (k, placement) in placements.iter().enumerate() {
            if !placement.is_flagged(flag_unreferenced) {
                continue;
            }
            let Some(contour) = cg.contours.get(k).filter(|c| !c.is_empty()) else {
                continue;
            };
            let shown_here = match placement {
                ContourPlacement::OnSlot { z, .. } => *z == slot,
                _ => contour
                    .iter()
                    .any(|p| (dot3(*p, basis.fixed) - plane_mm).abs() <= tol),
            };
            if !shown_here {
                continue;
            }
            let at = to_screen(project_uv(contour[0], basis));
            painter.circle_filled(at, 7.0, Color32::from_black_alpha(180));
            painter.text(
                at,
                egui::Align2::CENTER_CENTER,
                "!",
                FontId::proportional(11.0),
                FLAG_COLOR,
            );
            painter.circle_stroke(at, 7.0, Stroke::new(1.5, FLAG_COLOR));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_raw_vertex_dots_and_tooltip(
    painter: &egui::Painter,
    structures: &[Structure3D],
    plane: Plane,
    plane_mm: f32,
    // `(axial slot gap, dy, dx)`: see `axial_capture_tolerance_mm`.
    spacing: (f32, f32, f32),
    axial_slot: usize,
    reference: Option<&ReferenceCheck>,
    basis: &PlaneBasis,
    origin: Pos2,
    scale: f32,
    v_flip: bool,
    phys_h: f32,
    ct_origin: [f32; 3],
    structure_states: &[StructureState],
    prev_hovered_vertex: Option<HoveredVertex>,
    capture: ContourCapture,
    capture_mm: f32,
    highlight: Option<usize>,
) -> (Option<usize>, Option<HoveredVertex>) {
    const DOT_RADIUS: f32 = 2.5;
    /// Open-circle radius for a contour's first / last recorded point.
    const END_RADIUS: f32 = 4.0;
    const HIT_RADIUS_SQ: f32 = 8.0 * 8.0;

    let hover_pos = painter.ctx().input(|i| i.pointer.hover_pos());
    let dz = spacing.0;

    // (squared_distance, vertex_mm, structure_index)
    let mut best_hit: Option<(f32, [f32; 3], usize)> = None;

    for (si, structure) in structures.iter().enumerate() {
        if !structure.visible {
            continue;
        }
        let Some(cg) = structure.contour_geometry() else {
            continue;
        };
        // Axial dots honour the per-ROI capture slab; perpendicular views pull
        // exact crossings and ignore the tolerance.
        let axial_tol = if matches!(plane, Plane::Axial) {
            axial_capture_tolerance_mm(cg, dz, basis.fixed, capture, capture_mm)
        } else {
            0.0
        };
        let end_stroke = Stroke::new(
            if Some(si) == highlight {
                CONTOUR_WIDTH_HIGHLIGHT
            } else {
                CONTOUR_WIDTH
            },
            structure.color,
        );
        let slot = matches!(plane, Plane::Axial).then(|| AxialSlot {
            slot: axial_slot,
            placements: reference.and_then(|r| r.placements(si)),
        });
        for vertex in raw_contour_vertices_on(cg, plane, plane_mm, axial_tol, basis, slot) {
            let in_plane = project_uv(vertex.pos, basis);
            let screen =
                map_plane_mm_to_screen(in_plane[0], in_plane[1], origin, scale, v_flip, phys_h);
            // The contour's seam — its first and last recorded point — is drawn
            // as an open circle instead of a filled dot; the first point keeps a
            // small filled core so start and end stay distinguishable even
            // though they sit next to each other on the closed polygon. The ring
            // carries the same stroke width as the ROI's contour lines,
            // highlight included, so it reads as part of that contour.
            match vertex.kind {
                RawVertexKind::Interior => {
                    painter.circle_filled(screen, DOT_RADIUS, structure.color);
                }
                RawVertexKind::First => {
                    painter.circle_stroke(screen, END_RADIUS, end_stroke);
                    painter.circle_filled(screen, 1.0, structure.color);
                }
                RawVertexKind::Last => {
                    painter.circle_stroke(screen, END_RADIUS, end_stroke);
                }
            }

            if let Some(hp) = hover_pos {
                let dx = hp.x - screen.x;
                let dy = hp.y - screen.y;
                let d2 = dx * dx + dy * dy;
                if d2 < HIT_RADIUS_SQ && best_hit.as_ref().is_none_or(|(prev, _, _)| d2 < *prev) {
                    best_hit = Some((d2, vertex.pos, si));
                }
            }
        }
    }

    // The vertex to ring in THIS viewport: the fresh hit (cursor is here) or,
    // failing that, the vertex hovered in whichever viewport holds the mouse,
    // propagated from the previous frame. Ringing the propagated point in the
    // other views is what shows the same recorded point across the ACS planes.
    let this_frame = best_hit.map(|(_, v, si)| (si, v));
    if let Some((si, p)) = this_frame.or(prev_hovered_vertex)
        && let Some(structure) = structures.get(si)
        && structure.visible
    {
        // Only ring it where the point falls within the shown slice slab — the
        // same condition that decides whether a dot is displayed at all (axial
        // uses the per-ROI capture slab).
        let (_, dy, dx) = spacing;
        let tol = match plane {
            Plane::Axial => structure
                .contour_geometry()
                .map(|cg| axial_capture_tolerance_mm(cg, dz, basis.fixed, capture, capture_mm))
                .unwrap_or((dz * 0.5).max(0.1)),
            Plane::Coronal => (dy * 0.5).max(0.1),
            Plane::Sagittal => (dx * 0.5).max(0.1),
        };
        if (dot3(p, basis.fixed) - plane_mm).abs() <= tol {
            let in_plane = project_uv(p, basis);
            let dot_screen =
                map_plane_mm_to_screen(in_plane[0], in_plane[1], origin, scale, v_flip, phys_h);
            // Filled dot + ring, so a propagated point reads as a highlighted
            // vertex even in views that draw crossings rather than dots.
            painter.circle_filled(dot_screen, DOT_RADIUS, structure.color);
            painter.circle_stroke(
                dot_screen,
                DOT_RADIUS + 2.5,
                Stroke::new(1.5, structure.color),
            );
        }
    }

    // Tooltip only where the mouse is (a fresh hit in this viewport).
    let (Some((_, vertex, si)), Some(hp)) = (best_hit, hover_pos) else {
        return (None, this_frame);
    };
    let Some(structure) = structures.get(si) else {
        return (None, this_frame);
    };

    // Combined tooltip: ROI swatch + name + volume + absolute patient-mm
    // coordinates. Contour data is stored relative to the CT origin (see
    // rtstruct_worker), so add it back for display.
    let abs = [
        vertex[0] + ct_origin[0],
        vertex[1] + ct_origin[1],
        vertex[2] + ct_origin[2],
    ];
    let volume_mm3 = structure_states.get(si).and_then(|s| s.volume_mm3);
    draw_vertex_with_roi_tooltip(
        painter,
        hp,
        &structure.name,
        structure.color,
        volume_mm3,
        abs,
    );
    (Some(si), this_frame)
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
