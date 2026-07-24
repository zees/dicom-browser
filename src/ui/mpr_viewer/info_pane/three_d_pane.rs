use egui::{Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2};

use super::super::MprViewer;
use super::super::bev as bev_mod;
use super::super::geometry::{add3, cross3, dot3, normalize3, scale3};
use super::super::three_d;
use super::super::types::PaneDirtyFlags;
use super::{TAB_STROKE, TEXT_SECONDARY};

pub(super) fn show_threed_meta_controls(viewer: &mut MprViewer, ui: &mut Ui) {
    if viewer.rt_plan.is_some() {
        ui.checkbox(&mut viewer.show_treatment_beams, "Display treatment beams");
        ui.checkbox(&mut viewer.show_setup_beams, "Display setup beams");
    }
    ui.checkbox(&mut viewer.show_bone_surface, "Show bone iso-surface");
    ui.checkbox(&mut viewer.show_skin_surface, "Show skin iso-surface");
}

pub(super) fn render_three_d(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    _vol_dims: Option<(usize, usize, usize)>,
    _spacing: (f32, f32, f32),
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
                    viewer.three_d_state.skin = result.skin;
                    viewer.three_d_state.bone = result.bone;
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

    // ── Kick off a build if we don't have one yet ───────────────────────────
    if !viewer.three_d_state.build_started
        && viewer.three_d_state.skin.is_none()
        && viewer.three_d_state.bone.is_none()
    {
        viewer.three_d_state.build_started = true;
        viewer.three_d_state.pending = Some(three_d::spawn_iso_build(
            volume.clone(),
            viewer.three_d_state.generation,
            viewer.iso_smoothing.blur_passes(),
            // Modality now lives on the volume itself — single source of truth.
            volume.modality.clone(),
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
            "Failed to extract surfaces from the CT volume."
        } else {
            "Building 3D surfaces from the CT volume…"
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
        let iop = volume.iop.unwrap_or([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
        viewer.three_d_state.target = super::super::geometry::voxel_to_patient(
            iop,
            volume.origin,
            volume.spacing,
            viewer.cursor.x,
            viewer.cursor.y,
            viewer.cursor.z,
        );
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
    // Fold per-frame toggleable flags into the upload signature so a change
    // (e.g. user disabling the bone or skin surface) bumps the generation
    // and forces the GPU cache to re-upload with the new mesh selection.
    let upload_signature = structure_signature(&structure_uploads)
        ^ (viewer.show_bone_surface as u64)
        ^ ((viewer.show_skin_surface as u64) << 1);
    if upload_signature != viewer.three_d_state.last_structures_signature {
        viewer.three_d_state.last_structures_signature = upload_signature;
        // Pull a fresh globally-unique id so the shared GPU cache definitely
        // sees a change. A simple +=1 could end up matching a *different*
        // viewer's existing cached_generation and silently skip the re-upload.
        viewer.three_d_state.generation = three_d::fresh_generation();
    }
    let upload = three_d::MeshUpload {
        // Setting toggle — instant skip without invalidating the cached build.
        skin: if viewer.show_skin_surface {
            viewer.three_d_state.skin.clone()
        } else {
            None
        },
        // Setting toggle — instant skip without invalidating the cached build.
        bone: if viewer.show_bone_surface {
            viewer.three_d_state.bone.clone()
        } else {
            None
        },
        structures: structure_uploads,
    };
    let callback = three_d::ThreeDPaintCallback {
        view_proj,
        camera_pos,
        light_dir,
        generation: viewer.three_d_state.generation,
        viewport_size,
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

    // ── RT Plan beam geometry overlay ────────────────────────────────────────
    if (viewer.show_treatment_beams || viewer.show_setup_beams)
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
            viewer.show_treatment_beams,
            viewer.show_setup_beams,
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
    // Camera basis (right=s, up=u, forward=f) — matches `build_view_proj`'s
    // RH look-at construction, with world-up locked to +Z (patient superior).
    let f = {
        let v = [
            target[0] - camera_pos[0],
            target[1] - camera_pos[1],
            target[2] - camera_pos[2],
        ];
        let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt().max(1e-6);
        [v[0] / len, v[1] / len, v[2] / len]
    };
    let up_world = [0.0_f32, 0.0, 1.0];
    let cross = |a: [f32; 3], b: [f32; 3]| -> [f32; 3] {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    };
    let normalize = |v: [f32; 3]| -> [f32; 3] {
        let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt().max(1e-6);
        [v[0] / len, v[1] / len, v[2] / len]
    };
    let s = normalize(cross(f, up_world)); // screen-right axis (world LPS)
    let u = cross(s, f); // screen-up axis (already unit)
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

/// Rodrigues' rotation: rotate `v` around unit `axis` by `angle` radians.
pub(super) fn rodrigues_rotate(v: [f32; 3], axis: [f32; 3], angle: f32) -> [f32; 3] {
    let (cos_a, sin_a) = (angle.cos(), angle.sin());
    add3(
        add3(scale3(v, cos_a), scale3(cross3(axis, v), sin_a)),
        scale3(axis, dot3(axis, v) * (1.0 - cos_a)),
    )
}

/// Returns the signed arc in degrees that the gantry traverses from `first` to
/// `last` given a rotation direction ("CW", "CC", or anything else for short arc).
pub(super) fn signed_arc_deg(first: f32, last: f32, direction: &str) -> f32 {
    let diff = last - first;
    match direction.trim().to_ascii_uppercase().as_str() {
        "CW" => {
            if diff > 0.0 {
                diff
            } else if diff < 0.0 {
                diff + 360.0
            } else {
                0.0
            }
        }
        "CC" => {
            if diff < 0.0 {
                diff
            } else if diff > 0.0 {
                diff - 360.0
            } else {
                0.0
            }
        }
        _ => {
            let mut d = diff;
            while d > 180.0 {
                d -= 360.0;
            }
            while d < -180.0 {
                d += 360.0;
            }
            d
        }
    }
}

/// Samples `steps+1` arc points by rotating in the plane of the two
/// source–isocenter vectors (Rodrigues), respecting CW/CC direction so that
/// arcs spanning more than 180° are drawn correctly.  `arc_diff_deg` is the
/// signed sweep produced by `signed_arc_deg`.
pub(super) fn arc_source_points_directed(
    iso: [f32; 3],
    first_gantry: f32,
    couch: f32,
    sad: f32,
    arc_diff_deg: f32,
    steps: usize,
) -> Vec<[f32; 3]> {
    let last_gantry = first_gantry + arc_diff_deg;
    let u = scale3(bev_mod::beam_direction(first_gantry, couch), -1.0);
    let v = scale3(bev_mod::beam_direction(last_gantry, couch), -1.0);

    let n_raw = cross3(u, v);
    let n_len = (n_raw[0] * n_raw[0] + n_raw[1] * n_raw[1] + n_raw[2] * n_raw[2]).sqrt();
    if n_len < 1e-6 {
        return vec![add3(iso, scale3(u, sad)), add3(iso, scale3(v, sad))];
    }
    let n = normalize3(n_raw);

    let short_angle = dot3(u, v).clamp(-1.0, 1.0).acos();

    // Determine whether CW (increasing gantry) maps to +n or -n rotation.
    let u_cw = scale3(bev_mod::beam_direction(first_gantry + 0.1, couch), -1.0);
    let cw_is_positive = dot3(cross3(u, u_cw), n) > 0.0;

    let is_cw = arc_diff_deg > 0.0;
    let base_ang = if arc_diff_deg.abs() <= 180.0 {
        short_angle
    } else {
        std::f32::consts::TAU - short_angle
    };
    let theta: f32 = if is_cw == cw_is_positive {
        base_ang
    } else {
        -base_ang
    };

    (0..=steps)
        .map(|i| {
            let t = i as f32 / steps as f32;
            add3(iso, scale3(rodrigues_rotate(u, n, theta * t), sad))
        })
        .collect()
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
/// Static beams: one dashed blue line from X-ray source to isocenter.
/// Arc beams: dashed lines at start and end gantry angles, connected by a
/// smooth arc lying in the plane of those two lines (Rodrigues rotation).
///
/// Returns `(hover_pos, tooltip_text)` when the pointer is within 8 px of
/// any beam line so the caller can display a styled tooltip.
pub(super) fn draw_beam_overlays_3d(
    painter: &egui::Painter,
    rect: Rect,
    view_proj: [[f32; 4]; 4],
    plan: &crate::model::RtPlan,
    hover_pos: Option<Pos2>,
    show_treatment: bool,
    show_setup: bool,
) -> Option<(Pos2, String)> {
    let hover_color = Color32::WHITE;
    const HOVER_DIST: f32 = 8.0;
    const ARC_STEPS: usize = 32;
    const DASH: f32 = 7.0;
    const GAP: f32 = 4.0;
    const LABEL_INSET: f32 = 18.0;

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

        let Some(iso) = beam.control_points.iter().find_map(|cp| cp.isocenter_mm) else {
            continue;
        };

        let first_gantry = beam
            .control_points
            .first()
            .map(|cp| cp.gantry_angle_deg)
            .unwrap_or(0.0);
        let last_gantry = beam
            .control_points
            .last()
            .map(|cp| cp.gantry_angle_deg)
            .unwrap_or(0.0);
        let couch = beam
            .control_points
            .first()
            .map(|cp| cp.patient_support_angle_deg)
            .unwrap_or(0.0);
        let rotation_dir = beam
            .control_points
            .first()
            .map(|cp| cp.gantry_rotation_direction.as_str())
            .unwrap_or("");
        let is_arc = beam.control_points.len() >= 2 && (first_gantry - last_gantry).abs() > 1.0;
        let arc_diff = signed_arc_deg(first_gantry, last_gantry, rotation_dir);

        let source_at = |gantry: f32| -> [f32; 3] {
            let dir = bev_mod::beam_direction(gantry, couch);
            add3(iso, scale3(dir, -sad))
        };

        let beam_color = if is_treatment {
            Color32::from_rgb(255, 80, 80)
        } else {
            Color32::from_rgb(80, 160, 255)
        };

        let iso_screen = world_to_screen(iso, view_proj, rect);
        let src_start = source_at(first_gantry);
        let src_end = source_at(last_gantry);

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
            min_dist = min_dist.min(test(src_start, iso));
            if is_arc {
                min_dist = min_dist.min(test(src_end, iso));
                let pts =
                    arc_source_points_directed(iso, first_gantry, couch, sad, arc_diff, ARC_STEPS);
                for w in pts.windows(2) {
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
        if let (Some(s), Some(i)) = (world_to_screen(src_start, view_proj, rect), iso_screen) {
            draw_dashed_line(painter, s, i, stroke, DASH, GAP);
        }
        if is_arc {
            if let (Some(s), Some(i)) = (world_to_screen(src_end, view_proj, rect), iso_screen) {
                draw_dashed_line(painter, s, i, stroke, DASH, GAP);
            }
            let pts =
                arc_source_points_directed(iso, first_gantry, couch, sad, arc_diff, ARC_STEPS);
            let screens: Vec<Option<Pos2>> = pts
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
            tooltip = if is_arc {
                let dir_label = match rotation_dir.trim().to_ascii_uppercase().as_str() {
                    "CW" => " CW",
                    "CC" => " CC",
                    _ => "",
                };
                Some((
                    hp,
                    format!(
                        "{} (arc)\nGantry: {:.1}° → {:.1}° ({:+.1}°{})\nCouch: {:.1}°\nSAD: {:.0} mm",
                        beam.name, first_gantry, last_gantry, arc_diff, dir_label, couch, sad,
                    ),
                ))
            } else {
                Some((
                    hp,
                    format!(
                        "{}\nGantry: {:.1}°\nCouch: {:.1}°\nSAD: {:.0} mm",
                        beam.name, first_gantry, couch, sad,
                    ),
                ))
            };
        }
    }

    tooltip
}

pub(super) fn collect_structure_uploads(
    viewer: &MprViewer,
) -> Vec<(three_d::SurfaceMesh, egui::Color32)> {
    let Some(cache) = viewer.structure_masks.as_ref() else {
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
    let mut out = Vec::new();
    for (i, structure) in viewer.structures.iter().enumerate() {
        if !structure.visible {
            continue;
        }
        if let Some(Some(mesh)) = cache.per_structure.get(i) {
            out.push((
                three_d::structure_to_surface_with_offset(mesh, origin),
                structure.color,
            ));
        }
    }
    out
}

pub(super) fn structure_signature(uploads: &[(three_d::SurfaceMesh, egui::Color32)]) -> u64 {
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
