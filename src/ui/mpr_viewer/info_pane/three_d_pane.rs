use egui::{Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2};

use super::super::MprViewer;
use super::super::bev as bev_mod;
use super::super::geometry::{add3, scale3};
use super::super::orientation_figure::{self, FigureBody, ViewBasis};
use super::super::three_d;
use super::super::types::PaneDirtyFlags;
use super::{TAB_STROKE, TEXT_SECONDARY};

pub(super) fn show_threed_meta_controls(viewer: &mut MprViewer, ui: &mut Ui) {
    if viewer.has_beams() {
        ui.checkbox(
            &mut viewer.display_3d.show_treatment_beams,
            "Display treatment beams",
        );
        ui.checkbox(
            &mut viewer.display_3d.show_setup_beams,
            "Display setup beams",
        );
    }
    ui.checkbox(
        &mut viewer.display_3d.show_bone_surface,
        "Show bone iso-surface",
    );
    ui.checkbox(
        &mut viewer.display_3d.show_skin_surface,
        "Show skin iso-surface",
    );

    // Isodose shells — only offered where there is a dose wash to take the
    // levels from, mirroring how the beam boxes above need an RT plan.
    let Some(requested) = dose_wash_overlay(viewer).map(|ov| isodose_levels(ov).len()) else {
        return;
    };
    // Report what is actually on screen once the build lands: the top stop
    // sits at the grid maximum and usually has no surface to show, so the
    // requested count would over-promise.
    let n_levels = match viewer.three_d_state.isodose.len() {
        0 => requested,
        built => built,
    };

    // Snapshot + deferred changes: the tooltip closure edits local copies, so
    // it never holds a borrow of `viewer` across the checkbox's own borrow.
    let mut show = viewer.display_3d.show_isodose_surfaces;
    let mut percent = viewer.display_3d.isodose_alpha * 100.0;
    let range = super::super::ISODOSE_ALPHA_RANGE;
    let (lo, hi) = (*range.start() * 100.0, *range.end() * 100.0);

    // The tooltip holds interactive widgets, which is what keeps it open while
    // the pointer travels into it (egui only lets a tooltip "stick" when it
    // has something to interact with).
    ui.checkbox(&mut show, "Show isodose surfaces")
        .on_hover_ui(|ui| {
            ui.label(RichText::new("Isodose surface transparency").small());
            ui.horizontal(|ui| {
                ui.add(egui::Slider::new(&mut percent, lo..=hi).show_value(false));
                ui.add(
                    egui::DragValue::new(&mut percent)
                        .speed(1.0)
                        .range(lo..=hi)
                        .suffix(" %"),
                );
            });
            ui.label(
                RichText::new(match n_levels {
                    0 => "No dose level above the wash's display threshold.".to_owned(),
                    1 => "1 level, taken from the dose wash.".to_owned(),
                    n => format!("{n} levels, taken from the dose wash."),
                })
                .small()
                .color(TEXT_SECONDARY),
            );
        });

    viewer.display_3d.show_isodose_surfaces = show;
    viewer.display_3d.isodose_alpha = (percent / 100.0).clamp(*range.start(), *range.end());
}

/// The visible dose-wash overlay — the single source of both the isodose
/// levels and their colours, so the 3D shells can never disagree with the 2D
/// wash about what a colour means.
fn dose_wash_overlay(viewer: &MprViewer) -> Option<&crate::model::OverlayLayer> {
    viewer
        .overlays
        .iter()
        .find(|o| o.visible && o.colormap == crate::model::Colormap::Wash)
}

/// Dose levels to surface, ascending: the wash's colour stops at or above its
/// lower display threshold. Below that threshold the 2D wash draws nothing, so
/// a 3D shell there would contradict it.
fn isodose_levels(ov: &crate::model::OverlayLayer) -> Vec<f32> {
    let mut levels: Vec<f32> = ov
        .dose_stops
        .iter()
        .map(|s| s.dose_gy)
        .filter(|g| *g > 0.0 && *g >= ov.display_range.0)
        .collect();
    levels.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    levels
}

