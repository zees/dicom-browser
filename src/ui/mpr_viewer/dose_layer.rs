// ---------------------------------------------------------------------------
// Dose-wash layer for the MPR viewports.
//
// The wash is not baked into the slice image: that would tie it to the image
// grid and blur it with the image's texture filter. Instead each viewport
// renders it as its own transparent texture at screen resolution — sampling the
// dose per physical pixel (trilinear, or nearest-neighbour per the Dose setting)
// — and draws it over the slice, below the contours.
//
// Re-rendering is kept to what actually changed:
// - The texture is placed by its plane-mm rectangle, so panning moves it for
//   free. It is rendered with a margin around the viewport and only re-rendered
//   once the view leaves that margin.
// - It only covers where the dose grid crosses the plane (inside the image),
//   so the dose-free rest of the viewport costs nothing.
// - Slice, zoom, DPI and dose-setting changes do re-render (the `content_key`);
//   until then the previous texture stays on screen.
// ---------------------------------------------------------------------------

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, mpsc};

use egui::{Color32, Pos2, Rect, TextureHandle, TextureOptions, Vec2};

use crate::model::ImageVolume;

use super::MprViewer;
use super::geometry::{cross3, dot3};
use super::slice_extraction::{DoseGridMap, DoseOverlayParams, render_dose_layer};
use super::types::Plane;
use super::viewport_render::ViewportTransform;

/// Largest layer texture side, in texels. The pan margin shrinks to stay within
/// it; only a viewport larger than this renders coarser than screen resolution.
const MAX_LAYER_SIDE: usize = 4096;

/// Margin rendered around the viewport on each side, as a fraction of the
/// viewport's extent along that axis.
const PAN_MARGIN: f32 = 0.5;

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
    /// [`content_key`] the texture was rendered for.
    key: u64,
}

struct PendingLayer {
    rx: mpsc::Receiver<egui::ColorImage>,
    rect_mm: Rect,
    key: u64,
}

impl MprViewer {
    /// Snapshot of the visible dose-wash overlay (the first visible layer).
    /// Cheap: the dose grid is shared by `Arc`, only the stops are copied.
    pub(super) fn dose_overlay_params(&self) -> Option<DoseOverlayParams> {
        self.overlays
            .iter()
            .position(|o| o.visible)
            .and_then(|i| self.overlay_params(i))
    }

    /// Snapshot of dose overlay `i`, visible or not.
    pub(super) fn overlay_params(&self, i: usize) -> Option<DoseOverlayParams> {
        self.overlays.get(i).map(|o| DoseOverlayParams {
            volume: Arc::clone(&o.volume),
            iop: o.iop,
            alpha: o.alpha,
            display_range: o.display_range,
            colormap: o.colormap,
            dose_stops: Arc::new(o.dose_stops.clone()),
            interpolation: self.dose_interpolation,
        })
    }

    /// Dose (Gy) of the visible dose overlay at the patient point `p`, exactly
    /// as the wash shows it there; `None` without a visible overlay or outside
    /// its grid. The single source for every point-dose readout.
    pub(super) fn dose_at_patient(&self, p: [f32; 3]) -> Option<f32> {
        let ov = self.overlays.iter().find(|o| o.visible)?;
        DoseGridMap::from_grid(&ov.volume, ov.iop).dose_at(&ov.volume, self.dose_interpolation, p)
    }
}

/// How display-mm on one viewport relates to patient space: the in-plane
/// axes, the fixed slice and the flip, per the slice image's transform.
/// Shared with the deformation-field overlay (`field_layer`).
#[derive(Clone, Copy)]
pub(super) struct PlaneFrame {
    plane: Plane,
    origin: [f32; 3],
    /// Unit column, row and normal directions of the primary volume.
    dirs: [[f32; 3]; 3],
    fixed_mm: f32,
    v_flip: bool,
    phys_h: f32,
}

