//! Viewer for a **radial** (spoke) image series.
//!
//! A radial series has no slice axis and no volume — its images are planes
//! rotated about a shared axis (see [`crate::model::radial_series`]). So this is
//! deliberately *not* an MPR viewer: there is one image pane, the out-of-plane
//! control is a rotation rather than a slice index, and no reformats are offered
//! because none exist. The spokes are read by sweeping through them, which is
//! how radial hip, shoulder and rotational cardiac studies are actually read, so
//! the sweep can also be animated.
//!
//! Anatomical edge letters are still honest here — each spoke carries its own
//! `ImageOrientationPatient` and the letters are computed per spoke. What is
//! *not* shown is a plane name: every spoke is oblique, so calling one
//! "Transversal" would be a lie. The angle and the axis dial say where you are
//! instead.

use std::time::{Duration, Instant};

use egui::{Color32, Pos2, Rect, RichText, Sense, Stroke, TextureHandle, TextureOptions, Vec2};

use crate::config::ImageInterpolation;
use crate::model::{RadialSeries, RawFrame, compute_auto_window, frame_to_color_image};
use crate::ui::mpr_viewer::PatientInfo;

/// Degrees of sweep per second when playing.
const PLAY_DEG_PER_SEC: f32 = 90.0;
const TEXT_PRIMARY: Color32 = Color32::from_rgb(240, 240, 240);
const TEXT_MUTED: Color32 = Color32::from_rgb(170, 170, 170);
const ACCENT: Color32 = Color32::from_rgb(120, 180, 255);

/// One image of the series, in spoke (rotation) order.
struct SpokeImage {
    frame: RawFrame,
    angle_deg: f32,
    iop: [f32; 6],
    /// InstanceNumber, for the readout — users navigate by it.
    instance_number: usize,
}

pub struct RadialViewer {
    spokes: Vec<SpokeImage>,
    axis: [f32; 3],
    axis_is_vertical: bool,
    step_deg: f32,
    span_deg: f32,

    pub patient: PatientInfo,
    pub series_description: Option<String>,

    current: usize,
    playing: bool,
    last_tick: Option<Instant>,

    pub window_center: f64,
    pub window_width: f64,
    zoom: f32,
    pan: Vec2,

    tex: Option<TextureHandle>,
    /// `(spoke, wc, ww)` the cached texture was built for.
    tex_key: Option<(usize, u64, u64)>,

    pub image_interpolation: ImageInterpolation,
}

impl RadialViewer {
    /// Build a viewer from a detected radial series and the decoded frames it
    /// was detected on. `instance_numbers` is parallel to `frames`.
    pub fn new(
        radial: &RadialSeries,
        frames: &[RawFrame],
        instance_numbers: &[usize],
        patient: PatientInfo,
    ) -> Self {
        let spokes: Vec<SpokeImage> = radial
            .spokes
            .iter()
            .filter_map(|s| {
                let frame = frames.get(s.frame_index)?;
                Some(SpokeImage {
                    iop: frame.image_orientation()?,
                    frame: frame.clone(),
                    angle_deg: s.angle_deg,
                    instance_number: instance_numbers
                        .get(s.frame_index)
                        .copied()
                        .unwrap_or(s.frame_index + 1),
                })
            })
            .collect();

        let (wc, ww) = spokes
            .first()
            .map(|s| compute_auto_window(&s.frame))
            .unwrap_or((0.0, 1.0));
        let settings = crate::config::AppSettings::load_or_default();

        Self {
            spokes,
            axis: radial.axis,
            axis_is_vertical: radial.axis_is_vertical,
            step_deg: radial.step_deg,
            span_deg: radial.span_deg,
            patient,
            series_description: None,
            current: 0,
            playing: false,
            last_tick: None,
            window_center: wc,
            window_width: ww,
            zoom: 1.0,
            pan: Vec2::ZERO,
            tex: None,
            tex_key: None,
            image_interpolation: settings.image_interpolation,
        }
    }

    pub fn len(&self) -> usize {
        self.spokes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.spokes.is_empty()
    }

