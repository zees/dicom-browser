use dicom_core::Tag;
use egui::{Align2, Color32, FontId, Pos2, Sense, Stroke, Vec2};

use super::AttributeRenderer;

// ---------------------------------------------------------------------------
// ContourData  (3006,0050)
// ---------------------------------------------------------------------------
// VR = DS, VM = 3n: a flat list  x1\y1\z1\x2\y2\z2\…  of one *planar* contour
// (a single ContourSequence item).  The adapted view projects the points onto
// the two patient axes with the largest extent and draws them as a closed
// outline plus one dot per vertex.  Hovering a dot shows its exact x/y/z (mm),
// mirroring the raw-mode contour dots in the MPR viewer.

const TAG_CONTOUR_DATA: Tag = Tag(0x3006, 0x0050);

/// Axis labels indexed by patient-axis (0 = X, 1 = Y, 2 = Z).
const AXIS_LABELS: [&str; 3] = ["X", "Y", "Z"];

/// Dot radius (matches the MPR raw-vertex overlay).
const DOT_RADIUS: f32 = 2.5;
/// Squared screen-pixel radius for hover hit-testing (matches the MPR overlay).
const HIT_RADIUS_SQ: f32 = 8.0 * 8.0;

pub(super) struct ContourDataRenderer;

impl AttributeRenderer for ContourDataRenderer {
    fn name(&self) -> &str {
        "Contour Data"
    }
    fn priority(&self) -> u32 {
        30
    }
    fn matches(&self, tag: &Tag, keyword: &str, _vr: &str) -> bool {
        *tag == TAG_CONTOUR_DATA || keyword == "ContourData"
    }

    fn render(&self, ui: &mut egui::Ui, value: &str, _multiplicity: u32) {
        // Parse the flat float list into x/y/z triples.
        let flat: Vec<f64> = value
            .split('\\')
            .filter_map(|s| s.trim().parse::<f64>().ok())
            .collect();
        let points: Vec<[f64; 3]> = flat.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect();

        if points.len() < 2 {
            ui.label(
                egui::RichText::new(format!(
                    "Cannot parse contour data ({} coordinate value(s)).",
                    flat.len()
                ))
                .color(Color32::from_rgb(200, 60, 60)),
            );
            return;
        }

        // Per-axis min/max.
        let mut min = [f64::INFINITY; 3];
        let mut max = [f64::NEG_INFINITY; 3];
        for p in &points {
            for a in 0..3 {
                min[a] = min[a].min(p[a]);
                max[a] = max[a].max(p[a]);
            }
        }
        let range = [max[0] - min[0], max[1] - min[1], max[2] - min[2]];

        // Pick the two axes with the largest extent as the projection plane;
        // the remaining axis is the (near-constant) "flat" axis.  Assign the
        // lower axis index to the horizontal so the mapping stays intuitive
        // (X→horizontal for axial, X for coronal, Y for sagittal).
        let mut order = [0usize, 1, 2];
        order.sort_by(|&a, &b| range[b].partial_cmp(&range[a]).unwrap());
        let flat_axis = order[2];
        let (hor, ver) = if order[0] < order[1] {
            (order[0], order[1])
        } else {
            (order[1], order[0])
        };

        // Header: point count, projection plane, and the flat-axis midpoint.
        let flat_mid = (min[flat_axis] + max[flat_axis]) / 2.0;
        ui.label(
            egui::RichText::new(format!(
                "{} points · plane {}–{} · {} ≈ {:.1} mm",
                points.len(),
                AXIS_LABELS[hor],
                AXIS_LABELS[ver],
                AXIS_LABELS[flat_axis],
                flat_mid,
            ))
            .small()
            .color(Color32::GRAY),
        );
        ui.add_space(4.0);

        // Drawing area (scrolls/clips inside the dialog's ScrollArea).
        let size = Vec2::new(ui.available_width().max(220.0), 360.0);
        let (resp, painter) = ui.allocate_painter(size, Sense::hover());
        let rect = resp.rect;
        painter.rect_filled(rect, 2.0, Color32::from_black_alpha(24));

        // Aspect-preserving map from patient mm (hor/ver axes) to screen.
        let inner = rect.shrink(28.0);
        let rng_h = (range[hor] as f32).max(1e-3);
        let rng_v = (range[ver] as f32).max(1e-3);
        let scale = (inner.width() / rng_h).min(inner.height() / rng_v);
        let c_h = ((min[hor] + max[hor]) / 2.0) as f32;
        let c_v = ((min[ver] + max[ver]) / 2.0) as f32;
        let center = inner.center();
        // Increasing horizontal → right, increasing vertical → down (radiology
        // convention: e.g. patient Y grows downward on screen).
        let map = |p: &[f64; 3]| {
            Pos2::new(
                center.x + (p[hor] as f32 - c_h) * scale,
                center.y + (p[ver] as f32 - c_v) * scale,
            )
        };
        let screen: Vec<Pos2> = points.iter().map(map).collect();

        // Closed outline, then a dot per vertex.
        let line_color = Color32::from_rgb(90, 170, 250);
        painter.add(egui::Shape::closed_line(
            screen.clone(),
            Stroke::new(1.0, line_color.gamma_multiply(0.6)),
        ));
        for &sp in &screen {
            painter.circle_filled(sp, DOT_RADIUS, line_color);
        }

        // Axis direction labels along the top edge (arrows show screen direction).
        let lbl = FontId::monospace(11.0);
        painter.text(
            Pos2::new(rect.right() - 6.0, rect.top() + 6.0),
            Align2::RIGHT_TOP,
            format!("→ {}", AXIS_LABELS[hor]),
            lbl.clone(),
            Color32::GRAY,
        );
        painter.text(
            Pos2::new(rect.left() + 6.0, rect.bottom() - 6.0),
            Align2::LEFT_BOTTOM,
            format!("↓ {}", AXIS_LABELS[ver]),
            lbl,
            Color32::GRAY,
        );

        // Hover: nearest dot within HIT_RADIUS → highlight ring + x/y/z tooltip.
        let mut hovered: Option<usize> = None;
        if let Some(pos) = resp.hover_pos() {
            let mut best = HIT_RADIUS_SQ;
            for (i, sp) in screen.iter().enumerate() {
                let d2 = sp.distance_sq(pos);
                if d2 <= best {
                    best = d2;
                    hovered = Some(i);
                }
            }
        }

        if let Some(i) = hovered {
            painter.circle_stroke(
                screen[i],
                DOT_RADIUS + 2.0,
                Stroke::new(1.5, Color32::from_rgb(255, 210, 80)),
            );
            let p = points[i];
            resp.on_hover_ui_at_pointer(|ui| {
                ui.monospace(format!("x = {:>10.3} mm", p[0]));
                ui.monospace(format!("y = {:>10.3} mm", p[1]));
                ui.monospace(format!("z = {:>10.3} mm", p[2]));
            });
        }
    }
}
