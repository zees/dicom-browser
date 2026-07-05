use egui::{Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, Vec2};

use super::{
    MprViewer, geometry,
    slice_extraction::{
        dose_sample_trilinear, fit_scale_phys, in_plane_cursor_mm, plane_phys_size,
    },
    structure_cache::draw_structure_overlays,
    types::{
        AnglePhase, DistancePhase, GeometryItem, GeometryTool, MarkerKind, MaximizedQuadrant,
        PaneDirtyFlags, Plane, PointMarker,
    },
};
use crate::model::frame_to_color_image;

// ---------------------------------------------------------------------------
// Building-phase placeholder layout
// ---------------------------------------------------------------------------

impl MprViewer {
    pub(super) fn show_building(&mut self, ui: &mut egui::Ui) {
        let avail = ui.available_rect_before_wrap();
        let half_h = (avail.height() / 2.0).max(1.0);
        let side_w = (avail.width() * 0.18).clamp(160.0, 240.0);
        let col_w = ((avail.width() - side_w) / 2.0).max(1.0);

        let axial_rect = Rect::from_min_size(avail.min, Vec2::new(col_w, half_h));
        let coronal_rect =
            Rect::from_min_size(avail.min + Vec2::new(col_w, 0.0), Vec2::new(col_w, half_h));
        let sagittal_rect =
            Rect::from_min_size(avail.min + Vec2::new(0.0, half_h), Vec2::new(col_w, half_h));
        let info_rect = Rect::from_min_size(
            avail.min + Vec2::new(col_w, half_h),
            Vec2::new(col_w, half_h),
        );
        let side_rect = Rect::from_min_size(
            avail.min + Vec2::new(col_w * 2.0, 0.0),
            Vec2::new(side_w, avail.height()),
        );

        ui.allocate_rect(avail, Sense::hover());

        // ── Axial: show the middle raw frame ──────────────────────────────────
        {
            let painter = ui.painter().with_clip_rect(axial_rect);
            painter.rect_filled(axial_rect, 0.0, Color32::BLACK);

            if self.placeholder_tex.is_none() && !self.frames.is_empty() {
                let mid = self.frames.len() / 2;
                let img =
                    frame_to_color_image(&self.frames[mid], self.window_center, self.window_width);
                self.placeholder_tex = Some(ui.ctx().load_texture(
                    "mpr_placeholder",
                    img,
                    self.slice_texture_options(),
                ));
            }

            if let Some(tex) = &self.placeholder_tex {
                let tid = tex.id();
                let tex_size = tex.size_vec2();
                let scale = (axial_rect.width() / tex_size.x).min(axial_rect.height() / tex_size.y);
                let img_rect = Rect::from_center_size(axial_rect.center(), tex_size * scale);
                painter.image(
                    tid,
                    img_rect,
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
            }

            painter.text(
                axial_rect.min + Vec2::new(5.0, 3.0),
                Align2::LEFT_TOP,
                "Axial",
                FontId::proportional(11.0),
                Color32::from_rgb(255, 220, 0),
            );
            painter.rect_stroke(
                axial_rect,
                0.0,
                Stroke::new(1.0, Color32::from_gray(55)),
                egui::StrokeKind::Outside,
            );
        }

        // ── Coronal + Sagittal: progress while building ───────────────────────
        for (rect, label) in [(coronal_rect, "Coronal"), (sagittal_rect, "Sagittal")] {
            let painter = ui.painter().with_clip_rect(rect);
            painter.rect_filled(rect, 0.0, Color32::BLACK);
            painter.text(
                rect.min + Vec2::new(5.0, 3.0),
                Align2::LEFT_TOP,
                label,
                FontId::proportional(11.0),
                Color32::from_rgb(255, 220, 0),
            );
            painter.rect_stroke(
                rect,
                0.0,
                Stroke::new(1.0, Color32::from_gray(55)),
                egui::StrokeKind::Outside,
            );

            let bar_w = (rect.width() * 0.6).max(120.0);
            let bar_h = 20.0_f32;
            let bar_rect = Rect::from_center_size(rect.center(), Vec2::new(bar_w, bar_h));

            match self.build_progress {
                Some((done, total)) if total > 0 => {
                    let fraction = done as f32 / total as f32;
                    let label_text = format!("Building volume… {done} / {total}");
                    ui.put(bar_rect, egui::ProgressBar::new(fraction).text(label_text));
                }
                _ => {
                    let spinner_center = rect.center() - Vec2::new(0.0, 16.0);
                    ui.put(
                        Rect::from_center_size(spinner_center, Vec2::splat(32.0)),
                        egui::Spinner::new().size(32.0),
                    );
                    painter.text(
                        rect.center() + Vec2::new(0.0, 8.0),
                        Align2::CENTER_TOP,
                        "Building volume…",
                        FontId::proportional(12.0),
                        Color32::GRAY,
                    );
                }
            }
        }

        // ── Info pane ─────────────────────────────────────────────────────────
        {
            let painter = ui.painter().with_clip_rect(info_rect);
            painter.rect_filled(info_rect, 0.0, Color32::BLACK);
            painter.rect_stroke(
                info_rect,
                0.0,
                Stroke::new(1.0, Color32::from_gray(55)),
                egui::StrokeKind::Outside,
            );
        }

        {
            let painter = ui.painter().with_clip_rect(side_rect);
            painter.rect_filled(side_rect, 0.0, Color32::BLACK);
            painter.rect_stroke(
                side_rect,
                0.0,
                Stroke::new(1.0, Color32::from_gray(55)),
                egui::StrokeKind::Outside,
            );
        }

        ui.ctx().request_repaint();
    }
}

// ---------------------------------------------------------------------------
// Per-viewport render + input loop
// ---------------------------------------------------------------------------

/// Renders and handles input for all three MPR viewports (axial/coronal/sagittal).
///
/// Returns `(dirty_flags, hovered_structure, cursor_in_any_viewport)`.
pub(super) fn render_viewport_cells(
    viewer: &mut MprViewer,
    ui: &mut egui::Ui,
    vol_dims: Option<(usize, usize, usize)>,
    spacing: (f32, f32, f32),
    vp_rects: [Rect; 3],
    vp_visible: [bool; 3],
) -> (PaneDirtyFlags, Option<usize>, bool) {
    let mut dirty = PaneDirtyFlags::default();
    let mut next_hover: Option<usize> = None;
    let mut cursor_in_any_viewport = false;

    // Cancel active geometry tool on Escape.
    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        viewer.active_geometry_tool = GeometryTool::None;
    }

