use egui::Rect;

use super::super::geometry;
use super::super::slice_extraction::{dose_sample_trilinear, fit_scale_phys, plane_phys_size};
use super::super::types::{
    AnglePhase, DistancePhase, GeometryItem, GeometryTool, MarkerKind, PaneDirtyFlags, Plane,
    PointMarker,
};
use super::super::MprViewer;
use super::ViewportTransform;

// ---------------------------------------------------------------------------
// Interaction-handling helpers for a single viewport cell.
// ---------------------------------------------------------------------------

/// Scroll-wheel slice navigation (skipped when Ctrl is held, which is
/// reserved for zoom).
pub(super) fn handle_slice_scroll(
    ui: &egui::Ui,
    viewer: &mut MprViewer,
    rect: Rect,
    plane: Plane,
    vol_dims: Option<(usize, usize, usize)>,
    dirty: &mut PaneDirtyFlags,
) {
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
}

/// Shows the grab-in-progress cursor while an endpoint drag is active, and —
/// at button-press time — claims `hover_endpoint` (computed by
/// `cells::draw_geometry_overlay` during this same frame) as the active drag
/// target before any further cursor movement can stale the hit.
pub(super) fn handle_geometry_drag_claim(
    ui: &egui::Ui,
    viewer: &mut MprViewer,
    rect: Rect,
    hover_endpoint: Option<(usize, usize)>,
) {
    // Show grab-in-progress cursor while dragging an endpoint.
    if viewer.geometry_drag.is_some() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    }

    // Claim the drag target at button-press time using the hover state
    // computed above — before any cursor movement can stale the hit.
    if matches!(viewer.active_geometry_tool, GeometryTool::None) && viewer.geometry_drag.is_none()
    {
        let pressed_here = ui.input(|i| {
            i.pointer.primary_pressed()
                && i.pointer.press_origin().is_some_and(|p| rect.contains(p))
        });
        if pressed_here
            && let Some(ep) = hover_endpoint
        {
            viewer.geometry_drag = Some(ep);
        }
    }
}

/// Left-drag: either moves a grabbed geometry endpoint in-place, or pans the
/// in-plane image (which also nudges the other two viewports' slice index).
#[allow(clippy::too_many_arguments)]
pub(super) fn handle_left_drag(
    ui: &egui::Ui,
    response: &egui::Response,
    viewer: &mut MprViewer,
    rect: Rect,
    plane: Plane,
    vol_dims: Option<(usize, usize, usize)>,
    spacing: (f32, f32, f32),
    transform: Option<ViewportTransform>,
    dirty: &mut PaneDirtyFlags,
) {
    if response.dragged_by(egui::PointerButton::Primary) {
        if let Some((item_idx, ep_idx)) = viewer.geometry_drag {
            // ── Endpoint drag: update geometry item in-place ───────────────
            if let (Some(pos), Some(t)) = (response.interact_pointer_pos(), transform) {
                let u_mm = (pos.x - t.origin.x) / t.scale;
                let v_mm_raw = (pos.y - t.origin.y) / t.scale;
                let v_mm = if t.v_flip {
                    t.phys_h - v_mm_raw
                } else {
                    v_mm_raw
                };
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
}

/// Right-drag: adjusts window center/width (all viewports, since the
/// underlying volume is shared).
pub(super) fn handle_right_drag(
    response: &egui::Response,
    viewer: &mut MprViewer,
    dirty: &mut PaneDirtyFlags,
) {
    if response.dragged_by(egui::PointerButton::Secondary) {
        let delta = response.drag_delta();
        viewer.window_width = (viewer.window_width + delta.x as f64 * 2.0).max(1.0);
        viewer.window_center -= delta.y as f64 * 2.0;
        dirty.mark_all();
        viewer.invalidate_bev();
    }
}

/// Double-click: places a point marker at the clicked voxel (only when no
/// geometry tool is active — double-click during a geometry tool is a no-op
/// here, single-click drives tool placement instead).
pub(super) fn handle_double_click_marker(
    response: &egui::Response,
    viewer: &mut MprViewer,
    plane: Plane,
    vol_dims: Option<(usize, usize, usize)>,
    spacing: (f32, f32, f32),
    transform: Option<ViewportTransform>,
) {
    if response.double_clicked()
        && matches!(viewer.active_geometry_tool, GeometryTool::None)
        && let (Some(pos), Some((nz, ny, nx))) = (response.interact_pointer_pos(), vol_dims)
    {
        let (dz, dy, dx) = spacing;
        if dx > 0.0
            && dy > 0.0
            && dz > 0.0
            && let Some(t) = transform
        {
            let u_mm = (pos.x - t.origin.x) / t.scale;
            let v_mm_raw = (pos.y - t.origin.y) / t.scale;
            let v_mm = if t.v_flip {
                t.phys_h - v_mm_raw
            } else {
                v_mm_raw
            };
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
}

/// Single-click: advances the active geometry tool's multi-click placement
/// state machine (distance: 2 clicks, angle: 3 clicks), pushing a completed
/// `GeometryItem` once the last point is placed.
pub(super) fn handle_single_click_geometry(
    response: &egui::Response,
    viewer: &mut MprViewer,
    plane: Plane,
    vol_dims: Option<(usize, usize, usize)>,
    spacing: (f32, f32, f32),
    transform: Option<ViewportTransform>,
) {
    if response.clicked()
        && !response.double_clicked()
        && !matches!(viewer.active_geometry_tool, GeometryTool::None)
        && let (Some(pos), Some((_, ny, nx))) = (response.interact_pointer_pos(), vol_dims)
    {
        let (dz, dy, dx) = spacing;
        if dx > 0.0
            && dy > 0.0
            && dz > 0.0
            && let Some(t) = transform
        {
            let u_mm = (pos.x - t.origin.x) / t.scale;
            let v_mm_raw = (pos.y - t.origin.y) / t.scale;
            let v_mm = if t.v_flip {
                t.phys_h - v_mm_raw
            } else {
                v_mm_raw
            };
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