/// Colour for a meshed level: the stop nearest it in dose. Looked up at upload
/// time rather than baked into the mesh, so recolouring a stop never re-meshes.
fn isodose_color(ov: &crate::model::OverlayLayer, level_gy: f32) -> Color32 {
    ov.dose_stops
        .iter()
        .min_by(|a, b| {
            (a.dose_gy - level_gy)
                .abs()
                .partial_cmp(&(b.dose_gy - level_gy).abs())
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|s| s.color)
        .unwrap_or(Color32::WHITE)
}

/// Identity of the dose geometry the shells were meshed from: the grid itself
/// plus the requested levels. Colours are deliberately absent — they are
/// resolved at upload time, so a recolour must not invalidate the meshes.
fn isodose_geometry_signature(ov: &crate::model::OverlayLayer, levels: &[f32]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    // Pointer identity alone would be ambiguous after a free/realloc, so the
    // grid's shape and placement go in with it.
    (std::sync::Arc::as_ptr(&ov.volume) as usize).hash(&mut hasher);
    ov.volume.data.shape().hash(&mut hasher);
    for c in ov.volume.origin {
        c.to_bits().hash(&mut hasher);
    }
    let geom = &ov.volume.geometry;
    for z in 0..geom.n_slices() {
        geom.slot_to_mm(z as f32).to_bits().hash(&mut hasher);
    }
    for s in [geom.row_mm(), geom.col_mm()] {
        s.to_bits().hash(&mut hasher);
    }
    for c in ov.iop {
        c.to_bits().hash(&mut hasher);
    }
    for l in levels {
        l.to_bits().hash(&mut hasher);
    }
    hasher.finish()
}

pub(super) fn render_three_d(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    _vol_dims: Option<(usize, usize, usize)>,
    _geom: &crate::model::VolumeGeometry,
    _dirty: &mut PaneDirtyFlags,
) {
    use std::sync::Arc;

    let Some(volume) = viewer.volume.as_ref().map(Arc::clone) else {
        ui.label(
            RichText::new("No image volume.")
                .small()
                .italics()
                .color(TEXT_SECONDARY),
        );
        return;
    };

    // ── Drain any completed iso-surface build ───────────────────────────────
    let mut just_built = false;
    if let Some(rx) = viewer.three_d_state.pending.take() {
        match rx.try_recv() {
            Ok(result) => {
                if result.generation == viewer.three_d_state.generation {
                    let skin_n = result
                        .skin
                        .as_ref()
                        .map(|m| m.indices.len() / 3)
                        .unwrap_or(0);
                    let bone_n = result
                        .bone
                        .as_ref()
                        .map(|m| m.indices.len() / 3)
                        .unwrap_or(0);
                    viewer.three_d_state.skin = result.skin.map(Arc::new);
                    viewer.three_d_state.bone = result.bone.map(Arc::new);
                    viewer.three_d_state.target = result.center_mm;
                    viewer.three_d_state.radius = result.radius_mm * 2.5;
                    viewer.three_d_state.base_radius = viewer.three_d_state.radius;
                    log::info!(
                        "[3D] build delivered to UI: skin_tris={skin_n} bone_tris={bone_n} \
                         target=({:.1},{:.1},{:.1}) radius={:.1}",
                        viewer.three_d_state.target[0],
                        viewer.three_d_state.target[1],
                        viewer.three_d_state.target[2],
                        viewer.three_d_state.radius,
                    );
                    just_built = true;
                }
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                viewer.three_d_state.pending = Some(rx);
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                log::warn!("[3D] iso-build channel disconnected (build failed)");
                viewer.three_d_state.build_failed = true;
            }
        }
    }
    if just_built {
        ui.ctx().request_repaint();
    }

    // ── Isodose shells: drain a finished build, start a stale one ───────────
    sync_isodose_build(viewer, ui);

    // ── Kick off a build if we don't have one yet ───────────────────────────
    if !viewer.three_d_state.build_started
        && viewer.three_d_state.skin.is_none()
        && viewer.three_d_state.bone.is_none()
    {
        viewer.three_d_state.build_started = true;
        viewer.three_d_state.pending = Some(three_d::spawn_iso_build(
            volume.clone(),
            viewer.three_d_state.generation,
            viewer.display_3d.iso_smoothing.blur_passes(),
            // Modality now lives on the volume itself — single source of truth.
            volume.modality.clone(),
            volume.mr,
            viewer.display_3d.mr_bone_surface,
        ));
    }

    // ── Allocate the full pane rect for the 3D viewport ─────────────────────
    let rect = ui.available_rect_before_wrap();
    let response = ui.allocate_rect(rect, Sense::click_and_drag());
    if rect.width() < 8.0 || rect.height() < 8.0 {
        return;
    }
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0.0, Color32::BLACK);

    let pixels_per_point = ui.ctx().pixels_per_point();
    let viewport_size = (
        (rect.width() * pixels_per_point).round().max(1.0) as u32,
        (rect.height() * pixels_per_point).round().max(1.0) as u32,
    );

    // ── Interaction: drag = orbit, Ctrl+scroll = zoom ───────────────────────
    if response.dragged_by(egui::PointerButton::Primary) {
        let delta = ui.input(|i| i.pointer.delta());
        viewer.three_d_state.azimuth_deg += delta.x * 0.5;
        viewer.three_d_state.elevation_deg =
            (viewer.three_d_state.elevation_deg + delta.y * 0.5).clamp(-85.0, 85.0);
    }
    let ctrl_scroll = ui.input(|i| {
        if !response.hovered() {
            return 0.0;
        }
        i.events.iter().fold(0.0, |acc, e| match e {
            egui::Event::MouseWheel {
                delta, modifiers, ..
            } if modifiers.ctrl => acc + delta.y,
            _ => acc,
        })
    });
    if ctrl_scroll != 0.0 {
        let factor = (1.0 - ctrl_scroll.signum() * 0.1).clamp(0.5, 1.5);
        viewer.three_d_state.radius = (viewer.three_d_state.radius * factor)
            .clamp(20.0, viewer.three_d_state.base_radius * 5.0);
        ui.ctx().request_repaint();
    }

    // ── If nothing is ready yet, draw a status hint and stop ────────────────
    let has_any_mesh = viewer.three_d_state.skin.is_some() || viewer.three_d_state.bone.is_some();
    if !has_any_mesh {
        let msg = if viewer.three_d_state.build_failed {
            "Failed to extract surfaces from the image volume."
        } else {
            "Building 3D surfaces from the image volume…"
        };
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            msg,
            FontId::proportional(13.0),
            TEXT_SECONDARY,
        );
        if !viewer.three_d_state.build_failed {
            ui.ctx().request_repaint();
        }
        // Border for visual consistency with the MLC pane.
        painter.rect_stroke(
            rect,
            0.0,
            Stroke::new(1.0, TAB_STROKE),
            egui::StrokeKind::Outside,
        );
        return;
    }

    // ── Sync camera target to cursor so 2D panning moves the 3D scene ──────────
    // The 3D scene lives in true patient LPS, so project the voxel cursor
    // through the IOP basis (identity fallback matches axis-aligned volumes).
    {
        let c = viewer.cursor;
        viewer.three_d_state.target = volume.voxel_to_patient([c.x, c.y, c.z]);
    }

    // ── Camera matrices for this frame ──────────────────────────────────────
    let aspect = rect.width() / rect.height().max(1.0);
    let (view_proj, camera_pos) = three_d::build_view_proj(
        viewer.three_d_state.target,
        viewer.three_d_state.azimuth_deg,
        viewer.three_d_state.elevation_deg,
        viewer.three_d_state.radius,
        aspect,
    );
    // Light along the camera forward direction with a slight offset so surfaces
    // closer to the viewer are brighter.
    let light_dir = {
        let to_target = [
            viewer.three_d_state.target[0] - camera_pos[0],
            viewer.three_d_state.target[1] - camera_pos[1],
            viewer.three_d_state.target[2] - camera_pos[2],
        ];
        let len = (to_target[0].powi(2) + to_target[1].powi(2) + to_target[2].powi(2))
            .sqrt()
            .max(1e-6);
        [to_target[0] / len, to_target[1] / len, to_target[2] / len]
    };

    // ── Snapshot meshes + structures for the upload path ────────────────────
    let structure_uploads = collect_structure_uploads(viewer);
    let isodose_uploads = collect_isodose_uploads(viewer);
    // Fold per-frame toggleable flags into the upload signature so a change
    // (e.g. user disabling the bone or skin surface) bumps the generation
    // and forces the GPU cache to re-upload with the new mesh selection.
    // `isodose_alpha` is deliberately NOT in here — it travels in the camera
    // uniform, so dragging the slider costs no re-upload.
    let upload_signature = structure_signature(&structure_uploads)
        ^ (viewer.display_3d.show_bone_surface as u64)
        ^ ((viewer.display_3d.show_skin_surface as u64) << 1)
        ^ ((viewer.display_3d.show_isodose_surfaces as u64) << 2)
        ^ structure_signature(&isodose_uploads).rotate_left(17)
        // Which levels these shells stand for. Triangle counts alone could in
        // principle repeat across a re-mesh; the geometry signature cannot.
        ^ viewer.three_d_state.isodose_signature.rotate_left(43);
    if upload_signature != viewer.three_d_state.last_structures_signature {
        viewer.three_d_state.last_structures_signature = upload_signature;
        // Pull a fresh globally-unique id so the shared GPU cache definitely
        // sees a change. A simple +=1 could end up matching a *different*
        // viewer's existing cached_generation and silently skip the re-upload.
        viewer.three_d_state.generation = three_d::fresh_generation();
    }
    let upload = three_d::MeshUpload {
        // Setting toggle — instant skip without invalidating the cached build.
        skin: if viewer.display_3d.show_skin_surface {
            viewer.three_d_state.skin.clone()
        } else {
            None
        },
        // Setting toggle — instant skip without invalidating the cached build.
        bone: if viewer.display_3d.show_bone_surface {
            viewer.three_d_state.bone.clone()
        } else {
            None
        },
        structures: structure_uploads,
        isodose: isodose_uploads,
    };
    let callback = three_d::ThreeDPaintCallback {
        view_proj,
        camera_pos,
        light_dir,
        generation: viewer.three_d_state.generation,
        viewport_size,
        isodose_alpha: viewer.display_3d.isodose_alpha,
        upload: Some(upload),
    };

    // `new_paint_callback` already returns an `egui::PaintCallback` with the
    // wgpu-renderer-recognized inner Arc — do NOT wrap it again, that hides
    // the callback from egui_wgpu and the pane silently renders nothing.
    let cb = eframe::egui_wgpu::Callback::new_paint_callback(rect, callback);
    painter.add(cb);

    // ── Patient-orientation labels + axis lines ─────────────────────────────
    // For each of the six DICOM-LPS axes we project the world-space axis
    // through the camera basis to find its 2-D screen direction, then place
    // a label at the corresponding edge of the viewport. Letters are drawn
    // upright (egui text never rotates); only their *position* rotates with
    // the camera orbit, matching the convention from the MPR views. Three
    // thin axis lines through the patient are drawn at the same time in the
    // same colour and clipped just short of the labels.
    draw_three_d_orientation_labels(&painter, rect, viewer.three_d_state.target, camera_pos);

    // ── Patient orientation figure ──────────────────────────────────────────
    // Bottom-right corner, orbiting with the camera. The 3D scene is true
    // patient LPS (plan-13), so no IOP is involved here.
    if viewer.orientation_marker.shows_figure()
        && rect.width() >= orientation_figure::MIN_VIEWPORT_SIDE
        && rect.height() >= orientation_figure::MIN_VIEWPORT_SIDE
    {
        let basis = ViewBasis::for_camera(viewer.three_d_state.target, camera_pos);
        orientation_figure::draw(
            &painter,
            orientation_figure::hover_badge_rect(&painter, rect),
            &basis,
            FigureBody::for_patient(&viewer.patient),
        );
    }

    // ── RT Plan beam geometry overlay ────────────────────────────────────────
    if (viewer.display_3d.show_treatment_beams || viewer.display_3d.show_setup_beams)
        && let Some(plan) = viewer.rt_plan.as_ref()
    {
        let hover_pos = ui
            .input(|i| i.pointer.hover_pos())
            .filter(|&p| rect.contains(p));
        if let Some((tooltip_pos, tooltip_text)) = draw_beam_overlays_3d(
            &painter,
            rect,
            view_proj,
            plan,
            hover_pos,
            viewer.display_3d.show_treatment_beams,
            viewer.display_3d.show_setup_beams,
            viewer.patient_position(None),
        ) {
            let galley =
                painter.layout_no_wrap(tooltip_text, FontId::proportional(11.0), Color32::WHITE);
            let tl = Pos2::new(
                (tooltip_pos.x + 14.0).min(rect.max.x - galley.size().x - 10.0),
                (tooltip_pos.y - galley.size().y - 8.0).max(rect.min.y + 4.0),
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
    } // end if viewer.show_beams

    // ── Defacing plane and block (plan-57) ─────────────────────────────────
    super::super::deface::draw_overlay_3d(viewer, &painter, |p| {
        world_to_screen(p, view_proj, rect)
    });

    // ── Border on top of the 3D viewport ────────────────────────────────────
    painter.rect_stroke(
        rect,
        0.0,
        Stroke::new(1.0, TAB_STROKE),
        egui::StrokeKind::Outside,
    );
}

/// Draws the six anatomical orientation labels (L/R/A/P/S/I) around the edge
/// of the 3D viewport plus three thin axis lines through the patient on the
/// same axes. Both labels and lines disappear together once an axis tips
/// past the hide threshold (~13° from the camera direction). Line endpoints
/// are anchored to the label positions in screen space, then shortened by
/// `LABEL_CLEARANCE` so the line never overlaps a letter.
pub(in crate::ui::mpr_viewer) fn draw_three_d_orientation_labels(
    painter: &egui::Painter,
    rect: Rect,
    target: [f32; 3],
    camera_pos: [f32; 3],
) {
    // Camera basis (screen-right = s, screen-up = u) — the same
    // `build_view_proj` RH look-at construction the orientation figure uses,
    // so the letters and the figure can never disagree.
    let ViewBasis { s, u } = ViewBasis::for_camera(target, camera_pos);
    let dot3_local = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];

    // DICOM LPS: +X = patient Left, +Y = Posterior, +Z = Superior.
    let axes: [(&str, [f32; 3]); 6] = [
        ("L", [1.0, 0.0, 0.0]),
        ("R", [-1.0, 0.0, 0.0]),
        ("P", [0.0, 1.0, 0.0]),
        ("A", [0.0, -1.0, 0.0]),
        ("S", [0.0, 0.0, 1.0]),
        ("I", [0.0, 0.0, -1.0]),
    ];

    const INSET: f32 = 14.0;
    let center = rect.center();
    let half_w = (rect.width() * 0.5 - INSET).max(0.0);
    let half_h = (rect.height() * 0.5 - INSET).max(0.0);
    let font = FontId::proportional(13.0);
    let color = Color32::from_rgb(255, 220, 0);

    // ── Edge-stick vs. move-inward thresholds ────────────────────────────
    // `len` is sin(angle-between-axis-and-camera-forward). When the axis is
    // mostly in the screen plane (len ≥ EDGE_THRESHOLD), the label sticks
    // to the corresponding viewport edge. Once the angle drops below 45°
    // (len < cos 45° ≈ 0.707), the label leaves the edge and moves toward
    // the centre, reflecting the fact that the axis is foreshortened. When
    // it gets within ~13° of the camera direction (len < HIDE_THRESHOLD)
    // it disappears entirely — at that point the four labels still on the
    // edges already convey the orientation, and a near-centre label would
    // collide with the opposite-axis label.
    const EDGE_THRESHOLD: f32 = 0.707; // 45°
    const HIDE_THRESHOLD: f32 = 0.22; // ~13°

    // ── Thin anatomical axis lines (drawn first so labels render on top) ───
    // One line per LPS axis (X = L/R, Y = A/P, Z = S/I). Endpoints are
    // computed in *screen* space using exactly the same formula the labels
    // use, then shortened by `LABEL_CLEARANCE` so the line never overlaps
    // the letter. Each line vanishes alongside its label pair (same
    // HIDE_THRESHOLD check).
    let line_axes: [[f32; 3]; 3] = [
        [1.0, 0.0, 0.0], // X — L/R
        [0.0, 1.0, 0.0], // Y — A/P
        [0.0, 0.0, 1.0], // Z — S/I
    ];
    const LABEL_CLEARANCE: f32 = 12.0; // ≈ font ascent for 13 px text
    let axis_stroke = Stroke::new(0.75, color);
    for axis in line_axes {
        let sx = dot3_local(s, axis);
        let sy = -dot3_local(u, axis);
        let len = (sx * sx + sy * sy).sqrt();
        if len < HIDE_THRESHOLD {
            continue;
        }
        let nx = sx / len;
        let ny = sy / len;
        let tx = if nx.abs() > 1e-6 {
            half_w / nx.abs()
        } else {
            f32::INFINITY
        };
        let ty = if ny.abs() > 1e-6 {
            half_h / ny.abs()
        } else {
            f32::INFINITY
        };
        let t_edge = tx.min(ty);
        let radius_scale = (len / EDGE_THRESHOLD).min(1.0);
        let t_label = t_edge * radius_scale;
        let half_line = t_label - LABEL_CLEARANCE;
        if half_line < 4.0 {
            // Labels are too close to centre to fit a meaningful line.
            continue;
        }
        let pos = Pos2::new(center.x + nx * half_line, center.y + ny * half_line);
        let neg = Pos2::new(center.x - nx * half_line, center.y - ny * half_line);
        painter.line_segment([neg, pos], axis_stroke);
    }

    for (label, axis) in axes {
        // Screen-space direction: x = axis · right, y = -(axis · up)
        // (negate because screen y grows downward but `u` is world-up).
        let sx = dot3_local(s, axis);
        let sy = -dot3_local(u, axis);
        let len = (sx * sx + sy * sy).sqrt();
        if len < HIDE_THRESHOLD {
            continue;
        }
        let nx = sx / len;
        let ny = sy / len;
        // Distance from centre to the inset rect edge along (nx, ny).
        let tx = if nx.abs() > 1e-6 {
            half_w / nx.abs()
        } else {
            f32::INFINITY
        };
        let ty = if ny.abs() > 1e-6 {
            half_h / ny.abs()
        } else {
            f32::INFINITY
        };
        let t_edge = tx.min(ty);
        // For shallow angles (len < EDGE_THRESHOLD), shrink the radius so
        // the label drifts inward proportionally to the in-plane axis length.
        let radius_scale = (len / EDGE_THRESHOLD).min(1.0);
        let t = t_edge * radius_scale;
        let pos = Pos2::new(center.x + nx * t, center.y + ny * t);
        painter.text(pos, Align2::CENTER_CENTER, label, font.clone(), color);
    }
}

