use egui::{Align2, Color32, CursorIcon, FontId, Pos2, Rect, RichText, Stroke, TextureId, Vec2};

use crate::model::VolumeGeometry;

use super::super::MprViewer;
use super::super::geometry;
use super::super::orientation_figure::{self, FigureBody, ViewBasis};
use super::super::slice_extraction::{
    fit_scale_phys, in_plane_cursor_mm, plane_phys_size, slice_image_rect_mm,
};
use super::super::structure_cache::{OverlayHover, draw_structure_overlays};
use super::super::types::{
    AnglePhase, ContourViewSettings, DistancePhase, GeometryItem, GeometryTool, MarkerKind,
    MaximizedQuadrant, Plane,
};
use super::ViewportTransform;
use super::input;
use super::labels::{
    PlaneTitle, draw_dashed_line, orientation_labels_for_plane, render_viewport_maximize_button,
};

// ---------------------------------------------------------------------------
// Drawing-only helpers for a single viewport cell.
// ---------------------------------------------------------------------------

/// Fills the viewport background and blits the current slice texture, scaled
/// and positioned to match `viewer.cursor`/`viewer.zoom`. Returns the
/// resulting screen-space transform (`None` when there is no texture or
/// volume yet) for reuse by the rest of the per-viewport pipeline.
pub(super) fn draw_viewport_image(
    painter: &egui::Painter,
    rect: Rect,
    tex_id: Option<TextureId>,
    vol_dims: Option<(usize, usize, usize)>,
    geom: &VolumeGeometry,
    plane: Plane,
    viewer: &MprViewer,
) -> Option<ViewportTransform> {
    painter.rect_filled(rect, 0.0, Color32::BLACK);

    let mut plane_transform = None;
    if let (Some(tid), Some((_, ny, nx))) = (tex_id, vol_dims) {
        let (phys_w, phys_h) = plane_phys_size(plane, ny, nx, geom);
        if phys_w > 0.0 && phys_h > 0.0 {
            let scale = fit_scale_phys(phys_w, phys_h, rect) * viewer.zoom;
            let (pu_mm, pv_mm_raw) = in_plane_cursor_mm(viewer.cursor, plane, geom);
            let v_flip = matches!(plane, Plane::Coronal | Plane::Sagittal);
            let pv_mm = if v_flip {
                phys_h - pv_mm_raw
            } else {
                pv_mm_raw
            };
            let origin = rect.center() - Vec2::new(pu_mm * scale, pv_mm * scale);
            let image_mm = slice_image_rect_mm(plane, geom, phys_w, phys_h, v_flip);
            plane_transform = Some(ViewportTransform {
                phys_h,
                scale,
                v_flip,
                origin,
                image_mm,
            });
            let img_rect = Rect::from_min_max(
                origin + image_mm.min.to_vec2() * scale,
                origin + image_mm.max.to_vec2() * scale,
            );
            let uv_rect = if v_flip {
                Rect::from_min_max(Pos2::new(0.0, 1.0), Pos2::new(1.0, 0.0))
            } else {
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0))
            };
            painter.image(tid, img_rect, uv_rect, Color32::WHITE);
        }
    }
    plane_transform
}

/// Draws RT structure contours (projected onto the current plane) and returns
/// what the overlay detected under the cursor this frame — the hovered
/// structure and, in raw+vertex-dots mode, the hovered contour vertex. Returns
/// the default (no detection) when there is no image transform yet.
pub(super) fn draw_structure_hover_overlay(
    painter: &egui::Painter,
    viewer: &MprViewer,
    plane: Plane,
    vol_dims: Option<(usize, usize, usize)>,
    geom: &VolumeGeometry,
    transform: Option<ViewportTransform>,
) -> OverlayHover {
    let Some(t) = transform else {
        return OverlayHover::default();
    };
    // While the defacing preview is on, contours are drawn through the same
    // clip as the image (display only; `structures` is untouched).
    let clip_spec = viewer.deface_preview_display_spec();
    let clip = clip_spec
        .as_ref()
        .map(|spec| move |p: [f32; 3]| super::super::deface::display_masks(spec, p));
    draw_structure_overlays(
        painter,
        viewer.structures.items(),
        viewer.structures.masks.as_ref(),
        plane,
        viewer.cursor,
        vol_dims.unwrap_or((0, 0, 0)),
        geom,
        viewer.iop(),
        t.origin,
        t.scale,
        t.v_flip,
        t.phys_h,
        ContourViewSettings {
            display: viewer.contour_display,
            show_vertices: viewer.show_contour_vertices,
            capture: viewer.contour_capture,
            capture_mm: viewer.contour_capture_mm,
        },
        viewer.volume.as_ref().map(|v| v.origin).unwrap_or([0.0; 3]),
        viewer.hovered_structure,
        viewer.hovered_vertex,
        viewer.structures.states(),
        clip.as_ref().map(|f| f as &dyn Fn([f32; 3]) -> bool),
        viewer.reference_check.as_ref(),
        viewer.brto_flag_unreferenced,
    )
}

