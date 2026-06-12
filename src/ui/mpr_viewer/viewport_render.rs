use egui::{Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, Vec2};

use crate::model::frame_to_color_image;
use super::{
    geometry,
    slice_extraction::{dose_sample_trilinear, fit_scale_phys, in_plane_cursor_mm, plane_phys_size},
    structure_cache::draw_structure_overlays,
    types::{MarkerKind, MaximizedQuadrant, PaneDirtyFlags, Plane, PointMarker},
    MprViewer,
};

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
        let coronal_rect = Rect::from_min_size(
            avail.min + Vec2::new(col_w, 0.0),
            Vec2::new(col_w, half_h),
        );
        let sagittal_rect = Rect::from_min_size(
            avail.min + Vec2::new(0.0, half_h),
            Vec2::new(col_w, half_h),
        );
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
                let img = frame_to_color_image(&self.frames[mid], self.window_center, self.window_width);
                self.placeholder_tex = Some(
                    ui.ctx().load_texture("mpr_placeholder", img, self.slice_texture_options()),
                );
            }

            if let Some(tex) = &self.placeholder_tex {
                let tid      = tex.id();
                let tex_size = tex.size_vec2();
                let scale    = (axial_rect.width() / tex_size.x)
                    .min(axial_rect.height() / tex_size.y);
                let img_rect = Rect::from_center_size(
                    axial_rect.center(),
                    tex_size * scale,
                );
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
            painter.rect_stroke(axial_rect, 0.0, Stroke::new(1.0, Color32::from_gray(55)), egui::StrokeKind::Outside);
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
            painter.rect_stroke(rect, 0.0, Stroke::new(1.0, Color32::from_gray(55)), egui::StrokeKind::Outside);

            let bar_w  = (rect.width() * 0.6).max(120.0);
            let bar_h  = 20.0_f32;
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
            painter.rect_stroke(info_rect, 0.0, Stroke::new(1.0, Color32::from_gray(55)), egui::StrokeKind::Outside);
        }

        {
            let painter = ui.painter().with_clip_rect(side_rect);
            painter.rect_filled(side_rect, 0.0, Color32::BLACK);
            painter.rect_stroke(side_rect, 0.0, Stroke::new(1.0, Color32::from_gray(55)), egui::StrokeKind::Outside);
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

    const LABELS: [&str; 3] = ["Axial", "Coronal", "Sagittal"];

    for vp_idx in 0..3usize {
        if !vp_visible[vp_idx] {
            continue;
        }
        let rect  = vp_rects[vp_idx];
        let plane = viewer.viewports[vp_idx].plane;
        let tex_id = viewer.viewports[vp_idx].tex.as_ref().map(|t| t.id());
        let mut plane_transform: Option<(f32, f32, f32, bool, Pos2)> = None;

        // ── Render ───────────────────────────────────────────────────────────
        let painter = ui.painter().with_clip_rect(rect);
        painter.rect_filled(rect, 0.0, Color32::BLACK);

        if let (Some(tid), Some((nz, ny, nx))) = (tex_id, vol_dims) {
            let (phys_w, phys_h) = plane_phys_size(plane, nz, ny, nx, spacing);
            if phys_w > 0.0 && phys_h > 0.0 {
                let scale              = fit_scale_phys(phys_w, phys_h, rect) * viewer.zoom;
                let (pu_mm, pv_mm_raw) = in_plane_cursor_mm(viewer.cursor, plane, spacing);
                let v_flip = matches!(plane, Plane::Coronal | Plane::Sagittal);
                let pv_mm  = if v_flip { phys_h - pv_mm_raw } else { pv_mm_raw };
                let origin = rect.center() - Vec2::new(pu_mm * scale, pv_mm * scale);
                plane_transform = Some((phys_w, phys_h, scale, v_flip, origin));
                let img_rect = Rect::from_min_size(
                    origin,
                    Vec2::new(phys_w * scale, phys_h * scale),
                );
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
        let center     = rect.center();
        let ch_stroke  = Stroke::new(1.0, Color32::from_rgb(255, 220, 0));
        let gap        = 8.0_f32;
        let edge_inset = 22.0_f32;
        painter.line_segment(
            [Pos2::new(rect.min.x + edge_inset, center.y), Pos2::new(center.x - gap, center.y)],
            ch_stroke,
        );
        painter.line_segment(
            [Pos2::new(center.x + gap, center.y), Pos2::new(rect.max.x - edge_inset, center.y)],
            ch_stroke,
        );
        painter.line_segment(
            [Pos2::new(center.x, rect.min.y + edge_inset), Pos2::new(center.x, center.y - gap)],
            ch_stroke,
        );
        painter.line_segment(
            [Pos2::new(center.x, center.y + gap), Pos2::new(center.x, rect.max.y - edge_inset)],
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
        painter.rect_stroke(rect, 0.0, Stroke::new(1.0, Color32::from_gray(55)), egui::StrokeKind::Outside);

        // ── Input: scroll (slice navigation — skip when Ctrl is held) ─────────
        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
        if ui.rect_contains_pointer(rect) && scroll != 0.0
            && !ui.input(|i| i.modifiers.ctrl)
        {
            let step = if scroll > 0.0 { -1.0_f32 } else { 1.0_f32 };
            if let Some((nz, ny, nx)) = vol_dims {
                match plane {
                    Plane::Axial => {
                        viewer.cursor.z = (viewer.cursor.z + step)
                            .clamp(0.0, nz.saturating_sub(1) as f32);
                        dirty.axial = true;
                    }
                    Plane::Coronal => {
                        viewer.cursor.y = (viewer.cursor.y + step)
                            .clamp(0.0, ny.saturating_sub(1) as f32);
                        dirty.coronal = true;
                    }
                    Plane::Sagittal => {
                        viewer.cursor.x = (viewer.cursor.x + step)
                            .clamp(0.0, nx.saturating_sub(1) as f32);
                        dirty.sagittal = true;
                    }
                }
            }
        }

        // ── Marker dots ────────────────────────────────────────────────────────
        if let Some((_, phys_h, scale, v_flip, origin)) = plane_transform {
            let (dz, dy, dx) = spacing;
            for marker in &viewer.markers {
                let (mu_mm, mv_mm_raw, on_slice) = match plane {
                    Plane::Axial => (
                        marker.x_mm, marker.y_mm,
                        (marker.z_mm / dz).round() as usize == viewer.cursor.axial_index(),
                    ),
                    Plane::Coronal => (
                        marker.x_mm, marker.z_mm,
                        (marker.y_mm / dy).round() as usize == viewer.cursor.coronal_index(),
                    ),
                    Plane::Sagittal => (
                        marker.y_mm, marker.z_mm,
                        (marker.x_mm / dx).round() as usize == viewer.cursor.sagittal_index(),
                    ),
                };
                let mv_mm = if v_flip { phys_h - mv_mm_raw } else { mv_mm_raw };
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

        // ── Input: drag ────────────────────────────────────────────────────────
        let response = ui.interact(rect, ui.id().with(vp_idx), Sense::click_and_drag());

        // Maximize/restore button — added AFTER ui.interact so the button
        // is the topmost interactive widget at its rect and receives the click.
        let this_quadrant = match plane {
            Plane::Axial => MaximizedQuadrant::Axial,
            Plane::Coronal => MaximizedQuadrant::Coronal,
            Plane::Sagittal => MaximizedQuadrant::Sagittal,
        };
        if let Some(new_state) = render_viewport_maximize_button(
            ui,
            rect,
            this_quadrant,
            viewer.maximized_quadrant,
        ) {
            viewer.maximized_quadrant = new_state;
        }

        // ── Left-drag: pan / navigate ──────────────────────────────────────────
        if response.dragged_by(egui::PointerButton::Primary) {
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
                            dirty.coronal  = true;
                        }
                        Plane::Coronal => {
                            viewer.cursor.x = (viewer.cursor.x - delta.x / (dx * scale))
                                .clamp(0.0, nx.saturating_sub(1) as f32);
                            viewer.cursor.z = (viewer.cursor.z + delta.y / (dz * scale))
                                .clamp(0.0, nz.saturating_sub(1) as f32);
                            dirty.sagittal = true;
                            dirty.axial    = true;
                        }
                        Plane::Sagittal => {
                            viewer.cursor.y = (viewer.cursor.y - delta.x / (dy * scale))
                                .clamp(0.0, ny.saturating_sub(1) as f32);
                            viewer.cursor.z = (viewer.cursor.z + delta.y / (dz * scale))
                                .clamp(0.0, nz.saturating_sub(1) as f32);
                            dirty.coronal = true;
                            dirty.axial   = true;
                        }
                    }
                }
            }
        }

        // ── Right-drag: windowing ──────────────────────────────────────────────
        if response.dragged_by(egui::PointerButton::Secondary) {
            let delta = response.drag_delta();
            viewer.window_width  = (viewer.window_width  + delta.x as f64 * 2.0).max(1.0);
            viewer.window_center -= delta.y as f64 * 2.0;
            dirty.mark_all();
            viewer.invalidate_bev();
        }

        // ── Double-click: place point marker ──────────────────────────────────
        if response.double_clicked() {
            if let (Some(pos), Some((nz, ny, nx))) =
                (response.interact_pointer_pos(), vol_dims)
            {
                let (dz, dy, dx) = spacing;
                if dx > 0.0 && dy > 0.0 && dz > 0.0 {
                    if let Some((_, phys_h, scale, v_flip, origin)) = plane_transform {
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
                            let dose_gy = viewer.overlays.iter().find(|o| o.visible).and_then(|ov| {
                                let vol = viewer.volume.as_ref()?;
                                let p_iop = viewer.iop_or_identity();
                                let col_dir = [p_iop[0], p_iop[1], p_iop[2]];
                                let row_dir = [p_iop[3], p_iop[4], p_iop[5]];
                                let normal  = geometry::cross3(col_dir, row_dir);
                                let (pdz, pdy, pdx) = vol.spacing;
                                let orig = vol.origin;
                                let px = orig[0] + xi as f32 * pdx * col_dir[0] + yi as f32 * pdy * row_dir[0] + zi as f32 * pdz * normal[0];
                                let py = orig[1] + xi as f32 * pdx * col_dir[1] + yi as f32 * pdy * row_dir[1] + zi as f32 * pdz * normal[1];
                                let pz = orig[2] + xi as f32 * pdx * col_dir[2] + yi as f32 * pdy * row_dir[2] + zi as f32 * pdz * normal[2];
                                let d_iop = ov.iop;
                                let d_col = [d_iop[0], d_iop[1], d_iop[2]];
                                let d_row = [d_iop[3], d_iop[4], d_iop[5]];
                                let d_nrm = geometry::cross3(d_col, d_row);
                                let (d_dz, d_dy, d_dx) = ov.volume.spacing;
                                let d_orig = ov.volume.origin;
                                let off = [px - d_orig[0], py - d_orig[1], pz - d_orig[2]];
                                let dc  = geometry::dot3(off, d_col) / d_dx;
                                let dr  = geometry::dot3(off, d_row) / d_dy;
                                let dz_f = geometry::dot3(off, d_nrm) / d_dz;
                                let nz = ov.volume.n_slices() as f32;
                                let nr = ov.volume.rows()    as f32;
                                let nc = ov.volume.cols()    as f32;
                                if dz_f < 0.0 || dz_f >= nz || dr < 0.0 || dr >= nr || dc < 0.0 || dc >= nc {
                                    return None;
                                }
                                Some(dose_sample_trilinear(&ov.volume, dz_f, dr, dc))
                            });
                            viewer.markers.push(PointMarker {
                                x_mm: xi as f32 * dx,
                                y_mm: yi as f32 * dy,
                                z_mm: zi as f32 * dz,
                                hu,
                                dose_gy,
                                kind: MarkerKind::UserDefined,
                            });
                        }
                    }
                }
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
        0 if positive => "L",     // +X = patient's Left (DICOM LPS)
        0 => "R",
        1 if positive => "P",     // +Y = Posterior
        1 => "A",
        _ if positive => "S",     // +Z = Superior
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
        RichText::new(label).size(14.0).color(Color32::from_rgb(240, 240, 240)),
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
        Some(if am_maximized { None } else { Some(this_quadrant) })
    } else {
        None
    }
}
