use std::sync::Arc;

use egui::{Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2};

use crate::model::{RtMlcDefinition, RtPlan};

const TEXT_SECONDARY: Color32 = Color32::from_rgb(205, 205, 205);
const TAB_STROKE: Color32 = Color32::from_rgb(96, 96, 96);

// ── Dialog state ─────────────────────────────────────────────────────────────

pub struct MlcViewerDialog {
    pub plan: RtPlan,
    pub selected_beam: usize,
    pub selected_cp: usize,
    pub zoom: f32,
    pub open: bool,
}

impl MlcViewerDialog {
    pub fn new(plan: RtPlan) -> Self {
        Self {
            plan,
            selected_beam: 0,
            selected_cp: 0,
            zoom: 1.0,
            open: true,
        }
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        if !self.open {
            return;
        }
        let title = self.plan.label.clone();
        let mut open = self.open;
        egui::Window::new(title)
            .id(egui::Id::new("mlc_viewer_dialog"))
            .open(&mut open)
            .resizable(true)
            .default_size([520.0, 580.0])
            .show(ctx, |ui| {
                draw_mlc_view(ui, self);
            });
        self.open = open;
    }
}

// ── Standalone MLC view renderer ─────────────────────────────────────────────

pub fn draw_mlc_view(ui: &mut Ui, state: &mut MlcViewerDialog) {
    let rt_plan = &state.plan;

    // ── Beam selector ────────────────────────────────────────────────────────
    let beam_choices: Vec<(usize, String)> = rt_plan.beams.iter().enumerate()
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
        ui.label(RichText::new("No beams in RT Plan.").small().italics().color(TEXT_SECONDARY));
        return;
    }

    let selected = state.selected_beam.min(beam_choices.len().saturating_sub(1));
    let sel_label = beam_choices.get(selected).map(|(_, l)| l.clone()).unwrap_or_default();
    ui.horizontal(|ui| {
        egui::ComboBox::from_id_salt("mlc_dlg_beam_sel")
            .selected_text(sel_label)
            .show_ui(ui, |ui| {
                for (idx, label) in &beam_choices {
                    if ui.selectable_label(state.selected_beam == *idx, label).clicked() {
                        state.selected_beam = *idx;
                        state.selected_cp = 0;
                    }
                }
            });
    });
    ui.add_space(2.0);

    let Some(beam) = rt_plan.beams.get(state.selected_beam) else {
        ui.label(RichText::new("No beam selected.").small().italics().color(TEXT_SECONDARY));
        return;
    };

    let cp_count = beam.control_points.len();
    let cp_idx = state.selected_cp.min(cp_count.saturating_sub(1));
    let cp = &beam.control_points[cp_idx];

    // Jaws: current CP, fall back to first CP that has the data.
    let jaws_x = cp.jaws_x_mm
        .or_else(|| beam.control_points.iter().find_map(|c| c.jaws_x_mm));
    let jaws_y = cp.jaws_y_mm
        .or_else(|| beam.control_points.iter().find_map(|c| c.jaws_y_mm));

    // View extent driven by MLC boundaries and jaws.
    let mlc_max = beam.mlc.as_ref()
        .map(|m| m.leaf_boundaries_mm.iter().cloned().fold(0.0f32, |a, b| a.max(b.abs())))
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
    let view_extent = (base_extent / state.zoom.max(0.01)).max(5.0);

    // Collimator angle derived directly from the control point — no volume needed.
    let coll_deg = cp.collimator_angle_deg;
    let coll_rad = coll_deg.to_radians();
    let cos_c = coll_rad.cos();
    let sin_c = coll_rad.sin();

    let gantry_deg = cp.gantry_angle_deg;
    let support_deg = cp.patient_support_angle_deg;
    let mlc_def = beam.mlc.as_ref();
    let mlc_positions = cp.mlc_leaf_positions_mm.as_deref();

    let rect = ui.available_rect_before_wrap();
    let response = ui.allocate_rect(rect, Sense::click_and_drag());
    let painter = ui.painter_at(rect);

    if rect.width() < 4.0 || rect.height() < 4.0 {
        return;
    }

    let scale = rect.width().min(rect.height()) / (2.0 * view_extent);
    if scale <= 0.0 {
        return;
    }

    painter.rect_filled(rect, 0.0, Color32::from_gray(8));

    let hover_pos = ui.input(|i| i.pointer.hover_pos()).filter(|p| rect.contains(*p));

    let hovered_tooltip = paint_mlc_aperture(
        &painter, rect, hover_pos,
        jaws_x, jaws_y,
        mlc_def, mlc_positions,
        cos_c, sin_c, scale,
    );

    // ── Info overlay ─────────────────────────────────────────────────────────
    painter.text(
        rect.min + Vec2::new(6.0, 4.0),
        Align2::LEFT_TOP,
        format!(
            "CP {}/{} | G:{:.1}° C:{:.1}° T:{:.1}°",
            cp_idx + 1, cp_count, gantry_deg, coll_deg, support_deg
        ),
        FontId::monospace(10.0),
        Color32::from_gray(170),
    );

    // ── Hover tooltip ─────────────────────────────────────────────────────────
    if let Some((pos, text)) = hovered_tooltip {
        let galley = painter.layout_no_wrap(
            text,
            FontId::proportional(11.0),
            Color32::WHITE,
        );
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
            egui::Event::MouseWheel { delta, modifiers, .. } if modifiers.ctrl => {
                (c + delta.y, p)
            }
            egui::Event::MouseWheel { delta, modifiers, .. } if !modifiers.ctrl => {
                (c, p + delta.y)
            }
            _ => (c, p),
        })
    });
    if plain_delta != 0.0 && cp_count > 1 {
        let step = if plain_delta > 0.0 { -1i32 } else { 1i32 };
        let next = (state.selected_cp as i32 + step)
            .clamp(0, (cp_count as i32) - 1) as usize;
        state.selected_cp = next;
        ui.ctx().request_repaint();
    }
    if ctrl_delta != 0.0 {
        state.zoom = (state.zoom * (1.0 + ctrl_delta.signum() * 0.1)).clamp(0.1, 20.0);
        ui.ctx().request_repaint();
    }
}