/// Crosshair — always at viewport centre. Arms stop short of each edge to
/// leave room for the anatomical-orientation labels.
pub(super) fn draw_crosshair(painter: &egui::Painter, rect: Rect) {
    let center = rect.center();
    let ch_stroke = Stroke::new(1.0, Color32::from_rgb(255, 220, 0));
    let gap = 8.0_f32;
    let edge_inset = 22.0_f32;
    painter.line_segment(
        [
            Pos2::new(rect.min.x + edge_inset, center.y),
            Pos2::new(center.x - gap, center.y),
        ],
        ch_stroke,
    );
    painter.line_segment(
        [
            Pos2::new(center.x + gap, center.y),
            Pos2::new(rect.max.x - edge_inset, center.y),
        ],
        ch_stroke,
    );
    painter.line_segment(
        [
            Pos2::new(center.x, rect.min.y + edge_inset),
            Pos2::new(center.x, center.y - gap),
        ],
        ch_stroke,
    );
    painter.line_segment(
        [
            Pos2::new(center.x, center.y + gap),
            Pos2::new(center.x, rect.max.y - edge_inset),
        ],
        ch_stroke,
    );
}

/// Registration edit guide: a dashed circle in the secondary image set's
/// amber around the viewport centre. A drag starting inside shifts the
/// secondary, one starting outside rotates it about the crosshair.
pub(super) fn draw_reg_edit_guide(painter: &egui::Painter, rect: Rect, radius: f32) {
    const DASHES: usize = 36;
    let stroke = Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 191, 0, 140));
    let center = rect.center();
    let at = |k: f32| {
        let a = k / DASHES as f32 * std::f32::consts::TAU;
        center + Vec2::angled(a) * radius
    };
    for k in 0..DASHES {
        let k = k as f32;
        painter.line_segment([at(k), at(k + 0.6)], stroke);
    }
}

/// Viewport label (top-left) plus the patient-orientation labels (R/L/A/P/S/I)
/// on each edge, when the IOP is known.
///
/// Returns the screen rect of the corner label so the caller can hang the
/// hover detail on it.
pub(super) fn draw_viewport_labels(
    painter: &egui::Painter,
    rect: Rect,
    title: &PlaneTitle,
    iop: Option<[f32; 6]>,
    plane: Plane,
) -> Rect {
    // Viewport label. The long spelling names the tilt outright; a narrow
    // viewport gets the compact one rather than a name running under the
    // maximize button.
    let font = FontId::proportional(11.0);
    let color = Color32::from_rgb(255, 220, 0);
    let pos = rect.min + Vec2::new(5.0, 3.0);
    let mut galley = painter.layout_no_wrap(title.full.clone(), font.clone(), color);
    if galley.rect.width() > rect.width() * 0.45 {
        galley = painter.layout_no_wrap(title.short.clone(), font, color);
    }
    let label_rect = Rect::from_min_size(pos, galley.rect.size());
    painter.galley(pos, galley, color);

    // Patient-orientation labels (R/L/A/P/S/I) on each edge.
    if let Some(iop) = iop {
        let labels = orientation_labels_for_plane(plane, iop);
        let orient_font = FontId::proportional(13.0);
        let orient_color = Color32::from_rgb(255, 220, 0);
        let center = rect.center();
        const EDGE_PAD: f32 = 4.0;
        painter.text(
            Pos2::new(center.x, rect.min.y + EDGE_PAD),
            Align2::CENTER_TOP,
            labels[0],
            orient_font.clone(),
            orient_color,
        );
        painter.text(
            Pos2::new(center.x, rect.max.y - EDGE_PAD),
            Align2::CENTER_BOTTOM,
            labels[1],
            orient_font.clone(),
            orient_color,
        );
        painter.text(
            Pos2::new(rect.min.x + EDGE_PAD, center.y),
            Align2::LEFT_CENTER,
            labels[2],
            orient_font.clone(),
            orient_color,
        );
        painter.text(
            Pos2::new(rect.max.x - EDGE_PAD, center.y),
            Align2::RIGHT_CENTER,
            labels[3],
            orient_font,
            orient_color,
        );
    }

    label_rect
}