impl PlaneFrame {
    /// The frame of viewport `vp_idx` under the slice image's transform `t`;
    /// `None` without a volume.
    pub(super) fn of_viewport(
        viewer: &MprViewer,
        vp_idx: usize,
        t: ViewportTransform,
    ) -> Option<Self> {
        let plane = viewer.viewports[vp_idx].plane;
        let volume = viewer.volume.as_ref()?;
        let iop = viewer.iop_or_identity();
        // The slice image shows the rounded cursor index, so overlays are
        // taken on exactly that plane.
        let geom = &volume.geometry;
        let (dy, dx) = (geom.row_mm(), geom.col_mm());
        let fixed_mm = match plane {
            Plane::Axial => geom.slot_to_mm(viewer.cursor.axial_index() as f32),
            Plane::Coronal => viewer.cursor.coronal_index() as f32 * dy,
            Plane::Sagittal => viewer.cursor.sagittal_index() as f32 * dx,
        };
        let col = [iop[0], iop[1], iop[2]];
        let row = [iop[3], iop[4], iop[5]];
        Some(Self {
            plane,
            origin: volume.origin,
            dirs: [col, row, cross3(col, row)],
            fixed_mm,
            v_flip: t.v_flip,
            phys_h: t.phys_h,
        })
    }

    /// The frame of acquired slot `slot` shown unflipped, as a grid cell
    /// shows it (plan-82).
    pub(super) fn axial_slot(volume: &ImageVolume, iop: [f32; 6], slot: usize) -> Self {
        let col = [iop[0], iop[1], iop[2]];
        let row = [iop[3], iop[4], iop[5]];
        Self {
            plane: Plane::Axial,
            origin: volume.origin,
            dirs: [col, row, cross3(col, row)],
            fixed_mm: volume.geometry.slot_to_mm(slot as f32),
            v_flip: false,
            phys_h: volume.rows() as f32 * volume.geometry.row_mm(),
        }
    }

    /// Unit patient-space directions of screen-right and screen-down.
    pub(super) fn screen_axes(&self) -> ([f32; 3], [f32; 3]) {
        let (u, v) = match self.plane {
            Plane::Axial => (self.dirs[0], self.dirs[1]),
            Plane::Coronal => (self.dirs[0], self.dirs[2]),
            Plane::Sagittal => (self.dirs[1], self.dirs[2]),
        };
        let down = if self.v_flip { v.map(|x| -x) } else { v };
        (u, down)
    }

    /// Display-mm `(u, v down)` → patient mm.
    pub(super) fn display_to_patient(&self, u: f32, v_raw: f32) -> [f32; 3] {
        let v = if self.v_flip {
            self.phys_h - v_raw
        } else {
            v_raw
        };
        let a = match self.plane {
            Plane::Axial => [u, v, self.fixed_mm],
            Plane::Coronal => [u, self.fixed_mm, v],
            Plane::Sagittal => [self.fixed_mm, u, v],
        };
        std::array::from_fn(|i| {
            self.origin[i]
                + a[0] * self.dirs[0][i]
                + a[1] * self.dirs[1][i]
                + a[2] * self.dirs[2][i]
        })
    }

    /// Patient mm → `(u, v_raw, offset from the displayed plane)`.
    fn patient_to_display(&self, p: [f32; 3]) -> (f32, f32, f32) {
        let rel = [
            p[0] - self.origin[0],
            p[1] - self.origin[1],
            p[2] - self.origin[2],
        ];
        let a: [f32; 3] = std::array::from_fn(|k| dot3(rel, self.dirs[k]));
        let (u, v, s) = match self.plane {
            Plane::Axial => (a[0], a[1], a[2]),
            Plane::Coronal => (a[0], a[2], a[1]),
            Plane::Sagittal => (a[1], a[2], a[0]),
        };
        let v_raw = if self.v_flip { self.phys_h - v } else { v };
        (u, v_raw, s - self.fixed_mm)
    }