/// Projects a 3-D patient-space point through the camera matrix to viewport
/// screen coordinates. Returns `None` when the point is behind the near plane.
pub(super) fn world_to_screen(pos: [f32; 3], vp: [[f32; 4]; 4], rect: Rect) -> Option<Pos2> {
    // `vp` is column-major: vp[col][row].  This matches the WGSL `M * v` convention.
    let x = vp[0][0] * pos[0] + vp[1][0] * pos[1] + vp[2][0] * pos[2] + vp[3][0];
    let y = vp[0][1] * pos[0] + vp[1][1] * pos[1] + vp[2][1] * pos[2] + vp[3][1];
    let w = vp[0][3] * pos[0] + vp[1][3] * pos[1] + vp[2][3] * pos[2] + vp[3][3];
    if w < 1e-4 {
        return None;
    }
    let ndx = x / w;
    let ndy = y / w;
    Some(Pos2::new(
        (ndx + 1.0) * 0.5 * rect.width() + rect.min.x,
        (1.0 - ndy) * 0.5 * rect.height() + rect.min.y,
    ))
}

/// Returns a screen position even when outside the viewport rect (w > 0).
/// Used to extrapolate where an off-screen source point would land so the
/// label can be clamped to the boundary.
pub(super) fn world_to_screen_unclamped(
    pos: [f32; 3],
    vp: [[f32; 4]; 4],
    rect: Rect,
) -> Option<Pos2> {
    let x = vp[0][0] * pos[0] + vp[1][0] * pos[1] + vp[2][0] * pos[2] + vp[3][0];
    let y = vp[0][1] * pos[0] + vp[1][1] * pos[1] + vp[2][1] * pos[2] + vp[3][1];
    let w = vp[0][3] * pos[0] + vp[1][3] * pos[1] + vp[2][3] * pos[2] + vp[3][3];
    if w <= 0.0 {
        return None;
    }
    Some(Pos2::new(
        (x / w + 1.0) * 0.5 * rect.width() + rect.min.x,
        (1.0 - y / w) * 0.5 * rect.height() + rect.min.y,
    ))
}

