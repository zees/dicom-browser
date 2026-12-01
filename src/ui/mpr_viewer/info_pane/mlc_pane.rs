use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

use egui::{Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2};

use super::super::MprViewer;
use super::super::body_region;
use super::super::linac_room;
use super::super::orientation_figure::FigureBody;
use super::super::rt_images::BeamRtImage;
use super::super::structure_cache;
use super::super::types::{MlcBackground, PaneDirtyFlags, RoiShadowCache, RoiShadowMsg, ShadowKey};
use super::{TAB_STROKE, TEXT_PRIMARY, TEXT_SECONDARY};
use crate::model::{RtImage2d, rt_image_to_iso_plane};

pub(super) fn show_mlc_beam_selector(viewer: &mut MprViewer, ui: &mut Ui) {
    let Some(rt_plan) = viewer.rt_plan.as_ref() else {
        return;
    };
    let beam_choices: Vec<(usize, String)> = rt_plan
        .beams
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let mut label = if b.name.is_empty() {
                format!("Beam {}", b.number)
            } else {
                format!("{} ({})", b.name, b.number)
            };
            let delivery = b.treatment_delivery_type.trim();
            if delivery.eq_ignore_ascii_case("TREATMENT") {
                label.push_str(" - Tx");
            } else if delivery.eq_ignore_ascii_case("SETUP") {
                label.push_str(" - Setup");
            } else if !delivery.is_empty() {
                label.push_str(" - ");
                label.push_str(delivery);
            }
            (i, label)
        })
        .collect();
    if beam_choices.is_empty() {
        return;
    }
    let selected = viewer
        .bev_state
        .active_beam
        .min(beam_choices.len().saturating_sub(1));
    let sel_label = beam_choices
        .get(selected)
        .map(|(_, l)| l.clone())
        .unwrap_or_default();
    // Truncate: a long beam name would otherwise widen the box past the sidebar
    // and inflate `available_width()` for the widgets below it.
    egui::ComboBox::from_id_salt("mlc_beam_sel")
        .selected_text(sel_label)
        .width(ui.available_width())
        .truncate()
        .show_ui(ui, |ui| {
            for (idx, label) in &beam_choices {
                if ui
                    .selectable_label(viewer.bev_state.active_beam == *idx, label)
                    .clicked()
                {
                    viewer.set_active_beam(*idx);
                }
            }
        });

    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.checkbox(&mut viewer.bev_state.mlc_full_leaves, "Full leaves")
            .on_hover_text(
                "Draw every leaf at its full length, as the MLC viewer does.\n\
                 Off: only the leaves that move during the beam are drawn, faded \
                 back from their tips so they do not cover the anatomy.",
            );
        ui.separator();
        for (mode, label, tip) in [
            (
                MlcBackground::Image,
                "Image",
                "The reconstructed slice in the beam's isocenter plane, with the ROIs cut by that same plane.",
            ),
            (
                MlcBackground::RoiProjection,
                "ROIs",
                "No image: every visible ROI drawn as the shadow it casts on the isocenter plane — its whole extent as the beam sees it, not a cross-section.",
            ),
        ] {
            let active = viewer.bev_state.mlc_background == mode;
            if ui
                .selectable_label(active, RichText::new(label).small().color(TEXT_PRIMARY))
                .on_hover_text(tip)
                .clicked()
                && !active
            {
                viewer.bev_state.mlc_background = mode;
            }
        }
    });

    // Control-point scrubber. The pane itself steps on plain scroll, which is
    // one control point per notch and says nothing about where in the beam that
    // is; the slider is the whole beam at once, with the current point read out
    // above it in the plan's own 1-based numbering.
    let cp_count = viewer
        .active_beam()
        .map_or(0, |beam| beam.control_points.len());
    if cp_count > 1 {
        let mut cp = viewer.bev_state.active_control_point.min(cp_count - 1);
        ui.add_space(4.0);
        ui.label(
            RichText::new(format!("CP {} / {}", cp + 1, cp_count))
                .small()
                .color(TEXT_SECONDARY),
        );
        // The rail spans the sidebar — the number is on the line above rather
        // than in a drag box, which at this width would leave no rail worth
        // dragging — but stops a hair inside it: a widget wider than the region
        // inflates `available_width()` for everything laid out below it.
        ui.spacing_mut().slider_width = (ui.available_width() - 4.0).max(40.0);
        if ui
            .add(
                egui::Slider::new(&mut cp, 0..=cp_count - 1)
                    .show_value(false)
                    .handle_shape(egui::style::HandleShape::Rect { aspect_ratio: 0.5 }),
            )
            .on_hover_text("Scrub through the beam's control points.")
            .changed()
        {
            viewer.set_bev_control_point(cp);
        }
    }
}

