// ---------------------------------------------------------------------------
// Dose-wash layer for the MPR viewports.
//
// The wash is not baked into the slice image: that would tie it to the image
// grid and blur it with the image's texture filter. Instead each viewport
// renders it as its own transparent texture at screen resolution — sampling the
// dose trilinearly per physical pixel — and draws it over the slice, below the
// contours. The texture is placed by its plane-mm rectangle, so a stale layer
// keeps lining up with the image while a newer one is computed during pan/zoom.
// ---------------------------------------------------------------------------

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, mpsc};

use egui::{Color32, Pos2, Rect, TextureHandle, TextureOptions, Vec2};

use super::MprViewer;
use super::geometry::cross3;
use super::slice_extraction::{DoseOverlayParams, render_dose_layer};
use super::types::Plane;
use super::viewport_render::ViewportTransform;

/// Largest layer texture side, in texels. Beyond it the layer is rendered at a
/// coarser-than-screen resolution rather than exceeding GPU texture limits.
const MAX_LAYER_SIDE: usize = 4096;

const TEXTURE_NAMES: [&str; 3] = ["mpr_dose_axial", "mpr_dose_coronal", "mpr_dose_sagittal"];

/// Per-viewport dose layer: the texture on screen plus at most one render in
/// flight. Like the slice texture, an in-flight render is never cancelled — it
/// is uploaded when done and a newer one scheduled if the view moved meanwhile.
#[derive(Default)]
pub(super) struct DoseLayerState {
    shown: Option<LayerTexture>,
    pending: Option<PendingLayer>,
}

struct LayerTexture {
    tex: TextureHandle,
    /// Plane-mm rectangle the texture covers, in display orientation
    /// (u to the right, v down — before the coronal/sagittal flip).
    rect_mm: Rect,
    signature: u64,
}

struct PendingLayer {
    rx: mpsc::Receiver<egui::ColorImage>,
    rect_mm: Rect,
    signature: u64,
}

impl MprViewer {
    /// Snapshot of the visible dose-wash overlay (the first visible layer).
    /// Cheap: the dose grid is shared by `Arc`, only the stops are copied.
    pub(super) fn dose_overlay_params(&self) -> Option<DoseOverlayParams> {
        self.overlays
            .iter()
            .find(|o| o.visible)
            .map(|o| DoseOverlayParams {
                volume: Arc::clone(&o.volume),
                iop: o.iop,
                alpha: o.alpha,
                display_range: o.display_range,
                colormap: o.colormap,
                dose_stops: Arc::new(o.dose_stops.clone()),
            })
    }
}