/// Given a ray from `inside` (inside `rect`) toward `outside`, returns the
/// point where the ray exits the rect boundary.
pub(super) fn line_rect_exit(inside: Pos2, outside: Pos2, rect: Rect) -> Pos2 {
    let d = outside - inside;
    let mut t = 1.0_f32;
    if d.x > 1e-4 {
        t = t.min((rect.max.x - inside.x) / d.x);
    } else if d.x < -1e-4 {
        t = t.min((rect.min.x - inside.x) / d.x);
    }
    if d.y > 1e-4 {
        t = t.min((rect.max.y - inside.y) / d.y);
    } else if d.y < -1e-4 {
        t = t.min((rect.min.y - inside.y) / d.y);
    }
    inside + d * t.clamp(0.0, 1.0)
}

/// X-ray source position for a gantry/couch angle pair: `sad` mm from the
/// isocenter, opposite the beam direction.
///
/// `position` is what turns the machine angles into patient coordinates — this
/// overlay is drawn in the patient's frame, so without it a feet-first plan
/// puts every lateral beam on the wrong side of the body.
fn source_at(
    iso: [f32; 3],
    gantry: f32,
    couch: f32,
    sad: f32,
    position: crate::model::PatientPosition,
) -> [f32; 3] {
    add3(
        iso,
        scale3(
            position.to_patient(bev_mod::beam_direction(gantry, couch)),
            -sad,
        ),
    )
}

