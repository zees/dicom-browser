use std::sync::Arc;

use egui::{Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2};

use super::super::MprViewer;
use super::super::body_region;
use super::super::linac_room;
use super::super::orientation_figure::FigureBody;
use super::super::structure_cache;
use super::super::types::PaneDirtyFlags;
use super::{TAB_STROKE, TEXT_SECONDARY};

pub(super) fn show_mlc_beam_selector(viewer: &mut MprViewer, ui: &mut Ui) {
    let Some(rt_plan) = viewer.rt_plan.as_ref() else {
        return;
    };
    let beam_choices: Vec<(usize, String)> = rt_plan
        .beams
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let label = if b.name.is_empty() {
                format!("Beam {}", b.number)
            } else {
                format!("{} ({})", b.name, b.number)
            };
            (i, label)
        })
        .collect();
    if beam_choices.is_empty() {
        return;
    }
    let selected = viewer
        .bev_state
        .active_beam
        .min(beam_choices.len().saturating_sub(1));
    let sel_label = beam_choices
        .get(selected)
        .map(|(_, l)| l.clone())
        .unwrap_or_default();
    // Truncate: a long beam name would otherwise widen the box past the sidebar
    // and inflate `available_width()` for the widgets below it.
    egui::ComboBox::from_id_salt("mlc_beam_sel")
        .selected_text(sel_label)
        .width(ui.available_width())
        .truncate()
        .show_ui(ui, |ui| {
            for (idx, label) in &beam_choices {
                if ui
                    .selectable_label(viewer.bev_state.active_beam == *idx, label)
                    .clicked()
                {
                    viewer.set_active_beam(*idx);
                }
            }
        });

    // Only offered for a stacked MLC: on a conventional one there is a single
    // layer and the toggle would say nothing.
    if viewer
        .active_beam()
        .and_then(|b| b.mlc.as_ref())
        .is_some_and(|d| d.is_layered())
    {
        ui.checkbox(
            &mut viewer.bev_state.mlc_show_layers,
            RichText::new("Show both MLC layers").small(),
        )
        .on_hover_text(
            "Off, this pane draws only the effective aperture — the intersection \
             of the two layers, which is what is actually irradiated. On, each \
             layer's leaves are drawn as well, at the cost of hiding more anatomy.",
        );
    }
}

