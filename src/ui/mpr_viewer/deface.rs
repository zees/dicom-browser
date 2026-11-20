//! The defacing tool of the MPR viewer (plan-57 §5): a cut plane and a dental
//! block, positioned with handles in the three views, previewed on a masked
//! copy of the volume, and handed to the anonymize tab as patient-mm geometry.
//!
//! The viewer only **authors** the geometry. The masking itself happens per
//! instance in the de-identification engine, on stored pixels; the preview
//! goes through the same [`RowMasker`](crate::model::deface::RowMasker), so
//! what is shown is what is written.
//!
//! # Frames
//!
//! The shapes live in the viewer's display frame — mm along the volume's own
//! axes, voxel `(0, 0, 0)` at zero (see [`VolumeFrame`]). They cross into
//! patient mm exactly once on the way out ([`MprViewer::deface_spec`]) and once
//! on the way in ([`DefaceTool::attach`], applied when the volume exists).

use std::sync::{Arc, mpsc};

use egui::{Color32, CursorIcon, Pos2, Rect, Shape, Stroke, Vec2};

use crate::app::TabId;
use crate::model::ImageVolume;
use crate::model::deface::{
    CutPlane, DefaceSpec, DentalBlock, FillPolicy, VolumeFrame, block_half_planes, clip_convex,
    cross, cut_half_plane, dot, masks, normalize, preview_mask, sub,
};

use super::MprViewer;
use super::types::{PaneDirtyFlags, Plane};
use super::viewport_render::ViewportTransform;

const PLANE_COLOR: Color32 = Color32::from_rgb(255, 90, 90);
const BLOCK_COLOR: Color32 = Color32::from_rgb(255, 160, 60);
const REMOVED_TINT: Color32 = Color32::from_rgba_premultiplied(90, 20, 20, 90);
const BLOCK_TINT: Color32 = Color32::from_rgba_premultiplied(90, 50, 10, 80);
const HANDLE_RADIUS: f32 = 6.0;
const HIT_PX: f32 = 7.0;
/// Below this, a face or a plane is seen edge-on in a view and has no line to
/// grab there.
const EDGE_ON: f64 = 0.2;

/// What a press on a handle grabbed.
#[derive(Clone, Copy, Debug)]
enum Drag {
    /// Move the plane along its normal.
    PlaneLine,
    /// Tilt the plane about the view's axis, around the other handle.
    PlaneTilt { pivot: [f64; 3] },
    /// Move the block within the view.
    BlockMove { last: [f64; 3] },
    /// Move one face of the block: axis `k`, `+1` or `−1` side.
    BlockFace { k: usize, sign: f64 },
    /// Turn the block about the view's axis; `None` until the first frame of
    /// the drag has recorded where the pointer started.
    BlockRotate { last_angle: Option<f64> },
}

/// The hover target a press would grab, found while drawing.
#[derive(Clone, Copy, Debug)]
pub(super) struct Hit(Drag);

/// What a viewer asks the app to do with its geometry.
pub(crate) struct DefaceOutgoing {
    /// The anonymize tab to send it to; `None` opens one on the study.
    pub target: Option<TabId>,
    pub spec: DefaceSpec,
}

/// The operator looked at this viewer's series and confirmed it shows no
/// face (Strict, a frame without Body Part Examined).
pub(crate) struct NoFaceConfirmation {
    /// The anonymize tab that asked.
    pub target: TabId,
    /// The primary series' original FrameOfReferenceUID.
    pub for_uid: String,
}

pub(crate) struct DefaceTool {
    pub active: bool,
    /// Display frame (see the module docs).
    pub plane: Option<CutPlane>,
    pub block: Option<DentalBlock>,
    pub preview: bool,
    /// The anonymize tab this viewer authors for, when opened from one.
    pub target: Option<TabId>,
    /// Whether `target` is still open, refreshed every frame by the tab view.
    pub target_open: bool,
    /// The target runs the Strict preset and cannot tell from the header
    /// whether this frame shows a face: offer *Confirm: no face*.
    pub offer_no_face: bool,
    /// The primary series' FrameOfReferenceUID, from its first instance.
    pub frame_of_reference_uid: Option<String>,
    pub status: Option<String>,
    drag: Option<Drag>,
    /// A patient-mm spec to load once the volume exists, and whether to turn
    /// the preview on with it.
    pending_load: Option<(DefaceSpec, bool)>,
    /// The shapes changed since the preview copy was built.
    changed: bool,
    /// While the preview is shown: the volume it replaced and the copy shown.
    original: Option<Arc<ImageVolume>>,
    copy: Option<Arc<ImageVolume>>,
    building: Option<mpsc::Receiver<ImageVolume>>,
    outgoing: Option<DefaceOutgoing>,
    no_face: Option<NoFaceConfirmation>,
}

impl DefaceTool {
    pub fn new() -> Self {
        Self {
            active: false,
            plane: None,
            block: None,
            preview: false,
            target: None,
            target_open: false,
            offer_no_face: false,
            frame_of_reference_uid: None,
            status: None,
            drag: None,
            pending_load: None,
            changed: false,
            original: None,
            copy: None,
            building: None,
            outgoing: None,
            no_face: None,
        }
    }