/// Patient orientation figure — a small mannequin in the viewport's
/// bottom-right corner, seen from the same direction the viewport looks from.
///
/// Drawn only when the IOP is known: without it the orientation is a guess,
/// and a figure is read pre-attentively and trusted, so guessing would be
/// worse than drawing nothing. Same reason the edge letters are conditional.
pub(super) fn draw_orientation_figure(
    painter: &egui::Painter,
    rect: Rect,
    viewer: &MprViewer,
    plane: Plane,
) {
    if !viewer.orientation_marker.shows_figure() {
        return;
    }
    let Some(iop) = viewer.iop() else { return };
    if rect.width() < orientation_figure::MIN_VIEWPORT_SIDE
        || rect.height() < orientation_figure::MIN_VIEWPORT_SIDE
    {
        return;
    }
    let basis = ViewBasis::for_plane(plane, iop);
    orientation_figure::draw(
        painter,
        orientation_figure::hover_badge_rect(painter, rect),
        &basis,
        FigureBody::for_patient(&viewer.patient),
    );
}

/// Cursor value readout: patient (LPS) coordinate, image value, and — when a
/// dose overlay is shown and covers the point — the dose there.
///
/// Anchored *above-left* of the cursor, while the ROI hover tooltip sits
/// below-right of it, so both can be up at once without covering each other.
pub(super) fn draw_value_tooltip(
    painter: &egui::Painter,
    anchor: Pos2,
    modality: Option<&str>,
    native_only: bool,
    probe: &input::VoxelProbe,
) {
    const PAD: f32 = 6.0;
    const LINE_GAP: f32 = 2.0;
    const BG: Color32 = Color32::from_rgba_premultiplied(20, 20, 20, 230);
    const FG: Color32 = Color32::from_rgb(240, 240, 240);
    const STROKE_COL: Color32 = Color32::from_gray(90);

    let font = FontId::monospace(10.0);
    // Only CT samples are Hounsfield units; anything else is a raw stored value
    // and saying "HU" there would be a claim the data does not support.
    let value_label = if modality.is_some_and(|m| m.eq_ignore_ascii_case("CT")) {
        "HU"
    } else {
        "Value"
    };
    // Position and dose are the pointer's own, not the image voxel's centre:
    // the dose grid may be much finer than the image, and the wash under the
    // pointer is sampled there too. The image value is that of the voxel the
    // point lies in.
    let mut lines = vec![
        format!(
            "{:.2}/{:.2}/{:.2}",
            probe.point_mm[0], probe.point_mm[1], probe.point_mm[2]
        ),
        match (probe.rgb, native_only) {
            (Some([r, g, b]), false) => format!("RGB: {r} {g} {b}"),
            (Some([r, g, b]), true) => format!("RGB (native): {r} {g} {b}"),
            (None, true) => format!("{value_label} (native): {:.0}", probe.value),
            (None, false) => format!("{value_label}: {:.0}", probe.value),
        },
    ];
    if let Some(dose) = probe.point_dose_gy {
        lines.push(format!("Dose: {dose:.3} Gy"));
    }

    let galleys: Vec<_> = lines
        .into_iter()
        .map(|l| painter.layout_no_wrap(l, font.clone(), FG))
        .collect();
    let content_w = galleys.iter().fold(0.0_f32, |w, g| w.max(g.size().x));
    let content_h =
        galleys.iter().map(|g| g.size().y).sum::<f32>() + LINE_GAP * (galleys.len() - 1) as f32;
    let size = Vec2::new(content_w + PAD * 2.0, content_h + PAD * 2.0);

    let clip = painter.clip_rect();
    let mut tl = Pos2::new(anchor.x - 14.0 - size.x, anchor.y - 14.0 - size.y);
    if tl.x < clip.min.x {
        tl.x = anchor.x + 14.0;
    }
    if tl.y < clip.min.y {
        tl.y = anchor.y + 14.0;
    }
    tl.x = tl.x.min(clip.max.x - size.x - 2.0).max(clip.min.x + 2.0);
    tl.y = tl.y.min(clip.max.y - size.y - 2.0).max(clip.min.y + 2.0);

    let bg = Rect::from_min_size(tl, size);
    painter.rect_filled(bg, 3.0, BG);
    painter.rect_stroke(
        bg,
        3.0,
        Stroke::new(0.5, STROKE_COL),
        egui::StrokeKind::Outside,
    );

    let mut y = tl.y + PAD;
    for g in galleys {
        let h = g.size().y;
        painter.galley(Pos2::new(tl.x + PAD, y), g, FG);
        y += h + LINE_GAP;
    }
}

