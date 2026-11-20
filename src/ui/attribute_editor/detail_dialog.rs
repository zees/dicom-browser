use super::AttributeEditorDialog;
use super::hex_pane::BytesStatus;
use super::hex_view::{self, HexState};
use crate::dicomhelper::dicom_edit::AttrPath;
use crate::model::{RawFrame, compute_auto_window, frame_to_color_image};
use crate::ui::attribute_renderers::RenderContext;
use dicom_core::Tag;
use dicom_object::{DefaultDicomObject, InMemDicomObject};
use egui::{Color32, RichText, Window};

#[derive(Debug, Clone, PartialEq)]
pub(super) enum ViewMode {
    Raw,
    Adapted,
    /// The element's bytes as stored in the file.
    Hex,
}

fn detail_window_id(id: u64) -> egui::Id {
    egui::Id::unique(("attr_detail_dialog", id))
}

pub(super) struct AttributeDetailState {
    /// Unique among the open dialogs (assigned by `open_detail_dialog`):
    /// keys the window and its widgets.
    pub(super) id: u64,
    pub(super) tag: Tag,
    /// Where the attribute lives in the data set — finds its bytes in the file.
    pub(super) path: AttrPath,
    pub(super) hex: HexState,
    pub(super) keyword: String,
    pub(super) vr: String,
    pub(super) multiplicity: u32,
    pub(super) raw_value: String,
    pub(super) render_context: RenderContext,
    pub(super) view_mode: ViewMode,
    pub(super) pixel_preview: Option<PixelPreview>,
    pub(super) pixel_frame_count: u32,
    pub(super) pixel_frame: u32,
    pub(super) pixel_zoom: f32,
    pub(super) pixel_pan: egui::Vec2,
    pub(super) pixel_error: Option<String>,
    pub(super) pixel_decode_attempted: bool,
}

impl AttributeEditorDialog {
    /// Opens a detail dialog, or brings the one already showing this
    /// attribute to the front.
    pub(super) fn open_detail_dialog(
        &mut self,
        ctx: &egui::Context,
        mut state: AttributeDetailState,
    ) {
        if let Some(existing) = self.detail_dialogs.iter().find(|d| d.path == state.path) {
            ctx.move_to_top(egui::LayerId::new(
                egui::Order::Middle,
                detail_window_id(existing.id),
            ));
            return;
        }
        self.next_detail_id += 1;
        state.id = self.next_detail_id;
        self.detail_dialogs.push(state);
    }

    pub(super) fn show_detail_dialogs(&mut self, ctx: &egui::Context) {
        // A *Hex* tab shows the viewer's own bytes: map and scan them now if
        // nothing has yet — but never while a save replaces the file.
        let wants_bytes = self.detail_dialogs.iter().any(|d| {
            d.view_mode == ViewMode::Hex && matches!(d.hex, HexState::Idle | HexState::Waiting)
        });
        if wants_bytes && !self.edit.saving {
            self.hex_pane.ensure_started(ctx);
        }
        self.hex_pane.poll();
        let mut dialogs = std::mem::take(&mut self.detail_dialogs);
        dialogs.retain_mut(|state| self.show_detail_dialog(ctx, state));
        self.detail_dialogs = dialogs;
    }

