// ---------------------------------------------------------------------------
// RT structure mesh build pipeline and boundary rendering.
//
// Each visible structure is reconstructed as a smoothed 3D triangle mesh in
// `structure_mesh.rs`. This module orchestrates the parallel rayon build,
// streams progress via mpsc, and exposes the egui drawing bridges
// (`draw_structure_overlays`, `beam_plane_boundary_segments`).
// ---------------------------------------------------------------------------

use log::debug;
use std::sync::{mpsc, Arc};
use std::sync::atomic::{AtomicUsize, Ordering};

use egui::{Pos2, Stroke};
use rayon::prelude::*;

use crate::model::{Cursor3D, RtStructure, SamplingGeometry};

use super::geometry::{cross3, dot3, normalize3};
use super::structure_mesh::{
    self, intersect_mesh_with_axis_plane, intersect_mesh_with_oblique_plane, StructureMesh,
};
use super::types::{
    Plane, ResolvedContourSampling, StructureBuildMsg, StructureMaskCache,
};

// ── Screen coordinate helper ─────────────────────────────────────────────────

#[inline]
fn map_plane_mm_to_screen(
    u_mm: f32,
    v_mm_raw: f32,
    origin: Pos2,
    scale: f32,
    v_flip: bool,
    phys_h: f32,
) -> Pos2 {
    let v_mm = if v_flip { phys_h - v_mm_raw } else { v_mm_raw };
    Pos2::new(origin.x + u_mm * scale, origin.y + v_mm * scale)
}

// ── Structure overlay rendering ──────────────────────────────────────────────

/// Draw all visible RT structure overlays onto a viewport painter.
///
/// Falls back to direct geometric contour intersection while the mesh cache
/// is still building or for structures whose mesh isn't ready.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_structure_overlays(
    painter: &egui::Painter,
    structures: &[RtStructure],
    structure_masks: Option<&StructureMaskCache>,
    plane: Plane,
    cursor: Cursor3D,
    _target_dims: (usize, usize, usize),
    (dz, dy, dx): (f32, f32, f32),
    _target_iop: Option<[f32; 6]>,
    origin: Pos2,
    scale: f32,
    v_flip: bool,
    phys_h: f32,
) {
    if structures.is_empty() {
        return;
    }

    let plane_mm = match plane {
        Plane::Axial    => cursor.z * dz,
        Plane::Coronal  => cursor.y * dy,
        Plane::Sagittal => cursor.x * dx,
    };

    for (si, structure) in structures.iter().enumerate() {
        if !structure.visible {
            continue;
        }

        if let Some(cache) = structure_masks {
            if let Some(mesh) = cache.per_structure.get(si).and_then(|c| c.as_ref()) {
                let segments = intersect_mesh_with_axis_plane(mesh, plane, plane_mm);
                if !segments.is_empty() {
                    let stroke = Stroke::new(1.25, structure.color);
                    for (a, b) in segments {
                        painter.line_segment(
                            [
                                map_plane_mm_to_screen(a[0], a[1], origin, scale, v_flip, phys_h),
                                map_plane_mm_to_screen(b[0], b[1], origin, scale, v_flip, phys_h),
                            ],
                            stroke,
                        );
                    }
                    continue;
                }
                // Mesh exists but doesn't cross this plane — nothing more to draw.
                continue;
            }
        }

        // Fallback: direct geometric contour intersection (used while the mesh
        // cache is still building or for structures that have no cache entry).
        let (slice_mm, tolerance_mm) = match plane {
            Plane::Axial    => (cursor.z * dz, dz.max(0.5)),
            Plane::Coronal  => (cursor.y * dy, dy.max(0.5)),
            Plane::Sagittal => (cursor.x * dx, dx.max(0.5)),
        };

        let polylines_mm = match plane {
            Plane::Axial    => structure.intersect_axial(slice_mm, tolerance_mm),
            Plane::Coronal  => structure.intersect_coronal(slice_mm, tolerance_mm),
            Plane::Sagittal => structure.intersect_sagittal(slice_mm, tolerance_mm),
        };

        for poly in polylines_mm {
            if poly.len() >= 2 {
                let mut screen_pts = Vec::with_capacity(poly.len() + 1);
                for [u_mm, v_mm_raw] in &poly {
                    screen_pts.push(map_plane_mm_to_screen(
                        *u_mm,
                        *v_mm_raw,
                        origin,
                        scale,
                        v_flip,
                        phys_h,
                    ));
                }
                if screen_pts.first() != screen_pts.last() {
                    if let Some(first) = screen_pts.first().copied() {
                        screen_pts.push(first);
                    }
                }
                painter.add(egui::Shape::line(
                    screen_pts,
                    Stroke::new(1.5, structure.color),
                ));
            }
        }
    }
}