/// How long the window readout stays up after a right-drag ends.
const WINDOW_READOUT_LINGER_S: f64 = 3.0;

/// Window width/center readout in the bottom-left corner of the viewport a
/// right-drag windowing started in. Shown while dragging and for
/// [`WINDOW_READOUT_LINGER_S`] afterwards; the state is cleared once expired.
/// With a registration overlay, it names the window the drag drives.
pub(super) fn draw_window_readout(
    ctx: &egui::Context,
    painter: &egui::Painter,
    rect: Rect,
    vp_idx: usize,
    viewer: &mut MprViewer,
) {
    let Some((readout_vp, last_active)) = viewer.window_readout else {
        return;
    };
    let remaining = WINDOW_READOUT_LINGER_S - (ctx.input(|i| i.time) - last_active);
    if remaining <= 0.0 {
        viewer.window_readout = None;
        return;
    }
    if readout_vp != vp_idx {
        return;
    }
    ctx.request_repaint_after(std::time::Duration::from_secs_f64(remaining));

    let (ww, wc, prefix, color) = if viewer.reg.drag_secondary && viewer.reg.secondary.is_some() {
        (
            viewer.reg.secondary_ww,
            viewer.reg.secondary_wc,
            "Secondary  ",
            Color32::from_rgb(255, 180, 60),
        )
    } else {
        (
            viewer.window_width,
            viewer.window_center,
            "",
            Color32::from_rgb(255, 220, 0),
        )
    };
    painter.text(
        Pos2::new(rect.min.x + 5.0, rect.max.y - 4.0),
        Align2::LEFT_BOTTOM,
        format!("{prefix}W: {ww:.0}  L: {wc:.0}"),
        FontId::proportional(12.0),
        color,
    );
}

/// Viewport border stroke.
pub(super) fn draw_viewport_border(painter: &egui::Painter, rect: Rect) {
    painter.rect_stroke(
        rect,
        0.0,
        Stroke::new(1.0, Color32::from_gray(55)),
        egui::StrokeKind::Outside,
    );
}

