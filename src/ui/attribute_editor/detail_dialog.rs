use super::AttributeEditorDialog;
use crate::model::{RawFrame, compute_auto_window, frame_to_color_image};
use crate::ui::attribute_renderers::RenderContext;
use dicom_core::Tag;
use dicom_object::DefaultDicomObject;
use egui::{Color32, RichText, Window};

#[derive(Debug, Clone, PartialEq)]
pub(super) enum ViewMode {
    Raw,
    Adapted,
}

pub(super) struct AttributeDetailState {
    pub(super) tag: Tag,
    pub(super) keyword: String,
    pub(super) vr: String,
    pub(super) multiplicity: u32,
    pub(super) raw_value: String,
    pub(super) render_context: RenderContext,
    pub(super) view_mode: ViewMode,
    pub(super) pixel_texture: Option<egui::TextureHandle>,
    pub(super) pixel_frame_count: u32,
    pub(super) pixel_frame: u32,
    pub(super) pixel_window: (f64, f64),
    pub(super) pixel_error: Option<String>,
    pub(super) pixel_decode_attempted: bool,
}

impl AttributeEditorDialog {
    pub(super) fn show_detail_dialog(&mut self, ctx: &egui::Context) {
        // Lazy pixel decode before any borrow of self.detail_dialog.
        let pixel_needs_decode = self
            .detail_dialog
            .as_ref()
            .map(|s| s.tag == Tag(0x7FE0, 0x0010) && !s.pixel_decode_attempted)
            .unwrap_or(false);

        if pixel_needs_decode {
            let frame = self.detail_dialog.as_ref().unwrap().pixel_frame;
            let result = if let Some(file) = &self.file {
                decode_pixel_frame_from_obj(&file.obj, frame, ctx)
            } else {
                Err("Pixel data rendering requires a loaded file.".to_owned())
            };
            if let Some(s) = self.detail_dialog.as_mut() {
                s.pixel_decode_attempted = true;
                match result {
                    Ok((tex, nframes, window)) => {
                        s.pixel_texture = Some(tex);
                        s.pixel_frame_count = nframes;
                        s.pixel_window = window;
                    }
                    Err(e) => s.pixel_error = Some(e),
                }
            }
        }

        let Some(state) = &mut self.detail_dialog else {
            return;
        };
        let mut open = true;

        let is_pixel_data = state.tag == Tag(0x7FE0, 0x0010);
        let tag_str = format!("({:04X},{:04X})", state.tag.group(), state.tag.element());
        let title = format!("Attribute Detail – {}", tag_str);

        Window::new(title)
            .id(egui::Id::new("attr_detail_dialog"))
            .open(&mut open)
            .resizable(true)
            .default_width(520.0)
            .default_height(if is_pixel_data { 600.0 } else { 400.0 })
            .min_width(320.0)
            .min_height(200.0)
            .show(ctx, |ui| {
                egui::Grid::new("attr_detail_meta")
                    .num_columns(2)
                    .spacing([16.0, 4.0])
                    .show(ui, |ui| {
                        ui.strong("Tag:");
                        ui.label(RichText::new(&tag_str).monospace());
                        ui.end_row();
                        ui.strong("Keyword:");
                        ui.label(state.keyword.clone());
                        ui.end_row();
                        ui.strong("VR:");
                        ui.label(RichText::new(state.vr.clone()).monospace());
                        ui.end_row();
                        ui.strong("VM:");
                        ui.label(state.multiplicity.to_string());
                        ui.end_row();
                    });

                ui.separator();

                let has_adapted = self.renderer_registry.has_adapted_renderer(
                    &state.tag,
                    &state.keyword,
                    &state.vr,
                );

                ui.horizontal(|ui| {
                    ui.selectable_value(&mut state.view_mode, ViewMode::Raw, "Raw");
                    ui.add_enabled_ui(has_adapted, |ui| {
                        ui.selectable_value(&mut state.view_mode, ViewMode::Adapted, "Adapted");
                    });
                    ui.separator();
                    let can_copy = !state.raw_value.is_empty();
                    if ui
                        .add_enabled(can_copy, egui::Button::new("📋 Copy value"))
                        .on_hover_text("Copy the full raw value to the clipboard")
                        .clicked()
                    {
                        ui.ctx().copy_text(state.raw_value.clone());
                    }
                });

                ui.separator();

                egui::ScrollArea::both()
                    .id_salt("attr_detail_scroll")
                    .show(ui, |ui| match state.view_mode {
                        ViewMode::Raw => {
                            if state.raw_value.is_empty() {
                                ui.label(
                                    RichText::new("Binary data — not representable as text.")
                                        .italics()
                                        .color(Color32::GRAY),
                                );
                            } else {
                                // `&str` is an immutable `TextBuffer`: still selectable
                                // and copyable, but Cut/typing cannot pretend to edit a
                                // value that is never written back.
                                let mut v: &str = state.raw_value.as_str();
                                ui.add(
                                    egui::TextEdit::multiline(&mut v)
                                        .id(egui::Id::new("attr_detail_value"))
                                        .desired_width(f32::INFINITY)
                                        .font(egui::TextStyle::Monospace),
                                );
                            }
                        }
                        ViewMode::Adapted => {
                            if is_pixel_data {
                                if state.pixel_frame_count > 1 {
                                    ui.horizontal(|ui| {
                                        let can_prev = state.pixel_frame > 0;
                                        let can_next =
                                            state.pixel_frame + 1 < state.pixel_frame_count;
                                        if ui
                                            .add_enabled(can_prev, egui::Button::new("◀"))
                                            .clicked()
                                        {
                                            state.pixel_frame -= 1;
                                            state.pixel_decode_attempted = false;
                                            state.pixel_texture = None;
                                        }
                                        ui.label(format!(
                                            "Frame {} / {}",
                                            state.pixel_frame + 1,
                                            state.pixel_frame_count,
                                        ));
                                        if ui
                                            .add_enabled(can_next, egui::Button::new("▶"))
                                            .clicked()
                                        {
                                            state.pixel_frame += 1;
                                            state.pixel_decode_attempted = false;
                                            state.pixel_texture = None;
                                        }
                                    });
                                    ui.separator();
                                }

                                if let Some(err) = &state.pixel_error {
                                    ui.label(
                                        RichText::new(err).color(Color32::from_rgb(200, 60, 60)),
                                    );
                                } else if let Some(tex) = &state.pixel_texture {
                                    let tex_size =
                                        egui::vec2(tex.size()[0] as f32, tex.size()[1] as f32);
                                    let scale = (ui.available_width() / tex_size.x).min(1.0);
                                    let display_size = tex_size * scale;
                                    let (rect, _) =
                                        ui.allocate_exact_size(display_size, egui::Sense::hover());
                                    ui.painter().image(
                                        tex.id(),
                                        rect,
                                        egui::Rect::from_min_max(
                                            egui::Pos2::ZERO,
                                            egui::Pos2::new(1.0, 1.0),
                                        ),
                                        Color32::WHITE,
                                    );
                                    ui.add_space(4.0);
                                    let (wc, ww) = state.pixel_window;
                                    ui.label(
                                        RichText::new(format!(
                                            "{}×{} px   W: {:.0}  L: {:.0}",
                                            tex.size()[0],
                                            tex.size()[1],
                                            ww,
                                            wc,
                                        ))
                                        .small()
                                        .color(Color32::GRAY),
                                    );
                                } else {
                                    ui.horizontal(|ui| {
                                        ui.spinner();
                                        ui.label("Decoding pixel data…");
                                    });
                                }
                            } else {
                                let tag = state.tag;
                                let keyword = state.keyword.clone();
                                let vr = state.vr.clone();
                                let raw_value = state.raw_value.clone();
                                let multiplicity = state.multiplicity;
                                if let Some(renderer) =
                                    self.renderer_registry.find(&tag, &keyword, &vr)
                                {
                                    renderer.render(
                                        ui,
                                        &raw_value,
                                        multiplicity,
                                        &state.render_context,
                                    );
                                }
                            }
                        }
                    });
            });

        if !open {
            self.detail_dialog = None;
        }
    }
}