// ── Structure mesh build pipeline ────────────────────────────────────────────

pub(super) fn build_structure_slice_cache_with_progress(
    structures: &[RtStructure],
    build_flags: &[bool],
    dims: (usize, usize, usize),
    spacing: (f32, f32, f32),
    generation: u64,
    tx: &mpsc::Sender<StructureBuildMsg>,
) {
    let (nz, ny, nx) = dims;
    let (dz, dy, dx) = spacing;
    let total = structures.len();
    let done = Arc::new(AtomicUsize::new(0));
    let tx_progress = tx.clone();

    let _: Vec<()> = structures
        .par_iter()
        .enumerate()
        .map_init(
            || tx_progress.clone(),
            |tx_local, (idx, structure)| {
                if !build_flags.get(idx).copied().unwrap_or(false) {
                    return;
                }
                if dz <= 0.0 || dy <= 0.0 || dx <= 0.0 || nz == 0 || ny == 0 || nx == 0 {
                    return;
                }

                let resolved = resolve_contour_sampling(structure);
                if resolved.is_empty() {
                    let completed = done.fetch_add(1, Ordering::Relaxed) + 1;
                    let _ = tx_local.send(StructureBuildMsg::Progress {
                        generation,
                        done: completed,
                        total,
                    });
                    return;
                }

                if let Some(mesh) = structure_mesh::build_structure_mesh(&resolved, spacing) {
                    let _ = tx_local.send(StructureBuildMsg::RoiReady {
                        generation,
                        index: idx,
                        mesh,
                    });
                }

                let completed = done.fetch_add(1, Ordering::Relaxed) + 1;
                let _ = tx_local.send(StructureBuildMsg::Progress {
                    generation,
                    done: completed,
                    total,
                });
            },
        )
        .collect();
}

// ── Contour resolution (geometry-aware sampling) ─────────────────────────────

fn resolve_contour_sampling(structure: &RtStructure) -> Vec<ResolvedContourSampling> {
    let mut resolved = Vec::new();

    for (contour_index, points_mm) in structure.contours.iter().enumerate() {
        let Some(geometry) = structure.effective_sampling_geometry(contour_index).cloned() else {
            continue;
        };
        if points_mm.len() < 3 {
            continue;
        }

        let Some(plane_offset_mm) = structure
            .contour_sampling
            .get(contour_index)
            .and_then(|meta| meta.plane_offset_mm)
            .or_else(|| compute_contour_plane_offset_mm(points_mm, &geometry))
        else {
            debug!(
                "RTSTRUCT: contour resolution skipped for '{}' contour={} due to incomplete sampling geometry",
                structure.name,
                contour_index,
            );
            continue;
        };

        if let Some(normal_span_mm) = contour_normal_span_mm(points_mm, &geometry) {
            if normal_span_mm > 0.5 {
                debug!(
                    "RTSTRUCT: contour plane residual for '{}' contour={} is {:.6} mm",
                    structure.name,
                    contour_index,
                    normal_span_mm,
                );
            }
        }

        resolved.push(ResolvedContourSampling {
            contour_index,
            points_mm: points_mm.clone(),
            geometry,
            plane_offset_mm,
        });
    }

    resolved
}