    /// Human-readable summary of the geometry, for the tab tooltip and the
    /// series info line. Carries the axis, which is otherwise nowhere on screen.
    pub fn summary(&self) -> String {
        format!(
            "Radial series · {} spokes · {:.0}° apart · {:.0}° sweep · axis {}",
            self.len(),
            self.step_deg,
            self.span_deg + self.step_deg.min(self.span_deg),
            axis_description(self.axis)
        )
    }

    fn set_current(&mut self, idx: usize) {
        if self.spokes.is_empty() {
            return;
        }
        self.current = idx.min(self.spokes.len() - 1);
    }

    /// Step by `delta` spokes, wrapping — a sweep is a loop.
    fn advance(&mut self, delta: isize) {
        if self.spokes.is_empty() {
            return;
        }
        let n = self.spokes.len() as isize;
        self.current = (self.current as isize + delta).rem_euclid(n) as usize;
    }

    // -----------------------------------------------------------------------
    // Rendering
    // -----------------------------------------------------------------------

    pub fn show(&mut self, ui: &mut egui::Ui) {
        if self.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.label(
                    RichText::new("This radial series contains no displayable images.")
                        .italics()
                        .color(TEXT_MUTED),
                );
            });
            return;
        }

        self.tick_playback(ui.ctx());
        self.show_header(ui);
        self.show_toolbar(ui);
        ui.separator();
        self.show_image(ui);
    }

    /// Who and what is on screen. Not decoration — an image viewer that does not
    /// name its patient is a hazard, and the geometry line is how the reader
    /// knows this is a sweep and not a stack.
    fn show_header(&self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let who = match (self.patient.name.trim(), self.patient.id.trim()) {
                ("", "") => "Unknown patient".to_owned(),
                ("", id) => id.to_owned(),
                (name, "") => name.to_owned(),
                (name, id) => format!("{name} · {id}"),
            };
            ui.label(RichText::new(who).strong().color(TEXT_PRIMARY));
            if let Some(desc) = self.series_description.as_deref().filter(|d| !d.is_empty()) {
                ui.label(RichText::new(desc).color(TEXT_MUTED));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(RichText::new(self.summary()).small().color(TEXT_MUTED));
            });
        });
    }

    /// Advance the sweep while playing. Time-based rather than frame-based so
    /// the rotation runs at the same speed regardless of repaint rate.
    fn tick_playback(&mut self, ctx: &egui::Context) {
        if !self.playing {
            self.last_tick = None;
            return;
        }
        let per_spoke = seconds_per_spoke(self.step_deg);
        let now = Instant::now();
        // `get_or_insert` rather than `unwrap_or` is load-bearing: reading the
        // clock without also *starting* it left `last_tick` at `None` on every
        // repaint, so `elapsed` was always zero and the sweep never moved.
        let last = *self.last_tick.get_or_insert(now);
        let elapsed = now.duration_since(last).as_secs_f32();

        // Catch up whole steps if a repaint was slow, but never more than one
        // full turn — a backgrounded window should resume, not spin.
        let steps = (elapsed / per_spoke).floor().min(self.spokes.len() as f32);
        if steps >= 1.0 {
            self.advance(steps as isize);
            // Carry the remainder so the sweep does not drift slow.
            let leftover = Duration::from_secs_f32(elapsed - steps * per_spoke);
            self.last_tick = Some(now.checked_sub(leftover).unwrap_or(now));
        }
        ctx.request_repaint_after(Duration::from_secs_f32(per_spoke));
    }

    fn show_toolbar(&mut self, ui: &mut egui::Ui) {
        let n = self.spokes.len();
        let spoke = &self.spokes[self.current];
        let (angle, instance) = (spoke.angle_deg, spoke.instance_number);

        ui.horizontal(|ui| {
            let play_label = if self.playing { "⏸" } else { "▶" };
            if ui
                .button(RichText::new(play_label).size(16.0))
                .on_hover_text("Sweep through the spokes")
                .clicked()
            {
                self.playing = !self.playing;
                self.last_tick = None;
            }
            if ui.button("◀").on_hover_text("Previous spoke").clicked() {
                self.advance(-1);
            }
            if ui.button("▶|").on_hover_text("Next spoke").clicked() {
                self.advance(1);
            }

            ui.add_space(8.0);
            ui.label(
                RichText::new(format!("Spoke {} / {n}", self.current + 1))
                    .strong()
                    .color(TEXT_PRIMARY),
            );
            ui.label(
                RichText::new(format!("{angle:.0}°"))
                    .strong()
                    .color(ACCENT)
                    .monospace(),
            );
            ui.label(
                RichText::new(format!("· image {instance}"))
                    .small()
                    .color(TEXT_MUTED),
            );

            ui.add_space(12.0);
            let mut idx = self.current;
            let slider = ui.add(
                egui::Slider::new(&mut idx, 0..=n.saturating_sub(1))
                    .show_value(false)
                    .trailing_fill(true),
            );
            if slider.changed() {
                self.set_current(idx);
                self.playing = false;
            }
            slider.on_hover_text("Rotate through the sweep");
        });
    }

    fn show_image(&mut self, ui: &mut egui::Ui) {
        let rect = ui.available_rect_before_wrap();
        let response = ui.allocate_rect(rect, Sense::click_and_drag());

        // Scroll rotates — the same gesture that changes slice in the MPR
        // viewer, since rotation is this viewer's out-of-plane axis.
        // Raw wheel events, not `smooth_scroll_delta`: the smoothed delta
        // spreads one notch over several frames and would step several times.
        if response.hovered() {
            let scroll: f32 = ui.ctx().input(|i| {
                i.events
                    .iter()
                    .filter_map(|e| match e {
                        egui::Event::MouseWheel { delta, .. } => Some(delta.y),
                        _ => None,
                    })
                    .sum()
            });
            if scroll != 0.0 {
                self.advance(if scroll > 0.0 { 1 } else { -1 });
                self.playing = false;
            }
        }
        if response.dragged() {
            self.pan += response.drag_delta();
        }
        if response.double_clicked() {
            self.pan = Vec2::ZERO;
            self.zoom = 1.0;
        }

        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, Color32::BLACK);

        let tex = self.ensure_texture(ui.ctx());
        let Some(tex) = tex else { return };
        let size = tex.size_vec2();
        let fit = (rect.width() / size.x).min(rect.height() / size.y) * self.zoom;
        let draw = Rect::from_center_size(rect.center() + self.pan, size * fit);
        painter.image(
            tex.id(),
            draw,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );

        self.draw_rotation_axis(&painter, draw);
        self.draw_edge_letters(&painter, rect);
        self.draw_patient_figure(&painter, rect);
    }

    /// The same patient mannequin the MPR viewports draw, projected along this
    /// spoke's own orientation — so it turns as the sweep turns. Drawn through
    /// the MPR viewer's own badge code rather than reimplemented, which is what
    /// keeps a spoke and a slice of the same patient looking identical.
    fn draw_patient_figure(&self, painter: &egui::Painter, rect: Rect) {
        let Some(spoke) = self.spokes.get(self.current) else {
            return;
        };
        crate::ui::mpr_viewer::draw_patient_badge(
            painter,
            rect,
            spoke.iop,
            &self.patient,
            Some(self.axis),
        );
    }

    /// The rotation axis lies *in* every spoke's plane, so it projects to a
    /// single line through the image — vertical or horizontal depending on
    /// which cosine it is. Drawing it shows the pivot every spoke turns about,
    /// which is the one piece of 3-D context a single spoke cannot convey.
    fn draw_rotation_axis(&self, painter: &egui::Painter, image: Rect) {
        let stroke = Stroke::new(1.0, ACCENT.gamma_multiply(0.35));
        let (a, b) = if self.axis_is_vertical {
            (
                Pos2::new(image.center().x, image.top()),
                Pos2::new(image.center().x, image.bottom()),
            )
        } else {
            (
                Pos2::new(image.left(), image.center().y),
                Pos2::new(image.right(), image.center().y),
            )
        };
        painter.line_segment([a, b], stroke);
    }

    fn ensure_texture(&mut self, ctx: &egui::Context) -> Option<TextureHandle> {
        let key = (
            self.current,
            self.window_center.to_bits(),
            self.window_width.to_bits(),
        );
        if self.tex_key != Some(key) {
            let spoke = self.spokes.get(self.current)?;
            let img = frame_to_color_image(&spoke.frame, self.window_center, self.window_width);
            let options = match self.image_interpolation {
                ImageInterpolation::Linear => TextureOptions::LINEAR,
                ImageInterpolation::Nearest => TextureOptions::NEAREST,
            };
            self.tex = Some(ctx.load_texture("radial_spoke", img, options));
            self.tex_key = Some(key);
        }
        self.tex.clone()
    }

    /// R/L/A/P/S/I on the four edges, computed from *this spoke's* own
    /// orientation. Correct per image, which is the whole reason a radial
    /// series must not be shown through a single series-level orientation.
    fn draw_edge_letters(&self, painter: &egui::Painter, rect: Rect) {
        let Some(spoke) = self.spokes.get(self.current) else {
            return;
        };
        let labels = crate::ui::mpr_viewer::anatomical_edge_labels(spoke.iop);
        let pad = 6.0;
        let anchors = [
            (
                Pos2::new(rect.center().x, rect.top() + pad),
                egui::Align2::CENTER_TOP,
            ),
            (
                Pos2::new(rect.center().x, rect.bottom() - pad),
                egui::Align2::CENTER_BOTTOM,
            ),
            (
                Pos2::new(rect.left() + pad, rect.center().y),
                egui::Align2::LEFT_CENTER,
            ),
            (
                Pos2::new(rect.right() - pad, rect.center().y),
                egui::Align2::RIGHT_CENTER,
            ),
        ];
        for (label, (pos, align)) in labels.iter().zip(anchors) {
            painter.text(
                pos,
                align,
                *label,
                egui::FontId::proportional(14.0),
                Color32::from_rgb(200, 220, 255),
            );
        }
    }
}