fn decode_pixel_frame_from_obj(
    obj: &DefaultDicomObject,
    frame: u32,
    ctx: &egui::Context,
) -> Result<(egui::TextureHandle, u32, (f64, f64)), String> {
    use dicom_pixeldata::PixelDecoder as _;

    let slope = obj
        .element_opt(Tag(0x0028, 0x1053))
        .ok()
        .flatten()
        .and_then(|e| e.to_float64().ok())
        .unwrap_or(1.0);
    let intercept = obj
        .element_opt(Tag(0x0028, 0x1052))
        .ok()
        .flatten()
        .and_then(|e| e.to_float64().ok())
        .unwrap_or(0.0);

    let decoded = obj
        .decode_pixel_data()
        .map_err(|e| format!("Could not decode pixel data: {e}"))?;

    let nframes = decoded.number_of_frames();
    let rows = decoded.rows();
    let cols = decoded.columns();
    let bits = decoded.bits_allocated();
    let repr = decoded.pixel_representation() as u16;
    let photometric = decoded.photometric_interpretation().to_string();
    let invert = photometric.contains("MONOCHROME1");

    let frame_idx = frame.min(nframes.saturating_sub(1));
    let raw = decoded
        .frame_data(frame_idx)
        .map_err(|e| format!("Frame {frame_idx} decode error: {e}"))?
        .to_vec();

    let raw_frame = if photometric.contains("RGB") || photometric.contains("YBR") {
        let rgba: Vec<u8> = if bits == 8 {
            raw.chunks(3)
                .flat_map(|px| {
                    if photometric.contains("YBR") && px.len() >= 3 {
                        let y = px[0] as f32;
                        let cb = px[1] as f32 - 128.0;
                        let cr = px[2] as f32 - 128.0;
                        let r = (y + 1.402 * cr).clamp(0.0, 255.0) as u8;
                        let g = (y - 0.344_136 * cb - 0.714_136 * cr).clamp(0.0, 255.0) as u8;
                        let b = (y + 1.772 * cb).clamp(0.0, 255.0) as u8;
                        [r, g, b, 255u8]
                    } else if px.len() >= 3 {
                        [px[0], px[1], px[2], 255u8]
                    } else {
                        [0, 0, 0, 255u8]
                    }
                })
                .collect()
        } else {
            vec![128u8; (rows * cols * 4) as usize]
        };
        RawFrame::Rgb { rgba, rows, cols }
    } else {
        RawFrame::Gray {
            bytes: raw,
            rows,
            cols,
            bits_allocated: bits,
            pixel_repr: repr,
            rescale_slope: slope,
            rescale_intercept: intercept,
            invert,
            // Single-frame preview: nothing downstream needs the geometry.
            image_position: None,
            image_orientation: None,
            pixel_spacing_mm: None,
        }
    };

    let window = obj
        .element_opt(Tag(0x0028, 0x1050))
        .ok()
        .flatten()
        .and_then(|e| e.to_float64().ok())
        .zip(
            obj.element_opt(Tag(0x0028, 0x1051))
                .ok()
                .flatten()
                .and_then(|e| e.to_float64().ok()),
        )
        .filter(|&(_, ww)| ww > 0.0)
        .unwrap_or_else(|| compute_auto_window(&raw_frame));

    let color_image = frame_to_color_image(&raw_frame, window.0, window.1);
    let tex = ctx.load_texture(
        format!("pixel_detail_{frame_idx}"),
        color_image,
        egui::TextureOptions::LINEAR,
    );
    Ok((tex, nframes, window))
}