/// Bring viewport `vp_idx`'s dose layer up to date and draw it.
///
/// Call right after the slice image is drawn (so the wash sits above the image
/// and below contours, markers and labels). `transform` is the slice image's
/// screen transform for this frame; `dose` the visible dose overlay, if any.
pub(super) fn update_and_draw_dose_layer(
    viewer: &mut MprViewer,
    ctx: &egui::Context,
    painter: &egui::Painter,
    rect: Rect,
    vp_idx: usize,
    transform: Option<ViewportTransform>,
    dose: Option<&DoseOverlayParams>,
) {
    let plane = viewer.viewports[vp_idx].plane;
    let (Some(dose), Some(t), Some(volume)) = (dose, transform, viewer.volume.as_ref()) else {
        viewer.viewports[vp_idx].dose_layer = DoseLayerState::default();
        return;
    };
    let volume = Arc::clone(volume);
    let iop = viewer.iop_or_identity();
    // The slice image shows the rounded cursor index, so the wash is taken on
    // exactly that plane.
    let (dz, dy, dx) = volume.spacing;
    let fixed_mm = match plane {
        Plane::Axial => viewer.cursor.axial_index() as f32 * dz,
        Plane::Coronal => viewer.cursor.coronal_index() as f32 * dy,
        Plane::Sagittal => viewer.cursor.sagittal_index() as f32 * dx,
    };
    let state = &mut viewer.viewports[vp_idx].dose_layer;

    // ── Upload a finished render ─────────────────────────────────────────────
    if let Some(p) = &state.pending {
        match p.rx.try_recv() {
            Ok(img) => {
                let (rect_mm, signature) = (p.rect_mm, p.signature);
                match &mut state.shown {
                    Some(layer) => {
                        layer.tex.set(img, TextureOptions::LINEAR);
                        layer.rect_mm = rect_mm;
                        layer.signature = signature;
                    }
                    None => {
                        state.shown = Some(LayerTexture {
                            tex: ctx.load_texture(
                                TEXTURE_NAMES[vp_idx],
                                img,
                                TextureOptions::LINEAR,
                            ),
                            rect_mm,
                            signature,
                        });
                    }
                }
                state.pending = None;
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => state.pending = None,
        }
    }

    // ── Lay out the texel grid over the visible part of the image ────────────
    // Snapped outward to physical pixels so one texel is one screen pixel.
    let ppp = ctx.pixels_per_point();
    let img_rect = Rect::from_min_size(t.origin, Vec2::new(t.phys_w, t.phys_h) * t.scale);
    let vis = rect.intersect(img_rect);
    if vis.is_positive() {
        let vis = Rect::from_min_max(
            Pos2::new((vis.min.x * ppp).floor(), (vis.min.y * ppp).floor()) / ppp,
            Pos2::new((vis.max.x * ppp).ceil(), (vis.max.y * ppp).ceil()) / ppp,
        );
        let mut w = (vis.width() * ppp).round().max(1.0) as usize;
        let mut h = (vis.height() * ppp).round().max(1.0) as usize;
        let side = w.max(h);
        if side > MAX_LAYER_SIDE {
            w = (w * MAX_LAYER_SIDE).div_ceil(side);
            h = (h * MAX_LAYER_SIDE).div_ceil(side);
        }
        let rect_mm = Rect::from_min_max(
            ((vis.min - t.origin) / t.scale).to_pos2(),
            ((vis.max - t.origin) / t.scale).to_pos2(),
        );

        let signature = layer_signature(dose, &volume, iop, plane, fixed_mm, rect_mm, [w, h], t);
        let up_to_date = state
            .shown
            .as_ref()
            .is_some_and(|l| l.signature == signature);

        // ── Schedule a render ────────────────────────────────────────────────
        if !up_to_date && state.pending.is_none() {
            let col = [iop[0], iop[1], iop[2]];
            let row = [iop[3], iop[4], iop[5]];
            let normal = cross3(col, row);
            let origin = volume.origin;
            // Display-mm (u, v down) → patient mm on this viewport's plane.
            let to_patient = |u: f32, v_raw: f32| -> [f32; 3] {
                let v = if t.v_flip { t.phys_h - v_raw } else { v_raw };
                let (a_col, a_row, a_nrm) = match plane {
                    Plane::Axial => (u, v, fixed_mm),
                    Plane::Coronal => (u, fixed_mm, v),
                    Plane::Sagittal => (fixed_mm, u, v),
                };
                std::array::from_fn(|k| {
                    origin[k] + a_col * col[k] + a_row * row[k] + a_nrm * normal[k]
                })
            };
            let du = rect_mm.width() / w as f32;
            let dv = rect_mm.height() / h as f32;
            let (u0, v0) = (rect_mm.min.x + 0.5 * du, rect_mm.min.y + 0.5 * dv);
            let p00 = to_patient(u0, v0);
            let px = to_patient(u0 + du, v0);
            let py = to_patient(u0, v0 + dv);
            let step_x: [f32; 3] = std::array::from_fn(|k| px[k] - p00[k]);
            let step_y: [f32; 3] = std::array::from_fn(|k| py[k] - p00[k]);

            let (tx, rx) = mpsc::channel();
            state.pending = Some(PendingLayer {
                rx,
                rect_mm,
                signature,
            });
            let dose = dose.clone();
            let ctx = ctx.clone();
            rayon::spawn(move || {
                let img = render_dose_layer(&dose, [w, h], p00, step_x, step_y);
                let _ = tx.send(img);
                ctx.request_repaint();
            });
        }
    }

    // ── Draw ─────────────────────────────────────────────────────────────────
    if let Some(layer) = &state.shown {
        let screen = Rect::from_min_max(
            t.origin + layer.rect_mm.min.to_vec2() * t.scale,
            t.origin + layer.rect_mm.max.to_vec2() * t.scale,
        );
        painter.image(
            layer.tex.id(),
            screen,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
    }
}

/// Everything a rendered layer depends on. A layer whose signature matches the
/// current one is up to date; any change (dose settings, slice, pan, zoom,
/// viewport size, DPI) schedules a re-render.
#[allow(clippy::too_many_arguments)]
fn layer_signature(
    dose: &DoseOverlayParams,
    volume: &Arc<crate::model::ImageVolume>,
    iop: [f32; 6],
    plane: Plane,
    fixed_mm: f32,
    rect_mm: Rect,
    size: [usize; 2],
    t: ViewportTransform,
) -> u64 {
    let mut h = DefaultHasher::new();
    let mut f = |x: f32| x.to_bits().hash(&mut h);
    for x in dose.iop {
        f(x);
    }
    f(dose.alpha);
    f(dose.display_range.0);
    f(dose.display_range.1);
    for s in dose.dose_stops.iter() {
        f(s.dose_gy);
    }
    for x in iop {
        f(x);
    }
    for x in volume.origin {
        f(x);
    }
    f(fixed_mm);
    f(rect_mm.min.x);
    f(rect_mm.min.y);
    f(rect_mm.max.x);
    f(rect_mm.max.y);
    f(t.phys_h);
    (Arc::as_ptr(&dose.volume) as usize).hash(&mut h);
    (dose.colormap as u8).hash(&mut h);
    for s in dose.dose_stops.iter() {
        s.color.to_array().hash(&mut h);
    }
    (Arc::as_ptr(volume) as usize).hash(&mut h);
    (plane as u8).hash(&mut h);
    t.v_flip.hash(&mut h);
    size.hash(&mut h);
    h.finish()
}