    /// Point this viewer at an anonymize tab and optionally load a spec into
    /// it (plan-57 §6). The spec is applied once the volume exists.
    pub fn attach(&mut self, target: TabId, spec: Option<DefaceSpec>, preview: bool) {
        self.target = Some(target);
        self.active = true;
        if let Some(spec) = spec {
            self.pending_load = Some((spec, preview));
        }
    }

    pub fn has_shapes(&self) -> bool {
        self.plane.is_some() || self.block.is_some()
    }

    /// The preview copy is on screen.
    pub fn preview_shown(&self) -> bool {
        self.copy.is_some()
    }

    pub fn preview_building(&self) -> bool {
        self.building.is_some()
    }

    /// What the viewer asked the app for this frame.
    pub(crate) fn take_outgoing(&mut self) -> Option<DefaceOutgoing> {
        self.outgoing.take()
    }

    /// The *Confirm: no face* the operator gave this frame, if any.
    pub(crate) fn take_no_face(&mut self) -> Option<NoFaceConfirmation> {
        self.no_face.take()
    }

    /// The shapes, as one spec in the display frame — the predicate the
    /// display-only clips use.
    fn display_spec(&self) -> DefaceSpec {
        DefaceSpec {
            frame_of_reference_uid: String::new(),
            plane: self.plane,
            block: self.block,
            fill: FillPolicy::Air,
        }
    }

    pub(super) fn touched(&mut self) {
        self.changed = true;
    }
}

impl Default for DefaceTool {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Frames and views
// ---------------------------------------------------------------------------

impl MprViewer {
    /// The display frame of the primary volume. While the preview is shown,
    /// the copy has the same geometry, so either serves.
    pub(super) fn deface_frame(&self) -> Option<VolumeFrame> {
        let v = self.volume.as_ref()?;
        let iop = self.iop_or_identity();
        Some(VolumeFrame::from_iop(
            v.origin.map(f64::from),
            iop.map(f64::from),
        ))
    }

    /// The authored geometry as a patient-mm spec of the primary series'
    /// frame of reference — the one place it leaves the display frame.
    pub(crate) fn deface_spec(&self) -> Option<DefaceSpec> {
        let for_uid = self.deface.frame_of_reference_uid.as_deref()?;
        if !self.deface.has_shapes() {
            return None;
        }
        Some(self.deface_frame()?.spec_to_patient(
            self.deface.plane,
            self.deface.block,
            for_uid,
            FillPolicy::Air,
        ))
    }

    /// The patient-mm spec while the preview is on screen, for the display
    /// clips that work in patient mm (the 3-D structure meshes).
    pub(super) fn deface_preview_patient_spec(&self) -> Option<DefaceSpec> {
        if !self.deface.preview_shown() {
            return None;
        }
        Some(self.deface_frame()?.spec_to_patient(
            self.deface.plane,
            self.deface.block,
            "",
            FillPolicy::Air,
        ))
    }

    /// The display-frame predicate while the preview is shown, for the 2-D
    /// contour overlays.
    pub(super) fn deface_preview_display_spec(&self) -> Option<DefaceSpec> {
        self.deface
            .preview_shown()
            .then(|| self.deface.display_spec())
    }

    /// Tell the anonymize tab this frame shows no face. Needs the target, the
    /// frame of reference and the loaded volume the operator looked at.
    pub(super) fn deface_confirm_no_face(&mut self) {
        match (
            self.deface.target,
            self.deface.frame_of_reference_uid.clone(),
            self.volume.is_some(),
        ) {
            (Some(target), Some(for_uid), true) => {
                self.deface.no_face = Some(NoFaceConfirmation { target, for_uid });
                self.deface.status = None;
            }
            _ => {
                self.deface.status = Some(
                    "Cannot confirm yet: wait until the series is loaded and its frame \
                     of reference is known."
                        .to_owned(),
                );
            }
        }
    }

    /// Send the geometry to the anonymize tab (or open one).
    pub(super) fn deface_send(&mut self) {
        match self.deface_spec() {
            Some(spec) => {
                self.deface.outgoing = Some(DefaceOutgoing {
                    target: self.deface.target,
                    spec,
                });
                self.deface.status = None;
            }
            None => {
                self.deface.status = Some(
                    "Nothing to send: add a plane or a block, and wait for the series' \
                     frame of reference."
                        .to_owned(),
                );
            }
        }
    }
}

/// One viewport's mapping between screen and display mm.
#[derive(Clone, Copy)]
struct View {
    /// Display axes shown as screen u, screen v, and the one through the view.
    axes: (usize, usize, usize),
    /// The displayed slice along the through-axis, display mm.
    w: f64,
    t: ViewportTransform,
}

impl View {
    fn new(viewer: &MprViewer, plane: Plane, t: ViewportTransform) -> Self {
        let geom = viewer.volume.as_ref().map(|v| &v.geometry);
        let (dy, dx) = geom.map_or((1.0, 1.0), |g| (g.row_mm(), g.col_mm()));
        let c = viewer.cursor;
        let axial_mm = geom.map_or(c.axial_index() as f32, |g| {
            g.slot_to_mm(c.axial_index() as f32)
        });
        let (axes, w) = match plane {
            Plane::Axial => ((0, 1, 2), axial_mm),
            Plane::Coronal => ((0, 2, 1), c.coronal_index() as f32 * dy),
            Plane::Sagittal => ((1, 2, 0), c.sagittal_index() as f32 * dx),
        };
        Self {
            axes,
            w: w as f64,
            t,
        }
    }