/// Draws isocenter / user-defined point markers that fall on the current
/// slice of this viewport. The marker nearest `hover_pos` (within a few
/// pixels) gets its label drawn beside it.
pub(super) fn draw_markers(
    painter: &egui::Painter,
    viewer: &MprViewer,
    plane: Plane,
    geom: &VolumeGeometry,
    transform: Option<ViewportTransform>,
    hover_pos: Option<Pos2>,
) {
    const HOVER_RADIUS_PX: f32 = 8.0;
    let mut hovered: Option<(f32, Pos2, String)> = None;
    let Some(t) = transform else { return };
    let (dy, dx) = (geom.row_mm(), geom.col_mm());
    let iop = viewer.iop_or_identity();
    let col_dir = [iop[0], iop[1], iop[2]];
    let row_dir = [iop[3], iop[4], iop[5]];
    let normal = geometry::cross3(col_dir, row_dir);
    let vol_orig = viewer.volume.as_ref().map(|v| v.origin).unwrap_or([0.0; 3]);
    for marker in &viewer.markers {
        // Convert patient LPS marker to voxel-space mm (distance from
        // volume corner along each image axis) for screen projection.
        let off = [
            marker.x_mm - vol_orig[0],
            marker.y_mm - vol_orig[1],
            marker.z_mm - vol_orig[2],
        ];
        let vx_mm = geometry::dot3(off, col_dir);
        let vy_mm = geometry::dot3(off, row_dir);
        let vz_mm = geometry::dot3(off, normal);
        let (mu_mm, mv_mm_raw, on_slice) = match plane {
            Plane::Axial => (
                vx_mm,
                vy_mm,
                geom.slot_containing(vz_mm) == Some(viewer.cursor.axial_index()),
            ),
            Plane::Coronal => (
                vx_mm,
                vz_mm,
                (vy_mm / dy).round() as usize == viewer.cursor.coronal_index(),
            ),
            Plane::Sagittal => (
                vy_mm,
                vz_mm,
                (vx_mm / dx).round() as usize == viewer.cursor.sagittal_index(),
            ),
        };
        let mv_mm = if t.v_flip {
            t.phys_h - mv_mm_raw
        } else {
            mv_mm_raw
        };
        if on_slice {
            let sx = t.origin.x + mu_mm * t.scale;
            let sy = t.origin.y + mv_mm * t.scale;
            if let Some(hp) = hover_pos {
                let d = hp.distance(Pos2::new(sx, sy));
                if d <= HOVER_RADIUS_PX && hovered.as_ref().is_none_or(|(best, ..)| d < *best) {
                    hovered = Some((d, Pos2::new(sx, sy), marker.kind.description()));
                }
            }
            match &marker.kind {
                MarkerKind::Isocenter(_) => {
                    let arm = 5.0_f32;
                    let color = Color32::from_rgb(255, 220, 0);
                    painter.line_segment(
                        [Pos2::new(sx - arm, sy - arm), Pos2::new(sx + arm, sy + arm)],
                        Stroke::new(1.5, color),
                    );
                    painter.line_segment(
                        [Pos2::new(sx + arm, sy - arm), Pos2::new(sx - arm, sy + arm)],
                        Stroke::new(1.5, color),
                    );
                }
                MarkerKind::DoseReference { .. } => {
                    // Upright cross + ring, to read apart from the isocenter's X.
                    let arm = 5.0_f32;
                    let color = Color32::from_rgb(120, 255, 140);
                    painter.line_segment(
                        [Pos2::new(sx - arm, sy), Pos2::new(sx + arm, sy)],
                        Stroke::new(1.5, color),
                    );
                    painter.line_segment(
                        [Pos2::new(sx, sy - arm), Pos2::new(sx, sy + arm)],
                        Stroke::new(1.5, color),
                    );
                    painter.circle_stroke(Pos2::new(sx, sy), arm * 0.6, Stroke::new(1.0, color));
                }
                MarkerKind::UserDefined { .. } => {
                    painter.circle_stroke(
                        Pos2::new(sx, sy),
                        5.0,
                        Stroke::new(1.5, Color32::from_rgb(255, 80, 80)),
                    );
                }
            }
        }
    }

    if let Some((_, at, text)) = hovered {
        let galley =
            painter.layout_no_wrap(text, FontId::proportional(12.0), Color32::from_gray(235));
        let text_pos = Pos2::new(at.x + 9.0, at.y - galley.size().y - 4.0);
        let bg = Rect::from_min_size(text_pos, galley.size()).expand(3.0);
        painter.rect_filled(bg, 3.0, Color32::from_black_alpha(190));
        painter.galley(text_pos, galley, Color32::from_gray(235));
    }
}