pub(super) fn draw_dashed_line(
    painter: &egui::Painter,
    a: Pos2,
    b: Pos2,
    stroke: Stroke,
    dash: f32,
    gap: f32,
) {
    let delta = b - a;
    let total = delta.length();
    if total < 1.0 {
        return;
    }
    let dir = delta / total;
    let period = dash + gap;
    let mut t = 0.0_f32;
    while t < total {
        let t_end = (t + dash).min(total);
        painter.line_segment([a + dir * t, a + dir * t_end], stroke);
        t += period;
    }
}

pub(super) fn point_seg_dist(p: Pos2, a: Pos2, b: Pos2) -> f32 {
    let ab = b - a;
    let ap = p - a;
    let len_sq = ab.length_sq();
    if len_sq < 1e-6 {
        return ap.length();
    }
    let t = (ap.dot(ab) / len_sq).clamp(0.0, 1.0);
    (p - (a + ab * t)).length()
}

/// Draws RT plan beam geometry over the 3D viewport as a 2D overlay.
///
/// Static beams: one dashed line from X-ray source to isocenter.
/// Arc beams: the gantry path swept along the beam's unwrapped trajectory
/// ([`RtPlanBeam::gantry_trajectory`]), with a dashed source line at the start,
/// at the end, and at every point where the gantry turns around. The spokes run
/// the full SAD while the arc is pulled in to `ARC_RADIUS_FRAC` of it, so the
/// annotation stays inside the viewport; a beam that reverses draws each leg at
/// a slightly smaller radius again so the legs stay tellable apart instead of
/// falling on top of each other.
///
/// Returns `(hover_pos, tooltip_text)` when the pointer is within 8 px of
/// any beam line so the caller can display a styled tooltip.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_beam_overlays_3d(
    painter: &egui::Painter,
    rect: Rect,
    view_proj: [[f32; 4]; 4],
    plan: &crate::model::RtPlan,
    hover_pos: Option<Pos2>,
    show_treatment: bool,
    show_setup: bool,
    fallback_position: crate::model::PatientPosition,
) -> Option<(Pos2, String)> {
    let hover_color = Color32::WHITE;
    const HOVER_DIST: f32 = 8.0;
    const DASH: f32 = 7.0;
    const GAP: f32 = 4.0;
    const LABEL_INSET: f32 = 18.0;
    /// The arc is drawn at a fraction of the SAD. At the true source distance a
    /// 1 m orbit dwarfs the patient and leaves the viewport at any normal zoom;
    /// pulled in it reads as an annotation spanning the source spokes, which do
    /// keep their full length.
    const ARC_RADIUS_FRAC: f32 = 0.5;
    /// Each successive leg of a reversing arc is drawn this much closer in.
    const RUN_RADIUS_STEP: f32 = 0.04;
    const MAX_RUN_INSET: usize = 4;

    let mut tooltip: Option<(Pos2, String)> = None;

    for beam in &plan.beams {
        let is_treatment = beam
            .treatment_delivery_type
            .eq_ignore_ascii_case("TREATMENT");
        if is_treatment && !show_treatment {
            continue;
        }
        if !is_treatment && !show_setup {
            continue;
        }

        let sad = beam.source_axis_distance_mm.unwrap_or(1000.0);
        // The beam's own patient setup, or the image series' position when the
        // plan states none.
        let position = beam.patient_position.unwrap_or(fallback_position);

        let Some(iso) = beam.control_points.iter().find_map(|cp| cp.isocenter_mm) else {
            continue;
        };

        let traj = beam.gantry_trajectory();
        if traj.deg.is_empty() {
            continue;
        }
        let is_arc = traj.is_arc();
        let last_cp = traj.deg.len() - 1;

        // One polyline per run, each a little further in than the last so the
        // return leg of a reversing arc does not hide under the outward leg.
        let step_deg = (traj.traveled_deg() / 128.0).clamp(1.0, 5.0);
        let arc_radius = sad * ARC_RADIUS_FRAC;
        let legs: Vec<Vec<[f32; 3]>> = traj
            .runs
            .iter()
            .enumerate()
            .map(|(k, run)| {
                let r = arc_radius * (1.0 - RUN_RADIUS_STEP * k.min(MAX_RUN_INSET) as f32);
                traj.sample_range(run.start, run.end, step_deg)
                    .into_iter()
                    .map(|(g, c)| source_at(iso, g, c, r, position))
                    .collect()
            })
            .collect();

        // Dashed spokes: the start, and for an arc also the end and every point
        // where the gantry turns around. A static beam keeps its single line.
        let mut spoke_cps: Vec<usize> = vec![0];
        if is_arc {
            spoke_cps.push(last_cp);
            spoke_cps.extend(traj.runs.iter().skip(1).map(|r| r.start));
            spoke_cps.sort_unstable();
            spoke_cps.dedup();
        }
        let spokes: Vec<[f32; 3]> = spoke_cps
            .iter()
            .map(|&i| source_at(iso, traj.deg[i], traj.couch_deg[i], sad, position))
            .collect();

        let beam_color = if is_treatment {
            Color32::from_rgb(255, 80, 80)
        } else {
            Color32::from_rgb(80, 160, 255)
        };

        let iso_screen = world_to_screen(iso, view_proj, rect);
        let src_start = spokes[0];

        // ── Hover test ───────────────────────────────────────────────────────
        let mut min_dist = f32::MAX;
        if let Some(hp) = hover_pos {
            let test = |a3: [f32; 3], b3: [f32; 3]| -> f32 {
                match (
                    world_to_screen(a3, view_proj, rect),
                    world_to_screen(b3, view_proj, rect),
                ) {
                    (Some(a2), Some(b2)) => point_seg_dist(hp, a2, b2),
                    _ => f32::MAX,
                }
            };
            for &s in &spokes {
                min_dist = min_dist.min(test(s, iso));
            }
            for leg in &legs {
                for w in leg.windows(2) {
                    min_dist = min_dist.min(test(w[0], w[1]));
                }
            }
        }

        let is_hovered = min_dist < HOVER_DIST;
        let stroke = if is_hovered {
            Stroke::new(2.5, hover_color)
        } else {
            Stroke::new(1.5, beam_color)
        };

        // ── Draw ─────────────────────────────────────────────────────────────
        if let Some(i) = iso_screen {
            for &s in &spokes {
                if let Some(s2) = world_to_screen(s, view_proj, rect) {
                    draw_dashed_line(painter, s2, i, stroke, DASH, GAP);
                }
            }
        }
        for leg in &legs {
            let screens: Vec<Option<Pos2>> = leg
                .iter()
                .map(|&p| world_to_screen(p, view_proj, rect))
                .collect();
            for w in screens.windows(2) {
                if let (Some(a), Some(b)) = (w[0], w[1]) {
                    painter.line_segment([a, b], stroke);
                }
            }
        }

        // ── Beam name label at the source end, clamped to viewport ───────────
        let color = if is_hovered { hover_color } else { beam_color };
        if let Some(src_unc) = world_to_screen_unclamped(src_start, view_proj, rect) {
            let label_pos = if rect.shrink(LABEL_INSET).contains(src_unc) {
                // Source well inside viewport: offset slightly away from isocenter.
                let outward = if let Some(iso_s) = iso_screen {
                    let d = src_unc - iso_s;
                    let len = d.length();
                    if len > 1.0 {
                        d / len * 8.0
                    } else {
                        Vec2::new(0.0, -8.0)
                    }
                } else {
                    Vec2::new(0.0, -8.0)
                };
                src_unc + outward
            } else if let Some(iso_s) = iso_screen {
                // Source off-screen: place label at the line's viewport-boundary
                // crossing, then nudge LABEL_INSET pixels toward the isocenter.
                let exit = line_rect_exit(iso_s, src_unc, rect);
                let inward = {
                    let d = iso_s - exit;
                    let len = d.length();
                    if len > 1.0 {
                        d / len * LABEL_INSET
                    } else {
                        Vec2::ZERO
                    }
                };
                exit + inward
            } else {
                continue;
            };
            painter.text(
                label_pos,
                Align2::LEFT_CENTER,
                &beam.name,
                FontId::proportional(11.0),
                color,
            );
        }

        // ── Tooltip ───────────────────────────────────────────────────────────
        if is_hovered && tooltip.is_none() {
            let hp = hover_pos.unwrap();
            let couch_txt = couch_summary(&traj);
            tooltip = Some((
                hp,
                if is_arc {
                    format!(
                        "{} (arc)\nGantry: {}\nCouch: {}\nSAD: {:.0} mm",
                        beam.name,
                        gantry_summary(&traj),
                        couch_txt,
                        sad,
                    )
                } else {
                    format!(
                        "{}\nGantry: {:.1}°\nCouch: {}\nSAD: {:.0} mm",
                        beam.name,
                        traj.wrapped_at(0),
                        couch_txt,
                        sad,
                    )
                },
            ));
        }
    }

    tooltip
}