/// Beam-geometry-keyed ROI shadows for [`MlcBackground::RoiProjection`].
/// Returns `true` once every visible ROI's outline is the current geometry's.
///
/// Projecting a reconstructed mesh costs a few milliseconds for an ordinary ROI
/// and around twenty for a body-sized one, so it happens on a worker, never on
/// the UI thread, and the outlines already on screen stay there until their
/// replacements land. A control point that changes the geometry therefore lags
/// by however long the projection takes, and never blinks.
/// Move every outline the worker has finished into the cache it was projected
/// for, and let go of the channel once that worker is done.
fn take_delivery(cache: &mut RoiShadowCache) {
    let Some(rx) = cache.pending.as_ref() else {
        return;
    };
    loop {
        match rx.try_recv() {
            // Structure index is identity: the outline is stored at the index it
            // was projected for, never pushed in arrival order.
            Ok(msg) => {
                if let Some(slot) = cache.per_structure.get_mut(msg.index) {
                    *slot = Some(msg.segments);
                }
            }
            Err(mpsc::TryRecvError::Empty) => return,
            // Disconnected: that worker is done, whether or not it covered every
            // structure the current frame wants.
            Err(mpsc::TryRecvError::Disconnected) => {
                cache.pending = None;
                return;
            }
        }
    }
}