/// Draws completed geometry measurements (distance, angle), the rubber-band
/// preview for an in-progress tool, and the endpoint-grab highlight for the
/// hovered endpoint (if any). Returns the endpoint under the pointer, if any,
/// so the caller can claim it as a drag target.
pub(super) fn draw_geometry_overlay(
    painter: &egui::Painter,
    ui: &egui::Ui,
    rect: Rect,
    viewer: &MprViewer,
    plane: Plane,
    transform: ViewportTransform,
) -> Option<(usize, usize)> {
    let ViewportTransform {
        phys_h,
        scale,
        v_flip,
        origin,
        ..
    } = transform;
    let geom_color = Color32::from_rgb(0, 210, 255);
    let geom_stroke = Stroke::new(1.5, geom_color);

    // Project a stored 3D point [x_mm, y_mm, z_mm] onto this plane.
    let project = |p: [f32; 3]| -> Pos2 {
        let (u, v_raw) = match plane {
            Plane::Axial => (p[0], p[1]),
            Plane::Coronal => (p[0], p[2]),
            Plane::Sagittal => (p[1], p[2]),
        };
        let v = if v_flip { phys_h - v_raw } else { v_raw };
        Pos2::new(origin.x + u * scale, origin.y + v * scale)
    };

    for item in &viewer.geometry_items {
        match item {
            GeometryItem::Distance { p1, p2 } => {
                let s1 = project(*p1);
                let s2 = project(*p2);
                painter.line_segment([s1, s2], geom_stroke);
                painter.circle_filled(s1, 3.0, geom_color);
                painter.circle_filled(s2, 3.0, geom_color);
                let d = [p2[0] - p1[0], p2[1] - p1[1], p2[2] - p1[2]];
                let dist_mm = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
                let mid = Pos2::new((s1.x + s2.x) * 0.5, (s1.y + s2.y) * 0.5);
                painter.text(
                    mid + Vec2::new(4.0, -8.0),
                    Align2::LEFT_BOTTOM,
                    format!("{dist_mm:.1} mm"),
                    FontId::proportional(11.0),
                    geom_color,
                );
            }
            GeometryItem::Angle { arm1, apex, arm2 } => {
                let sa1 = project(*arm1);
                let sapex = project(*apex);
                let sa2 = project(*arm2);
                painter.line_segment([sa1, sapex], geom_stroke);
                painter.line_segment([sa2, sapex], geom_stroke);
                painter.circle_filled(sa1, 3.0, geom_color);
                painter.circle_filled(sapex, 3.0, geom_color);
                painter.circle_filled(sa2, 3.0, geom_color);
                let v1 = [arm1[0] - apex[0], arm1[1] - apex[1], arm1[2] - apex[2]];
                let v2 = [arm2[0] - apex[0], arm2[1] - apex[1], arm2[2] - apex[2]];
                let cos_a = geometry::dot3(geometry::normalize3(v1), geometry::normalize3(v2))
                    .clamp(-1.0, 1.0);
                let angle_deg = cos_a.acos().to_degrees();
                painter.text(
                    sapex + Vec2::new(6.0, -6.0),
                    Align2::LEFT_BOTTOM,
                    format!("{angle_deg:.1}°"),
                    FontId::proportional(11.0),
                    geom_color,
                );
            }
        }
    }

    // Rubber-band line preview for in-progress tool.
    let mut hover_endpoint: Option<(usize, usize)> = None;
    let hover_pos = ui.input(|i| i.pointer.hover_pos());
    if let Some(hover) = hover_pos
        && rect.contains(hover)
    {
        let preview_color = Color32::from_rgba_unmultiplied(0, 210, 255, 160);
        let preview_stroke = Stroke::new(1.0, preview_color);
        match &viewer.active_geometry_tool {
            GeometryTool::Distance(DistancePhase::WaitingSecond(p1)) => {
                let s1 = project(*p1);
                painter.circle_filled(s1, 3.0, geom_color);
                draw_dashed_line(painter, s1, hover, preview_stroke);
            }
            GeometryTool::Angle(AnglePhase::WaitingSecond(arm1)) => {
                let s1 = project(*arm1);
                painter.circle_filled(s1, 3.0, geom_color);
                draw_dashed_line(painter, s1, hover, preview_stroke);
            }
            GeometryTool::Angle(AnglePhase::WaitingThird(arm1, apex)) => {
                let sa1 = project(*arm1);
                let sapex = project(*apex);
                painter.circle_filled(sa1, 3.0, geom_color);
                painter.circle_filled(sapex, 3.0, geom_color);
                painter.line_segment([sa1, sapex], geom_stroke);
                draw_dashed_line(painter, sapex, hover, preview_stroke);
            }
            _ => {}
        }

        // Endpoint grab highlight — only when no placement tool is active.
        // Also records hover_endpoint so drag-start can use it directly.
        if matches!(viewer.active_geometry_tool, GeometryTool::None) {
            const HIT_RADIUS: f32 = 8.0;
            'hit: for (item_idx, item) in viewer.geometry_items.iter().enumerate() {
                match item {
                    GeometryItem::Distance { p1, p2 } => {
                        for (ep_idx, pt) in [*p1, *p2].iter().enumerate() {
                            let sp = project(*pt);
                            if (sp - hover).length() <= HIT_RADIUS {
                                hover_endpoint = Some((item_idx, ep_idx));
                                painter.circle_stroke(
                                    sp,
                                    HIT_RADIUS,
                                    Stroke::new(1.0, Color32::WHITE),
                                );
                                if viewer.geometry_drag.is_none() {
                                    ui.ctx().set_cursor_icon(CursorIcon::Grab);
                                }
                                break 'hit;
                            }
                        }
                    }
                    GeometryItem::Angle { arm1, apex, arm2 } => {
                        for (ep_idx, pt) in [*arm1, *apex, *arm2].iter().enumerate() {
                            let sp = project(*pt);
                            if (sp - hover).length() <= HIT_RADIUS {
                                hover_endpoint = Some((item_idx, ep_idx));
                                painter.circle_stroke(
                                    sp,
                                    HIT_RADIUS,
                                    Stroke::new(1.0, Color32::WHITE),
                                );
                                if viewer.geometry_drag.is_none() {
                                    ui.ctx().set_cursor_icon(CursorIcon::Grab);
                                }
                                break 'hit;
                            }
                        }
                    }
                }
            }
        }
    }

    hover_endpoint
}

