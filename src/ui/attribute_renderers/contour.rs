use dicom_core::Tag;
use egui::{Align2, Color32, FontId, Pos2, Sense, Stroke, Vec2};

use super::{AttributeRenderer, RenderContext};

// ---------------------------------------------------------------------------
// ContourData  (3006,0050)
// ---------------------------------------------------------------------------
// VR = DS, VM = 3n: a flat list  x1\y1\z1\x2\y2\z2\…  of one *planar* contour
// (a single ContourSequence item).  The adapted view projects the points onto
// the two patient axes with the largest extent and draws them as a closed
// outline plus one dot per vertex.  Hovering a dot shows its exact x/y/z (mm),
// mirroring the raw-mode contour dots in the MPR viewer.  Ctrl+scroll / pinch
// zooms about the pointer, dragging pans, double-click refits.  The outline
// uses the ROIDisplayColor of the enclosing ROI Contour item when present.

const TAG_CONTOUR_DATA: Tag = Tag(0x3006, 0x0050);
const TAG_ROI_DISPLAY_COLOR: Tag = Tag(0x3006, 0x002A);

/// Outline colour when no enclosing item defines a usable ROIDisplayColor.
const DEFAULT_LINE_COLOR: Color32 = Color32::from_rgb(90, 170, 250);

/// Axis labels indexed by patient-axis (0 = X, 1 = Y, 2 = Z).
const AXIS_LABELS: [&str; 3] = ["X", "Y", "Z"];

/// Dot radius (matches the MPR raw-vertex overlay).
const DOT_RADIUS: f32 = 2.5;
/// Squared screen-pixel radius for hover hit-testing (matches the MPR overlay).
const HIT_RADIUS_SQ: f32 = 8.0 * 8.0;

/// Zoom limits, relative to the fit-to-canvas scale.
const MIN_ZOOM: f32 = 0.25;
const MAX_ZOOM: f32 = 500.0;
/// Zoom factor applied per −/+ button press.
const ZOOM_STEP: f32 = 1.5;

/// Per-contour view transform on top of the fit-to-canvas mapping.
#[derive(Clone, Copy)]
struct ViewState {
    zoom: f32,
    /// Screen-pixel offset of the contour centre from the canvas centre.
    pan: Vec2,
}

impl Default for ViewState {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            pan: Vec2::ZERO,
        }
    }
}

impl ViewState {
    /// Zooms by `factor` (clamped to the limits), keeping the point at
    /// `anchor` — relative to the canvas centre — fixed on screen.
    fn zoom_about(&mut self, factor: f32, anchor: Vec2) {
        let new_zoom = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        let applied = new_zoom / self.zoom;
        self.pan = anchor - (anchor - self.pan) * applied;
        self.zoom = new_zoom;
    }
}