pub(super) fn render_mlc_view(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    _vol_dims: Option<(usize, usize, usize)>,
    _spacing: (f32, f32, f32),
    _dirty: &mut PaneDirtyFlags,
) {
    use super::super::bev;

    let Some(vol) = viewer.volume.as_ref().map(Arc::clone) else {
        ui.label(
            RichText::new("No image volume.")
                .small()
                .italics()
                .color(TEXT_SECONDARY),
        );
        return;
    };
    if viewer.rt_plan.is_none() {
        ui.label(
            RichText::new("No RT Plan.")
                .small()
                .italics()
                .color(TEXT_SECONDARY),
        );
        return;
    };

    let Some(beam) = viewer.active_beam().cloned() else {
        ui.label(
            RichText::new("No beam selected.")
                .small()
                .italics()
                .color(TEXT_SECONDARY),
        );
        return;
    };

    let iop = viewer.iop_or_identity();
    let cp_idx = viewer
        .bev_state
        .active_control_point
        .min(beam.control_points.len().saturating_sub(1));
    let cp = beam.control_points[cp_idx].clone();
    let iso_center = bev::beam_reference_isocenter(&beam, &vol, iop);
    let projection = bev::compute_bev_projection(&vol, iop, &cp, Some(iso_center), None);

    // Jaws: use current CP, fall back to first CP that has the data.
    let jaws_x = cp
        .jaws_x_mm
        .or_else(|| beam.control_points.iter().find_map(|c| c.jaws_x_mm));
    let jaws_y = cp
        .jaws_y_mm
        .or_else(|| beam.control_points.iter().find_map(|c| c.jaws_y_mm));

    // View extent driven by MLC boundaries and jaws — the union over the layers,
    // which may differ in height on a stacked MLC.
    let mlc_max = beam
        .mlc
        .as_ref()
        .and_then(|m| {
            m.layers
                .iter()
                .flat_map(|l| l.leaf_boundaries_mm.iter())
                .fold(None, |a: Option<f32>, &b| {
                    Some(a.map_or(b.abs(), |x| x.max(b.abs())))
                })
        })
        .unwrap_or(100.0);
    let jaw_max = [
        jaws_x.map(|j| j[0].abs().max(j[1].abs())),
        jaws_y.map(|j| j[0].abs().max(j[1].abs())),
    ]
    .iter()
    .flatten()
    .cloned()
    .fold(0.0f32, f32::max);
    let base_extent = mlc_max.max(jaw_max).max(50.0) * 1.15;
    let mlc_zoom = viewer.bev_state.mlc_view_zoom;
    let view_extent = (base_extent / mlc_zoom.max(0.01)).max(1.0);

    // iso_center_mm is in absolute patient LPS space.  Structure masks store
    // coordinates shifted by vol.origin (origin-relative), so we must subtract
    // vol.origin before sampling the occupancy lattice.
    let vol_origin = vol.origin;
    let iso = {
        let a = projection.iso_center_mm;
        [
            a[0] - vol_origin[0],
            a[1] - vol_origin[1],
            a[2] - vol_origin[2],
        ]
    };
    // Pre-collimation beam-frame axes: anatomy is sampled in this frame so
    // structures appear in their natural orientation.  The BLD field aperture
    // (leaves / jaws) is then drawn rotated by the collimator angle so the
    // 45° BLD rotation is visually obvious.
    let right_beam = projection.right_beam;
    let up_beam = projection.up_beam;
    let coll_deg = projection.collimator_angle_deg;
    let coll_rad = coll_deg.to_radians();
    let cos_c = coll_rad.cos();
    let sin_c = coll_rad.sin();

    // Snapshot beam/CP info for the overlay label.
    let cp_count = beam.control_points.len();
    let gantry_deg = cp.gantry_angle_deg;
    let support_deg = cp.patient_support_angle_deg;
    let mlc_def = beam.mlc.clone();
    let mlc_positions = cp.mlc_leaf_positions_mm.clone();
    // Leaves parked at the same position for the whole beam are clutter in this
    // overlay — they hide the anatomy behind them without saying anything about
    // the delivery — so only the moving ones are drawn. `None` (a static field,
    // or leaf data that cannot be compared) draws them all.
    let moving_leaves = beam.moving_leaves_per_layer();
    let hidden_leaves: usize = moving_leaves
        .iter()
        .map(|m| {
            m.as_ref()
                .map(|v| v.iter().filter(|moved| !**moved).count())
                .unwrap_or(0)
        })
        .sum();
    // Clutter is the constraint here — this pane's job is the aperture against
    // the anatomy — so a layered beam defaults to the effective aperture alone,
    // with the per-layer leaves available from the pane's controls.
    let layered = mlc_def.as_ref().is_some_and(|d| d.is_layered());
    let show_layers = !layered || viewer.bev_state.mlc_show_layers;
    let layer_shown: Vec<bool> = mlc_def
        .as_ref()
        .map(|d| vec![show_layers; d.layers.len()])
        .unwrap_or_default();

    // Allocate the full available content rect.
    let rect = ui.available_rect_before_wrap();
    let response = ui.allocate_rect(rect, Sense::click_and_drag());
    let painter = ui.painter_at(rect);

    if rect.width() < 4.0 || rect.height() < 4.0 {
        return;
    }

    // ── Beam-plane oblique MPR texture (background) ──────────────────────────
    // Render at max(w,h) with a proportionally larger extent so the image fills
    // the full rect rather than leaving dark strips beside a min-side square.
    // The painter is already clipped to rect, so the oversize square is trimmed.
    let min_side = rect.width().min(rect.height());
    let max_side = rect.width().max(rect.height());
    let tex_view_extent = view_extent * max_side / min_side;
    let side_px = max_side as usize;
    viewer.ensure_beam_plane_texture(ui.ctx(), side_px, tex_view_extent);

    painter.rect_filled(rect, 0.0, Color32::from_gray(8));
    if let Some(tex) = viewer.bev_state.beam_plane_tex.as_ref().map(|t| t.id()) {
        let tex_rect = egui::Rect::from_center_size(rect.center(), Vec2::splat(max_side));
        let uv = egui::Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        painter.image(tex, tex_rect, uv, Color32::WHITE);
    }

    let scale = rect.width().min(rect.height()) / (2.0 * view_extent);
    if scale <= 0.0 {
        return;
    }
    let cx = rect.center().x;
    let cy = rect.center().y;

    // Coordinate transforms: beam (u_mm, v_mm) ↔ screen pixels.
    let to_screen =
        move |u_mm: f32, v_mm: f32| -> Pos2 { Pos2::new(cx + u_mm * scale, cy - v_mm * scale) };
    let hover_pos = ui
        .input(|i| i.pointer.hover_pos())
        .filter(|p| rect.contains(*p));

    // ── Structure contours: beam-plane cross-section from voxel volume ───────
    // Sample the 3-D occupancy mask on a 2-D grid in the beam's isocenter
    // plane.  The masks are built in the background while the user works in
    // the MPR view, so they are ready by the time the MLC tab is opened.
    // Nothing is drawn for structures whose mask isn't ready yet.
    for (si, structure) in viewer.structures.iter().enumerate() {
        if !structure.visible {
            continue;
        }
        let Some(mesh) = viewer
            .structure_masks
            .as_ref()
            .and_then(|m| m.per_structure.get(si))
            .and_then(|o| o.as_ref())
        else {
            continue;
        };
        let _ = view_extent;
        for (a, b) in structure_cache::beam_plane_boundary_segments(mesh, iso, right_beam, up_beam)
        {
            painter.line_segment(
                [to_screen(a[0], a[1]), to_screen(b[0], b[1])],
                Stroke::new(1.5, structure.color),
            );
        }
    }

    let hovered_tooltip = crate::ui::mlc_view::paint_mlc_aperture(
        &painter,
        rect,
        hover_pos,
        jaws_x,
        jaws_y,
        &crate::ui::mlc_view::MlcDraw {
            def: mlc_def.as_ref(),
            positions: &mlc_positions,
            visible_leaves: &moving_leaves,
            layer_shown: &layer_shown,
            show_effective: true,
        },
        cos_c,
        sin_c,
        scale,
        crate::ui::mlc_view::LeafStyle::Gradient,
        0.0, // outline_leaf_len: unused by the gradient style
    );

    // ── Room's-eye linac model (bottom-right) ────────────────────────────────
    // The region is a guess from the plan's own words — nothing in the plan
    // relates the isocenter to a drawing of a body — and `None` means the words
    // did not say, which draws the placement the room had before plan-27.
    // Not the mannequin the other panes get: this view is drawn *from the
    // source*, so the machine is precisely what a patient-frame badge cannot
    // show, and the figure reshapes on every control point in a way that reads
    // as the patient moving rather than the gantry. The room view shows the two
    // angles in the overlay above — gantry and table — as a picture. It is
    // larger than the mannequin badge and needs a correspondingly larger pane.
    if viewer.orientation_marker.shows_figure()
        && rect.width() >= linac_room::MIN_PANE_SIDE
        && rect.height() >= linac_room::MIN_PANE_SIDE
    {
        let region = body_region::classify(&body_region::SiteEvidence::gather(
            viewer.rt_plan.as_ref(),
            &viewer.structures,
            viewer.series_description.as_deref(),
        ));
        linac_room::draw(
            &painter,
            linac_room::badge_rect(rect),
            &beam,
            gantry_deg,
            support_deg,
            region,
            FigureBody::for_patient(&viewer.patient),
        );
    }

    // ── Info overlay (top-left) ───────────────────────────────────────────────
    let mut overlay = format!(
        "CP {}/{} | G:{:.1}° C:{:.1}° T:{:.1}°",
        cp_idx + 1,
        cp_count,
        gantry_deg,
        coll_deg,
        support_deg
    );
    // The view is deliberately incomplete when leaves are dropped; say so, so a
    // missing leaf is never read as missing plan data.
    if hidden_leaves > 0 && show_layers {
        let word = if hidden_leaves == 1 { "leaf" } else { "leaves" };
        overlay.push_str(&format!(" | {hidden_leaves} static {word} hidden"));
    }
    // Same reason: a stacked MLC drawn as one outline must never be read as a
    // single-layer beam.
    if let Some(def) = mlc_def.as_ref().filter(|d| d.is_layered()) {
        overlay.push_str(&format!(
            " | {} · {}",
            def.layer_summary(),
            if show_layers {
                "both layers + effective"
            } else {
                "effective aperture"
            }
        ));
    }
    painter.text(
        rect.min + Vec2::new(6.0, 4.0),
        Align2::LEFT_TOP,
        overlay,
        FontId::monospace(10.0),
        Color32::from_gray(170),
    );

    // ── Hover tooltip ─────────────────────────────────────────────────────────
    if let Some((pos, text)) = hovered_tooltip {
        let galley = painter.layout_no_wrap(text, FontId::proportional(11.0), Color32::WHITE);
        let tl = Pos2::new(
            (pos.x + 14.0).min(rect.max.x - galley.size().x - 10.0),
            (pos.y - galley.size().y - 8.0).max(rect.min.y + 4.0),
        );
        let bg = Rect::from_min_size(tl, galley.size() + Vec2::splat(6.0));
        painter.rect_filled(bg, 3.0, Color32::from_rgba_unmultiplied(20, 20, 20, 220));
        painter.rect_stroke(
            bg,
            3.0,
            Stroke::new(0.5, Color32::from_gray(90)),
            egui::StrokeKind::Outside,
        );
        painter.galley(bg.min + Vec2::splat(3.0), galley, Color32::WHITE);
    }

    // ── Border ────────────────────────────────────────────────────────────────
    painter.rect_stroke(
        rect,
        0.0,
        Stroke::new(1.0, TAB_STROKE),
        egui::StrokeKind::Outside,
    );

    // ── Input: plain scroll = step control point, Ctrl+scroll = zoom ─────────
    let (ctrl_delta, plain_delta) = ui.input(|i| {
        if !response.hovered() {
            return (0.0f32, 0.0f32);
        }
        i.events.iter().fold((0.0, 0.0), |(c, p), e| match e {
            egui::Event::MouseWheel {
                delta, modifiers, ..
            } if modifiers.ctrl => (c + delta.y, p),
            egui::Event::MouseWheel {
                delta, modifiers, ..
            } if !modifiers.ctrl => (c, p + delta.y),
            _ => (c, p),
        })
    });
    if plain_delta != 0.0 && cp_count > 1 {
        let step = if plain_delta > 0.0 { -1 } else { 1 };
        viewer.step_bev_control_point(step);
        ui.ctx().request_repaint();
    }
    if ctrl_delta != 0.0 {
        viewer.bev_state.mlc_view_zoom =
            crate::ui::zoom::zoom_by_scroll(mlc_zoom, ctrl_delta.signum());
        viewer.bev_state.beam_plane_dirty = true;
        ui.ctx().request_repaint();
    }
}