/// Maximize/restore button — added AFTER `ui.interact` so the button is the
/// topmost interactive widget at its rect and receives the click.
pub(super) fn draw_maximize_button(
    ui: &mut egui::Ui,
    rect: Rect,
    plane: Plane,
    viewer: &mut MprViewer,
) {
    let this_quadrant = match plane {
        Plane::Axial => MaximizedQuadrant::Axial,
        Plane::Coronal => MaximizedQuadrant::Coronal,
        Plane::Sagittal => MaximizedQuadrant::Sagittal,
    };
    if let Some(new_state) =
        render_viewport_maximize_button(ui, rect, this_quadrant, viewer.maximized_quadrant)
    {
        viewer.maximized_quadrant = new_state;
    }
}

/// Eye button — only on the Axial (native-plane) viewport. Opens the current
/// slice's native instance in an Attribute Viewer tab.
pub(super) fn draw_eye_button(
    ui: &mut egui::Ui,
    rect: Rect,
    vp_idx: usize,
    viewer: &mut MprViewer,
) {
    if vp_idx == 0
        && let Some(ref native_ref) = viewer.native_instance_ref.clone()
    {
        let slice_sop = viewer
            .slice_sop_uids
            .get(viewer.cursor.axial_index())
            .filter(|s| !s.is_empty())
            .cloned();
        if let Some(sop_uid) = slice_sop {
            const BTN_SIZE: f32 = 22.0;
            const BTN_PAD: f32 = 6.0;
            const BTN_GAP: f32 = 4.0;
            let btn_rect = Rect::from_min_size(
                Pos2::new(
                    rect.max.x - BTN_SIZE * 2.0 - BTN_PAD * 2.0 - BTN_GAP,
                    rect.min.y + BTN_PAD,
                ),
                Vec2::splat(BTN_SIZE),
            );
            let button = egui::Button::new(
                RichText::new("👁")
                    .size(13.0)
                    .color(Color32::from_rgb(240, 240, 240)),
            )
            .fill(Color32::from_rgb(36, 36, 36))
            .stroke(Stroke::new(1.0, Color32::from_gray(96)));
            if ui
                .put(btn_rect, button)
                .on_hover_text("Open in Attribute Viewer")
                .clicked()
            {
                viewer.pending_open_instance =
                    Some(super::super::types::LoadedInstanceRef::of_modality(
                        &native_ref.modality,
                        crate::backend::InstanceRef {
                            sop_uid,
                            ..native_ref.instance.clone()
                        },
                    ));
            }
        }
    }
}
