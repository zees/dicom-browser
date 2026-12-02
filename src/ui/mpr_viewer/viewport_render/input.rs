use egui::Rect;

use crate::model::VolumeGeometry;

use super::super::MprViewer;
use super::super::geometry;
use super::super::slice_extraction::{fit_scale_phys, plane_phys_size};
use super::super::types::{
    AnglePhase, DistancePhase, GeometryItem, GeometryTool, MarkerKind, PaneDirtyFlags, Plane,
    PointMarker, RegEditGesture, next_point_label,
};
use super::ViewportTransform;

// ---------------------------------------------------------------------------
// Interaction-handling helpers for a single viewport cell.
// ---------------------------------------------------------------------------

/// Scroll-wheel slice navigation (skipped when Ctrl is held, which is
/// reserved for zoom).
///
/// Reads the raw `MouseWheel` events rather than `smooth_scroll_delta`: egui
/// spreads one wheel notch over several frames of smoothed delta, so stepping
/// once per non-zero frame would skip several slices per notch.
pub(super) fn handle_slice_scroll(
    ui: &egui::Ui,
    viewer: &mut MprViewer,
    rect: Rect,
    plane: Plane,
    vol_dims: Option<(usize, usize, usize)>,
    dirty: &mut PaneDirtyFlags,
) {
    let scroll: f32 = ui.input(|i| {
        i.events
            .iter()
            .filter_map(|e| match e {
                egui::Event::MouseWheel {
                    delta, modifiers, ..
                } if !modifiers.ctrl => Some(delta.y),
                _ => None,
            })
            .sum()
    });
    if ui.rect_contains_pointer(rect) && scroll != 0.0 {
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
    if matches!(viewer.active_geometry_tool, GeometryTool::None) && viewer.geometry_drag.is_none() {
        let pressed_here = ui.input(|i| {
            i.pointer.primary_pressed()
                && i.pointer.press_origin().is_some_and(|p| rect.contains(p))
        });
        if pressed_here && let Some(ep) = hover_endpoint {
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
    geom: &VolumeGeometry,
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
                let (dy, dx) = (geom.row_mm(), geom.col_mm());
                let (phys_w, phys_h) = plane_phys_size(plane, ny, nx, geom);
                let scale = fit_scale_phys(phys_w, phys_h, rect) * viewer.zoom;
                // Vertical drag on a reformat moves the cursor by mm along the
                // normal, converted through the (possibly non-uniform) axis.
                let drag_z = |z: f32| {
                    geom.mm_to_slot(geom.slot_to_mm(z) + delta.y / scale)
                        .clamp(0.0, nz.saturating_sub(1) as f32)
                };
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
                            viewer.cursor.z = drag_z(viewer.cursor.z);
                            dirty.sagittal = true;
                            dirty.axial = true;
                        }
                        Plane::Sagittal => {
                            viewer.cursor.y = (viewer.cursor.y - delta.x / (dy * scale))
                                .clamp(0.0, ny.saturating_sub(1) as f32);
                            viewer.cursor.z = drag_z(viewer.cursor.z);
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

/// Radius of the registration edit guide circle around the viewport centre:
/// an edit-mode drag that starts inside it shifts the secondary image set,
/// one that starts outside rotates it.
pub(super) fn reg_edit_radius(rect: Rect) -> f32 {
    0.3 * rect.width().min(rect.height())
}

/// Patient-space directions (LPS, unit length) of screen +x and screen +y
/// (down) in a viewport, read off the primary volume's axes the way the
/// slice is laid out: coronal and sagittal draw increasing Z upwards.
fn screen_axes_patient(plane: Plane, iop: [f32; 6]) -> ([f32; 3], [f32; 3]) {
    let col = [iop[0], iop[1], iop[2]];
    let row = [iop[3], iop[4], iop[5]];
    let down_z = geometry::scale3(geometry::cross3(col, row), -1.0);
    match plane {
        Plane::Axial => (col, row),
        Plane::Coronal => (col, down_z),
        Plane::Sagittal => (row, down_z),
    }
}

/// Registration edit mode: left-drag moves the secondary image set while the
/// primary stays fixed. A drag starting inside the guide circle
/// ([`reg_edit_radius`]) shifts it along with the pointer; one starting
/// outside rotates it about the axis perpendicular to the viewport through
/// the crosshair, following the pointer's angle around the centre (in the
/// transversal viewport that is the superior–inferior axis).
///
/// Returns `true` when edit mode owns the left button, so the caller skips
/// the ordinary pan.
#[allow(clippy::too_many_arguments)]
pub(super) fn handle_reg_edit_drag(
    ui: &egui::Ui,
    response: &egui::Response,
    viewer: &mut MprViewer,
    rect: Rect,
    plane: Plane,
    geom: &VolumeGeometry,
    transform: Option<ViewportTransform>,
    dirty: &mut PaneDirtyFlags,
) -> bool {
    if !viewer.reg_edit_active() {
        viewer.reg.edit_drag = None;
        return false;
    }
    let center = rect.center();
    let gesture_at = |p: egui::Pos2| {
        if (p - center).length() <= reg_edit_radius(rect) {
            RegEditGesture::Translate
        } else {
            RegEditGesture::Rotate
        }
    };

    if response.drag_started_by(egui::PointerButton::Primary) {
        viewer.reg.edit_drag = ui.input(|i| i.pointer.press_origin()).map(gesture_at);
    }
    if !ui.input(|i| i.pointer.primary_down()) {
        viewer.reg.edit_drag = None;
    }

    if response.hovered() || response.dragged_by(egui::PointerButton::Primary) {
        let gesture = viewer
            .reg
            .edit_drag
            .or_else(|| response.hover_pos().map(gesture_at));
        ui.ctx().set_cursor_icon(match gesture {
            Some(RegEditGesture::Rotate) if viewer.reg.edit_drag.is_some() => {
                egui::CursorIcon::Grabbing
            }
            Some(RegEditGesture::Rotate) => egui::CursorIcon::Grab,
            _ => egui::CursorIcon::Move,
        });
    }

    let (Some(gesture), Some(t), Some(pos)) = (
        viewer.reg.edit_drag,
        transform,
        response.interact_pointer_pos(),
    ) else {
        return true;
    };
    let delta = response.drag_delta();
    if !response.dragged_by(egui::PointerButton::Primary) || delta == egui::Vec2::ZERO {
        return true;
    }
    let (right, down) = screen_axes_patient(plane, viewer.iop_or_identity());
    let to64 = |v: [f32; 3]| v.map(f64::from);
    match gesture {
        RegEditGesture::Translate => {
            let shift = geometry::add3(
                geometry::scale3(right, delta.x / t.scale),
                geometry::scale3(down, delta.y / t.scale),
            );
            viewer.adjust_registration(|a| a.translate(to64(shift)));
        }
        RegEditGesture::Rotate => {
            // Signed angle the pointer swept around the centre this frame.
            // Screen y points down, so a positive angle turns +x towards +y,
            // which is the right-hand rotation about right × down.
            let a = (pos - delta) - center;
            let b = pos - center;
            let angle = (a.x * b.y - a.y * b.x).atan2(a.x * b.x + a.y * b.y);
            let Some(vol) = viewer.volume.as_ref() else {
                return true;
            };
            let c = viewer.cursor;
            let pivot =
                geom.voxel_to_patient(viewer.iop_or_identity(), vol.origin, [c.x, c.y, c.z]);
            let axis = geometry::cross3(right, down);
            viewer.adjust_registration(|a| {
                a.rotate_about(to64(axis), to64(pivot), f64::from(angle));
            });
        }
    }
    dirty.mark_all();
    true
}

/// Right-drag: adjusts window center/width (all viewports, since the
/// underlying volume is shared). With a registration overlay loaded, the
/// Overlay pane selects whether the primary or the secondary window is driven.
///
/// While the drag lasts, `viewer.window_readout` names this viewport so the
/// window values are drawn there (see [`super::cells::draw_window_readout`]).
pub(super) fn handle_right_drag(
    response: &egui::Response,
    viewer: &mut MprViewer,
    vp_idx: usize,
    dirty: &mut PaneDirtyFlags,
) {
    if response.dragged_by(egui::PointerButton::Secondary) {
        let delta = response.drag_delta();
        // Only once the pointer actually moves: a right click or the first
        // half of a right double-click is not windowing.
        if delta != egui::Vec2::ZERO || viewer.window_readout.is_some_and(|(i, _)| i == vp_idx) {
            viewer.window_readout = Some((vp_idx, response.ctx.input(|i| i.time)));
        }
        if viewer.reg.drag_secondary && viewer.reg.secondary.is_some() {
            viewer.reg.secondary_ww = (viewer.reg.secondary_ww + delta.x as f64 * 2.0).max(1.0);
            viewer.reg.secondary_wc -= delta.y as f64 * 2.0;
            dirty.mark_all();
        } else {
            viewer.window_width = (viewer.window_width + delta.x as f64 * 2.0).max(1.0);
            viewer.window_center -= delta.y as f64 * 2.0;
            dirty.mark_all();
            viewer.invalidate_bev();
        }
    }
}

/// What the volume holds under one screen position in a viewport.
///
/// The voxel is the one the position falls in, clamped to the volume bounds —
/// `inside` says whether the position was within them to begin with, so a
/// caller that must not read off the edge of the image (the cursor readout) can
/// reject it while one that has always accepted the clamp (marker placement)
/// keeps its behaviour.
pub(super) struct VoxelProbe {
    /// Voxel centre in DICOM patient LPS millimetres.
    pub(super) patient_mm: [f32; 3],
    /// Volume sample at that voxel (Hounsfield units for CT).
    pub(super) value: f32,
    /// The acquired colour of that voxel, for a colour volume (`value` is then
    /// its luminance).
    pub(super) rgb: Option<[u8; 3]>,
    /// Dose from the first visible dose overlay at the voxel centre, if one
    /// covers it.
    pub(super) dose_gy: Option<f32>,
    /// The position itself on the displayed plane (patient LPS mm): in-plane
    /// exactly under the pointer, through-plane on the displayed slice. Unlike
    /// `patient_mm` it is not snapped to the image grid, which is far coarser
    /// than a fine dose grid (2 mm CT slices over a 0.5 mm dose, say).
    pub(super) point_mm: [f32; 3],
    /// Dose at `point_mm` — what the dose wash shows under the pointer.
    pub(super) point_dose_gy: Option<f32>,
    /// `false` when the position lies outside the slice and the voxel was clamped.
    pub(super) inside: bool,
}

/// Sample the volume (and any visible dose overlay) at a screen position inside
/// a viewport. Returns `None` when there is no volume, no image transform, or
/// degenerate spacing.
pub(super) fn probe_at_screen_pos(
    viewer: &MprViewer,
    plane: Plane,
    pos: egui::Pos2,
    vol_dims: Option<(usize, usize, usize)>,
    geom: &VolumeGeometry,
    transform: Option<ViewportTransform>,
) -> Option<VoxelProbe> {
    let (nz, ny, nx) = vol_dims?;
    let t = transform?;
    let (dy, dx) = (geom.row_mm(), geom.col_mm());
    if dx <= 0.0 || dy <= 0.0 || nz == 0 {
        return None;
    }
    let volume = viewer.volume.as_ref()?;

    let u_mm = (pos.x - t.origin.x) / t.scale;
    let v_mm_raw = (pos.y - t.origin.y) / t.scale;
    let v_mm = if t.v_flip {
        t.phys_h - v_mm_raw
    } else {
        v_mm_raw
    };

    // `inside` tracks the unclamped index, so a position off the slice is
    // reported as such instead of silently snapping to the border voxel.
    let mut inside = true;
    let mut idx = |mm: f32, d: f32, n: usize| -> usize {
        let raw = (mm / d).round();
        if raw < 0.0 || raw > (n - 1) as f32 {
            inside = false;
        }
        raw.clamp(0.0, (n - 1) as f32) as usize
    };
    // Along the normal: the acquired slice whose band holds the position.
    let slot = |mm: f32| -> (usize, bool) {
        match geom.slot_containing(mm) {
            Some(z) => (z, true),
            None => (geom.nearest_slot(mm).0, false),
        }
    };
    let mut z_inside = true;
    let (xi, yi, zi) = match plane {
        Plane::Axial => (
            idx(u_mm, dx, nx),
            idx(v_mm, dy, ny),
            viewer.cursor.axial_index(),
        ),
        Plane::Coronal => {
            let (z, ok) = slot(v_mm);
            z_inside = ok;
            (idx(u_mm, dx, nx), viewer.cursor.coronal_index(), z)
        }
        Plane::Sagittal => {
            let (z, ok) = slot(v_mm);
            z_inside = ok;
            (viewer.cursor.sagittal_index(), idx(u_mm, dy, ny), z)
        }
    };
    inside &= z_inside;
    let value = volume.data[[zi, yi, xi]];

    // Patient LPS position of that voxel.
    let p_iop = viewer.iop_or_identity();
    let orig = volume.origin;
    let voxel_mm = geom.voxel_to_patient(p_iop, orig, [xi as f32, yi as f32, zi as f32]);

    // The unsnapped position: continuous voxel coordinates along the two
    // in-plane axes, the displayed slice (as the wash uses it) through-plane.
    let (fx, fy, fz) = match plane {
        Plane::Axial => (u_mm / dx, v_mm / dy, zi as f32),
        Plane::Coronal => (u_mm / dx, yi as f32, geom.mm_to_slot(v_mm)),
        Plane::Sagittal => (xi as f32, u_mm / dy, geom.mm_to_slot(v_mm)),
    };
    let point_mm = geom.voxel_to_patient(p_iop, orig, [fx, fy, fz]);

    let dose_gy = viewer.dose_at_patient(voxel_mm);
    let point_dose_gy = viewer.dose_at_patient(point_mm);

    Some(VoxelProbe {
        patient_mm: voxel_mm,
        value,
        rgb: volume.color_at(zi, yi, xi),
        dose_gy,
        point_mm,
        point_dose_gy,
        inside,
    })
}

/// Double-click: places a point marker at the clicked voxel (only when no
/// geometry tool is active — double-click during a geometry tool is a no-op
/// here, single-click drives tool placement instead).
pub(super) fn handle_double_click_marker(
    response: &egui::Response,
    viewer: &mut MprViewer,
    plane: Plane,
    vol_dims: Option<(usize, usize, usize)>,
    geom: &VolumeGeometry,
    transform: Option<ViewportTransform>,
) {
    if response.double_clicked()
        && matches!(viewer.active_geometry_tool, GeometryTool::None)
        && let Some(pos) = response.interact_pointer_pos()
        && let Some(probe) = probe_at_screen_pos(viewer, plane, pos, vol_dims, geom, transform)
    {
        let label = next_point_label(&viewer.markers);
        viewer.markers.push(PointMarker {
            x_mm: probe.patient_mm[0],
            y_mm: probe.patient_mm[1],
            z_mm: probe.patient_mm[2],
            hu: probe.value,
            dose_gy: probe.dose_gy,
            kind: MarkerKind::UserDefined { label },
        });
    }
}

/// Right-button double-click: toggles the cursor value readout for this viewer.
/// The persisted default in File→Settings is untouched — this is a per-viewer
/// override, the same gesture in reverse turns it back off.
pub(super) fn handle_value_tooltip_toggle(response: &egui::Response, viewer: &mut MprViewer) {
    if response.double_clicked_by(egui::PointerButton::Secondary) {
        viewer.show_value_tooltip = !viewer.show_value_tooltip;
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
    geom: &VolumeGeometry,
    transform: Option<ViewportTransform>,
) {
    if response.clicked()
        && !response.double_clicked()
        && !matches!(viewer.active_geometry_tool, GeometryTool::None)
        && let (Some(pos), Some((_, ny, nx))) = (response.interact_pointer_pos(), vol_dims)
    {
        let (dy, dx) = (geom.row_mm(), geom.col_mm());
        if dx > 0.0
            && dy > 0.0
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
                // The displayed acquired slice's own position.
                Plane::Axial => [
                    u_mm,
                    v_mm,
                    geom.slot_to_mm(viewer.cursor.axial_index() as f32),
                ],
                Plane::Coronal => [u_mm, viewer.cursor.y * dy, v_mm],
                Plane::Sagittal => [viewer.cursor.x * dx, u_mm, v_mm],
            };
            let _ = (nx, ny); // dims validated above via dx/dy checks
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