    const LABELS: [&str; 3] = ["Axial", "Coronal", "Sagittal"];

    for vp_idx in 0..3usize {
        if !vp_visible[vp_idx] {
            continue;
        }
        let rect = vp_rects[vp_idx];
        let plane = viewer.viewports[vp_idx].plane;
        let tex_id = viewer.viewports[vp_idx].tex.as_ref().map(|t| t.id());
        let mut plane_transform: Option<(f32, f32, f32, bool, Pos2)> = None;

        // ── Render ───────────────────────────────────────────────────────────
        let painter = ui.painter().with_clip_rect(rect);
        painter.rect_filled(rect, 0.0, Color32::BLACK);

        if let (Some(tid), Some((nz, ny, nx))) = (tex_id, vol_dims) {
            let (phys_w, phys_h) = plane_phys_size(plane, nz, ny, nx, spacing);
            if phys_w > 0.0 && phys_h > 0.0 {
                let scale = fit_scale_phys(phys_w, phys_h, rect) * viewer.zoom;
                let (pu_mm, pv_mm_raw) = in_plane_cursor_mm(viewer.cursor, plane, spacing);
                let v_flip = matches!(plane, Plane::Coronal | Plane::Sagittal);
                let pv_mm = if v_flip {
                    phys_h - pv_mm_raw
                } else {
                    pv_mm_raw
                };
                let origin = rect.center() - Vec2::new(pu_mm * scale, pv_mm * scale);
                plane_transform = Some((phys_w, phys_h, scale, v_flip, origin));
                let img_rect =
                    Rect::from_min_size(origin, Vec2::new(phys_w * scale, phys_h * scale));
                let uv_rect = if v_flip {
                    Rect::from_min_max(Pos2::new(0.0, 1.0), Pos2::new(1.0, 0.0))
                } else {
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0))
                };
                painter.image(tid, img_rect, uv_rect, Color32::WHITE);
            }
        }

        // RT structures (contours) projected onto the current plane.
        if let Some((_, phys_h, scale, v_flip, origin)) = plane_transform {
            let hover_result = draw_structure_overlays(
                &painter,
                &viewer.structures,
                viewer.structure_masks.as_ref(),
                plane,
                viewer.cursor,
                vol_dims.unwrap_or((0, 0, 0)),
                spacing,
                viewer.iop(),
                origin,
                scale,
                v_flip,
                phys_h,
                viewer.contour_display,
                viewer.show_contour_vertices,
                viewer.volume.as_ref().map(|v| v.origin).unwrap_or([0.0; 3]),
                viewer.hovered_structure,
                &viewer.structure_volume_mm3,
            );
            if let Some(d) = hover_result {
                next_hover = d;
                cursor_in_any_viewport = true;
            }
        }

        // Crosshair — always at viewport centre. Arms stop short of each edge
        // to leave room for the anatomical-orientation labels.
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

        // Viewport label.
        painter.text(
            rect.min + Vec2::new(5.0, 3.0),
            Align2::LEFT_TOP,
            LABELS[vp_idx],
            FontId::proportional(11.0),
            Color32::from_rgb(255, 220, 0),
        );

        // Patient-orientation labels (R/L/A/P/S/I) on each edge.
        if let Some(iop) = viewer.iop() {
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

        // Border.
        painter.rect_stroke(
            rect,
            0.0,
            Stroke::new(1.0, Color32::from_gray(55)),
            egui::StrokeKind::Outside,
        );

        // ── Input: scroll (slice navigation — skip when Ctrl is held) ─────────
        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
        if ui.rect_contains_pointer(rect) && scroll != 0.0 && !ui.input(|i| i.modifiers.ctrl) {
            let step = if scroll > 0.0 { -1.0_f32 } else { 1.0_f32 };
            if let Some((nz, ny, nx)) = vol_dims {
                match plane {
                    Plane::Axial => {
                        viewer.cursor.z =
                            (viewer.cursor.z + step).clamp(0.0, nz.saturating_sub(1) as f32);
                        dirty.axial = true;
                    }
                    Plane::Coronal => {
                        viewer.cursor.y =
                            (viewer.cursor.y + step).clamp(0.0, ny.saturating_sub(1) as f32);
                        dirty.coronal = true;
                    }
                    Plane::Sagittal => {
                        viewer.cursor.x =
                            (viewer.cursor.x + step).clamp(0.0, nx.saturating_sub(1) as f32);
                        dirty.sagittal = true;
                    }
                }
            }
        }

        // ── Marker dots ────────────────────────────────────────────────────────
        if let Some((_, phys_h, scale, v_flip, origin)) = plane_transform {
            let (dz, dy, dx) = spacing;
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
                        (vz_mm / dz).round() as usize == viewer.cursor.axial_index(),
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
                let mv_mm = if v_flip {
                    phys_h - mv_mm_raw
                } else {
                    mv_mm_raw
                };
                if on_slice {
                    let sx = origin.x + mu_mm * scale;
                    let sy = origin.y + mv_mm * scale;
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
                        MarkerKind::UserDefined => {
                            painter.circle_stroke(
                                Pos2::new(sx, sy),
                                5.0,
                                Stroke::new(1.5, Color32::from_rgb(255, 80, 80)),
                            );
                        }
                    }
                }
            }
        }

        // ── Geometry items (distance, angle) and rubber-band preview ──────────
        // Populated during rendering so drag-start can reuse it without a
        // second hit-test against a stale pointer position.
        let mut hover_endpoint: Option<(usize, usize)> = None;
        if let Some((_, phys_h, scale, v_flip, origin)) = plane_transform {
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
                        let cos_a =
                            geometry::dot3(geometry::normalize3(v1), geometry::normalize3(v2))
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
                        draw_dashed_line(&painter, s1, hover, preview_stroke);
                    }
                    GeometryTool::Angle(AnglePhase::WaitingSecond(arm1)) => {
                        let s1 = project(*arm1);
                        painter.circle_filled(s1, 3.0, geom_color);
                        draw_dashed_line(&painter, s1, hover, preview_stroke);
                    }
                    GeometryTool::Angle(AnglePhase::WaitingThird(arm1, apex)) => {
                        let sa1 = project(*arm1);
                        let sapex = project(*apex);
                        painter.circle_filled(sa1, 3.0, geom_color);
                        painter.circle_filled(sapex, 3.0, geom_color);
                        painter.line_segment([sa1, sapex], geom_stroke);
                        draw_dashed_line(&painter, sapex, hover, preview_stroke);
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
                                            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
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
                                            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
                                        }
                                        break 'hit;
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Show grab-in-progress cursor while dragging an endpoint.
            if viewer.geometry_drag.is_some() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            }

            // Claim the drag target at button-press time using the hover state
            // computed above — before any cursor movement can stale the hit.
            if matches!(viewer.active_geometry_tool, GeometryTool::None)
                && viewer.geometry_drag.is_none()
            {
                let pressed_here = ui.input(|i| {
                    i.pointer.primary_pressed()
                        && i.pointer.press_origin().is_some_and(|p| rect.contains(p))
                });
                if pressed_here && let Some(ep) = hover_endpoint {
                    viewer.geometry_drag = Some(ep);
                }
            }
        }

        // ── Input: drag ────────────────────────────────────────────────────────
        let response = ui.interact(rect, ui.id().with(vp_idx), Sense::click_and_drag());

        // Maximize/restore button — added AFTER ui.interact so the button
        // is the topmost interactive widget at its rect and receives the click.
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

        // Eye button — only on the Axial (native-plane) viewport.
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
                    viewer.pending_open_instance = Some(super::types::LoadedInstanceRef {
                        label: native_ref.modality.clone(),
                        modality: native_ref.modality.clone(),
                        study_uid: native_ref.study_uid.clone(),
                        series_uid: native_ref.series_uid.clone(),
                        sop_class_uid: native_ref.sop_class_uid.clone(),
                        sop_uid,
                    });
                }
            }
        }

        // ── Left-drag: endpoint move OR pan ───────────────────────────────────
        if response.dragged_by(egui::PointerButton::Primary) {
            if let Some((item_idx, ep_idx)) = viewer.geometry_drag {
                // ── Endpoint drag: update geometry item in-place ───────────────
                if let (Some(pos), Some((_, phys_h, scale, v_flip, origin))) =
                    (response.interact_pointer_pos(), plane_transform)
                {
                    let u_mm = (pos.x - origin.x) / scale;
                    let v_mm_raw = (pos.y - origin.y) / scale;
                    let v_mm = if v_flip { phys_h - v_mm_raw } else { v_mm_raw };
                    if let Some(item) = viewer.geometry_items.get_mut(item_idx) {
                        match item {
                            GeometryItem::Distance { p1, p2 } => {
                                let ep = if ep_idx == 0 { p1 } else { p2 };
                                *ep = match plane {
                                    Plane::Axial => [u_mm, v_mm, ep[2]],
                                    Plane::Coronal => [u_mm, ep[1], v_mm],
                                    Plane::Sagittal => [ep[0], u_mm, v_mm],
                                };
                            }
                            GeometryItem::Angle { arm1, apex, arm2 } => {
                                let ep = match ep_idx {
                                    0 => arm1,
                                    1 => apex,
                                    _ => arm2,
                                };
                                *ep = match plane {
                                    Plane::Axial => [u_mm, v_mm, ep[2]],
                                    Plane::Coronal => [u_mm, ep[1], v_mm],
                                    Plane::Sagittal => [ep[0], u_mm, v_mm],
                                };
                            }
                        }
                    }
                }
            } else {
                // ── Pan / navigate ─────────────────────────────────────────────
                let delta = response.drag_delta();
                if let Some((nz, ny, nx)) = vol_dims {
                    let (dz, dy, dx) = spacing;
                    let (phys_w, phys_h) = plane_phys_size(plane, nz, ny, nx, spacing);
                    let scale = fit_scale_phys(phys_w, phys_h, rect) * viewer.zoom;
                    if scale > 0.0 {
                        match plane {
                            Plane::Axial => {
                                viewer.cursor.x = (viewer.cursor.x - delta.x / (dx * scale))
                                    .clamp(0.0, nx.saturating_sub(1) as f32);
                                viewer.cursor.y = (viewer.cursor.y - delta.y / (dy * scale))
                                    .clamp(0.0, ny.saturating_sub(1) as f32);
                                dirty.sagittal = true;
                                dirty.coronal = true;
                            }
                            Plane::Coronal => {
                                viewer.cursor.x = (viewer.cursor.x - delta.x / (dx * scale))
                                    .clamp(0.0, nx.saturating_sub(1) as f32);
                                viewer.cursor.z = (viewer.cursor.z + delta.y / (dz * scale))
                                    .clamp(0.0, nz.saturating_sub(1) as f32);
                                dirty.sagittal = true;
                                dirty.axial = true;
                            }
                            Plane::Sagittal => {
                                viewer.cursor.y = (viewer.cursor.y - delta.x / (dy * scale))
                                    .clamp(0.0, ny.saturating_sub(1) as f32);
                                viewer.cursor.z = (viewer.cursor.z + delta.y / (dz * scale))
                                    .clamp(0.0, nz.saturating_sub(1) as f32);
                                dirty.coronal = true;
                                dirty.axial = true;
                            }
                        }
                    }
                }
            }
        } else if !ui.input(|i| i.pointer.primary_down()) {
            // Button fully released — clear any active endpoint drag.
            // (Keep geometry_drag while the button is held but below drag threshold.)
            viewer.geometry_drag = None;
        }

        // ── Right-drag: windowing ──────────────────────────────────────────────
        if response.dragged_by(egui::PointerButton::Secondary) {
            let delta = response.drag_delta();
            viewer.window_width = (viewer.window_width + delta.x as f64 * 2.0).max(1.0);
            viewer.window_center -= delta.y as f64 * 2.0;
            dirty.mark_all();
            viewer.invalidate_bev();
        }

        // ── Double-click: place point marker (only when no geometry tool active) ─
        if response.double_clicked()
            && matches!(viewer.active_geometry_tool, GeometryTool::None)
            && let (Some(pos), Some((nz, ny, nx))) = (response.interact_pointer_pos(), vol_dims)
        {
            let (dz, dy, dx) = spacing;
            if dx > 0.0
                && dy > 0.0
                && dz > 0.0
                && let Some((_, phys_h, scale, v_flip, origin)) = plane_transform
            {
                let u_mm = (pos.x - origin.x) / scale;
                let v_mm_raw = (pos.y - origin.y) / scale;
                let v_mm = if v_flip { phys_h - v_mm_raw } else { v_mm_raw };
                let (xi, yi, zi) = match plane {
                    Plane::Axial => (
                        (u_mm / dx).round().clamp(0.0, (nx - 1) as f32) as usize,
                        (v_mm / dy).round().clamp(0.0, (ny - 1) as f32) as usize,
                        viewer.cursor.axial_index(),
                    ),
                    Plane::Coronal => (
                        (u_mm / dx).round().clamp(0.0, (nx - 1) as f32) as usize,
                        viewer.cursor.coronal_index(),
                        (v_mm / dz).round().clamp(0.0, (nz - 1) as f32) as usize,
                    ),
                    Plane::Sagittal => (
                        viewer.cursor.sagittal_index(),
                        (u_mm / dy).round().clamp(0.0, (ny - 1) as f32) as usize,
                        (v_mm / dz).round().clamp(0.0, (nz - 1) as f32) as usize,
                    ),
                };
                let hu = viewer.volume.as_ref().map(|v| v.data[[zi, yi, xi]]);
                if let Some(hu) = hu {
                    // Compute patient LPS position for this voxel.
                    let p_iop = viewer.iop_or_identity();
                    let col_dir = [p_iop[0], p_iop[1], p_iop[2]];
                    let row_dir = [p_iop[3], p_iop[4], p_iop[5]];
                    let normal = geometry::cross3(col_dir, row_dir);
                    let orig = viewer.volume.as_ref().map(|v| v.origin).unwrap_or([0.0; 3]);
                    let (pdz, pdy, pdx) = spacing;
                    let px = orig[0]
                        + xi as f32 * pdx * col_dir[0]
                        + yi as f32 * pdy * row_dir[0]
                        + zi as f32 * pdz * normal[0];
                    let py = orig[1]
                        + xi as f32 * pdx * col_dir[1]
                        + yi as f32 * pdy * row_dir[1]
                        + zi as f32 * pdz * normal[1];
                    let pz = orig[2]
                        + xi as f32 * pdx * col_dir[2]
                        + yi as f32 * pdy * row_dir[2]
                        + zi as f32 * pdz * normal[2];

                    let dose_gy = viewer.overlays.iter().find(|o| o.visible).and_then(|ov| {
                        let d_iop = ov.iop;
                        let d_col = [d_iop[0], d_iop[1], d_iop[2]];
                        let d_row = [d_iop[3], d_iop[4], d_iop[5]];
                        let d_nrm = geometry::cross3(d_col, d_row);
                        let (d_dz, d_dy, d_dx) = ov.volume.spacing;
                        let d_orig = ov.volume.origin;
                        let off = [px - d_orig[0], py - d_orig[1], pz - d_orig[2]];
                        let dc = geometry::dot3(off, d_col) / d_dx;
                        let dr = geometry::dot3(off, d_row) / d_dy;
                        let dz_f = geometry::dot3(off, d_nrm) / d_dz;
                        let nz = ov.volume.n_slices() as f32;
                        let nr = ov.volume.rows() as f32;
                        let nc = ov.volume.cols() as f32;
                        if dz_f < 0.0 || dz_f >= nz || dr < 0.0 || dr >= nr || dc < 0.0 || dc >= nc
                        {
                            return None;
                        }
                        Some(dose_sample_trilinear(&ov.volume, dz_f, dr, dc))
                    });
                    viewer.markers.push(PointMarker {
                        x_mm: px,
                        y_mm: py,
                        z_mm: pz,
                        hu,
                        dose_gy,
                        kind: MarkerKind::UserDefined,
                    });
                }
            }
        }

        // ── Single-click: advance active geometry tool ─────────────────────────
        if response.clicked()
            && !response.double_clicked()
            && !matches!(viewer.active_geometry_tool, GeometryTool::None)
            && let (Some(pos), Some((_, ny, nx))) = (response.interact_pointer_pos(), vol_dims)
        {
            let (dz, dy, dx) = spacing;
            if dx > 0.0
                && dy > 0.0
                && dz > 0.0
                && let Some((_, phys_h, scale, v_flip, origin)) = plane_transform
            {
                let u_mm = (pos.x - origin.x) / scale;
                let v_mm_raw = (pos.y - origin.y) / scale;
                let v_mm = if v_flip { phys_h - v_mm_raw } else { v_mm_raw };
                let pt: [f32; 3] = match plane {
                    Plane::Axial => [u_mm, v_mm, viewer.cursor.z * dz],
                    Plane::Coronal => [u_mm, viewer.cursor.y * dy, v_mm],
                    Plane::Sagittal => [viewer.cursor.x * dx, u_mm, v_mm],
                };
                let _ = (nx, ny); // dims validated above via dx/dy/dz checks
                let tool = viewer.active_geometry_tool.clone();
                let new_tool = match tool {
                    GeometryTool::Distance(DistancePhase::WaitingFirst) => {
                        GeometryTool::Distance(DistancePhase::WaitingSecond(pt))
                    }
                    GeometryTool::Distance(DistancePhase::WaitingSecond(p1)) => {
                        viewer
                            .geometry_items
                            .push(GeometryItem::Distance { p1, p2: pt });
                        GeometryTool::None
                    }
                    GeometryTool::Angle(AnglePhase::WaitingFirst) => {
                        GeometryTool::Angle(AnglePhase::WaitingSecond(pt))
                    }
                    GeometryTool::Angle(AnglePhase::WaitingSecond(arm1)) => {
                        GeometryTool::Angle(AnglePhase::WaitingThird(arm1, pt))
                    }
                    GeometryTool::Angle(AnglePhase::WaitingThird(arm1, apex)) => {
                        viewer.geometry_items.push(GeometryItem::Angle {
                            arm1,
                            apex,
                            arm2: pt,
                        });
                        GeometryTool::None
                    }
                    other => other,
                };
                viewer.active_geometry_tool = new_tool;
            }
        }
    }

    (dirty, next_hover, cursor_in_any_viewport)
}

