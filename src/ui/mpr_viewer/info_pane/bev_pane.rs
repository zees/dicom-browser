use egui::{Color32, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2};

use super::super::MprViewer;
use super::super::types::PaneDirtyFlags;
use super::{TAB_STROKE, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY};

pub(super) fn show_bev_meta_controls(viewer: &mut MprViewer, ui: &mut Ui) {
    let Some(rt_plan) = viewer.rt_plan.as_ref() else {
        ui.label(
            RichText::new("No RT Plan attached.")
                .small()
                .italics()
                .color(TEXT_SECONDARY),
        );
        return;
    };

    ui.horizontal(|ui| {
        ui.label(RichText::new("Plan").small().color(TEXT_SECONDARY));
        // Horizontal layouts default to `Extend`; a long plan label would widen
        // the sidebar region and mis-size everything laid out below it.
        ui.add(
            egui::Label::new(RichText::new(&rt_plan.label).small().color(TEXT_PRIMARY)).truncate(),
        )
        .on_hover_text(&rt_plan.label);
    });
    ui.add_space(2.0);

    let beam_choices: Vec<(usize, String)> = rt_plan
        .beams
        .iter()
        .enumerate()
        .map(|(idx, beam)| {
            let label = if beam.name.is_empty() {
                format!("Beam {}", beam.number)
            } else {
                format!("{} ({})", beam.name, beam.number)
            };
            (idx, label)
        })
        .collect();

    if beam_choices.is_empty() {
        ui.label(RichText::new("No beams in plan.").small().color(TEXT_MUTED));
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
    egui::ComboBox::from_id_salt("bev_beam_sel")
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

    let Some(beam) = viewer.active_beam() else {
        return;
    };
    let cp_idx = viewer
        .bev_state
        .active_control_point
        .min(beam.control_points.len().saturating_sub(1));
    let cp = &beam.control_points[cp_idx];

    ui.add_space(4.0);
    egui::Grid::new("bev_meta_grid")
        .num_columns(2)
        .spacing([6.0, 2.0])
        .show(ui, |ui| {
            ui.label(RichText::new("CP").small().color(TEXT_SECONDARY));
            ui.label(
                RichText::new(format!("{}/{}", cp_idx + 1, beam.control_points.len()))
                    .small()
                    .color(TEXT_PRIMARY),
            );
            ui.end_row();
            ui.label(RichText::new("Gantry").small().color(TEXT_SECONDARY));
            ui.label(
                RichText::new(format!("{:.1}°", cp.gantry_angle_deg))
                    .small()
                    .color(TEXT_PRIMARY),
            );
            ui.end_row();
            ui.label(RichText::new("Collimator").small().color(TEXT_SECONDARY));
            ui.label(
                RichText::new(format!("{:.1}°", cp.collimator_angle_deg))
                    .small()
                    .color(TEXT_PRIMARY),
            );
            ui.end_row();
            ui.label(RichText::new("Table").small().color(TEXT_SECONDARY));
            ui.label(
                RichText::new(format!("{:.1}°", cp.patient_support_angle_deg))
                    .small()
                    .color(TEXT_PRIMARY),
            );
            ui.end_row();
            ui.label(RichText::new("Zoom").small().color(TEXT_SECONDARY));
            ui.label(
                RichText::new(format!("{:.2}x", viewer.bev_state.zoom))
                    .small()
                    .color(TEXT_PRIMARY),
            );
            ui.end_row();
        });
}

pub(super) fn render_bev_dummy(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    _vol_dims: Option<(usize, usize, usize)>,
    _spacing: (f32, f32, f32),
    _dirty: &mut PaneDirtyFlags,
) {
    if viewer.volume.is_none() {
        ui.label(
            RichText::new("No image volume available for BEV rendering.")
                .small()
                .italics()
                .color(TEXT_SECONDARY),
        );
        return;
    }
    let Some(beam) = viewer.active_beam().cloned() else {
        ui.label(
            RichText::new("No beam selected.")
                .small()
                .italics()
                .color(TEXT_SECONDARY),
        );
        return;
    };
    let cp_index = viewer
        .bev_state
        .active_control_point
        .min(beam.control_points.len().saturating_sub(1));
    let cp = beam.control_points[cp_index].clone();

    // Square, so it must fit the *shorter* pane axis: the 4th quadrant is wide
    // and short, and sizing off the width alone ran the image off the bottom.
    let avail = ui.available_size();
    let bev_side = avail.x.min(avail.y).clamp(64.0, 420.0);
    viewer.ensure_bev_texture(ui.ctx(), bev_side.round() as usize);
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(bev_side), Sense::click_and_drag());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0.0, Color32::BLACK);
    painter.rect_stroke(
        rect,
        0.0,
        Stroke::new(1.0, TAB_STROKE),
        egui::StrokeKind::Outside,
    );

    if let Some(tex) = &viewer.bev_state.tex {
        painter.image(
            tex.id(),
            rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
    } else {
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "Rendering BEV…",
            egui::FontId::proportional(14.0),
            TEXT_SECONDARY,
        );
    }

    draw_bev_overlay(
        &painter,
        rect,
        &beam,
        &cp,
        viewer.bev_state.extent_mm.max(1.0),
    );

    if response.dragged_by(egui::PointerButton::Secondary) {
        let delta = ui.input(|i| i.pointer.delta());
        viewer.adjust_bev_windowing(delta.x, delta.y);
        ui.ctx().request_repaint();
    }

    let (ctrl_scroll_delta, plain_scroll_delta) = ui.input(|i| {
        if !response.hovered() {
            return (0.0, 0.0);
        }
        i.events
            .iter()
            .fold((0.0, 0.0), |(ctrl_sum, plain_sum), event| match event {
                egui::Event::MouseWheel {
                    delta, modifiers, ..
                } if modifiers.ctrl => (ctrl_sum + delta.y, plain_sum),
                egui::Event::MouseWheel {
                    delta, modifiers, ..
                } if !modifiers.ctrl => (ctrl_sum, plain_sum + delta.y),
                _ => (ctrl_sum, plain_sum),
            })
    });
    if ctrl_scroll_delta != 0.0 {
        viewer.zoom_bev(ctrl_scroll_delta.signum());
        ui.ctx().request_repaint();
    } else if plain_scroll_delta != 0.0 && beam.control_points.len() > 1 {
        let step = if plain_scroll_delta > 0.0 { -1 } else { 1 };
        viewer.step_bev_control_point(step);
        ui.ctx().request_repaint();
    }
}