// ── Shared aperture painting primitive ───────────────────────────────────────
// Draws jaws, MLC leaf gradient meshes, and isocenter crosshair.
// Returns a tooltip (screen position, text) when a leaf is hovered.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_mlc_aperture(
    painter: &egui::Painter,
    rect: egui::Rect,
    hover_pos: Option<egui::Pos2>,
    jaws_x: Option<[f32; 2]>,
    jaws_y: Option<[f32; 2]>,
    mlc_def: Option<&RtMlcDefinition>,
    mlc_positions: Option<&[f32]>,
    cos_c: f32,
    sin_c: f32,
    scale: f32,
) -> Option<(egui::Pos2, String)> {
    let cx = rect.center().x;
    let cy = rect.center().y;

    let to_screen = move |u_mm: f32, v_mm: f32| -> Pos2 {
        Pos2::new(cx + u_mm * scale, cy - v_mm * scale)
    };
    let to_screen_bld = move |u_bld: f32, v_bld: f32| -> Pos2 {
        to_screen(u_bld * cos_c - v_bld * sin_c, u_bld * sin_c + v_bld * cos_c)
    };
    let from_screen = move |pos: Pos2| -> (f32, f32) {
        ((pos.x - cx) / scale, -(pos.y - cy) / scale)
    };
    let hover_uv_bld = hover_pos.map(from_screen).map(|(hu, hv)| (
        hu * cos_c + hv * sin_c,
        -hu * sin_c + hv * cos_c,
    ));

    // ── Jaws ─────────────────────────────────────────────────────────────────
    if let (Some(jx), Some(jy)) = (jaws_x, jaws_y) {
        painter.add(egui::epaint::PathShape::closed_line(
            vec![
                to_screen_bld(jx[0], jy[0]),
                to_screen_bld(jx[1], jy[0]),
                to_screen_bld(jx[1], jy[1]),
                to_screen_bld(jx[0], jy[1]),
            ],
            Stroke::new(2.0, Color32::from_rgb(255, 200, 80)),
        ));
    }

    // ── MLC leaves ────────────────────────────────────────────────────────────
    let mut hovered_tooltip: Option<(Pos2, String)> = None;

    if let (Some(mlc), Some(positions)) = (mlc_def, mlc_positions) {
        let pairs   = (positions.len() / 2).min(mlc.leaf_boundaries_mm.len().saturating_sub(1));
        let is_mlcy = mlc.device_type == "MLCY";

        let leaf_fill           = Color32::from_rgba_unmultiplied(20, 90, 20, 200);
        let leaf_fill_hovered   = Color32::from_rgba_unmultiplied(35, 135, 35, 230);
        let leaf_stroke_hovered = Stroke::new(1.5, Color32::from_rgb(120, 230, 120));
        let max_opening = (0..pairs)
            .filter(|&i| i + pairs < positions.len())
            .map(|i| positions[i + pairs] - positions[i])
            .fold(0.0_f32, f32::max)
            .max(0.0);
        let grad_len = (max_opening * 0.5).clamp(15.0, 80.0);

        for leaf_idx in 0..pairs {
            let bank_b_idx = leaf_idx + pairs;
            if bank_b_idx >= positions.len()
                || leaf_idx + 1 >= mlc.leaf_boundaries_mm.len()
            {
                break;
            }

            let b0    = mlc.leaf_boundaries_mm[leaf_idx];
            let b1    = mlc.leaf_boundaries_mm[leaf_idx + 1];
            let pos_a = positions[leaf_idx];
            let pos_b = positions[bank_b_idx];

            let hovered_a = hover_uv_bld
                .map(|(hu, hv)| {
                    if is_mlcy { hu >= b0 && hu <= b1 && hv <= pos_a }
                    else        { hv >= b0 && hv <= b1 && hu <= pos_a }
                })
                .unwrap_or(false);
            let hovered_b = hover_uv_bld
                .map(|(hu, hv)| {
                    if is_mlcy { hu >= b0 && hu <= b1 && hv >= pos_b }
                    else        { hv >= b0 && hv <= b1 && hu >= pos_b }
                })
                .unwrap_or(false);

            // Bank A: transparent at far end, opaque at aperture tip.
            {
                let fill = if hovered_a { leaf_fill_hovered } else { leaf_fill };
                let (ax0, ay0, ax1, ay1) = if is_mlcy { (b0, pos_a - grad_len, b1, pos_a) }
                                            else        { (pos_a - grad_len, b0, pos_a, b1) };
                let (c00, c10, c01, c11) = if is_mlcy {
                    (Color32::TRANSPARENT, Color32::TRANSPARENT, fill, fill)
                } else {
                    (Color32::TRANSPARENT, fill, Color32::TRANSPARENT, fill)
                };
                let mut m = egui::Mesh::default();
                m.colored_vertex(to_screen_bld(ax0, ay0), c00);
                m.colored_vertex(to_screen_bld(ax1, ay0), c10);
                m.colored_vertex(to_screen_bld(ax0, ay1), c01);
                m.colored_vertex(to_screen_bld(ax1, ay1), c11);
                m.indices.extend_from_slice(&[0, 1, 2, 1, 3, 2]);
                painter.add(egui::Shape::Mesh(Arc::new(m)));
                if hovered_a {
                    let (e0, e1) = if is_mlcy { ((b0, pos_a), (b1, pos_a)) }
                                   else        { ((pos_a, b0), (pos_a, b1)) };
                    painter.line_segment(
                        [to_screen_bld(e0.0, e0.1), to_screen_bld(e1.0, e1.1)],
                        leaf_stroke_hovered,
                    );
                }
            }

            // Bank B: opaque at aperture tip, transparent at far end.
            {
                let fill = if hovered_b { leaf_fill_hovered } else { leaf_fill };
                let (bx0, by0, bx1, by1) = if is_mlcy { (b0, pos_b, b1, pos_b + grad_len) }
                                             else        { (pos_b, b0, pos_b + grad_len, b1) };
                let (c00, c10, c01, c11) = if is_mlcy {
                    (fill, fill, Color32::TRANSPARENT, Color32::TRANSPARENT)
                } else {
                    (fill, Color32::TRANSPARENT, fill, Color32::TRANSPARENT)
                };
                let mut m = egui::Mesh::default();
                m.colored_vertex(to_screen_bld(bx0, by0), c00);
                m.colored_vertex(to_screen_bld(bx1, by0), c10);
                m.colored_vertex(to_screen_bld(bx0, by1), c01);
                m.colored_vertex(to_screen_bld(bx1, by1), c11);
                m.indices.extend_from_slice(&[0, 1, 2, 1, 3, 2]);
                painter.add(egui::Shape::Mesh(Arc::new(m)));
                if hovered_b {
                    let (e0, e1) = if is_mlcy { ((b0, pos_b), (b1, pos_b)) }
                                   else        { ((pos_b, b0), (pos_b, b1)) };
                    painter.line_segment(
                        [to_screen_bld(e0.0, e0.1), to_screen_bld(e1.0, e1.1)],
                        leaf_stroke_hovered,
                    );
                }
            }

            if hovered_a && hovered_tooltip.is_none() {
                if let Some(pos) = hover_pos {
                    hovered_tooltip = Some((
                        pos,
                        format!("Leaf {} Bank A: {:.1} mm", leaf_idx + 1, pos_a),
                    ));
                }
            } else if hovered_b && hovered_tooltip.is_none() {
                if let Some(pos) = hover_pos {
                    hovered_tooltip = Some((
                        pos,
                        format!("Leaf {} Bank B: {:.1} mm", leaf_idx + 1, pos_b),
                    ));
                }
            }
        }
    }

    // ── Isocenter crosshair ───────────────────────────────────────────────────
    {
        let iso_s  = to_screen(0.0, 0.0);
        let arm_px = rect.width().min(rect.height()) * 0.06;
        let gap_px = 7.0_f32;
        let ch     = Stroke::new(1.5, Color32::from_rgb(255, 220, 0));
        painter.line_segment(
            [Pos2::new(iso_s.x - arm_px, iso_s.y), Pos2::new(iso_s.x - gap_px, iso_s.y)],
            ch,
        );
        painter.line_segment(
            [Pos2::new(iso_s.x + gap_px, iso_s.y), Pos2::new(iso_s.x + arm_px, iso_s.y)],
            ch,
        );
        painter.line_segment(
            [Pos2::new(iso_s.x, iso_s.y - arm_px), Pos2::new(iso_s.x, iso_s.y - gap_px)],
            ch,
        );
        painter.line_segment(
            [Pos2::new(iso_s.x, iso_s.y + gap_px), Pos2::new(iso_s.x, iso_s.y + arm_px)],
            ch,
        );
    }

    hovered_tooltip
}
