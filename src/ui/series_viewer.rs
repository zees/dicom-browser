use egui::{Color32, ColorImage, RichText, TextureHandle, TextureOptions};

// ---------------------------------------------------------------------------
// Raw decoded frame — ready for window/level application
// ---------------------------------------------------------------------------

pub enum RawFrame {
    Gray {
        bytes: Vec<u8>,
        rows: u32,
        cols: u32,
        bits_allocated: u16,
        /// 0 = unsigned, 1 = signed
        pixel_repr: u16,
        rescale_slope: f64,
        rescale_intercept: f64,
        /// true for MONOCHROME1 (inverted display)
        invert: bool,
    },
    /// Pre-rendered RGBA — used for color photometric interpretations.
    Rgb {
        rgba: Vec<u8>,
        rows: u32,
        cols: u32,
    },
}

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
            let (rows, cols) = frame_dims(&self.frames[i]);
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

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn frame_dims(frame: &RawFrame) -> (u32, u32) {
    match frame {
        RawFrame::Gray { rows, cols, .. } => (*rows, *cols),
        RawFrame::Rgb { rows, cols, .. } => (*rows, *cols),
    }
}


fn frame_to_color_image(frame: &RawFrame, wc: f64, ww: f64) -> ColorImage {
    match frame {
        RawFrame::Gray {
            bytes,
            rows,
            cols,
            bits_allocated,
            pixel_repr,
            rescale_slope,
            rescale_intercept,
            invert,
        } => apply_windowing_gray(
            bytes,
            *rows,
            *cols,
            *bits_allocated,
            *pixel_repr,
            *rescale_slope,
            *rescale_intercept,
            *invert,
            wc,
            ww,
        ),
        RawFrame::Rgb { rgba, rows, cols } => {
            ColorImage::from_rgba_unmultiplied([*cols as usize, *rows as usize], rgba)
        }
    }
}

fn apply_windowing_gray(
    bytes: &[u8],
    rows: u32,
    cols: u32,
    bits_allocated: u16,
    pixel_repr: u16,
    slope: f64,
    intercept: f64,
    invert: bool,
    wc: f64,
    ww: f64,
) -> ColorImage {
    let lower = wc - ww / 2.0;
    let range = ww.max(1.0);
    let total = (rows * cols) as usize;

    let pixels: Vec<Color32> = match (bits_allocated, pixel_repr) {
        (16, 1) => bytes
            .chunks_exact(2)
            .take(total)
            .map(|b| {
                let raw = i16::from_le_bytes([b[0], b[1]]) as f64;
                gray_pixel(raw * slope + intercept, lower, range, invert)
            })
            .collect(),
        (16, _) => bytes
            .chunks_exact(2)
            .take(total)
            .map(|b| {
                let raw = u16::from_le_bytes([b[0], b[1]]) as f64;
                gray_pixel(raw * slope + intercept, lower, range, invert)
            })
            .collect(),
        (8, _) => bytes
            .iter()
            .take(total)
            .map(|&b| gray_pixel(b as f64 * slope + intercept, lower, range, invert))
            .collect(),
        _ => vec![Color32::from_gray(64); total],
    };

    ColorImage {
        size: [cols as usize, rows as usize],
        pixels,
        source_size: egui::epaint::vec2(cols as f32, rows as f32),
    }
}

#[inline]
fn gray_pixel(val: f64, lower: f64, range: f64, invert: bool) -> Color32 {
    let mut norm = ((val - lower) / range).clamp(0.0, 1.0);
    if invert {
        norm = 1.0 - norm;
    }
    Color32::from_gray((norm * 255.0) as u8)
}

/// Compute window center/width from the min/max of a frame's pixel values.
/// Used as a fallback when the DICOM file has no WindowCenter/WindowWidth tags.
pub fn compute_auto_window(frame: &RawFrame) -> (f64, f64) {
    let (mut min, mut max) = (f64::INFINITY, f64::NEG_INFINITY);

    match frame {
        RawFrame::Gray {
            bytes,
            bits_allocated,
            pixel_repr,
            rescale_slope: slope,
            rescale_intercept: intercept,
            ..
        } => {
            match (bits_allocated, pixel_repr) {
                (16, 1) => {
                    for b in bytes.chunks_exact(2) {
                        let v =
                            i16::from_le_bytes([b[0], b[1]]) as f64 * slope + intercept;
                        if v < min {
                            min = v;
                        }
                        if v > max {
                            max = v;
                        }
                    }
                }
                (16, _) => {
                    for b in bytes.chunks_exact(2) {
                        let v =
                            u16::from_le_bytes([b[0], b[1]]) as f64 * slope + intercept;
                        if v < min {
                            min = v;
                        }
                        if v > max {
                            max = v;
                        }
                    }
                }
                _ => {
                    for &b in bytes.iter() {
                        let v = b as f64 * slope + intercept;
                        if v < min {
                            min = v;
                        }
                        if v > max {
                            max = v;
                        }
                    }
                }
            }
        }
        RawFrame::Rgb { .. } => return (128.0, 256.0),
    }

    if min.is_infinite() || max.is_infinite() || min >= max {
        return (128.0, 256.0);
    }
    let ww = max - min;
    let wc = (min + max) / 2.0;
    (wc, ww)
}