    fn screen_to_display(&self, pos: Pos2) -> [f64; 3] {
        let (iu, iv, iw) = self.axes;
        let u = (pos.x - self.t.origin.x) / self.t.scale;
        let v_raw = (pos.y - self.t.origin.y) / self.t.scale;
        let v = if self.t.v_flip {
            self.t.phys_h - v_raw
        } else {
            v_raw
        };
        let mut p = [0.0; 3];
        p[iu] = u as f64;
        p[iv] = v as f64;
        p[iw] = self.w;
        p
    }

    /// Screen → display mm as `p = o + x·ux + y·uy`, for the 2-D half-plane
    /// helpers of the model.
    fn affine(&self) -> ([f64; 3], [f64; 3], [f64; 3]) {
        let o = self.screen_to_display(Pos2::ZERO);
        let ux = sub(self.screen_to_display(Pos2::new(1.0, 0.0)), o);
        let uy = sub(self.screen_to_display(Pos2::new(0.0, 1.0)), o);
        (o, ux, uy)
    }

    /// The axis through the view.
    fn through(&self) -> [f64; 3] {
        let mut e = [0.0; 3];
        e[self.axes.2] = 1.0;
        e
    }

    fn image_rect(&self) -> Rect {
        Rect::from_min_max(
            self.t.origin + self.t.image_mm.min.to_vec2() * self.t.scale,
            self.t.origin + self.t.image_mm.max.to_vec2() * self.t.scale,
        )
    }
}

fn rect_poly(r: Rect) -> Vec<[f64; 2]> {
    [
        r.left_top(),
        r.right_top(),
        r.right_bottom(),
        r.left_bottom(),
    ]
    .iter()
    .map(|p| [p.x as f64, p.y as f64])
    .collect()
}

fn to_pos(p: [f64; 2]) -> Pos2 {
    Pos2::new(p[0] as f32, p[1] as f32)
}

fn eval(h: (f64, f64, f64), p: Pos2) -> f64 {
    h.0 * p.x as f64 + h.1 * p.y as f64 + h.2
}

/// The visible piece of the line `h = 0` inside `r`.
fn line_in_rect(h: (f64, f64, f64), r: Rect) -> Option<(Pos2, Pos2)> {
    let (a, b, _) = h;
    let n2 = a * a + b * b;
    if n2 < 1e-18 {
        return None;
    }
    let center = r.center();
    let f = eval(h, center);
    let x0 = [center.x as f64 - f * a / n2, center.y as f64 - f * b / n2];
    let len = n2.sqrt();
    let d = [-b / len, a / len];
    let big = (r.width() + r.height()) as f64 * 2.0;
    // Liang–Barsky against the rect.
    let (mut t0, mut t1) = (-big, big);
    for (p, q) in [
        (-d[0], x0[0] - r.min.x as f64),
        (d[0], r.max.x as f64 - x0[0]),
        (-d[1], x0[1] - r.min.y as f64),
        (d[1], r.max.y as f64 - x0[1]),
    ] {
        if p.abs() < 1e-12 {
            if q < 0.0 {
                return None;
            }
        } else {
            let t = q / p;
            if p < 0.0 {
                t0 = t0.max(t);
            } else {
                t1 = t1.min(t);
            }
        }
    }
    (t1 > t0).then(|| {
        (
            to_pos([x0[0] + t0 * d[0], x0[1] + t0 * d[1]]),
            to_pos([x0[0] + t1 * d[0], x0[1] + t1 * d[1]]),
        )
    })
}

fn seg_dist(p: Pos2, a: Pos2, b: Pos2) -> f32 {
    let ab = b - a;
    let t = ((p - a).dot(ab) / ab.length_sq().max(1e-6)).clamp(0.0, 1.0);
    (p - (a + ab * t)).length()
}

/// Rotate `v` about the unit axis `k` by `angle` (Rodrigues).
fn rotate(v: [f64; 3], k: [f64; 3], angle: f64) -> [f64; 3] {
    let (s, c) = angle.sin_cos();
    let kxv = cross(k, v);
    let kdv = dot(k, v);
    std::array::from_fn(|i| v[i] * c + kxv[i] * s + k[i] * kdv * (1.0 - c))
}

// ---------------------------------------------------------------------------
// 2-D overlay and handles
// ---------------------------------------------------------------------------

/// Where the plane's handles sit in this view: the visible line, inset.
fn plane_handles(view: &View, half: (f64, f64, f64)) -> Option<(Pos2, Pos2, Pos2, Pos2)> {
    let (e0, e1) = line_in_rect(half, view.image_rect())?;
    let h0 = e0 + (e1 - e0) * 0.12;
    let h1 = e1 - (e1 - e0) * 0.12;
    Some((e0, e1, h0, h1))
}

/// Draw the shapes in one viewport and find what a press would grab.
pub(super) fn draw_overlay(
    painter: &egui::Painter,
    ui: &egui::Ui,
    rect: Rect,
    viewer: &MprViewer,
    plane: Plane,
    t: ViewportTransform,
) -> Option<Hit> {
    let tool = &viewer.deface;
    if !tool.active || !tool.has_shapes() {
        return None;
    }
    let view = View::new(viewer, plane, t);
    let (o, ux, uy) = view.affine();
    let image = view.image_rect();
    let hover = ui
        .input(|i| i.pointer.hover_pos())
        .filter(|p| rect.contains(*p));
    let mut hit: Option<(f32, Drag)> = None;
    let mut offer = |d: f32, drag: Drag| {
        if d <= HIT_PX && hit.is_none_or(|(best, _)| d < best) {
            hit = Some((d, drag));
        }
    };

    // ── Block ───────────────────────────────────────────────────────────────
    if let Some(block) = &tool.block {
        let faces = block_half_planes(block, o, ux, uy);
        let poly = clip_convex(rect_poly(image.expand(4000.0)), &faces);
        if poly.len() >= 3 {
            let pts: Vec<Pos2> = poly.iter().copied().map(to_pos).collect();
            painter.add(Shape::convex_polygon(
                pts.clone(),
                BLOCK_TINT,
                Stroke::new(1.5, BLOCK_COLOR),
            ));
            // Rotation knob off the upper-right corner.
            let centroid = pts.iter().fold(Vec2::ZERO, |a, p| a + p.to_vec2()) / pts.len() as f32;
            let corner = *pts
                .iter()
                .max_by(|a, b| (a.x - a.y).total_cmp(&(b.x - b.y)))
                .expect("non-empty");
            let knob = corner + (corner - centroid.to_pos2()).normalized() * 12.0;
            painter.circle_stroke(knob, HANDLE_RADIUS - 1.0, Stroke::new(1.5, BLOCK_COLOR));
            if let Some(hp) = hover {
                offer((hp - knob).length(), Drag::BlockRotate { last_angle: None });
                // Faces seen as edges here. `g` is in mm; `|∇g|` in mm per
                // pixel, so `g / |∇g|` is the distance in pixels.
                let scale = view.t.scale as f64;
                let tolerance_mm = HIT_PX as f64 / scale;
                for (j, face) in faces.iter().enumerate() {
                    let ab = (face.0 * face.0 + face.1 * face.1).sqrt();
                    if ab * scale < EDGE_ON {
                        continue;
                    }
                    let near = (eval(*face, hp).abs() / ab) as f32;
                    // Along the edge, not on its extension past a corner.
                    let within = faces
                        .iter()
                        .enumerate()
                        .all(|(i, f)| i == j || eval(*f, hp) <= tolerance_mm);
                    if within {
                        offer(
                            near + 0.5,
                            Drag::BlockFace {
                                k: j / 2,
                                sign: if j % 2 == 0 { 1.0 } else { -1.0 },
                            },
                        );
                    }
                }
                if faces.iter().all(|f| eval(*f, hp) <= 0.0) {
                    offer(
                        HIT_PX - 0.1,
                        Drag::BlockMove {
                            last: view.screen_to_display(hp),
                        },
                    );
                }
            }
        }
    }

    // ── Plane ───────────────────────────────────────────────────────────────
    if let Some(half) = cut_half_plane(tool.plane.as_ref(), o, ux, uy) {
        let removed = clip_convex(rect_poly(image), &[half]);
        if removed.len() >= 3 {
            painter.add(Shape::convex_polygon(
                removed.iter().copied().map(to_pos).collect(),
                REMOVED_TINT,
                Stroke::NONE,
            ));
        }
        let edge_on = (half.0 * half.0 + half.1 * half.1).sqrt() * (view.t.scale as f64);
        if edge_on >= EDGE_ON
            && let Some((e0, e1, h0, h1)) = plane_handles(&view, half)
        {
            painter.line_segment([e0, e1], Stroke::new(2.0, PLANE_COLOR));
            for h in [h0, h1] {
                painter.circle_filled(h, HANDLE_RADIUS, PLANE_COLOR);
                painter.circle_stroke(h, HANDLE_RADIUS, Stroke::new(1.0, Color32::WHITE));
            }
            if let Some(hp) = hover {
                offer(
                    (hp - h0).length() - 1.0,
                    Drag::PlaneTilt {
                        pivot: view.screen_to_display(h1),
                    },
                );
                offer(
                    (hp - h1).length() - 1.0,
                    Drag::PlaneTilt {
                        pivot: view.screen_to_display(h0),
                    },
                );
                offer(seg_dist(hp, e0, e1) + 0.5, Drag::PlaneLine);
            }
        }
    }

    let hit = hit.map(|(_, d)| Hit(d));
    if hit.is_some() && tool.drag.is_none() {
        ui.ctx().set_cursor_icon(CursorIcon::Grab);
    }
    hit
}

/// Claim a press on a handle and follow the drag. Returns `true` while the
/// tool owns the left button, so the caller skips its pan.
#[allow(clippy::too_many_arguments)]
pub(super) fn handle_drag(
    ui: &egui::Ui,
    response: &egui::Response,
    viewer: &mut MprViewer,
    rect: Rect,
    plane: Plane,
    t: Option<ViewportTransform>,
    hit: Option<Hit>,
    dirty: &mut PaneDirtyFlags,
) -> bool {
    if !viewer.deface.active {
        viewer.deface.drag = None;
        return false;
    }
    let pressed_here = ui.input(|i| {
        i.pointer.primary_pressed() && i.pointer.press_origin().is_some_and(|p| rect.contains(p))
    });
    if pressed_here
        && viewer.deface.drag.is_none()
        && let Some(Hit(drag)) = hit
    {
        viewer.deface.drag = Some(drag);
    }
    if !ui.input(|i| i.pointer.primary_down()) {
        if viewer.deface.drag.take().is_some() {
            // Drag released: the preview catches up now, not per frame.
            viewer.deface.changed = true;
        }
        return false;
    }
    let Some(drag) = viewer.deface.drag else {
        return false;
    };
    ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
    let (Some(t), Some(pos)) = (
        t,
        response
            .interact_pointer_pos()
            .or_else(|| ui.input(|i| i.pointer.hover_pos())),
    ) else {
        return true;
    };
    if !response.dragged_by(egui::PointerButton::Primary) {
        return true;
    }
    let view = View::new(viewer, plane, t);
    let m = view.screen_to_display(pos);
    let tool = &mut viewer.deface;
    match drag {
        Drag::PlaneLine => {
            if let Some(p) = tool.plane.as_mut() {
                let s = dot(p.normal, sub(m, p.point));
                p.point = std::array::from_fn(|i| p.point[i] + s * p.normal[i]);
            }
        }
        Drag::PlaneTilt { pivot } => {
            if let Some(p) = tool.plane.as_mut() {
                let d = sub(m, pivot);
                let e = view.through();
                // The in-view direction perpendicular to the dragged line.
                let perp = cross(e, d);
                let len = dot(perp, perp).sqrt();
                if len > 1.0 {
                    let n_e = dot(p.normal, e);
                    let n_in: [f64; 3] = std::array::from_fn(|i| p.normal[i] - n_e * e[i]);
                    let mag = dot(n_in, n_in).sqrt();
                    let mut dir: [f64; 3] = std::array::from_fn(|i| perp[i] / len);
                    if dot(dir, n_in) < 0.0 {
                        dir = dir.map(|v| -v);
                    }
                    p.normal = normalize(std::array::from_fn(|i| dir[i] * mag + n_e * e[i]));
                    p.point = pivot;
                }
            }
        }
        Drag::BlockMove { last } => {
            if let Some(b) = tool.block.as_mut() {
                let d = sub(m, last);
                b.center = std::array::from_fn(|i| b.center[i] + d[i]);
            }
            tool.drag = Some(Drag::BlockMove { last: m });
        }
        Drag::BlockFace { k, sign } => {
            if let Some(b) = tool.block.as_mut() {
                let a = b.axes[k];
                let s = dot(a, sub(m, b.center));
                let h = b.half[k];
                // The opposite face stays where it is.
                let (lo, hi) = if sign > 0.0 { (-h, s) } else { (s, h) };
                if hi - lo >= 2.0 {
                    b.half[k] = (hi - lo) / 2.0;
                    let shift = (hi + lo) / 2.0;
                    b.center = std::array::from_fn(|i| b.center[i] + shift * a[i]);
                }
            }
        }
        Drag::BlockRotate { last_angle } => {
            if let Some(b) = tool.block.as_mut() {
                let (iu, iv, _) = view.axes;
                let rel = sub(m, b.center);
                let angle = rel[iv].atan2(rel[iu]);
                // The first frame of a drag only records the angle.
                if let Some(last_angle) = last_angle {
                    let delta = angle - last_angle;
                    // A rotation in the (u, v) plane is one about u × v.
                    let mut ue = [0.0; 3];
                    ue[iu] = 1.0;
                    let mut ve = [0.0; 3];
                    ve[iv] = 1.0;
                    let axis = cross(ue, ve);
                    b.axes = b.axes.map(|a| normalize(rotate(a, axis, delta)));
                }
                tool.drag = Some(Drag::BlockRotate {
                    last_angle: Some(angle),
                });
            }
        }
    }
    dirty.mark_all();
    true
}

// ---------------------------------------------------------------------------
// 3-D overlay
// ---------------------------------------------------------------------------

/// The plane as a translucent quad clipped to the volume bounds and the block
/// as a wireframe, projected by `project` (patient mm → screen).
pub(super) fn draw_overlay_3d(
    viewer: &MprViewer,
    painter: &egui::Painter,
    project: impl Fn([f32; 3]) -> Option<Pos2>,
) {
    let tool = &viewer.deface;
    if !tool.active {
        return;
    }
    let (Some(frame), Some(vol)) = (viewer.deface_frame(), viewer.volume.as_ref()) else {
        return;
    };
    let geom = &vol.geometry;
    let ext = [
        (vol.cols().saturating_sub(1)) as f64 * geom.col_mm() as f64,
        (vol.rows().saturating_sub(1)) as f64 * geom.row_mm() as f64,
        geom.span_mm() as f64,
    ];
    let to_screen = |p: [f64; 3]| project(frame.point_to_patient(p).map(|v| v as f32));

    if let Some(plane) = &tool.plane {
        let pts = plane_box_polygon(plane, ext);
        let screen: Option<Vec<Pos2>> = pts.iter().map(|p| to_screen(*p)).collect();
        if let Some(screen) = screen
            && screen.len() >= 3
        {
            painter.add(Shape::convex_polygon(
                screen,
                Color32::from_rgba_unmultiplied(255, 90, 90, 60),
                Stroke::new(1.5, PLANE_COLOR),
            ));
        }
    }
    if let Some(b) = &tool.block {
        let corner = |sx: f64, sy: f64, sz: f64| -> [f64; 3] {
            std::array::from_fn(|i| {
                b.center[i]
                    + sx * b.half[0] * b.axes[0][i]
                    + sy * b.half[1] * b.axes[1][i]
                    + sz * b.half[2] * b.axes[2][i]
            })
        };
        let signs = [-1.0, 1.0];
        let mut corners = Vec::with_capacity(8);
        for &sx in &signs {
            for &sy in &signs {
                for &sz in &signs {
                    corners.push(to_screen(corner(sx, sy, sz)));
                }
            }
        }
        // Corners differing in one sign are joined.
        for i in 0..8usize {
            for bit in [1usize, 2, 4] {
                let j = i ^ bit;
                if j > i
                    && let (Some(a), Some(b)) = (corners[i], corners[j])
                {
                    painter.line_segment([a, b], Stroke::new(1.5, BLOCK_COLOR));
                }
            }
        }
    }
}

/// The plane's intersection with the box `[0, ext]`, ordered around its
/// centre.
fn plane_box_polygon(plane: &CutPlane, ext: [f64; 3]) -> Vec<[f64; 3]> {
    let f = |p: [f64; 3]| dot(plane.normal, sub(p, plane.point));
    let mut pts = Vec::new();
    for axis in 0..3 {
        let (a, b) = ((axis + 1) % 3, (axis + 2) % 3);
        for &ca in &[0.0, ext[a]] {
            for &cb in &[0.0, ext[b]] {
                let mut p0 = [0.0; 3];
                p0[a] = ca;
                p0[b] = cb;
                let mut p1 = p0;
                p1[axis] = ext[axis];
                let (f0, f1) = (f(p0), f(p1));
                if (f0 <= 0.0) != (f1 <= 0.0) {
                    let t = f0 / (f0 - f1);
                    pts.push(std::array::from_fn(|i| p0[i] + t * (p1[i] - p0[i])));
                }
            }
        }
    }
    if pts.len() < 3 {
        return pts;
    }
    let c: [f64; 3] =
        std::array::from_fn(|i| pts.iter().map(|p| p[i]).sum::<f64>() / pts.len() as f64);
    let seed = if plane.normal[0].abs() < 0.9 {
        [1.0, 0.0, 0.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    let u = normalize(cross(plane.normal, seed));
    let v = cross(plane.normal, u);
    pts.sort_by(|p, q| {
        let ap = dot(sub(*p, c), v).atan2(dot(sub(*p, c), u));
        let aq = dot(sub(*q, c), v).atan2(dot(sub(*q, c), u));
        ap.total_cmp(&aq)
    });
    pts
}

// ---------------------------------------------------------------------------
// Preview (§5.3)
// ---------------------------------------------------------------------------

impl MprViewer {
    /// Keep the preview copy in step: load a pending spec, start a rebuild
    /// after a change, swap a finished copy in, and put the original back
    /// when the preview is turned off. Called once per frame.
    pub(super) fn sync_deface(&mut self, ctx: &egui::Context) {
        if let Some((spec, preview)) = self.deface.pending_load.take() {
            match self.deface_frame() {
                Some(frame) => {
                    let (plane, block) = frame.spec_from_patient(&spec);
                    self.deface.plane = plane;
                    self.deface.block = block;
                    self.deface.active = true;
                    self.deface.preview = preview;
                    self.deface.changed = true;
                }
                None => self.deface.pending_load = Some((spec, preview)),
            }
        }

        // The volume was replaced behind the preview's back (a reload): the
        // copy is stale and the original is not the one to put back.
        if let Some(copy) = &self.deface.copy
            && !self.volume.as_ref().is_some_and(|v| Arc::ptr_eq(v, copy))
        {
            self.deface.copy = None;
            self.deface.original = None;
            self.deface.changed = true;
        }

        let wanted = self.deface.active && self.deface.preview && self.deface.has_shapes();
        if !wanted {
            self.deface.building = None;
            self.restore_original_volume();
            return;
        }

        if let Some(rx) = &self.deface.building {
            match rx.try_recv() {
                Ok(volume) => {
                    self.deface.building = None;
                    if self.deface.original.is_none() {
                        self.deface.original = self.volume.clone();
                    }
                    let copy = Arc::new(volume);
                    self.deface.copy = Some(Arc::clone(&copy));
                    self.volume = Some(copy);
                    self.after_volume_swap();
                }
                Err(mpsc::TryRecvError::Empty) => ctx.request_repaint(),
                Err(mpsc::TryRecvError::Disconnected) => self.deface.building = None,
            }
        }

        let first = self.deface.copy.is_none() && self.deface.building.is_none();
        if (self.deface.changed || first)
            && self.deface.drag.is_none()
            && self.deface.building.is_none()
        {
            let base = self.deface.original.clone().or_else(|| self.volume.clone());
            let (Some(base), Some(frame)) = (base, self.deface_frame()) else {
                return;
            };
            let spec =
                frame.spec_to_patient(self.deface.plane, self.deface.block, "", FillPolicy::Air);
            let iop = self.iop_or_identity().map(f64::from);
            let (tx, rx) = mpsc::channel();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(masked_copy(&base, &spec, iop));
                ctx.request_repaint();
            });
            self.deface.building = Some(rx);
            self.deface.changed = false;
        }
    }

    fn restore_original_volume(&mut self) {
        let (Some(original), Some(copy)) = (self.deface.original.take(), self.deface.copy.take())
        else {
            self.deface.original = None;
            self.deface.copy = None;
            return;
        };
        if self.volume.as_ref().is_some_and(|v| Arc::ptr_eq(v, &copy)) {
            self.volume = Some(original);
            self.after_volume_swap();
        }
    }

    /// Slices, the beam's-eye view and the 3-D surfaces re-read the volume.
    fn after_volume_swap(&mut self) {
        for vp in &mut self.viewports {
            vp.invalidate();
        }
        self.invalidate_bev();
        self.three_d_state.invalidate();
    }
}

/// A copy of `base` with every removed voxel set to air in the volume's
/// units: −1000 HU for CT, no signal (0) otherwise — as the writer fills.
fn masked_copy(base: &ImageVolume, spec: &DefaceSpec, iop: [f64; 6]) -> ImageVolume {
    let (nz, ny, nx) = (base.n_slices(), base.rows(), base.cols());
    let geom = &base.geometry;
    let slice_offsets: Vec<f64> = (0..nz).map(|z| geom.slot_to_mm(z as f32) as f64).collect();
    let mask = preview_mask(
        spec,
        base.origin.map(f64::from),
        iop,
        (geom.row_mm() as f64, geom.col_mm() as f64),
        &slice_offsets,
        (ny, nx),
    );
    let air = if base
        .modality
        .as_deref()
        .is_some_and(|m| m.eq_ignore_ascii_case("CT"))
    {
        -1000.0
    } else {
        0.0
    };
    let mut data = base.data.clone();
    for ((z, y, x), v) in data.indexed_iter_mut() {
        if mask[(z * ny + y) * nx + x] {
            *v = air;
        }
    }
    base.with_data(data)
}

// ---------------------------------------------------------------------------
// Default placement (§5.4)
// ---------------------------------------------------------------------------

/// The body, sampled: display-mm positions of voxels above the body
/// threshold — −500 HU on CT, an Otsu split otherwise.
fn body_points(vol: &ImageVolume) -> Vec<[f64; 3]> {
    let (nz, ny, nx) = (vol.n_slices(), vol.rows(), vol.cols());
    let geom = &vol.geometry;
    let (dy, dx) = (geom.row_mm(), geom.col_mm());
    let ct = vol
        .modality
        .as_deref()
        .is_some_and(|m| m.eq_ignore_ascii_case("CT"));
    // Every other voxel in each direction is plenty for a starting position.
    let step = 2;
    let threshold = if ct {
        -500.0
    } else {
        otsu(vol.data.iter().step_by(7).copied())
    };
    let mut out = Vec::new();
    for z in (0..nz).step_by(step) {
        for y in (0..ny).step_by(step) {
            for x in (0..nx).step_by(step) {
                if vol.data[[z, y, x]] > threshold {
                    out.push([
                        x as f64 * dx as f64,
                        y as f64 * dy as f64,
                        geom.slot_to_mm(z as f32) as f64,
                    ]);
                }
            }
        }
    }
    out
}

/// Otsu's threshold over a sample.
fn otsu(values: impl Iterator<Item = f32>) -> f32 {
    let values: Vec<f32> = values.filter(|v| v.is_finite()).collect();
    let (lo, hi) = values
        .iter()
        .fold((f32::INFINITY, f32::NEG_INFINITY), |(a, b), &v| {
            (a.min(v), b.max(v))
        });
    if values.is_empty() || hi <= lo {
        return lo;
    }
    const BINS: usize = 256;
    let mut hist = [0usize; BINS];
    let width = (hi - lo) / BINS as f32;
    for &v in &values {
        hist[(((v - lo) / width) as usize).min(BINS - 1)] += 1;
    }
    let total = values.len() as f64;
    let sum_all: f64 = hist
        .iter()
        .enumerate()
        .map(|(i, &c)| i as f64 * c as f64)
        .sum();
    let (mut w0, mut sum0, mut best, mut best_i) = (0.0, 0.0, 0.0, 0usize);
    for (i, &c) in hist.iter().enumerate() {
        w0 += c as f64;
        if w0 == 0.0 || w0 == total {
            continue;
        }
        sum0 += i as f64 * c as f64;
        let m0 = sum0 / w0;
        let m1 = (sum_all - sum0) / (total - w0);
        let between = w0 * (total - w0) * (m0 - m1) * (m0 - m1);
        if between > best {
            best = between;
            best_i = i;
        }
    }
    lo + (best_i as f32 + 1.0) * width
}

/// Head height used to find the mouth when nothing better is known (mm).
const HEAD_HEIGHT_MM: f64 = 230.0;

impl MprViewer {
    /// *Add plane*: perpendicular to A-P, 40 mm behind the most anterior point
    /// of the head, normal pointing anterior. A start, never a claim.
    pub(super) fn deface_add_plane(&mut self) {
        let Some((frame, body)) = self.deface_body() else {
            return;
        };
        let anterior = frame.dir_from_patient([0.0, -1.0, 0.0]);
        let superior = frame.dir_from_patient([0.0, 0.0, 1.0]);
        let head = head_points(&body, superior);
        let (point, normal) = match max_along(&head, anterior) {
            Some(front) => {
                let c = centroid(&head);
                let shift = front - 40.0 - dot(c, anterior);
                (
                    std::array::from_fn(|i| c[i] + shift * anterior[i]),
                    anterior,
                )
            }
            None => (self.deface_volume_center(), anterior),
        };
        self.deface.plane = Some(CutPlane { point, normal });
        self.deface.active = true;
        self.deface.changed = true;
    }