pub(super) fn draw_bev_overlay(
    painter: &egui::Painter,
    rect: Rect,
    beam: &crate::model::RtPlanBeam,
    cp: &crate::model::RtControlPoint,
    extent_mm: f32,
) {
    let to_screen = |u_mm: f32, v_mm: f32| -> Pos2 {
        let x = rect.left() + ((u_mm / extent_mm) + 1.0) * 0.5 * rect.width();
        let y = rect.top() + (1.0 - ((v_mm / extent_mm) + 1.0) * 0.5) * rect.height();
        Pos2::new(x, y)
    };

    let center = to_screen(0.0, 0.0);
    painter.line_segment(
        [
            Pos2::new(center.x - 6.0, center.y),
            Pos2::new(center.x + 6.0, center.y),
        ],
        Stroke::new(1.0, Color32::from_rgb(255, 220, 0)),
    );
    painter.line_segment(
        [
            Pos2::new(center.x, center.y - 6.0),
            Pos2::new(center.x, center.y + 6.0),
        ],
        Stroke::new(1.0, Color32::from_rgb(255, 220, 0)),
    );

    if let (Some(jx), Some(jy)) = (cp.jaws_x_mm, cp.jaws_y_mm) {
        let jaw_rect = Rect::from_min_max(to_screen(jx[0], jy[1]), to_screen(jx[1], jy[0]));
        painter.rect_stroke(
            jaw_rect,
            0.0,
            Stroke::new(1.5, Color32::from_rgb(255, 200, 80)),
            egui::StrokeKind::Outside,
        );
    }

    let Some(mlc) = &beam.mlc else {
        return;
    };
    let Some(positions) = &cp.mlc_leaf_positions_mm else {
        return;
    };

    let pairs = (positions.len() / 2).min(mlc.leaf_boundaries_mm.len().saturating_sub(1));
    if pairs == 0 {
        return;
    }

    let jaw_x = cp.jaws_x_mm.unwrap_or([-extent_mm, extent_mm]);
    let jaw_y = cp.jaws_y_mm.unwrap_or([-extent_mm, extent_mm]);
    let fill = Color32::from_rgba_unmultiplied(180, 140, 0, 32);
    let stroke = Stroke::new(1.0, Color32::from_rgb(180, 140, 0));

    for leaf_idx in 0..pairs {
        let bank_b = leaf_idx + pairs;
        if bank_b >= positions.len() || leaf_idx + 1 >= mlc.leaf_boundaries_mm.len() {
            break;
        }

        let boundary0 = mlc.leaf_boundaries_mm[leaf_idx];
        let boundary1 = mlc.leaf_boundaries_mm[leaf_idx + 1];
        let pos0 = positions[leaf_idx];
        let pos1 = positions[bank_b];
        let low = pos0.min(pos1);
        let high = pos0.max(pos1);

        if mlc.device_type == "MLCY" {
            let x0 = boundary0.max(jaw_x[0]);
            let x1 = boundary1.min(jaw_x[1]);
            let y0 = low.max(jaw_y[0]);
            let y1 = high.min(jaw_y[1]);
            if x0 >= x1 || y0 >= y1 {
                continue;
            }
            let open_rect = Rect::from_min_max(to_screen(x0, y1), to_screen(x1, y0));
            painter.rect_filled(open_rect, 0.0, fill);
            painter.rect_stroke(open_rect, 0.0, stroke, egui::StrokeKind::Outside);
        } else {
            let x0 = low.max(jaw_x[0]);
            let x1 = high.min(jaw_x[1]);
            let y0 = boundary0.max(jaw_y[0]);
            let y1 = boundary1.min(jaw_y[1]);
            if x0 >= x1 || y0 >= y1 {
                continue;
            }
            let open_rect = Rect::from_min_max(to_screen(x0, y1), to_screen(x1, y0));
            painter.rect_filled(open_rect, 0.0, fill);
            painter.rect_stroke(open_rect, 0.0, stroke, egui::StrokeKind::Outside);
        }
    }
}