fn ensure_roi_shadows(
    viewer: &mut MprViewer,
    ctx: &egui::Context,
    iso: [f32; 3],
    right: [f32; 3],
    up: [f32; 3],
    beam_dir: [f32; 3],
    sad_mm: Option<f32>,
) -> bool {
    let (mask_dims, mask_spacing) = viewer
        .structures
        .masks
        .as_ref()
        .map_or(((0, 0, 0), (0.0, 0.0, 0.0)), |m| (m.dims, m.resolution_mm));
    let key = ShadowKey {
        mask_generation: viewer.structures.build_generation,
        mask_dims,
        mask_spacing: [
            mask_spacing.0.to_bits(),
            mask_spacing.1.to_bits(),
            mask_spacing.2.to_bits(),
        ],
        structure_count: viewer.structures.len(),
        iso: iso.map(f32::to_bits),
        right: right.map(f32::to_bits),
        up: up.map(f32::to_bits),
        beam_dir: beam_dir.map(f32::to_bits),
        sad: sad_mm.map_or(0, f32::to_bits),
    };

    // Structures whose mesh has not been reconstructed yet are simply not part
    // of this job; the mask generation is in the key, so they are picked up by
    // the job the next build triggers.
    let jobs: Vec<(
        usize,
        Arc<crate::ui::mpr_viewer::structure_mesh::StructureMesh>,
    )> = viewer
        .structures
        .iter()
        .enumerate()
        .filter(|(_, s)| s.visible)
        .filter_map(|(si, _)| {
            viewer
                .structures
                .masks
                .as_ref()
                .and_then(|m| m.per_structure.get(si))
                .and_then(|o| o.as_ref())
                .map(|mesh| (si, Arc::clone(mesh)))
        })
        .collect();

    let count = viewer.structures.len();
    // Delivery first, before the key is even looked at. An outline that arrived
    // since the last frame belongs to the geometry the cache is holding, and if
    // that geometry has just been superseded it becomes the stand-in the new one
    // is drawn against — dropping the channel unread instead would freeze the
    // stand-ins at whatever the last settled geometry was, which is exactly what
    // "the leaves move and the ROIs sit still" looked like.
    if let Some(cache) = viewer.bev_state.mlc_roi_shadows.as_mut() {
        take_delivery(cache);
    }

    let restart = match viewer.bev_state.mlc_roi_shadows.as_mut() {
        Some(cache) if cache.key == key => {
            let settled = jobs
                .iter()
                .all(|(si, _)| cache.per_structure.get(*si).is_some_and(Option::is_some));
            if settled {
                // Nothing left to wait for: release the worker's channel and the
                // stand-in outlines it was covering for.
                cache.pending = None;
                cache.previous = Vec::new();
                return true;
            }
            if cache.pending.is_some() {
                ctx.request_repaint();
                return false;
            }
            // Something this geometry's worker never saw: a structure switched
            // on since it started, or a mesh that finished reconstructing after
            // it did. Only the missing ones are projected — the filter below
            // drops the rest.
            true
        }
        // The geometry moved but the structures did not: what is on screen is
        // still a picture of these ROIs, so it stays up as a stand-in.
        Some(cache) if cache.key.same_structures(&key) => {
            let mut previous = std::mem::take(&mut cache.previous);
            previous.resize_with(count, || None);
            for (si, slot) in cache.per_structure.iter_mut().enumerate() {
                if let Some(segments) = slot.take() {
                    previous[si] = Some(segments);
                }
            }
            // Whatever is still being projected is for a geometry nobody is
            // looking at any more.
            cache.cancel.store(true, Ordering::Relaxed);
            cache.pending = None;
            cache.key = key;
            cache.per_structure = vec![None; count];
            cache.previous = previous;
            true
        }
        // A different set of structures: the old outlines describe something
        // else and are dropped rather than shown.
        _ => {
            viewer.bev_state.mlc_roi_shadows = Some(RoiShadowCache {
                key,
                per_structure: vec![None; count],
                previous: Vec::new(),
                pending: None,
                cancel: Arc::new(AtomicBool::new(false)),
            });
            true
        }
    };

    if restart {
        // Started at once, on every change, with no settling delay. Waiting for
        // the geometry to hold still meant a scrolled wheel or a dragged slider
        // never started a job at all — the leaves moved and the outlines sat
        // still — whereas a job started now is cancelled within a chunk of
        // triangles if it turns out to be premature. The ROIs that project in
        // about a frame therefore keep up with the aperture, and only the ones
        // too big to finish between frames wait for a pause.
        let (tx, rx) = mpsc::channel::<RoiShadowMsg>();
        let mut jobs = jobs;
        let cancel = Arc::new(AtomicBool::new(false));
        if let Some(cache) = viewer.bev_state.mlc_roi_shadows.as_mut() {
            jobs.retain(|(si, _)| cache.per_structure.get(*si).is_none_or(Option::is_none));
            // Smallest first: most ROIs project in a few milliseconds and appear
            // at once, leaving only a body contour to arrive late, rather than
            // every outline waiting behind the largest one.
            jobs.sort_by_key(|(_, mesh)| mesh.triangles.len());
            cache.cancel.store(true, Ordering::Relaxed);
            cache.cancel = Arc::clone(&cancel);
            cache.pending = Some(rx);
        }
        let ctx = ctx.clone();
        rayon::spawn(move || {
            // One structure at a time, each rasterized across the whole pool.
            // Running the structures in parallel *as well* was the wrong shape:
            // the pool is the bottleneck either way, so it did not finish the
            // set any sooner, but it interleaved them — every outline then
            // landed at the end together instead of the small ones appearing
            // straight away. Smallest first, so the picture fills in from the
            // ROIs that cost a millisecond and only a body contour arrives late.
            for (index, mesh) in jobs {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                let Some(segments) = structure_cache::beam_shadow_segments(
                    &mesh, iso, right, up, beam_dir, sad_mm, &cancel,
                ) else {
                    return;
                };
                // A send that fails means the UI has moved on; the rest of this
                // job's work is wasted either way.
                if tx.send(RoiShadowMsg { index, segments }).is_err() {
                    return;
                }
                ctx.request_repaint();
            }
        });
    }
    false
}