// ---------------------------------------------------------------------------
// Free helpers
// ---------------------------------------------------------------------------

/// Pick the anatomical label (R/L/A/P/S/I) for a unit-ish patient-LPS
/// direction vector by taking the axis with the largest absolute component.
fn anatomical_label_for_direction(dir: [f32; 3]) -> &'static str {
    let abs = [dir[0].abs(), dir[1].abs(), dir[2].abs()];
    let max_axis = if abs[0] >= abs[1] && abs[0] >= abs[2] {
        0
    } else if abs[1] >= abs[2] {
        1
    } else {
        2
    };
    let positive = dir[max_axis] >= 0.0;
    match max_axis {
        0 if positive => "L", // +X = patient's Left (DICOM LPS)
        0 => "R",
        1 if positive => "P", // +Y = Posterior
        1 => "A",
        _ if positive => "S", // +Z = Superior
        _ => "I",
    }
}

/// Returns the anatomical labels for the four edges of an MPR viewport,
/// derived from the patient orientation in the DICOM dataset (IOP). Order is
/// `[top, bottom, left, right]`. Accounts for the v-flip applied to coronal
/// and sagittal viewports so patient superior is always at screen-top.
fn orientation_labels_for_plane(plane: Plane, iop: [f32; 6]) -> [&'static str; 4] {
    let col_dir = [iop[0], iop[1], iop[2]];
    let row_dir = [iop[3], iop[4], iop[5]];
    let slice_normal = geometry::cross3(col_dir, row_dir);

    let (right_dir, down_dir) = match plane {
        Plane::Axial => (col_dir, row_dir),
        Plane::Coronal => (
            col_dir,
            [-slice_normal[0], -slice_normal[1], -slice_normal[2]],
        ),
        Plane::Sagittal => (
            row_dir,
            [-slice_normal[0], -slice_normal[1], -slice_normal[2]],
        ),
    };
    let left_dir = [-right_dir[0], -right_dir[1], -right_dir[2]];
    let up_dir = [-down_dir[0], -down_dir[1], -down_dir[2]];

    [
        anatomical_label_for_direction(up_dir),
        anatomical_label_for_direction(down_dir),
        anatomical_label_for_direction(left_dir),
        anatomical_label_for_direction(right_dir),
    ]
}