/// Parses an ROIDisplayColor value (`R\G\B`, IS, 0–255) leniently, clamping
/// each component like the RTSTRUCT loader does.
fn parse_display_color(value: &str) -> Option<Color32> {
    let vals: Vec<u8> = value
        .split('\\')
        .filter_map(|s| s.trim().parse::<i32>().ok())
        .map(|v| v.clamp(0, 255) as u8)
        .collect();
    (vals.len() >= 3).then(|| Color32::from_rgb(vals[0], vals[1], vals[2]))
}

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

    fn render(&self, ui: &mut egui::Ui, value: &str, _multiplicity: u32, ctx: &RenderContext) {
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

        let roi_color = ctx
            .enclosing_value(TAG_ROI_DISPLAY_COLOR)
            .and_then(parse_display_color);
        let line_color = roi_color.unwrap_or(DEFAULT_LINE_COLOR);

        // Header: point count, projection plane, the flat-axis midpoint, and
        // the ROI colour swatch when one was found.
        let flat_mid = (min[flat_axis] + max[flat_axis]) / 2.0;
        ui.horizontal(|ui| {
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
            if let Some(c) = roi_color {
                let (swatch, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                ui.painter().rect_filled(swatch, 2.0, c);
                ui.label(
                    egui::RichText::new(format!("ROI color {}\\{}\\{}", c.r(), c.g(), c.b()))
                        .small()
                        .color(Color32::GRAY),
                );
            }
        });
        ui.add_space(4.0);

        // Pan/zoom state persists across frames in egui memory, keyed by the
        // value so a different contour opens fitted.
        let view_id = ui.scope_id().with(("contour_data_view", value));
        let mut view: ViewState = ui.data(|d| d.get_temp(view_id)).unwrap_or_default();

        ui.horizontal(|ui| {
            if ui.small_button("−").on_hover_text("Zoom out").clicked() {
                view.zoom_about(1.0 / ZOOM_STEP, Vec2::ZERO);
            }
            if ui.small_button("+").on_hover_text("Zoom in").clicked() {
                view.zoom_about(ZOOM_STEP, Vec2::ZERO);
            }
            if ui
                .small_button("Fit")
                .on_hover_text("Reset zoom and pan")
                .clicked()
            {
                view = ViewState::default();
            }
            ui.label(
                egui::RichText::new("Ctrl+scroll / pinch: zoom · drag: pan · double-click: fit")
                    .small()
                    .color(Color32::GRAY),
            );
        });

        // Drawing area (scrolls/clips inside the dialog's ScrollArea).
        let size = Vec2::new(ui.available_width().max(220.0), 360.0);
        let (resp, painter) = ui.allocate_painter(size, Sense::click_and_drag());
        let rect = resp.rect;
        let center = rect.center();
        painter.rect_filled(rect, 2.0, Color32::from_black_alpha(24));

        // Ctrl+scroll arrives as `zoom_delta`, not as scroll, so the dialog's
        // ScrollArea keeps plain wheel scrolling.
        if let Some(pos) = resp.hover_pos() {
            let factor = ui.input(|i| i.zoom_delta());
            if factor != 1.0 {
                view.zoom_about(factor, pos - center);
            }
        }
        if resp.dragged() {
            view.pan += resp.drag_delta();
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        } else if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
        }
        if resp.double_clicked() {
            view = ViewState::default();
        }
        ui.data_mut(|d| d.insert_temp(view_id, view));

        // Aspect-preserving map from patient mm (hor/ver axes) to screen; at
        // zoom 1 / no pan the contour fits the canvas inset.
        let inner = rect.shrink(28.0);
        let rng_h = (range[hor] as f32).max(1e-3);
        let rng_v = (range[ver] as f32).max(1e-3);
        let scale = (inner.width() / rng_h).min(inner.height() / rng_v) * view.zoom;
        let c_h = ((min[hor] + max[hor]) / 2.0) as f32;
        let c_v = ((min[ver] + max[ver]) / 2.0) as f32;
        let origin = center + view.pan;
        // Increasing horizontal → right, increasing vertical → down (radiology
        // convention: e.g. patient Y grows downward on screen).
        let map = |p: &[f64; 3]| {
            Pos2::new(
                origin.x + (p[hor] as f32 - c_h) * scale,
                origin.y + (p[ver] as f32 - c_v) * scale,
            )
        };
        let screen: Vec<Pos2> = points.iter().map(map).collect();

        // Closed outline, then a dot per vertex.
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
            lbl.clone(),
            Color32::GRAY,
        );
        painter.text(
            Pos2::new(rect.right() - 6.0, rect.bottom() - 6.0),
            Align2::RIGHT_BOTTOM,
            format!("{:.0} %", view.zoom * 100.0),
            lbl,
            Color32::GRAY,
        );

        // Hover: nearest visible dot within HIT_RADIUS → highlight ring + x/y/z
        // tooltip (suppressed while panning).
        let mut hovered: Option<usize> = None;
        if let Some(pos) = resp.hover_pos().filter(|_| !resp.dragged()) {
            let mut best = HIT_RADIUS_SQ;
            for (i, sp) in screen.iter().enumerate() {
                let d2 = sp.distance_sq(pos);
                if d2 <= best && rect.contains(*sp) {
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
            // Overrides the pan hand set above: signals the tooltip below.
            ui.ctx().set_cursor_icon(egui::CursorIcon::Help);
            let p = points[i];
            resp.on_hover_ui_at_pointer(|ui| {
                ui.monospace(format!("x = {:>10.3} mm", p[0]));
                ui.monospace(format!("y = {:>10.3} mm", p[1]));
                ui.monospace(format!("z = {:>10.3} mm", p[2]));
            });
        }
    }
}