/// `181.0° → 179.0° (CW 358.0°)`, or one `→ angle (dir sweep)` clause per leg
/// followed by the total travel when the gantry reverses part way through.
fn gantry_summary(traj: &crate::model::BeamTrajectory) -> String {
    let mut out = format!("{:.1}°", traj.wrapped_at(0));
    for run in &traj.runs {
        out.push_str(&format!(
            " → {:.1}° ({} {:.1}°)",
            traj.wrapped_at(run.end),
            if run.sweep_deg >= 0.0 { "CW" } else { "CC" },
            run.sweep_deg.abs(),
        ));
    }
    if traj.runs.len() > 1 {
        out.push_str(&format!(" — total {:.1}°", traj.traveled_deg()));
    }
    out
}

/// A single couch angle, or its range when the beam is non-coplanar.
fn couch_summary(traj: &crate::model::BeamTrajectory) -> String {
    let (mut lo, mut hi) = (f32::MAX, f32::MIN);
    for &c in &traj.couch_deg {
        lo = lo.min(c);
        hi = hi.max(c);
    }
    if hi - lo > 0.05 {
        format!("{lo:.1}° → {hi:.1}°")
    } else {
        format!("{lo:.1}°")
    }
}

pub(super) fn collect_structure_uploads(
    viewer: &mut MprViewer,
) -> Vec<(std::sync::Arc<three_d::SurfaceMesh>, egui::Color32)> {
    use std::sync::Arc;

    let Some(cache) = viewer.structures.masks.as_ref() else {
        return Vec::new();
    };
    // RT contour vertices are stored RELATIVE to the CT origin (the rtstruct
    // worker subtracts origin_mm from each contour point on import). The
    // skin/bone iso-surfaces, by contrast, are in absolute patient LPS. Shift
    // structure vertices back into absolute LPS so they share a frame with
    // skin/bone in the 3D view.
    let origin = viewer
        .volume
        .as_ref()
        .map(|v| v.origin)
        .unwrap_or([0.0, 0.0, 0.0]);
    // The defacing preview cuts the meshes the way it cuts the image: a
    // triangle whose centre it removes is not drawn (display only).
    let clip = viewer.deface_preview_patient_spec();
    let state = &mut viewer.three_d_state;
    let key = Some((origin, clip.clone()));
    if state.structure_surfaces_key != key {
        state.structure_surfaces.clear();
        state.structure_surfaces_key = key;
    }
    state
        .structure_surfaces
        .resize(viewer.structures.len(), None);
    let mut out = Vec::new();
    for (i, structure) in viewer.structures.iter().enumerate() {
        if !structure.visible {
            continue;
        }
        if let Some(Some(mesh)) = cache.per_structure.get(i) {
            if let Some((source, surface)) = &state.structure_surfaces[i]
                && Arc::ptr_eq(source, mesh)
            {
                out.push((Arc::clone(surface), structure.color));
                continue;
            }
            let mut surface = three_d::structure_to_surface_with_offset(mesh, origin);
            if let Some(spec) = &clip {
                let v = &surface.vertices;
                let indices: Vec<u32> = surface
                    .indices
                    .chunks_exact(3)
                    .filter(|t| {
                        let c: [f64; 3] = std::array::from_fn(|k| {
                            (v[t[0] as usize][k] + v[t[1] as usize][k] + v[t[2] as usize][k]) as f64
                                / 3.0
                        });
                        !crate::model::deface::masks(spec, c)
                    })
                    .flatten()
                    .copied()
                    .collect();
                surface.indices = indices;
            }
            let surface = Arc::new(surface);
            state.structure_surfaces[i] = Some((Arc::clone(mesh), Arc::clone(&surface)));
            out.push((surface, structure.color));
        }
    }
    out
}