/// Seconds one spoke is held while playing, from the sweep's own angular step,
/// floored at one display frame.
fn seconds_per_spoke(step_deg: f32) -> f32 {
    (step_deg.max(0.1) / PLAY_DEG_PER_SEC).max(1.0 / 60.0)
}

/// Name the rotation axis by its dominant patient direction, e.g. `"S–I 28°"`
/// for an axis 28° off the cranio-caudal direction. Enough to orient the
/// reader without pretending the axis is cardinal.
fn axis_description(axis: [f32; 3]) -> String {
    let abs = [axis[0].abs(), axis[1].abs(), axis[2].abs()];
    let (i, name) = if abs[2] >= abs[0] && abs[2] >= abs[1] {
        (2, "S–I")
    } else if abs[1] >= abs[0] {
        (1, "A–P")
    } else {
        (0, "R–L")
    };
    let tilt = abs[i].clamp(0.0, 1.0).acos().to_degrees();
    if tilt < 1.0 {
        name.to_owned()
    } else {
        format!("{name} {tilt:.0}°")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spoke_is_held_long_enough_to_see() {
        // The reference sweep: 10° steps at 90°/s is ~9 spokes a second.
        assert!((seconds_per_spoke(10.0) - 10.0 / 90.0).abs() < 1e-6);
        // A very fine sweep is still clamped to one display frame, so playback
        // cannot ask for a repaint interval of zero.
        assert!(seconds_per_spoke(0.01) >= 1.0 / 60.0);
    }

    #[test]
    fn a_cardinal_axis_is_named_without_a_tilt() {
        assert_eq!(axis_description([0.0, 0.0, -1.0]), "S–I");
        assert_eq!(axis_description([1.0, 0.0, 0.0]), "R–L");
    }

    #[test]
    fn an_oblique_axis_carries_its_tilt() {
        // The reference dataset's axis: mostly cranio-caudal, tilted back.
        let d = axis_description([0.0353062, 0.462368, -0.885985]);
        assert_eq!(d, "S–I 28°");
    }
}