    /// *Add block*: 70 × 40 × 35 mm (L-R × A-P × S-I) at 75 % of the way
    /// from the top of the head to the chin, centred 20 mm behind the skin.
    pub(super) fn deface_add_block(&mut self) {
        let Some((frame, body)) = self.deface_body() else {
            return;
        };
        let left = frame.dir_from_patient([1.0, 0.0, 0.0]);
        let anterior = frame.dir_from_patient([0.0, -1.0, 0.0]);
        let superior = frame.dir_from_patient([0.0, 0.0, 1.0]);
        let center = match max_along(&body, superior) {
            Some(top) => {
                let level = top - 0.75 * HEAD_HEIGHT_MM;
                let slab: Vec<[f64; 3]> = body
                    .iter()
                    .copied()
                    .filter(|p| (dot(*p, superior) - level).abs() <= 10.0)
                    .collect();
                match max_along(&slab, anterior) {
                    Some(front) => {
                        let lr = dot(centroid(&slab), left);
                        let ap = front - 20.0;
                        std::array::from_fn(|i| {
                            lr * left[i] + ap * anterior[i] + level * superior[i]
                        })
                    }
                    None => self.deface_volume_center(),
                }
            }
            None => self.deface_volume_center(),
        };
        self.deface.block = Some(DentalBlock {
            center,
            axes: [left, anterior, superior],
            half: [35.0, 20.0, 17.5],
        });
        self.deface.active = true;
        self.deface.changed = true;
    }