    /// Display-mm bounding rectangle of the box with patient-mm `corners`
    /// (corner `c` at the high end of axis `k` when bit `k` is set) cut by
    /// this plane, or `None` when the plane misses the box.
    pub(super) fn footprint(&self, corners: [[f32; 3]; 8]) -> Option<Rect> {
        let corners = corners.map(|p| self.patient_to_display(p));
        let mut bounds: Option<Rect> = None;
        let mut add = |u: f32, v: f32| {
            let p = Pos2::new(u, v);
            bounds = Some(bounds.map_or(Rect::from_min_max(p, p), |r| {
                r.union(Rect::from_min_max(p, p))
            }));
        };
        for (u, v, s) in corners {
            if s == 0.0 {
                add(u, v);
            }
        }
        // The 12 box edges join corners differing in exactly one bit.
        for c in 0..8 {
            for k in 0..3 {
                if c & (1 << k) != 0 {
                    continue;
                }
                let (ua, va, sa) = corners[c];
                let (ub, vb, sb) = corners[c | (1 << k)];
                if (sa < 0.0 && sb > 0.0) || (sa > 0.0 && sb < 0.0) {
                    let t = sa / (sa - sb);
                    add(ua + (ub - ua) * t, va + (vb - va) * t);
                }
            }
        }
        bounds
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
    let (Some(dose), Some(t), Some(volume)) = (dose, transform, viewer.volume.as_ref()) else {
        viewer.viewports[vp_idx].dose_layer = DoseLayerState::default();
        return;
    };
    let volume = Arc::clone(volume);
    let iop = viewer.iop_or_identity();
    let Some(frame) = PlaneFrame::of_viewport(viewer, vp_idx, t) else {
        return;
    };
    let ppp = ctx.pixels_per_point();
    let key = content_key(dose, &volume, iop, &frame, t.scale, ppp);
    let state = &mut viewer.viewports[vp_idx].dose_layer;

    // ── Upload a finished render ─────────────────────────────────────────────
    if let Some(p) = &state.pending {
        match p.rx.try_recv() {
            Ok(img) => {
                let (rect_mm, layer_key) = (p.rect_mm, p.key);
                match &mut state.shown {
                    Some(layer) => {
                        layer.tex.set(img, TextureOptions::NEAREST);
                        layer.rect_mm = rect_mm;
                        layer.key = layer_key;
                    }
                    None => {
                        state.shown = Some(LayerTexture {
                            tex: ctx.load_texture(
                                TEXTURE_NAMES[vp_idx],
                                img,
                                TextureOptions::NEAREST,
                            ),
                            rect_mm,
                            key: layer_key,
                        });
                    }
                }
                state.pending = None;
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => state.pending = None,
        }
    }

    // ── What must be covered ─────────────────────────────────────────────────
    // Screen ↔ display-mm: screen = origin + mm · scale.
    let to_mm = |p: Pos2| ((p - t.origin) / t.scale).to_pos2();
    let limit = frame
        .footprint(DoseGridMap::new(dose).footprint_corners())
        .map(|f| f.intersect(t.image_mm))
        .filter(|r| r.is_positive());
    let view_mm = Rect::from_min_max(to_mm(rect.min), to_mm(rect.max));
    let needed = limit
        .map(|l| l.intersect(view_mm))
        .filter(|r| r.is_positive());

    match needed {
        None => {
            // Nothing of the dose is on screen. A layer for other content (e.g.
            // the previous slice) must not linger, as no render will replace it.
            if state.shown.as_ref().is_some_and(|l| l.key != key) {
                state.shown = None;
            }
        }
        Some(needed) => {
            let covered = state
                .shown
                .as_ref()
                .is_some_and(|l| l.key == key && l.rect_mm.contains_rect(needed));
            if !covered && state.pending.is_none() {
                let limit = limit.unwrap_or(needed);
                state.pending = Some(schedule_render(
                    ctx, dose, &frame, t, ppp, needed, view_mm, limit, key,
                ));
            }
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

/// Lay out a texel grid over `needed` plus the pan margin (within `limit`) and
/// start rendering it on the rayon pool.
#[allow(clippy::too_many_arguments)]
fn schedule_render(
    ctx: &egui::Context,
    dose: &DoseOverlayParams,
    frame: &PlaneFrame,
    t: ViewportTransform,
    ppp: f32,
    needed: Rect,
    view_mm: Rect,
    limit: Rect,
    key: u64,
) -> PendingLayer {
    // Physical pixels per mm, reduced only if even `needed` exceeds the cap.
    let px_per_mm = t.scale * ppp;
    let needed_px = needed.size().max_elem() * px_per_mm;
    let texels_per_mm = px_per_mm / (needed_px / MAX_LAYER_SIDE as f32).max(1.0);

    // Margin per axis: a fraction of the view, shrunk to keep within the cap.
    let budget_mm = MAX_LAYER_SIDE as f32 / texels_per_mm;
    let margin = Vec2::new(
        (view_mm.width() * PAN_MARGIN).min(((budget_mm - needed.width()) * 0.5).max(0.0)),
        (view_mm.height() * PAN_MARGIN).min(((budget_mm - needed.height()) * 0.5).max(0.0)),
    );
    let target = needed.expand2(margin).intersect(limit);

    // Snap outward to physical pixels at the current placement: one texel per
    // screen pixel. The texture is filtered NEAREST, so after a pan leaves it
    // off by a fraction of a pixel it stays crisp instead of being resampled.
    let screen_min = (t.origin + target.min.to_vec2() * t.scale) * ppp;
    let screen_max = (t.origin + target.max.to_vec2() * t.scale) * ppp;
    let snapped_min = Pos2::new(screen_min.x.floor(), screen_min.y.floor()) / ppp;
    let snapped_max = Pos2::new(screen_max.x.ceil(), screen_max.y.ceil()) / ppp;
    let rect_mm = Rect::from_min_max(
        ((snapped_min - t.origin) / t.scale).to_pos2(),
        ((snapped_max - t.origin) / t.scale).to_pos2(),
    );
    let w = ((rect_mm.width() * texels_per_mm).round() as usize).clamp(1, MAX_LAYER_SIDE);
    let h = ((rect_mm.height() * texels_per_mm).round() as usize).clamp(1, MAX_LAYER_SIDE);

    // Patient position of texel (0, 0)'s centre and the per-texel steps.
    let du = rect_mm.width() / w as f32;
    let dv = rect_mm.height() / h as f32;
    let (u0, v0) = (rect_mm.min.x + 0.5 * du, rect_mm.min.y + 0.5 * dv);
    let p00 = frame.display_to_patient(u0, v0);
    let px = frame.display_to_patient(u0 + du, v0);
    let py = frame.display_to_patient(u0, v0 + dv);
    let step_x: [f32; 3] = std::array::from_fn(|k| px[k] - p00[k]);
    let step_y: [f32; 3] = std::array::from_fn(|k| py[k] - p00[k]);

    let (tx, rx) = mpsc::channel();
    let dose = dose.clone();
    let ctx = ctx.clone();
    rayon::spawn(move || {
        let img = render_dose_layer(&dose, [w, h], p00, step_x, step_y);
        let _ = tx.send(img);
        ctx.request_repaint();
    });
    PendingLayer { rx, rect_mm, key }
}

/// The dose wash over acquired slot `slot`, for a grid cell (plan-82): the
/// part of the slice the dose grid crosses, sampled on the image's own pixel
/// pitch so it is independent of the cell's zoom. Returns the image and the
/// display-mm rectangle it covers (display mm (0, 0) = the centre of the first
/// pixel, v down), or `None` when the dose misses this slice.
pub(super) fn native_dose_layer(
    dose: &DoseOverlayParams,
    volume: &ImageVolume,
    iop: [f32; 6],
    slot: usize,
) -> Option<(egui::ColorImage, Rect)> {
    let frame = PlaneFrame::axial_slot(volume, iop, slot);
    let (dy, dx) = (volume.geometry.row_mm(), volume.geometry.col_mm());
    let image_mm = super::slice_extraction::slice_image_rect_mm(
        Plane::Axial,
        &volume.geometry,
        volume.cols() as f32 * dx,
        frame.phys_h,
        false,
    );
    let rect_mm = frame
        .footprint(DoseGridMap::new(dose).footprint_corners())?
        .intersect(image_mm);
    if !rect_mm.is_positive() {
        return None;
    }
    let texel_mm = dx.min(dy).max(1e-3);
    let w = ((rect_mm.width() / texel_mm).ceil() as usize).clamp(1, MAX_LAYER_SIDE);
    let h = ((rect_mm.height() / texel_mm).ceil() as usize).clamp(1, MAX_LAYER_SIDE);
    let (du, dv) = (rect_mm.width() / w as f32, rect_mm.height() / h as f32);
    let (u0, v0) = (rect_mm.min.x + 0.5 * du, rect_mm.min.y + 0.5 * dv);
    let p00 = frame.display_to_patient(u0, v0);
    let px = frame.display_to_patient(u0 + du, v0);
    let py = frame.display_to_patient(u0, v0 + dv);
    let step_x: [f32; 3] = std::array::from_fn(|k| px[k] - p00[k]);
    let step_y: [f32; 3] = std::array::from_fn(|k| py[k] - p00[k]);
    Some((
        render_dose_layer(dose, [w, h], p00, step_x, step_y),
        rect_mm,
    ))
}

/// Everything a rendered layer's *pixels* depend on — dose settings, the plane
/// (slice), zoom and DPI — but not where the view is panned to: a layer with a
/// matching key stays valid wherever it still covers the view.
fn content_key(
    dose: &DoseOverlayParams,
    volume: &Arc<crate::model::ImageVolume>,
    iop: [f32; 6],
    frame: &PlaneFrame,
    scale: f32,
    ppp: f32,
) -> u64 {
    let mut h = DefaultHasher::new();
    dose.signature().hash(&mut h);
    let mut f = |x: f32| x.to_bits().hash(&mut h);
    for x in iop {
        f(x);
    }
    for x in volume.origin {
        f(x);
    }
    f(frame.fixed_mm);
    f(frame.phys_h);
    f(scale);
    f(ppp);
    (Arc::as_ptr(volume) as usize).hash(&mut h);
    (frame.plane as u8).hash(&mut h);
    frame.v_flip.hash(&mut h);
    h.finish()
}

impl DoseOverlayParams {
    /// Everything that changes how the wash looks: the dose grid (identity and
    /// orientation), opacity, display range, colormap, every colour stop's
    /// dose and colour, and the sampling mode. Views that cache a rendered wash re-render when it
    /// changes.
    pub(super) fn signature(&self) -> u64 {
        let mut h = DefaultHasher::new();
        let mut f = |x: f32| x.to_bits().hash(&mut h);
        for x in self.iop {
            f(x);
        }
        f(self.alpha);
        f(self.display_range.0);
        f(self.display_range.1);
        for s in self.dose_stops.iter() {
            f(s.dose_gy);
        }
        (Arc::as_ptr(&self.volume) as usize).hash(&mut h);
        (self.colormap as u8).hash(&mut h);
        self.interpolation.hash(&mut h);
        for s in self.dose_stops.iter() {
            s.color.to_array().hash(&mut h);
        }
        h.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DoseInterpolation;
    use crate::model::Colormap;

    const IDENTITY: [f32; 6] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];

    /// A 20×20 CT, 1 mm pixels, slots at z = 0 … 4 mm.
    fn ct() -> ImageVolume {
        ImageVolume::uniform(
            ndarray::Array3::zeros((5, 20, 20)),
            (1.0, 1.0, 1.0),
            [0.0; 3],
            Some(IDENTITY),
            Some("CT".to_owned()),
        )
    }

    /// A 4×4×2 dose grid of 1 Gy with its first voxel centre at (5, 5, 1):
    /// it covers x, y ∈ [4.5, 8.5] and z ∈ [0.5, 2.5].
    fn dose() -> DoseOverlayParams {
        DoseOverlayParams {
            volume: Arc::new(ImageVolume::uniform(
                ndarray::Array3::from_elem((2, 4, 4), 1.0),
                (1.0, 1.0, 1.0),
                [5.0, 5.0, 1.0],
                Some(IDENTITY),
                Some("RTDOSE".to_owned()),
            )),
            iop: IDENTITY,
            alpha: 1.0,
            display_range: (0.0, 1.0),
            colormap: Colormap::Hot,
            dose_stops: Arc::new(Vec::new()),
            interpolation: DoseInterpolation::Nearest,
        }
    }

    #[test]
    fn a_grid_cell_wash_covers_only_where_the_dose_crosses_its_slice() {
        let (ct, dose) = (ct(), dose());
        // Slices outside the dose grid's slab get no wash at all.
        assert!(native_dose_layer(&dose, &ct, IDENTITY, 0).is_none());
        assert!(native_dose_layer(&dose, &ct, IDENTITY, 3).is_none());
        // Inside: the footprint, in display mm (pixel-centre origin), at the
        // image's own pixel pitch.
        let (img, rect_mm) = native_dose_layer(&dose, &ct, IDENTITY, 2).expect("crosses");
        let want = Rect::from_min_max(Pos2::new(4.5, 4.5), Pos2::new(8.5, 8.5));
        assert!(
            (rect_mm.min - want.min).length() < 1e-4 && (rect_mm.max - want.max).length() < 1e-4,
            "{rect_mm:?}"
        );
        assert_eq!(img.size, [4, 4]);
    }
}
