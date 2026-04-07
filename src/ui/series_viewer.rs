use egui::{Color32, RichText, TextureHandle, TextureOptions};

use crate::volume::{frame_to_color_image, RawFrame};

// ---------------------------------------------------------------------------
// Series viewer panel
// ---------------------------------------------------------------------------

pub struct SeriesViewer {
    frames: Vec<RawFrame>,
    /// Cached GPU textures, parallel to `frames`.  None = needs (re)creation.
    textures: Vec<Option<TextureHandle>>,
    /// Stable frame order key: (instance_order, frame_in_instance).
    frame_order: Vec<(usize, usize)>,
    /// Index of the currently displayed frame.
    pub current_frame: usize,
    pub window_center: f64,
    pub window_width: f64,
    pub error: Option<String>,
}

impl SeriesViewer {
    pub fn new(window_center: f64, window_width: f64) -> Self {
        Self {
            frames: Vec::new(),
            textures: Vec::new(),
            frame_order: Vec::new(),
            current_frame: 0,
            window_center,
            window_width,
            error: None,
        }
    }

    pub fn add_frame_with_order(
        &mut self,
        frame: RawFrame,
        instance_order: usize,
        frame_in_instance: usize,
    ) {
        self.frames.push(frame);
        self.textures.push(None);
        self.frame_order.push((instance_order, frame_in_instance));
    }

    pub fn sort_frames_by_order(&mut self) {
        if self.frames.len() < 2 || self.frame_order.len() != self.frames.len() {
            return;
        }

        let current_key = self
            .frame_order
            .get(self.current_frame)
            .copied()
            .unwrap_or((0, 0));

        let mut combined: Vec<(RawFrame, Option<TextureHandle>, (usize, usize))> = self
            .frames
            .drain(..)
            .zip(self.textures.drain(..))
            .zip(self.frame_order.drain(..))
            .map(|((f, t), o)| (f, t, o))
            .collect();

        combined.sort_by_key(|(_, _, order)| *order);

        let mut frames = Vec::with_capacity(combined.len());
        let mut textures = Vec::with_capacity(combined.len());
        let mut order = Vec::with_capacity(combined.len());
        for (f, t, o) in combined {
            frames.push(f);
            textures.push(t);
            order.push(o);
        }
        self.frames = frames;
        self.textures = textures;
        self.frame_order = order;

        self.current_frame = self
            .frame_order
            .iter()
            .position(|k| *k == current_key)
            .unwrap_or_else(|| self.current_frame.min(self.frames.len().saturating_sub(1)));
    }

    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        if let Some(err) = &self.error.clone() {
            ui.add_space(8.0);
            ui.colored_label(Color32::RED, format!("Error: {err}"));
            return;
        }

        // W/L controls (only meaningful for grayscale frames)
        let has_gray = self.frames.iter().any(|f| matches!(f, RawFrame::Gray { .. }));
        if has_gray {
            let before = (self.window_center, self.window_width);
            ui.horizontal(|ui| {
                ui.label("WC:");
                ui.add(
                    egui::DragValue::new(&mut self.window_center)
                        .speed(1.0),
                );
                ui.add_space(8.0);
                ui.label("WW:");
                ui.add(
                    egui::DragValue::new(&mut self.window_width)
                        .speed(1.0)
                        .range(1.0..=f64::MAX),
                );
            });
            if (self.window_center, self.window_width) != before {
                // Invalidate cached textures so they are rebuilt with new W/L.
                for t in &mut self.textures {
                    *t = None;
                }
            }
            ui.separator();
        }

        if self.frames.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.label(
                    RichText::new("No frames loaded yet…")
                        .italics()
                        .color(Color32::GRAY),
                );
            });
            return;
        }

        let n = self.frames.len();
        // Clamp in case frames were removed.
        if self.current_frame >= n {
            self.current_frame = n - 1;
        }

        // Frame navigation via scroll wheel — check pointer is within this
        // panel without allocating any space.
        let scroll_delta = ui.input(|i| i.smooth_scroll_delta.y);
        if ui.rect_contains_pointer(ui.max_rect()) && scroll_delta != 0.0 {
            if scroll_delta < 0.0 && self.current_frame + 1 < n {
                self.current_frame += 1;
            } else if scroll_delta > 0.0 && self.current_frame > 0 {
                self.current_frame -= 1;
            }
        }

        // Frame counter label.
        ui.horizontal(|ui| {
            if ui.button("◀").clicked() && self.current_frame > 0 {
                self.current_frame -= 1;
            }
            ui.label(format!("{} / {}", self.current_frame + 1, n));
            if ui.button("▶").clicked() && self.current_frame + 1 < n {
                self.current_frame += 1;
            }
        });
        ui.separator();

        let i = self.current_frame;
        let wc = self.window_center;
        let ww = self.window_width;

        // Lazily create or recreate texture.
        if self.textures[i].is_none() {
            let img = frame_to_color_image(&self.frames[i], wc, ww);
            self.textures[i] = Some(ui.ctx().load_texture(
                format!("series_frame_{i}"),
                img,
                TextureOptions::default(),
            ));
        }

        if let Some(tex) = &self.textures[i] {
            let (rows, cols) = self.frames[i].dims();
            let available = ui.available_size();
            let scale = if cols > 0 && rows > 0 {
                (available.x / cols as f32)
                    .min(available.y / rows as f32)
                    .min(4.0)
            } else {
                1.0
            };
            let display_size = egui::Vec2::new(cols as f32 * scale, rows as f32 * scale);
            let (rect, _resp) = ui.allocate_exact_size(display_size, egui::Sense::hover());
            ui.painter().image(
                tex.id(),
                rect,
                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
        }
    }
}