    /// Shows one detail dialog; `false` once the user closed it.
    fn show_detail_dialog(&self, ctx: &egui::Context, state: &mut AttributeDetailState) -> bool {
        // Lazy pixel decode.
        if state.tag == Tag(0x7FE0, 0x0010) && !state.pixel_decode_attempted {
            let obj = self
                .file
                .as_ref()
                .map(|f| &f.obj)
                .or(self.view_file.as_ref());
            let result = if let Some(obj) = obj {
                decode_pixel_frame_from_obj(obj, state.pixel_frame, ctx)
            } else {
                Err("Pixel data rendering requires a loaded file.".to_owned())
            };
            state.pixel_decode_attempted = true;
            match result {
                Ok((preview, nframes)) => {
                    state.pixel_preview = Some(preview);
                    state.pixel_frame_count = nframes;
                    state.pixel_error = None;
                }
                Err(e) => state.pixel_error = Some(e),
            }
        }

        // The hex view uses the viewer's bytes once they are ready.
        let hex_available = self.hex_pane.has_bytes();
        if state.view_mode == ViewMode::Hex
            && matches!(state.hex, HexState::Idle | HexState::Waiting)
        {
            let unsaved_edits = self
                .file
                .as_ref()
                .is_some_and(|f| !f.pending_ops().is_empty());
            state.hex = match self.hex_pane.status() {
                _ if self.edit.saving => HexState::Waiting,
                BytesStatus::Ready(raw) => {
                    hex_view::load(std::sync::Arc::clone(raw), &state.path, unsaved_edits)
                }
                BytesStatus::Pending => HexState::Waiting,
                BytesStatus::None(why) | BytesStatus::Failed(why) => {
                    HexState::Failed(why.to_owned())
                }
            };
        }

        let mut open = true;

        let is_pixel_data = state.tag == Tag(0x7FE0, 0x0010);
        let tag_str = format!("({:04X},{:04X})", state.tag.group(), state.tag.element());
        // The keyword tells several open dialogs apart.
        let title = if state.keyword.is_empty() {
            format!("Attribute Detail – {tag_str}")
        } else {
            format!("Attribute Detail – {tag_str} {}", state.keyword)
        };

        Window::new(title)
            .id(detail_window_id(state.id))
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
                        super::helpers::vr_hover(
                            ui.label(RichText::new(state.vr.clone()).monospace()),
                            &state.vr,
                        );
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
                    ui.add_enabled_ui(hex_available, |ui| {
                        ui.selectable_value(&mut state.view_mode, ViewMode::Hex, "Hex")
                            .on_hover_text(
                                "The bytes of this element exactly as stored in the file",
                            )
                            .on_disabled_hover_text(match self.hex_pane.status() {
                                BytesStatus::None(why) => why.to_owned(),
                                _ => String::new(),
                            });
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

                if state.view_mode == ViewMode::Hex {
                    // Its own (virtualised) scroll area: an element can be
                    // hundreds of megabytes.
                    hex_view::show(ui, &mut state.hex, state.id);
                    return;
                }

                egui::ScrollArea::both()
                    .id_salt("attr_detail_scroll")
                    .show(ui, |ui| match state.view_mode {
                        ViewMode::Hex => {}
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
                                        .id(egui::Id::unique(("attr_detail_value", state.id)))
                                        .desired_width(f32::INFINITY)
                                        .font(egui::TextStyle::Monospace),
                                );
                            }
                        }
                        ViewMode::Adapted => {
                            if is_pixel_data {
                                show_pixel_view(ui, state);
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

        open
    }
}

/// One decoded frame of the pixel-data preview: the texture plus what the
/// hover tooltip needs to report value and position.
pub(super) struct PixelPreview {
    texture: egui::TextureHandle,
    /// Window (centre, width) in rescaled units.
    window: (f64, f64),
    frame: RawFrame,
    /// Unit of the rescaled values (DoseUnits, RescaleType, `HU`), if known.
    unit: Option<String>,
    position: Option<FramePosition>,
}

/// Plane geometry of one frame, in patient mm.
struct FramePosition {
    /// Centre of the first transmitted pixel (ImagePositionPatient).
    ipp: [f64; 3],
    /// ImageOrientationPatient: `[0..3]` along a row (increasing column),
    /// `[3..6]` along a column (increasing row).
    iop: [f64; 6],
    /// PixelSpacing as `(row spacing, column spacing)`.
    spacing: (f64, f64),
}

impl FramePosition {
    fn patient_mm(&self, row: u32, col: u32) -> [f64; 3] {
        let (dr, dc) = self.spacing;
        let (r, c) = (row as f64 * dr, col as f64 * dc);
        std::array::from_fn(|k| self.ipp[k] + c * self.iop[k] + r * self.iop[k + 3])
    }
}

const TAG_MODALITY: Tag = Tag(0x0008, 0x0060);
const TAG_IPP: Tag = Tag(0x0020, 0x0032);
const TAG_IOP: Tag = Tag(0x0020, 0x0037);
const TAG_PLANE_POSITION_SEQ: Tag = Tag(0x0020, 0x9113);
const TAG_PLANE_ORIENTATION_SEQ: Tag = Tag(0x0020, 0x9116);
const TAG_NUMBER_OF_FRAMES: Tag = Tag(0x0028, 0x0008);
const TAG_PIXEL_SPACING: Tag = Tag(0x0028, 0x0030);
const TAG_WINDOW_CENTER: Tag = Tag(0x0028, 0x1050);
const TAG_WINDOW_WIDTH: Tag = Tag(0x0028, 0x1051);
const TAG_RESCALE_INTERCEPT: Tag = Tag(0x0028, 0x1052);
const TAG_RESCALE_SLOPE: Tag = Tag(0x0028, 0x1053);
const TAG_RESCALE_TYPE: Tag = Tag(0x0028, 0x1054);
const TAG_PIXEL_MEASURES_SEQ: Tag = Tag(0x0028, 0x9110);
const TAG_DOSE_UNITS: Tag = Tag(0x3004, 0x0002);
const TAG_GRID_FRAME_OFFSET_VECTOR: Tag = Tag(0x3004, 0x000C);
const TAG_DOSE_GRID_SCALING: Tag = Tag(0x3004, 0x000E);
const TAG_SHARED_FG: Tag = Tag(0x5200, 0x9229);
const TAG_PER_FRAME_FG: Tag = Tag(0x5200, 0x9230);

/// The frame selector, the zoomable/pannable image with its value tooltip,
/// and the size/window footer.
fn show_pixel_view(ui: &mut egui::Ui, state: &mut AttributeDetailState) {
    let nframes = state.pixel_frame_count;
    let mut target_frame = state.pixel_frame;

    if nframes > 1 {
        ui.horizontal(|ui| {
            if ui
                .add_enabled(target_frame > 0, egui::Button::new("◀"))
                .clicked()
            {
                target_frame -= 1;
            }
            ui.label("Frame");
            let mut shown = target_frame + 1;
            if ui
                .add(
                    egui::DragValue::new(&mut shown)
                        .range(1..=nframes)
                        .speed(0.1),
                )
                .on_hover_text("Click to type a frame number, or drag")
                .changed()
            {
                target_frame = shown - 1;
            }
            ui.label(format!("/ {nframes}"));
            if ui
                .add_enabled(target_frame + 1 < nframes, egui::Button::new("▶"))
                .clicked()
            {
                target_frame += 1;
            }
        });
    }
    ui.label(
        RichText::new(if nframes > 1 {
            "Scroll: frame · Ctrl+scroll: zoom · drag: pan · double-click: fit"
        } else {
            "Ctrl+scroll: zoom · drag: pan · double-click: fit"
        })
        .small()
        .color(Color32::GRAY),
    );
    ui.separator();

    if let Some(err) = &state.pixel_error {
        ui.label(RichText::new(err).color(Color32::from_rgb(200, 60, 60)));
    } else if let Some(preview) = &state.pixel_preview {
        let tex = &preview.texture;
        let tex_size = tex.size_vec2();
        // Canvas: the image shrunk to fit the width, never upscaled — zoom
        // does that. The view is clipped to the canvas.
        let fit = (ui.available_width() / tex_size.x).min(1.0);
        let canvas = egui::vec2(ui.available_width(), (tex_size.y * fit).max(64.0));
        let (resp, painter) = ui.allocate_painter(canvas, egui::Sense::click_and_drag());
        let rect = resp.rect;

        if let Some(pos) = resp.hover_pos() {
            // Ctrl+scroll arrives as `zoom_delta`; the plain wheel steps
            // frames. Raw wheel events, not `smooth_scroll_delta`: the smoothed
            // delta spreads one notch over several frames and would step
            // several times. It is cleared so the dialog's ScrollArea does
            // not scroll underneath the image.
            let (factor, wheel) = ui.input_mut(|i| {
                i.smooth_scroll_delta = egui::Vec2::ZERO;
                let wheel: f32 = i
                    .events
                    .iter()
                    .filter_map(|e| match e {
                        egui::Event::MouseWheel {
                            delta, modifiers, ..
                        } if !modifiers.command => Some(delta.y),
                        _ => None,
                    })
                    .sum();
                (i.zoom_delta(), wheel)
            });
            if factor != 1.0 {
                let new_zoom = (state.pixel_zoom * factor).clamp(0.1, 64.0);
                // Keep the image point under the cursor fixed.
                let offset = pos - rect.center() - state.pixel_pan;
                state.pixel_pan = pos - rect.center() - offset * (new_zoom / state.pixel_zoom);
                state.pixel_zoom = new_zoom;
            }
            if wheel != 0.0 && nframes > 1 {
                target_frame = if wheel > 0.0 {
                    target_frame.saturating_sub(1)
                } else {
                    (target_frame + 1).min(nframes - 1)
                };
            }
        }
        if resp.dragged() {
            state.pixel_pan += resp.drag_delta();
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        }
        if resp.double_clicked() {
            state.pixel_zoom = 1.0;
            state.pixel_pan = egui::Vec2::ZERO;
        }

        let scale = fit * state.pixel_zoom;
        let draw = egui::Rect::from_center_size(rect.center() + state.pixel_pan, tex_size * scale);
        painter.image(
            tex.id(),
            draw,
            egui::Rect::from_min_max(egui::Pos2::ZERO, egui::Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );

        if let Some(pos) = resp.hover_pos().filter(|_| !resp.dragged()) {
            let p = (pos - draw.min) / scale;
            let (rows, cols) = preview.frame.dims();
            if p.x >= 0.0 && p.y >= 0.0 && (p.x as u32) < cols && (p.y as u32) < rows {
                egui::Tooltip::for_widget(&resp)
                    .at_pointer()
                    .gap(12.0)
                    .show(|ui| pixel_tooltip(ui, preview, p.y as u32, p.x as u32));
            }
        }

        ui.add_space(4.0);
        let (wc, ww) = preview.window;
        ui.label(
            RichText::new(format!(
                "{}×{} px   W: {}  L: {}   Zoom: {:.0}%",
                tex.size()[0],
                tex.size()[1],
                fmt_value(ww),
                fmt_value(wc),
                scale * 100.0,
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

    if target_frame != state.pixel_frame {
        // The current frame stays on screen until the new one is decoded.
        state.pixel_frame = target_frame;
        state.pixel_decode_attempted = false;
    }
}

fn pixel_tooltip(ui: &mut egui::Ui, preview: &PixelPreview, row: u32, col: u32) {
    let value = match &preview.frame {
        RawFrame::Rgb { rgba, cols, .. } => {
            let i = ((row * cols + col) * 4) as usize;
            rgba.get(i..i + 3)
                .map(|px| format!("R {}  G {}  B {}", px[0], px[1], px[2]))
        }
        gray => gray.gray_value_at(row, col).map(|v| match &preview.unit {
            Some(unit) => format!("{} {unit}", fmt_value(v)),
            None => fmt_value(v),
        }),
    };
    egui::Grid::new("pixel_hover_grid")
        .num_columns(2)
        .spacing([12.0, 2.0])
        .show(ui, |ui| {
            ui.label("Value:");
            ui.label(RichText::new(value.unwrap_or_else(|| "—".to_owned())).monospace());
            ui.end_row();
            ui.label("Pixel (col, row):");
            ui.label(RichText::new(format!("{col}, {row}")).monospace());
            ui.end_row();
            if let Some(position) = &preview.position {
                let [x, y, z] = position.patient_mm(row, col);
                ui.label("Patient (mm):");
                ui.label(RichText::new(format!("{x:.2}, {y:.2}, {z:.2}")).monospace());
                ui.end_row();
            }
        });
}

/// Integers without decimals, anything else with four — dose values are
/// typically fractions of a Gy.
fn fmt_value(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e12 {
        format!("{v:.0}")
    } else {
        format!("{v:.4}")
    }
}

fn decode_pixel_frame_from_obj(
    obj: &DefaultDicomObject,
    frame: u32,
    ctx: &egui::Context,
) -> Result<(PixelPreview, u32), String> {
    use dicom_pixeldata::PixelDecoder as _;

    let dataset: &InMemDicomObject = obj;
    let nframes = float_at(dataset, TAG_NUMBER_OF_FRAMES)
        .map(|n| n.max(1.0) as u32)
        .unwrap_or(1);
    let frame_idx = frame.min(nframes - 1);

    // RT Dose carries its stored→dose factor as DoseGridScaling rather than
    // a RescaleSlope; treat it as the slope so window and values are in dose.
    let (slope, unit) = match (
        float_at(dataset, TAG_RESCALE_SLOPE),
        float_at(dataset, TAG_DOSE_GRID_SCALING),
    ) {
        (Some(slope), _) => (slope, str_at(dataset, TAG_RESCALE_TYPE)),
        (None, Some(scaling)) => (scaling, str_at(dataset, TAG_DOSE_UNITS)),
        (None, None) => (1.0, None),
    };
    let unit = unit.or_else(|| {
        (str_at(dataset, TAG_MODALITY).as_deref() == Some("CT")).then(|| "HU".to_owned())
    });
    let intercept = float_at(dataset, TAG_RESCALE_INTERCEPT).unwrap_or(0.0);

    // Decode just the requested frame — stepping through a large
    // (compressed) multi-frame object must not decode all of it each time.
    let decoded = obj
        .decode_pixel_data_frame(frame_idx)
        .map_err(|e| format!("Could not decode pixel data: {e}"))?;

    let rows = decoded.rows();
    let cols = decoded.columns();
    let bits = decoded.bits_allocated();
    let repr = decoded.pixel_representation() as u16;
    let photometric = decoded.photometric_interpretation().to_string();
    let invert = photometric.contains("MONOCHROME1");

    let raw = decoded
        .frame_data(0)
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

    let window = float_at(dataset, TAG_WINDOW_CENTER)
        .zip(float_at(dataset, TAG_WINDOW_WIDTH))
        .filter(|&(_, ww)| ww > 0.0)
        .unwrap_or_else(|| compute_auto_window(&raw_frame));

    let color_image = frame_to_color_image(&raw_frame, window.0, window.1);
    // Nearest when magnified, so individual pixels stay distinguishable.
    let texture = ctx.load_texture(
        format!("pixel_detail_{frame_idx}"),
        color_image,
        egui::TextureOptions {
            magnification: egui::TextureFilter::Nearest,
            ..egui::TextureOptions::LINEAR
        },
    );
    Ok((
        PixelPreview {
            texture,
            window,
            frame: raw_frame,
            unit,
            position: frame_position(dataset, frame_idx),
        },
        nframes,
    ))
}

fn float_at(obj: &InMemDicomObject, tag: Tag) -> Option<f64> {
    obj.element_opt(tag)
        .ok()
        .flatten()
        .and_then(|e| e.to_float64().ok())
}

fn floats_at(obj: &InMemDicomObject, tag: Tag) -> Option<Vec<f64>> {
    obj.element_opt(tag)
        .ok()
        .flatten()
        .and_then(|e| e.to_multi_float64().ok())
}

fn str_at(obj: &InMemDicomObject, tag: Tag) -> Option<String> {
    obj.element_opt(tag)
        .ok()
        .flatten()
        .and_then(|e| e.to_str().ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn sequence_items(obj: &InMemDicomObject, tag: Tag) -> &[InMemDicomObject] {
    obj.element_opt(tag)
        .ok()
        .flatten()
        .and_then(|e| e.items())
        .unwrap_or(&[])
}

/// `tag` inside the first item of functional-group macro `macro_seq`, looked
/// up in this frame's per-frame group first, then in the shared group.
fn functional_group_floats(
    obj: &InMemDicomObject,
    frame: u32,
    macro_seq: Tag,
    tag: Tag,
) -> Option<Vec<f64>> {
    let per_frame = sequence_items(obj, TAG_PER_FRAME_FG).get(frame as usize);
    let shared = sequence_items(obj, TAG_SHARED_FG).first();
    [per_frame, shared]
        .into_iter()
        .flatten()
        .find_map(|group| floats_at(sequence_items(group, macro_seq).first()?, tag))
}

/// Patient-space placement of `frame`: the enhanced multi-frame functional
/// groups, or the top-level attributes with the RT Dose GridFrameOffsetVector
/// applied along the plane normal.
fn frame_position(obj: &InMemDicomObject, frame: u32) -> Option<FramePosition> {
    let iop = floats_at(obj, TAG_IOP)
        .or_else(|| functional_group_floats(obj, frame, TAG_PLANE_ORIENTATION_SEQ, TAG_IOP))?;
    let spacing = floats_at(obj, TAG_PIXEL_SPACING).or_else(|| {
        functional_group_floats(obj, frame, TAG_PIXEL_MEASURES_SEQ, TAG_PIXEL_SPACING)
    })?;
    let iop: [f64; 6] = iop.get(..6)?.try_into().ok()?;
    let spacing = (*spacing.first()?, *spacing.get(1)?);

    let ipp = match functional_group_floats(obj, frame, TAG_PLANE_POSITION_SEQ, TAG_IPP) {
        Some(ipp) => ipp,
        None => {
            let mut ipp = floats_at(obj, TAG_IPP)?;
            // Relative vectors start at 0, absolute ones (axial only) at the
            // IPP z — the difference to the first entry covers both.
            if let Some(gfov) = floats_at(obj, TAG_GRID_FRAME_OFFSET_VECTOR)
                && let (Some(first), Some(offset)) = (gfov.first(), gfov.get(frame as usize))
            {
                let d = offset - first;
                let normal = [
                    iop[1] * iop[5] - iop[2] * iop[4],
                    iop[2] * iop[3] - iop[0] * iop[5],
                    iop[0] * iop[4] - iop[1] * iop[3],
                ];
                for (p, n) in ipp.iter_mut().zip(normal) {
                    *p += d * n;
                }
            }
            ipp
        }
    };
    Some(FramePosition {
        ipp: ipp.get(..3)?.try_into().ok()?,
        iop,
        spacing,
    })
}