/// Draw `img` as a textured quad in the beam's isocenter plane. The map is
/// affine, so its four corners carry the whole picture; the texture is
/// uploaded once per SOP UID and kept in `BevState`.
fn paint_rt_image(
    viewer: &mut MprViewer,
    ctx: &egui::Context,
    painter: &egui::Painter,
    img: &RtImage2d,
    to_screen: impl Fn(f32, f32) -> Pos2,
) {
    let Some(map) = rt_image_to_iso_plane(img) else {
        return;
    };
    let options = viewer.slice_texture_options();
    let tex = viewer
        .bev_state
        .rt_image_tex
        .entry(img.sop_uid.clone())
        .or_insert_with(|| {
            ctx.load_texture(
                format!("rt_image_{}", img.sop_uid),
                rt_image_color(img),
                options,
            )
        });
    // Pixel edges, not centres: the quad covers every pixel whole.
    let (c1, r1) = (img.cols as f32 - 0.5, img.rows as f32 - 0.5);
    let corners = [
        ((-0.5, -0.5), (0.0, 0.0)),
        ((c1, -0.5), (1.0, 0.0)),
        ((-0.5, r1), (0.0, 1.0)),
        ((c1, r1), (1.0, 1.0)),
    ];
    let mut mesh = egui::Mesh::with_texture(tex.id());
    for ((col, row), (u, v)) in corners {
        let [x, y] = map.map(col, row);
        mesh.vertices.push(egui::epaint::Vertex {
            pos: to_screen(x, y),
            uv: Pos2::new(u, v),
            color: Color32::WHITE,
        });
    }
    mesh.indices.extend_from_slice(&[0, 1, 2, 2, 1, 3]);
    painter.add(egui::Shape::Mesh(Arc::new(mesh)));
}

/// The image windowed to grey, inverted where its photometric interpretation
/// and intensity sign say so.
fn rt_image_color(img: &RtImage2d) -> egui::ColorImage {
    let (center, width) = img.window;
    let lo = center - width / 2.0;
    let width = width.max(1e-6);
    let gray: Vec<u8> = img
        .pixels
        .iter()
        .map(|&p| {
            let g = ((p as f64 - lo) / width).clamp(0.0, 1.0);
            let g = if img.invert { 1.0 - g } else { g };
            (g * 255.0).round() as u8
        })
        .collect();
    egui::ColorImage::from_gray([img.cols, img.rows], &gray)
}