/// Keep the cached isodose shells in step with the dose that is on screen:
/// drain a finished background build, and start one whenever the shells are
/// stale (a new dose selection, a moved stop, a changed display threshold).
///
/// Nothing is built while the toggle is off, so users who never ask for dose
/// surfaces never pay for them.
fn sync_isodose_build(viewer: &mut MprViewer, ui: &mut Ui) {
    // Drain first — a build started before the toggle was switched off should
    // still be collected rather than leaked.
    if let Some(rx) = viewer.three_d_state.isodose_pending.take() {
        match rx.try_recv() {
            Ok(result) => {
                // Accept only while the request still describes what is shown.
                if result.signature == viewer.three_d_state.isodose_signature {
                    log::info!(
                        "[3D] isodose build delivered to UI: {} shell(s)",
                        result.shells.len()
                    );
                    viewer.three_d_state.isodose = result.shells;
                    ui.ctx().request_repaint();
                }
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                viewer.three_d_state.isodose_pending = Some(rx);
                ui.ctx().request_repaint();
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                log::warn!("[3D] isodose build channel disconnected (build failed)");
            }
        }
    }

    if !viewer.display_3d.show_isodose_surfaces {
        return;
    }
    let Some(ov) = dose_wash_overlay(viewer) else {
        return;
    };
    let levels = isodose_levels(ov);
    let signature = isodose_geometry_signature(ov, &levels);
    if signature == viewer.three_d_state.isodose_signature {
        return;
    }

    // Stale: drop what we have and mesh the current levels in the background.
    // The dose grid is already in absolute patient LPS — same frame as the
    // skin/bone meshes — so the shells need no origin shift.
    let dose = std::sync::Arc::clone(&ov.volume);
    let iop = ov.iop;
    viewer.three_d_state.isodose_signature = signature;
    viewer.three_d_state.isodose = Vec::new();
    if levels.is_empty() {
        viewer.three_d_state.isodose_pending = None;
        return;
    }
    viewer.three_d_state.isodose_pending = Some(three_d::spawn_isodose_build(
        dose,
        iop,
        levels,
        viewer.display_3d.iso_smoothing.blur_passes(),
        signature,
    ));
    ui.ctx().request_repaint();
}

/// Pair each cached shell with its current dose-wash colour, ascending by
/// level so the paint order puts hotter levels on top.
fn collect_isodose_uploads(
    viewer: &MprViewer,
) -> Vec<(std::sync::Arc<three_d::SurfaceMesh>, egui::Color32)> {
    if !viewer.display_3d.show_isodose_surfaces {
        return Vec::new();
    }
    let Some(ov) = dose_wash_overlay(viewer) else {
        return Vec::new();
    };
    viewer
        .three_d_state
        .isodose
        .iter()
        .map(|shell| (shell.mesh.clone(), isodose_color(ov, shell.level_gy)))
        .collect()
}

pub(super) fn structure_signature(
    uploads: &[(std::sync::Arc<three_d::SurfaceMesh>, egui::Color32)],
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    uploads.len().hash(&mut hasher);
    for (mesh, color) in uploads {
        mesh.indices.len().hash(&mut hasher);
        mesh.vertices.len().hash(&mut hasher);
        color.to_array().hash(&mut hasher);
    }
    hasher.finish()
}