fn compute_contour_plane_offset_mm(
    points_mm: &[[f32; 3]],
    geometry: &SamplingGeometry,
) -> Option<f32> {
    let ipp = geometry.image_position?;
    let normal = sampling_geometry_normal(geometry)?;
    let sum = points_mm.iter().fold(0.0f32, |acc, point| {
        acc + dot3(
            [point[0] - ipp[0], point[1] - ipp[1], point[2] - ipp[2]],
            normal,
        )
    });
    Some(sum / points_mm.len() as f32)
}

fn contour_normal_span_mm(points_mm: &[[f32; 3]], geometry: &SamplingGeometry) -> Option<f32> {
    let ipp = geometry.image_position?;
    let normal = sampling_geometry_normal(geometry)?;
    let mut min_offset = f32::INFINITY;
    let mut max_offset = f32::NEG_INFINITY;
    for point in points_mm {
        let offset = dot3(
            [point[0] - ipp[0], point[1] - ipp[1], point[2] - ipp[2]],
            normal,
        );
        min_offset = min_offset.min(offset);
        max_offset = max_offset.max(offset);
    }
    Some(max_offset - min_offset)
}

fn sampling_geometry_normal(geometry: &SamplingGeometry) -> Option<[f32; 3]> {
    let iop = geometry.image_orientation?;
    Some(normalize3(cross3(
        [iop[0], iop[1], iop[2]],
        [iop[3], iop[4], iop[5]],
    )))
}

// ── Structure geometry estimates ─────────────────────────────────────────────

pub(super) fn estimate_structure_voxel_volume(
    structure: &RtStructure,
    (dz, dy, dx): (f32, f32, f32),
) -> usize {
    if dz <= 0.0 || dy <= 0.0 || dx <= 0.0 {
        return 0;
    }
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut min_z = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    let mut max_z = f32::NEG_INFINITY;

    for contour in &structure.contours {
        for point in contour {
            min_x = min_x.min(point[0]);
            min_y = min_y.min(point[1]);
            min_z = min_z.min(point[2]);
            max_x = max_x.max(point[0]);
            max_y = max_y.max(point[1]);
            max_z = max_z.max(point[2]);
        }
    }

    if !min_x.is_finite() || !min_y.is_finite() || !min_z.is_finite()
        || !max_x.is_finite() || !max_y.is_finite() || !max_z.is_finite()
    {
        return 0;
    }

    let sx = ((max_x - min_x) / dx).abs().ceil().max(1.0) as usize;
    let sy = ((max_y - min_y) / dy).abs().ceil().max(1.0) as usize;
    let sz = ((max_z - min_z) / dz).abs().ceil().max(1.0) as usize;
    sx.saturating_mul(sy).saturating_mul(sz)
}

pub(super) fn structure_z_range_mm(structure: &RtStructure) -> Option<(f32, f32)> {
    let mut z_min = f32::INFINITY;
    let mut z_max = f32::NEG_INFINITY;
    for contour in &structure.contours {
        for p in contour {
            z_min = z_min.min(p[2]);
            z_max = z_max.max(p[2]);
        }
    }
    if z_min.is_finite() && z_max.is_finite() {
        Some((z_min, z_max))
    } else {
        None
    }
}

// ── Beam's-eye-view oblique slice of a structure ─────────────────────────────

/// Slice the structure mesh with the beam's isocenter plane and return
/// boundary segments in beam (u, v) mm coordinates (u along `right`, v along
/// `up`, zero at `iso`).
pub(super) fn beam_plane_boundary_segments(
    mesh: &StructureMesh,
    iso: [f32; 3],
    right: [f32; 3],
    up: [f32; 3],
) -> Vec<([f32; 2], [f32; 2])> {
    intersect_mesh_with_oblique_plane(mesh, iso, right, up)
}