pub(super) fn render_mlc_view(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    _vol_dims: Option<(usize, usize, usize)>,
    _geom: &crate::model::VolumeGeometry,
    _dirty: &mut PaneDirtyFlags,
) {
    use super::super::bev;

    let Some(vol) = viewer.volume.as_ref().map(Arc::clone) else {
        ui.label(
            RichText::new("No image volume.")
                .small()
                .italics()
                .color(TEXT_SECONDARY),
        );
        return;
    };
    if viewer.rt_plan.is_none() {
        ui.label(
            RichText::new("No RT Plan.")
                .small()
                .italics()
                .color(TEXT_SECONDARY),
        );
        return;
    };

    let Some(beam) = viewer.active_beam().cloned() else {
        ui.label(
            RichText::new("No beam selected.")
                .small()
                .italics()
                .color(TEXT_SECONDARY),
        );
        return;
    };

    let iop = viewer.iop_or_identity();
    let cp_idx = viewer
        .bev_state
        .active_control_point
        .min(beam.control_points.len().saturating_sub(1));
    let cp = beam.control_points[cp_idx].clone();
    let iso_center = bev::beam_reference_isocenter(&beam, &vol, iop);
    let patient_position = viewer.patient_position(Some(&beam));
    // Whether that came from the data or is the HFS assumption — the overlay
    // names the position either way, and must not pass the assumption off as a
    // statement.
    let patient_position_stated = viewer.stated_patient_position(Some(&beam)).is_some();
    let projection =
        bev::compute_bev_projection(&vol, iop, &cp, patient_position, Some(iso_center));

    // Jaws: use current CP, fall back to first CP that has the data.
    let jaws_x = cp
        .jaws_x_mm
        .or_else(|| beam.control_points.iter().find_map(|c| c.jaws_x_mm));
    let jaws_y = cp
        .jaws_y_mm
        .or_else(|| beam.control_points.iter().find_map(|c| c.jaws_y_mm));

    // View extent driven by MLC boundaries and jaws — the union over the layers,
    // which may differ in height on a stacked MLC.
    let mlc_max = beam
        .mlc
        .as_ref()
        .and_then(|m| {
            m.layers
                .iter()
                .flat_map(|l| l.leaf_boundaries_mm.iter())
                .fold(None, |a: Option<f32>, &b| {
                    Some(a.map_or(b.abs(), |x| x.max(b.abs())))
                })
        })
        .unwrap_or(100.0);
    let jaw_max = [
        jaws_x.map(|j| j[0].abs().max(j[1].abs())),
        jaws_y.map(|j| j[0].abs().max(j[1].abs())),
    ]
    .iter()
    .flatten()
    .cloned()
    .fold(0.0f32, f32::max);
    let base_extent = mlc_max.max(jaw_max).max(50.0) * 1.15;
    let mlc_zoom = viewer.bev_state.mlc_view_zoom;
    let view_extent = (base_extent / mlc_zoom.max(0.01)).max(1.0);

    // iso_center_mm is in absolute patient LPS space.  Structure masks store
    // coordinates shifted by vol.origin (origin-relative), so we must subtract
    // vol.origin before sampling the occupancy lattice.
    let vol_origin = vol.origin;
    let iso = {
        let a = projection.iso_center_mm;
        [
            a[0] - vol_origin[0],
            a[1] - vol_origin[1],
            a[2] - vol_origin[2],
        ]
    };
    // Pre-collimation beam-frame axes: anatomy is sampled in this frame so
    // structures appear in their natural orientation.  The BLD field aperture
    // (leaves / jaws) is then drawn rotated by the collimator angle so the
    // 45° BLD rotation is visually obvious.
    let right_beam = projection.right_beam;
    let up_beam = projection.up_beam;
    let coll_deg = projection.collimator_angle_deg;
    let coll_rad = coll_deg.to_radians();
    let cos_c = coll_rad.cos();
    let sin_c = coll_rad.sin();

    // Snapshot beam/CP info for the overlay label.
    let cp_count = beam.control_points.len();
    let gantry_deg = cp.gantry_angle_deg;
    let support_deg = cp.patient_support_angle_deg;
    let mlc_def = beam.mlc.clone();
    let mlc_positions = cp.mlc_leaf_positions_mm.clone();
    // Leaves parked at the same position for the whole beam are clutter in this
    // overlay — they hide the anatomy behind them without saying anything about
    // the delivery — so only the moving ones are drawn. `None` (a static field,
    // or leaf data that cannot be compared) draws them all.
    //
    // *Full leaves* overrides that and draws the collimator the way the
    // standalone MLC viewer does: every leaf, as a hard outline running the
    // whole length of its travel, which is what a reader comparing this picture
    // against that one wants. It costs the view-through the gradient buys, so
    // it is a choice rather than the default.
    let moving_leaves = beam.moving_leaves_per_layer();
    let full_leaves = viewer.bev_state.mlc_full_leaves;
    // Drawn back twice the farthest travel, so a leaf that has crossed the
    // midline still spans the field — the same sizing the MLC viewer uses.
    let outline_leaf_len = (crate::ui::mlc_view::max_leaf_travel(&beam) * 2.0).max(20.0);
    let roi_projection = viewer.bev_state.mlc_background == MlcBackground::RoiProjection;
    // Every layer, all in one colour, drawn straight on top of each other — a
    // stacked MLC then reads as a conventional one whose leaves happen to
    // overlap, which is what this pane wants: its job is the aperture against
    // the anatomy, and a second hue plus a dashed outline turned that into a
    // drawing of the collimator instead. The hover tooltip still names the layer
    // when a leaf is asked about, and the overlay says how many layers there
    // are, so a stacked drawing is never read as a single-layer beam.

    // Allocate the full available content rect.
    let rect = ui.available_rect_before_wrap();
    let response = ui.allocate_rect(rect, Sense::click_and_drag());
    let painter = ui.painter_at(rect);

    if rect.width() < 4.0 || rect.height() < 4.0 {
        return;
    }

    // ── Beam-plane oblique MPR texture (background) ──────────────────────────
    // Render at max(w,h) with a proportionally larger extent so the image fills
    // the full rect rather than leaving dark strips beside a min-side square.
    // The painter is already clipped to rect, so the oversize square is trimmed.
    //
    // In ROI-projection mode nothing is reconstructed at all: the request is
    // skipped rather than rendered and hidden, so switching the image off also
    // stops the worker that produces it. The slice is invalidated on every beam
    // and control-point change regardless of which pane asked for it, so the
    // texture is rebuilt correctly when the image comes back.
    painter.rect_filled(rect, 0.0, Color32::from_gray(8));
    if !roi_projection {
        let min_side = rect.width().min(rect.height());
        let max_side = rect.width().max(rect.height());
        let tex_view_extent = view_extent * max_side / min_side;
        // In physical pixels, so a scaled (HiDPI) display isn't shown an
        // upscaled image. Capped to bound the per-render cost.
        let side_px = ((max_side * ui.ctx().pixels_per_point()) as usize).min(4096);
        viewer.ensure_beam_plane_texture(ui.ctx(), side_px, tex_view_extent);

        if let Some(tex) = viewer.bev_state.beam_plane_tex.as_ref().map(|t| t.id()) {
            let tex_rect = egui::Rect::from_center_size(rect.center(), Vec2::splat(max_side));
            let uv = egui::Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
            painter.image(tex, tex_rect, uv, Color32::WHITE);
        }
    }

    let scale = rect.width().min(rect.height()) / (2.0 * view_extent);
    if scale <= 0.0 {
        return;
    }
    let cx = rect.center().x;
    let cy = rect.center().y;

    // Coordinate transforms: beam (u_mm, v_mm) ↔ screen pixels.
    let to_screen =
        move |u_mm: f32, v_mm: f32| -> Pos2 { Pos2::new(cx + u_mm * scale, cy - v_mm * scale) };
    let hover_pos = ui
        .input(|i| i.pointer.hover_pos())
        .filter(|p| rect.contains(*p));

    // ── RT Image under the ROI shadows (plan-53) ─────────────────────────────
    // Only in ROI mode, where nothing else fills the background. The beam's
    // referenced images are asked for the first time this mode shows the beam;
    // the image receptor frame turns with the gantry but not the collimator,
    // so the image lands in the same pre-collimation frame as the shadows.
    let rt_image = if roi_projection {
        viewer.request_beam_rt_images(beam.number);
        let choice = viewer.beam_rt_image(&beam, cp_idx);
        if let BeamRtImage::Show(img) = &choice {
            paint_rt_image(viewer, ui.ctx(), &painter, img, to_screen);
        }
        choice
    } else {
        BeamRtImage::None
    };

    // ── Structures: beam-plane cross-section, or the shadow they cast ───────
    // Either way the geometry comes from the reconstructed meshes, which are
    // built in the background while the user works in the MPR view, so they are
    // ready by the time the MLC tab is opened. Nothing is drawn for a structure
    // whose mesh isn't ready yet.
    //
    // The cross-section belongs with the image: both are the isocenter plane,
    // and a contour that agrees with the anatomy under it is the point. The
    // shadow is the whole structure projected onto that plane along the beam —
    // the extent the aperture actually has to cover, which is what the ROI-only
    // mode is for, and which would be a second, contradictory outline if drawn
    // over a cross-sectional image.
    let shadows_settled = !roi_projection
        || ensure_roi_shadows(
            viewer,
            ui.ctx(),
            iso,
            right_beam,
            up_beam,
            projection.beam_dir,
            beam.source_axis_distance_mm,
        );
    for (si, structure) in viewer.structures.iter().enumerate() {
        if !structure.visible {
            continue;
        }
        let segments = if roi_projection {
            // The outline for this geometry when it is ready, and the one from
            // the geometry before it until then.
            viewer
                .bev_state
                .mlc_roi_shadows
                .as_ref()
                .and_then(|c| {
                    c.per_structure
                        .get(si)
                        .and_then(|s| s.as_deref())
                        .or_else(|| c.previous.get(si).and_then(|s| s.as_deref()))
                })
                .map(std::borrow::Cow::Borrowed)
        } else {
            viewer
                .structures
                .masks
                .as_ref()
                .and_then(|m| m.per_structure.get(si))
                .and_then(|o| o.as_ref())
                .map(|mesh| {
                    std::borrow::Cow::Owned(structure_cache::beam_plane_boundary_segments(
                        mesh, iso, right_beam, up_beam,
                    ))
                })
        };
        let Some(segments) = segments else {
            continue;
        };
        let _ = view_extent;
        for (a, b) in segments.iter() {
            painter.line_segment(
                [to_screen(a[0], a[1]), to_screen(b[0], b[1])],
                Stroke::new(1.5, structure.color),
            );
        }
    }

    let hovered_tooltip = crate::ui::mlc_view::paint_mlc_aperture(
        &painter,
        rect,
        hover_pos,
        jaws_x,
        jaws_y,
        &crate::ui::mlc_view::MlcDraw {
            def: mlc_def.as_ref(),
            positions: &mlc_positions,
            // An empty slice draws every leaf.
            visible_leaves: if full_leaves { &[] } else { &moving_leaves },
            layer_shown: &[],
            uniform_layer_color: true,
        },
        cos_c,
        sin_c,
        scale,
        if full_leaves {
            crate::ui::mlc_view::LeafStyle::Outline
        } else {
            crate::ui::mlc_view::LeafStyle::Gradient
        },
        outline_leaf_len, // unused by the gradient style
    );

    // ── Room's-eye linac model (bottom-right) ────────────────────────────────
    // The region is a guess from the plan's own words — nothing in the plan
    // relates the isocenter to a drawing of a body — and `None` means the words
    // did not say, which draws the placement the room had before plan-27.
    // Not the mannequin the other panes get: this view is drawn *from the
    // source*, so the machine is precisely what a patient-frame badge cannot
    // show, and the figure reshapes on every control point in a way that reads
    // as the patient moving rather than the gantry. The room view shows the two
    // angles in the overlay above — gantry and table — as a picture. It is
    // larger than the mannequin badge, and shrinks with a small pane.
    if viewer.orientation_marker.shows_figure()
        && let Some(badge) = linac_room::badge_rect(rect)
    {
        let region = body_region::classify(&body_region::SiteEvidence::gather(
            viewer.rt_plan.as_ref(),
            viewer.structures.items(),
            viewer.series_description.as_deref(),
        ));
        linac_room::draw(
            &painter,
            badge,
            &beam,
            gantry_deg,
            support_deg,
            region,
            FigureBody::for_patient(&viewer.patient),
            patient_position,
        );
    }

    // ── Info overlay (top-left) ───────────────────────────────────────────────
    let mut overlay = format!(
        "CP {}/{} | G:{:.1}° C:{:.1}° T:{:.1}°",
        cp_idx + 1,
        cp_count,
        gantry_deg,
        coll_deg,
        support_deg
    );
    // Which way the patient lies decides where the anatomy lands under the
    // aperture, and it is the one input to this picture that is not otherwise
    // written on it — so it is always named, never only when it is surprising.
    overlay.push_str(&format!(
        " | {}{}",
        patient_position.as_str(),
        if patient_position_stated {
            ""
        } else {
            " (assumed)"
        }
    ));
    // The picture is of the isocenter plane either way, so it cannot say by
    // itself whether the outlines are cut from that plane or projected onto it.
    if roi_projection {
        overlay.push_str(" | ROI projection");
        // Said plainly, because the outlines on screen are the previous control
        // point's until the new ones land.
        if !shadows_settled {
            overlay.push_str(" (projecting…)");
        }
    }
    match &rt_image {
        BeamRtImage::None => {}
        BeamRtImage::Show(img) => {
            let label = if img.label.is_empty() {
                "RT Image"
            } else {
                img.label.as_str()
            };
            match img.gantry_angle_deg {
                Some(g) => overlay.push_str(&format!(" | RT Image: {label} (G {g:.1}°)")),
                None => overlay.push_str(&format!(" | RT Image: {label}")),
            }
        }
        BeamRtImage::Loading => overlay.push_str(" | RT Image loading…"),
        BeamRtImage::NotNormal => overlay.push_str(" | RT Image not normal to the beam"),
        BeamRtImage::Failed(e) => {
            let e: String = e.chars().take(60).collect();
            overlay.push_str(&format!(" | RT Image unavailable: {e}"));
        }
        BeamRtImage::NoneAtThisAngle => overlay.push_str(" | no RT Image at this angle"),
    }
    // The layers are drawn as one, so the picture alone does not say there are
    // two of them.
    if let Some(def) = mlc_def.as_ref().filter(|d| d.is_layered()) {
        overlay.push_str(&format!(
            " | {} · {} stacked MLC layers",
            def.layer_summary(),
            def.layers.len()
        ));
    }
    painter.text(
        rect.min + Vec2::new(6.0, 4.0),
        Align2::LEFT_TOP,
        overlay,
        FontId::monospace(10.0),
        Color32::from_gray(170),
    );

    // ── Hover tooltip ─────────────────────────────────────────────────────────
    if let Some((pos, text)) = hovered_tooltip {
        let galley = painter.layout_no_wrap(text, FontId::proportional(11.0), Color32::WHITE);
        let tl = Pos2::new(
            (pos.x + 14.0).min(rect.max.x - galley.size().x - 10.0),
            (pos.y - galley.size().y - 8.0).max(rect.min.y + 4.0),
        );
        let bg = Rect::from_min_size(tl, galley.size() + Vec2::splat(6.0));
        painter.rect_filled(bg, 3.0, Color32::from_rgba_unmultiplied(20, 20, 20, 220));
        painter.rect_stroke(
            bg,
            3.0,
            Stroke::new(0.5, Color32::from_gray(90)),
            egui::StrokeKind::Outside,
        );
        painter.galley(bg.min + Vec2::splat(3.0), galley, Color32::WHITE);
    }

    // ── Border ────────────────────────────────────────────────────────────────
    painter.rect_stroke(
        rect,
        0.0,
        Stroke::new(1.0, TAB_STROKE),
        egui::StrokeKind::Outside,
    );

    // ── Input: plain scroll = step control point, Ctrl+scroll = zoom ─────────
    let (ctrl_delta, plain_delta) = ui.input(|i| {
        if !response.hovered() {
            return (0.0f32, 0.0f32);
        }
        i.events.iter().fold((0.0, 0.0), |(c, p), e| match e {
            egui::Event::MouseWheel {
                delta, modifiers, ..
            } if modifiers.ctrl => (c + delta.y, p),
            egui::Event::MouseWheel {
                delta, modifiers, ..
            } if !modifiers.ctrl => (c, p + delta.y),
            _ => (c, p),
        })
    });
    if plain_delta != 0.0 && cp_count > 1 {
        let step = if plain_delta > 0.0 { -1 } else { 1 };
        viewer.step_bev_control_point(step);
        ui.ctx().request_repaint();
    }
    if ctrl_delta != 0.0 {
        viewer.bev_state.mlc_view_zoom =
            crate::ui::zoom::zoom_by_scroll(mlc_zoom, ctrl_delta.signum());
        viewer.bev_state.beam_plane_dirty = true;
        ui.ctx().request_repaint();
    }
}