    fn deface_body(&self) -> Option<(VolumeFrame, Vec<[f64; 3]>)> {
        let frame = self.deface_frame()?;
        let vol = self.deface.original.as_ref().or(self.volume.as_ref())?;
        Some((frame, body_points(vol)))
    }

    fn deface_volume_center(&self) -> [f64; 3] {
        self.volume
            .as_ref()
            .map(|v| {
                let g = &v.geometry;
                // Centre of the slice image's extent (half a slot beyond the
                // outer slices, like the image).
                let (lo, _) = g.slot_bounds_mm(0);
                let (_, hi) = g.slot_bounds_mm(v.n_slices().saturating_sub(1));
                [
                    v.cols() as f64 * g.col_mm() as f64 / 2.0,
                    v.rows() as f64 * g.row_mm() as f64 / 2.0,
                    ((lo + hi) / 2.0) as f64,
                ]
            })
            .unwrap_or([0.0; 3])
    }
}

/// The top `HEAD_HEIGHT_MM` of the body.
fn head_points(body: &[[f64; 3]], superior: [f64; 3]) -> Vec<[f64; 3]> {
    let Some(top) = max_along(body, superior) else {
        return Vec::new();
    };
    body.iter()
        .copied()
        .filter(|p| dot(*p, superior) >= top - HEAD_HEIGHT_MM)
        .collect()
}

fn max_along(points: &[[f64; 3]], dir: [f64; 3]) -> Option<f64> {
    points
        .iter()
        .map(|p| dot(*p, dir))
        .max_by(|a, b| a.total_cmp(b))
}

fn centroid(points: &[[f64; 3]]) -> [f64; 3] {
    let n = points.len().max(1) as f64;
    std::array::from_fn(|i| points.iter().map(|p| p[i]).sum::<f64>() / n)
}

/// Whether a display-mm point is removed, for the 2-D contour clip.
pub(super) fn display_masks(spec: &DefaceSpec, p: [f32; 3]) -> bool {
    masks(spec, p.map(f64::from))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plane_box_polygon_is_a_slab_section() {
        let plane = CutPlane {
            point: [5.0, 5.0, 5.0],
            normal: [0.0, 1.0, 0.0],
        };
        let poly = plane_box_polygon(&plane, [10.0, 10.0, 10.0]);
        assert_eq!(poly.len(), 4);
        assert!(poly.iter().all(|p| (p[1] - 5.0).abs() < 1e-9));
    }

    #[test]
    fn otsu_splits_two_clusters() {
        let values = (0..100).map(|i| if i < 50 { 0.0 } else { 100.0 });
        let t = otsu(values);
        assert!(t > 0.0 && t <= 100.0, "{t}");
    }

    #[test]
    fn line_in_rect_crosses_the_rect() {
        let r = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(100.0, 50.0));
        // x = 30
        let (a, b) = line_in_rect((1.0, 0.0, -30.0), r).unwrap();
        assert!((a.x - 30.0).abs() < 1e-3 && (b.x - 30.0).abs() < 1e-3);
        assert!((a.y - b.y).abs() > 49.0);
        assert!(line_in_rect((1.0, 0.0, -300.0), r).is_none());
    }
}
