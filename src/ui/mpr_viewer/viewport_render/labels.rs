use egui::{Color32, Painter, Pos2, Rect, RichText, Stroke, Vec2};

use super::super::geometry;
use super::super::types::{MaximizedQuadrant, Plane};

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
pub(super) fn orientation_labels_for_plane(plane: Plane, iop: [f32; 6]) -> [&'static str; 4] {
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
pub(super) fn draw_dashed_line(painter: &Painter, a: Pos2, b: Pos2, stroke: Stroke) {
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
pub(super) fn render_viewport_maximize_button(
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
