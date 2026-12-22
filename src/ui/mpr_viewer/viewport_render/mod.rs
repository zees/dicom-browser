use egui::{Align2, Color32, FontId, Pos2, Rect, Sense, Stroke, Vec2};

use super::{
    MprViewer, dose_layer, field_layer, image_grid_layer,
    types::{GeometryTool, HoveredVertex, PaneDirtyFlags, Plane},
};
use crate::model::{VolumeGeometry, frame_to_color_image};

mod cells;
mod input;
pub(in crate::ui::mpr_viewer) mod labels;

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

        // Named from the staged IOP, which `iop()` already falls back to before
        // the volume exists — so the placeholder carries the same names the
        // finished viewports will.
        let iop = self.iop();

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
                labels::plane_title(Plane::Axial, iop).full,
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
        for (rect, plane) in [
            (coronal_rect, Plane::Coronal),
            (sagittal_rect, Plane::Sagittal),
        ] {
            let painter = ui.painter().with_clip_rect(rect);
            painter.rect_filled(rect, 0.0, Color32::BLACK);
            painter.text(
                rect.min + Vec2::new(5.0, 3.0),
                Align2::LEFT_TOP,
                labels::plane_title(plane, iop).full,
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

            let stage = self.build_stage.as_deref().unwrap_or("Building volume…");
            match self.build_progress {
                Some((done, total)) if total > 0 => {
                    let fraction = done as f32 / total as f32;
                    let label_text = match &self.build_stage {
                        Some(stage) => format!("{stage} {:.0} %", fraction * 100.0),
                        None => format!("Building volume… {done} / {total}"),
                    };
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
                        stage,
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
// Per-viewport shared transform
// ---------------------------------------------------------------------------

/// Screen-space transform for the slice image currently rendered in a single
/// viewport: physical (mm) plane size, fit-to-viewport scale, whether the
/// image is vertically flipped, and the screen position of display mm (0, 0)
/// — the voxel-grid origin, i.e. the *centre* of the first pixel.
///
/// Computed once per viewport per frame by [`cells::draw_viewport_image`] and
/// threaded through the rest of the per-viewport pipeline (structure overlay
/// hover, markers, geometry tools, drag handling) as a single value instead
/// of a loose tuple.
#[derive(Clone, Copy)]
pub(super) struct ViewportTransform {
    pub(super) phys_h: f32,
    pub(super) scale: f32,
    pub(super) v_flip: bool,
    pub(super) origin: Pos2,
    /// The slice image's extent in display mm, half a voxel off the origin on
    /// each axis (see [`super::slice_extraction::slice_image_rect_mm`]).
    pub(super) image_mm: Rect,
}

// ---------------------------------------------------------------------------
// Per-viewport render + input loop
// ---------------------------------------------------------------------------

/// Renders and handles input for all three MPR viewports (axial/coronal/sagittal).
///
/// Returns `(dirty_flags, hovered_structure, hovered_vertex, cursor_in_any_viewport)`.
pub(super) fn render_viewport_cells(
    viewer: &mut MprViewer,
    ui: &mut egui::Ui,
    vol_dims: Option<(usize, usize, usize)>,
    geom: &VolumeGeometry,
    vp_rects: [Rect; 3],
    vp_visible: [bool; 3],
) -> (PaneDirtyFlags, Option<usize>, Option<HoveredVertex>, bool) {
    let mut dirty = PaneDirtyFlags::default();
    let mut next_hover: Option<usize> = None;
    let mut next_hovered_vertex: Option<HoveredVertex> = None;
    let mut cursor_in_any_viewport = false;

    // Cancel active geometry tool on Escape.
    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        viewer.active_geometry_tool = GeometryTool::None;
    }

    let dose = viewer.dose_overlay_params();

    for vp_idx in 0..3usize {
        if !vp_visible[vp_idx] {
            continue;
        }
        let rect = vp_rects[vp_idx];
        let plane = viewer.viewports[vp_idx].plane;
        let tex_id = viewer.viewports[vp_idx].tex.as_ref().map(|t| t.id());

        // ── Render ───────────────────────────────────────────────────────────
        let painter = ui.painter().with_clip_rect(rect);

        let plane_transform =
            cells::draw_viewport_image(&painter, rect, tex_id, vol_dims, geom, plane, viewer);

        // Dose wash, as its own screen-resolution layer over the slice.
        dose_layer::update_and_draw_dose_layer(
            viewer,
            ui.ctx(),
            &painter,
            rect,
            vp_idx,
            plane_transform,
            dose.as_ref(),
        );

        // Deformation field (deformable registrations): grid and arrows.
        field_layer::draw_field_overlay(&painter, rect, viewer, vp_idx, plane_transform);

        // Another image grid's voxel boundaries (phantom export grid).
        image_grid_layer::draw_image_grid(&painter, rect, viewer, vp_idx, plane_transform);

        // RT structures (contours) projected onto the current plane.
        let hover_result = cells::draw_structure_hover_overlay(
            &painter,
            viewer,
            plane,
            vol_dims,
            geom,
            plane_transform,
        );
        if let Some(d) = hover_result.structure {
            next_hover = d;
            cursor_in_any_viewport = true;
        }
        if hover_result.vertex.is_some() {
            next_hovered_vertex = hover_result.vertex;
        }

        // Crosshair — always at viewport centre. Arms stop short of each edge
        // to leave room for the anatomical-orientation labels.
        cells::draw_crosshair(&painter, rect);

        // Registration edit mode: the circle splits shifting (inside) from
        // rotating about the crosshair (outside).
        if viewer.reg_edit_active() {
            cells::draw_reg_edit_guide(&painter, rect, input::reg_edit_radius(rect));
        }

        // Viewport label + patient-orientation labels (R/L/A/P/S/I). The name
        // is read off the same basis as the letters and the mannequin, so a
        // sagittal acquisition or a tilted gantry cannot make the three
        // disagree.
        let title = labels::plane_title(plane, viewer.iop());
        let label_rect = cells::draw_viewport_labels(&painter, rect, &title, viewer.iop(), plane);

        // Patient orientation figure (bottom-right corner badge).
        cells::draw_orientation_figure(&painter, rect, viewer, plane);

        // Border.
        cells::draw_viewport_border(&painter, rect);

        // ── Cursor value readout ──────────────────────────────────────────────
        // Drawn last so it sits above the slice, the contours and the markers.
        // Only in the viewport holding the pointer, and only where the pointer
        // is actually over the image — off the slice there is nothing to report.
        if viewer.show_value_tooltip
            && let Some(pos) = ui.ctx().pointer_hover_pos()
            && rect.contains(pos)
            && let Some(probe) =
                input::probe_at_screen_pos(viewer, plane, pos, vol_dims, geom, plane_transform)
            && probe.inside
        {
            let modality = viewer.volume.as_ref().and_then(|v| v.modality.as_deref());
            // The probe reads the native volume; say so while another image
            // set is displayed (plan-52).
            let native_only = viewer.displayed_base().is_some();
            cells::draw_value_tooltip(&painter, pos, modality, native_only, &probe);
        }

        // ── Input: scroll (slice navigation — skip when Ctrl is held) ─────────
        input::handle_slice_scroll(ui, viewer, rect, plane, vol_dims, &mut dirty);

        // ── Marker dots ────────────────────────────────────────────────────────
        let marker_hover = ui.ctx().pointer_hover_pos().filter(|p| rect.contains(*p));
        cells::draw_markers(&painter, viewer, plane, geom, plane_transform, marker_hover);

        // ── Geometry items (distance, angle) and rubber-band preview ──────────
        // Populated during rendering so drag-start can reuse it without a
        // second hit-test against a stale pointer position.
        // Defacing shapes (plan-57) go on top; their handles win a press.
        let deface_hit = plane_transform.and_then(|transform| {
            super::deface::draw_overlay(&painter, ui, rect, viewer, plane, transform)
        });
        if let Some(transform) = plane_transform {
            let hover_endpoint =
                cells::draw_geometry_overlay(&painter, ui, rect, viewer, plane, transform);
            // Edit mode owns the left button: no endpoint grabs, and neither
            // do the defacing handles.
            if !viewer.reg_edit_active() && deface_hit.is_none() {
                input::handle_geometry_drag_claim(ui, viewer, rect, hover_endpoint);
            }
        }

        // ── Input: drag ────────────────────────────────────────────────────────
        let response = ui.interact(rect, ui.scope_id().with(vp_idx), Sense::click_and_drag());

        // Maximize/restore button — added AFTER ui.interact so the button
        // is the topmost interactive widget at its rect and receives the click.
        cells::draw_maximize_button(ui, rect, plane, viewer);

        // Eye button — only on the Axial (native-plane) viewport.
        cells::draw_eye_button(ui, rect, vp_idx, viewer);

        // Hover detail for the corner label. Interacted after the viewport's
        // own click_and_drag response so it layers above without claiming the
        // drag — same ordering as the maximize button.
        ui.interact(
            label_rect,
            ui.scope_id().with(("plane_label", vp_idx)),
            Sense::hover(),
        )
        .on_hover_text(&title.detail);

        // ── Left-drag: registration edit, defacing handle, endpoint move OR pan
        let deface_owns = !viewer.reg_edit_active()
            && super::deface::handle_drag(
                ui,
                &response,
                viewer,
                rect,
                plane,
                plane_transform,
                deface_hit,
                &mut dirty,
            );
        if deface_owns {
            // The tool moved its shapes; nothing else takes the drag.
        } else if !input::handle_reg_edit_drag(
            ui,
            &response,
            viewer,
            rect,
            plane,
            geom,
            plane_transform,
            &mut dirty,
        ) {
            input::handle_left_drag(
                ui,
                &response,
                viewer,
                rect,
                plane,
                vol_dims,
                geom,
                plane_transform,
                &mut dirty,
            );
        }

        // ── Right-drag: windowing ──────────────────────────────────────────────
        input::handle_right_drag(&response, viewer, vp_idx, &mut dirty);
        cells::draw_window_readout(ui.ctx(), &painter, rect, vp_idx, viewer);

        // ── Right double-click: toggle the cursor value readout ────────────────
        input::handle_value_tooltip_toggle(&response, viewer);

        // ── Double-click: place point marker (only when no geometry tool active) ─
        input::handle_double_click_marker(
            &response,
            viewer,
            plane,
            vol_dims,
            geom,
            plane_transform,
        );

        // ── Single-click: advance active geometry tool ─────────────────────────
        input::handle_single_click_geometry(
            &response,
            viewer,
            plane,
            vol_dims,
            geom,
            plane_transform,
        );
    }

    (
        dirty,
        next_hover,
        next_hovered_vertex,
        cursor_in_any_viewport,
    )
}