/// Draw a dashed line between `a` and `b` using fixed dash/gap lengths.
fn draw_dashed_line(painter: &egui::Painter, a: Pos2, b: Pos2, stroke: Stroke) {
    let delta = b - a;
    let len = delta.length();
    if len < 1.0 {
        return;
    }
    let dir = delta / len;
    const DASH: f32 = 5.0;
    const GAP: f32 = 3.0;
    let mut t = 0.0_f32;
    while t < len {
        let t1 = (t + DASH).min(len);
        painter.line_segment([a + dir * t, a + dir * t1], stroke);
        t += DASH + GAP;
    }
}

/// Draw the small maximize/restore button at the top-right of `viewport_rect`.
/// Returns the new value for `MprViewer::maximized_quadrant` when clicked, or
/// `None` if nothing changed.
fn render_viewport_maximize_button(
    ui: &mut egui::Ui,
    viewport_rect: Rect,
    this_quadrant: MaximizedQuadrant,
    current: Option<MaximizedQuadrant>,
) -> Option<Option<MaximizedQuadrant>> {
    const BTN_SIZE: f32 = 22.0;
    const BTN_PAD: f32 = 6.0;
    let btn_rect = Rect::from_min_size(
        Pos2::new(
            viewport_rect.max.x - BTN_SIZE - BTN_PAD,
            viewport_rect.min.y + BTN_PAD,
        ),
        Vec2::splat(BTN_SIZE),
    );
    let am_maximized = current == Some(this_quadrant);
    let (label, tooltip) = if am_maximized {
        ("⊟", "Restore the four-quadrant layout")
    } else {
        ("⛶", "Maximize this view to cover all four viewports")
    };
    let button = egui::Button::new(
        RichText::new(label)
            .size(14.0)
            .color(Color32::from_rgb(240, 240, 240)),
    )
    .fill(Color32::from_rgb(36, 36, 36))
    .stroke(Stroke::new(1.0, Color32::from_gray(96)));
    let response = ui.put(btn_rect, button);
    let clicked = response.clicked();
    let hovered = response.hovered();
    response.on_hover_text(tooltip);
    if clicked || hovered {
        log::debug!(
            "[layout] viewport button @ {:?}: hovered={hovered} clicked={clicked}",
            this_quadrant
        );
    }
    if clicked {
        Some(if am_maximized {
            None
        } else {
            Some(this_quadrant)
        })
    } else {
        None
    }
}
