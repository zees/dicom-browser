// ---------------------------------------------------------------------------
// RT structure occupancy build pipeline and boundary rendering.
//
// Includes: parallel rayon rasterisation, mpsc progress messages,
// and the egui drawing bridge (draw_structure_overlays).
// ---------------------------------------------------------------------------

use log::{debug, trace};
use std::sync::{mpsc, Arc};
use std::sync::atomic::{AtomicUsize, Ordering};

use egui::{Color32, Pos2, Stroke};
use rayon::prelude::*;

use crate::model::{Cursor3D, RtStructure, SamplingGeometry};

use super::geometry::{
    add3, cross3, dot3, extract_boundary_segments_from_plane_mask,
    intersect_voxel_with_view_plane, is_identity_axial_iop, normalize3,
    oblique_plane_steps, point_in_polygon, polygon_covers_cell, scale3,
    voxel_corners,
};
use super::types::{
    ContourPlaneFrame, NativeOccupancyShape, OccupancyLattice,
    ResolvedContourSampling, StructureBuildMsg, StructureMaskCache,
    StructureNativeLattice, StructureOccupancy, TargetCacheLattice, Plane,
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
/// Falls back to direct geometric contour intersection while the occupancy
/// cache is still building.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_structure_overlays(
    painter: &egui::Painter,
    structures: &[RtStructure],
    structure_masks: Option<&StructureMaskCache>,
    plane: Plane,
    cursor: Cursor3D,
    target_dims: (usize, usize, usize),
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

    for (si, structure) in structures.iter().enumerate() {
        if !structure.visible {
            continue;
        }

        if let Some(cache) = structure_masks {
            if let Some(occupancy) = cache.per_structure.get(si).and_then(|c| c.as_ref()) {
                if draw_cached_occupancy_boundary(
                    painter,
                    occupancy,
                    plane,
                    cursor,
                    target_dims,
                    (dz, dy, dx),
                    origin,
                    scale,
                    v_flip,
                    phys_h,
                    structure.color,
                ) {
                    continue;
                }
            }
        }

        // Fallback: direct geometric contour intersection (used while cache
        // is still building or for structures that have no cache entry yet).
        let (slice_mm, tolerance_mm) = match plane {
            Plane::Axial => (cursor.z * dz, dz.max(0.5)),
            Plane::Coronal => (cursor.y * dy, dy.max(0.5)),
            Plane::Sagittal => (cursor.x * dx, dx.max(0.5)),
        };

        let polylines_mm = match plane {
            Plane::Axial => structure.intersect_axial(slice_mm, tolerance_mm),
            Plane::Coronal => structure.intersect_coronal(slice_mm, tolerance_mm),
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

#[allow(dead_code)]
fn _structure_max_normal_span_mm(structure: &RtStructure, normal: [f32; 3]) -> f32 {
    let mut max_span = 0.0f32;

    for contour in &structure.contours {
        if contour.is_empty() {
            continue;
        }
        let mut min_t = f32::INFINITY;
        let mut max_t = f32::NEG_INFINITY;
        for p in contour {
            let t = p[0] * normal[0] + p[1] * normal[1] + p[2] * normal[2];
            min_t = min_t.min(t);
            max_t = max_t.max(t);
        }
        if min_t.is_finite() && max_t.is_finite() {
            max_span = max_span.max(max_t - min_t);
        }
    }

    max_span
}

#[allow(clippy::too_many_arguments)]
fn draw_cached_occupancy_boundary(
    painter: &egui::Painter,
    occupancy: &StructureOccupancy,
    plane: Plane,
    cursor: Cursor3D,
    target_dims: (usize, usize, usize),
    target_spacing: (f32, f32, f32),
    origin: Pos2,
    scale: f32,
    v_flip: bool,
    phys_h: f32,
    color: Color32,
) -> bool {
    let stroke = Stroke::new(1.25, color);
    let Some(segments) = extract_occupancy_segments_for_plane(
        occupancy,
        plane,
        cursor,
        target_dims,
        target_spacing,
    ) else {
        return false;
    };
    for (a, b) in segments {
        painter.line_segment(
            [
                map_plane_mm_to_screen(a[0], a[1], origin, scale, v_flip, phys_h),
                map_plane_mm_to_screen(b[0], b[1], origin, scale, v_flip, phys_h),
            ],
            stroke,
        );
    }
    true
}

// ── Occupancy segment extraction ─────────────────────────────────────────────

fn extract_occupancy_segments_for_plane(
    occupancy: &StructureOccupancy,
    plane: Plane,
    cursor: Cursor3D,
    target_dims: (usize, usize, usize),
    target_spacing: (f32, f32, f32),
) -> Option<Vec<([f32; 2], [f32; 2])>> {
    match occupancy.lattice {
        OccupancyLattice::Target(target_lattice) => {
            Some(extract_target_occupancy_segments_for_plane(occupancy, target_lattice, plane, cursor))
        }
        OccupancyLattice::Native(native_lattice, shape) => {
            extract_native_occupancy_segments_for_plane(
                occupancy,
                native_lattice,
                shape,
                plane,
                cursor,
                target_dims,
                target_spacing,
            )
        }
    }
}

fn extract_target_occupancy_segments_for_plane(
    occupancy: &StructureOccupancy,
    target_lattice: TargetCacheLattice,
    plane: Plane,
    cursor: Cursor3D,
) -> Vec<([f32; 2], [f32; 2])> {
    let (nz, ny, nx) = target_lattice.dims;
    let (dz, dy, dx) = target_lattice.spacing;
    let mask = &occupancy.filled_cells;
    let mut plane_mask;
    let (width, height, u_step, v_step) = match plane {
        Plane::Axial => {
            let z = cursor.axial_index();
            if z >= nz {
                return Vec::new();
            }
            plane_mask = vec![0u8; ny * nx];
            for y in 0..ny {
                let src = z * ny * nx + y * nx;
                let dst = y * nx;
                plane_mask[dst..dst + nx].copy_from_slice(&mask[src..src + nx]);
            }
            (nx, ny, dx, dy)
        }
        Plane::Coronal => {
            let y = cursor.coronal_index();
            if y >= ny {
                return Vec::new();
            }
            plane_mask = vec![0u8; nz * nx];
            for z in 0..nz {
                for x in 0..nx {
                    plane_mask[z * nx + x] = mask[z * ny * nx + y * nx + x];
                }
            }
            (nx, nz, dx, dz)
        }
        Plane::Sagittal => {
            let x = cursor.sagittal_index();
            if x >= nx {
                return Vec::new();
            }
            plane_mask = vec![0u8; nz * ny];
            for z in 0..nz {
                for y in 0..ny {
                    plane_mask[z * ny + y] = mask[z * ny * nx + y * nx + x];
                }
            }
            (ny, nz, dy, dz)
        }
    };

    extract_boundary_segments_from_plane_mask(&plane_mask, width, height, u_step, v_step, 0.0, 0.0)
}

fn extract_native_occupancy_segments_for_plane(
    occupancy: &StructureOccupancy,
    native_lattice: StructureNativeLattice,
    shape: NativeOccupancyShape,
    plane: Plane,
    cursor: Cursor3D,
    target_dims: (usize, usize, usize),
    target_spacing: (f32, f32, f32),
) -> Option<Vec<([f32; 2], [f32; 2])>> {
    if !is_identity_axial_iop(native_lattice.image_orientation) {
        return extract_oblique_native_occupancy_segments_for_plane(
            occupancy,
            native_lattice,
            shape,
            plane,
            cursor,
            target_dims,
            target_spacing,
        );
    }

    let (dz, dy, dx) = target_spacing;
    let mut plane_mask;
    let (width, height, u_step, v_step, u_origin, v_origin, plane_mm) = match plane {
        Plane::Axial => {
            plane_mask = vec![0u8; shape.cols * shape.rows];
            (
                shape.rows,
                shape.cols,
                native_lattice.pixel_spacing.0,
                native_lattice.pixel_spacing.1,
                native_lattice.image_position[0] + shape.row_start as f32 * native_lattice.pixel_spacing.0,
                native_lattice.image_position[1] + shape.col_start as f32 * native_lattice.pixel_spacing.1,
                cursor.z * dz,
            )
        }
        Plane::Coronal => {
            plane_mask = vec![0u8; shape.slices * shape.rows];
            (
                shape.rows,
                shape.slices,
                native_lattice.pixel_spacing.0,
                native_lattice.slice_spacing,
                native_lattice.image_position[0] + shape.row_start as f32 * native_lattice.pixel_spacing.0,
                native_lattice.image_position[2] + shape.slice_start as f32 * native_lattice.slice_spacing,
                cursor.y * dy,
            )
        }
        Plane::Sagittal => {
            plane_mask = vec![0u8; shape.slices * shape.cols];
            (
                shape.cols,
                shape.slices,
                native_lattice.pixel_spacing.1,
                native_lattice.slice_spacing,
                native_lattice.image_position[1] + shape.col_start as f32 * native_lattice.pixel_spacing.1,
                native_lattice.image_position[2] + shape.slice_start as f32 * native_lattice.slice_spacing,
                cursor.x * dx,
            )
        }
    };

    for slice in 0..shape.slices {
        for row in 0..shape.rows {
            for col in 0..shape.cols {
                let native_idx = slice * shape.rows * shape.cols + row * shape.cols + col;
                if occupancy.filled_cells[native_idx] == 0 {
                    continue;
                }

                match plane {
                    Plane::Axial => {
                        let z0 = native_lattice.image_position[2]
                            + (shape.slice_start + slice as i32) as f32 * native_lattice.slice_spacing;
                        let z1 = z0 + native_lattice.slice_spacing;
                        if plane_mm >= z0 && plane_mm <= z1 {
                            plane_mask[col * shape.rows + row] = 1;
                        }
                    }
                    Plane::Coronal => {
                        let y0 = native_lattice.image_position[1]
                            + (shape.col_start + col as i32) as f32 * native_lattice.pixel_spacing.1;
                        let y1 = y0 + native_lattice.pixel_spacing.1;
                        if plane_mm >= y0 && plane_mm <= y1 {
                            plane_mask[slice * shape.rows + row] = 1;
                        }
                    }
                    Plane::Sagittal => {
                        let x0 = native_lattice.image_position[0]
                            + (shape.row_start + row as i32) as f32 * native_lattice.pixel_spacing.0;
                        let x1 = x0 + native_lattice.pixel_spacing.0;
                        if plane_mm >= x0 && plane_mm <= x1 {
                            plane_mask[slice * shape.cols + col] = 1;
                        }
                    }
                }
            }
        }
    }

    Some(extract_boundary_segments_from_plane_mask(
        &plane_mask,
        width,
        height,
        u_step,
        v_step,
        u_origin,
        v_origin,
    ))
}

fn extract_oblique_native_occupancy_segments_for_plane(
    occupancy: &StructureOccupancy,
    native_lattice: StructureNativeLattice,
    shape: NativeOccupancyShape,
    plane: Plane,
    cursor: Cursor3D,
    _target_dims: (usize, usize, usize),
    target_spacing: (f32, f32, f32),
) -> Option<Vec<([f32; 2], [f32; 2])>> {
    let plane_mm = match plane {
        Plane::Axial => cursor.z * target_spacing.0,
        Plane::Coronal => cursor.y * target_spacing.1,
        Plane::Sagittal => cursor.x * target_spacing.2,
    };

    let row_vec = scale3(
        [
            native_lattice.image_orientation[0],
            native_lattice.image_orientation[1],
            native_lattice.image_orientation[2],
        ],
        native_lattice.pixel_spacing.0,
    );
    let col_vec = scale3(
        [
            native_lattice.image_orientation[3],
            native_lattice.image_orientation[4],
            native_lattice.image_orientation[5],
        ],
        native_lattice.pixel_spacing.1,
    );
    let normal = normalize3(cross3(
        [
            native_lattice.image_orientation[0],
            native_lattice.image_orientation[1],
            native_lattice.image_orientation[2],
        ],
        [
            native_lattice.image_orientation[3],
            native_lattice.image_orientation[4],
            native_lattice.image_orientation[5],
        ],
    ));
    let slice_vec = scale3(normal, native_lattice.slice_spacing);

    let (u_step, v_step) = oblique_plane_steps(row_vec, col_vec, slice_vec, plane)?;
    let mut polygons: Vec<Vec<[f32; 2]>> = Vec::new();
    let mut min_u = f32::INFINITY;
    let mut min_v = f32::INFINITY;
    let mut max_u = f32::NEG_INFINITY;
    let mut max_v = f32::NEG_INFINITY;

    for slice in 0..shape.slices {
        for row in 0..shape.rows {
            for col in 0..shape.cols {
                let native_idx = slice * shape.rows * shape.cols + row * shape.cols + col;
                if occupancy.filled_cells[native_idx] == 0 {
                    continue;
                }

                let voxel_origin = add3(
                    add3(
                        add3(
                            native_lattice.image_position,
                            scale3(row_vec, (shape.row_start + row as i32) as f32),
                        ),
                        scale3(col_vec, (shape.col_start + col as i32) as f32),
                    ),
                    scale3(slice_vec, (shape.slice_start + slice as i32) as f32),
                );

                let corners = voxel_corners(voxel_origin, row_vec, col_vec, slice_vec);
                let polygon = intersect_voxel_with_view_plane(&corners, plane, plane_mm);
                if polygon.len() < 3 {
                    continue;
                }
                for point in &polygon {
                    min_u = min_u.min(point[0]);
                    min_v = min_v.min(point[1]);
                    max_u = max_u.max(point[0]);
                    max_v = max_v.max(point[1]);
                }
                polygons.push(polygon);
            }
        }
    }

    if polygons.is_empty() || !min_u.is_finite() || !min_v.is_finite() || !max_u.is_finite() || !max_v.is_finite() {
        return Some(Vec::new());
    }

    let width = (((max_u - min_u) / u_step).ceil().max(0.0) as usize).saturating_add(1);
    let height = (((max_v - min_v) / v_step).ceil().max(0.0) as usize).saturating_add(1);
    if width == 0 || height == 0 {
        return Some(Vec::new());
    }

    let mut plane_mask = vec![0u8; width * height];
    for polygon_mm in polygons {
        let polygon_uv: Vec<(f32, f32)> = polygon_mm
            .iter()
            .map(|point| ((point[0] - min_u) / u_step, (point[1] - min_v) / v_step))
            .collect();
        let ((u0, u1), (v0, v1)) = polygon_bounds_i32(&polygon_uv);
        for vv in v0..=v1 {
            for uu in u0..=u1 {
                if uu < 0 || vv < 0 {
                    continue;
                }
                let (u_idx, v_idx) = (uu as usize, vv as usize);
                if u_idx >= width || v_idx >= height {
                    continue;
                }
                if polygon_covers_cell(uu as f32, vv as f32, &polygon_uv) {
                    plane_mask[v_idx * width + u_idx] = 1;
                }
            }
        }
    }

    Some(extract_boundary_segments_from_plane_mask(
        &plane_mask,
        width,
        height,
        u_step,
        v_step,
        min_u,
        min_v,
    ))
}

// ── Structure build pipeline ─────────────────────────────────────────────────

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

                let resolved_contours = resolve_contour_sampling(structure);
                let target_lattice = TargetCacheLattice {
                    dims: (nz, ny, nx),
                    spacing: (dz, dy, dx),
                };

                if let Some(target_occupancy) = build_target_occupancy_from_sampling_geometry(
                    structure,
                    &resolved_contours,
                    target_lattice,
                ) {
                    let _ = tx_local.send(StructureBuildMsg::RoiReady {
                        generation,
                        index: idx,
                        occupancy: target_occupancy,
                    });

                    let completed = done.fetch_add(1, Ordering::Relaxed) + 1;
                    let _ = tx_local.send(StructureBuildMsg::Progress {
                        generation,
                        done: completed,
                        total,
                    });
                    return;
                }

                // ── Fallback raster path ─────────────────────────────────
                // This path is used for BRTO contours and for structures
                // whose SPPC metadata is incomplete. The occupancy mask is
                // indexed in CT grid coordinates.
                //
                // The mask is always indexed in CT grid (nz × ny × nx) with
                // CT spacing.  Each contour's filled pixels are converted back
                // to patient-XYZ and mapped to the CT grid cell.
                let target_occupancy = match rasterize_resolved_contours_to_target_occupancy(
                    &structure.name,
                    &resolved_contours,
                    target_lattice,
                ) {
                    Some(occupancy) => occupancy,
                    None => {
                        let completed = done.fetch_add(1, Ordering::Relaxed) + 1;
                        let _ = tx_local.send(StructureBuildMsg::Progress {
                            generation,
                            done: completed,
                            total,
                        });
                        return;
                    }
                };

                let _ = tx_local.send(StructureBuildMsg::RoiReady {
                    generation,
                    index: idx,
                    occupancy: target_occupancy,
                });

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

fn build_target_occupancy_from_sampling_geometry(
    _structure: &RtStructure,
    resolved_contours: &[ResolvedContourSampling],
    _target_lattice: TargetCacheLattice,
) -> Option<StructureOccupancy> {
    let native_lattice = derive_structure_native_lattice(resolved_contours)?;
    rasterize_structure_to_native_occupancy(
        resolved_contours,
        native_lattice,
    )
}

fn rasterize_structure_to_native_occupancy(
    resolved_contours: &[ResolvedContourSampling],
    native_lattice: StructureNativeLattice,
) -> Option<StructureOccupancy> {
    let iop = native_lattice.image_orientation;
    let ipp = native_lattice.image_position;
    let (ps_row, ps_col) = native_lattice.pixel_spacing;
    let slice_spacing = native_lattice.slice_spacing;
    if ps_row <= 0.0 || ps_col <= 0.0 {
        return None;
    }

    let row_dir = normalize3([iop[0], iop[1], iop[2]]);
    let col_dir = normalize3([iop[3], iop[4], iop[5]]);
    let slice_fill_ranges = contour_slice_fill_ranges(resolved_contours, slice_spacing);

    let mut min_slice = i32::MAX;
    let mut max_slice = i32::MIN;
    let mut min_row = i32::MAX;
    let mut max_row = i32::MIN;
    let mut min_col = i32::MAX;
    let mut max_col = i32::MIN;

    for (contour_idx, resolved) in resolved_contours.iter().enumerate() {
        if resolved.points_mm.len() < 3 {
            continue;
        }

        let poly_uv = project_points_to_plane_uv(&resolved.points_mm, ipp, row_dir, col_dir, ps_row, ps_col);

        if poly_uv.len() < 3 {
            continue;
        }

        let (slice_start, slice_end) = slice_fill_ranges[contour_idx];
        min_slice = min_slice.min(slice_start);
        max_slice = max_slice.max(slice_end);

        let (mut min_u, mut max_u, mut min_v, mut max_v) = (
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
        );
        for (u, v) in &poly_uv {
            min_u = min_u.min(*u);
            max_u = max_u.max(*u);
            min_v = min_v.min(*v);
            max_v = max_v.max(*v);
        }

        let u0 = min_u.floor() as i32;
        let u1 = max_u.ceil() as i32;
        let v0 = min_v.floor() as i32;
        let v1 = max_v.ceil() as i32;
        min_col = min_col.min(u0);
        max_col = max_col.max(u1);
        min_row = min_row.min(v0);
        max_row = max_row.max(v1);
    }

    if min_slice > max_slice || min_row > max_row || min_col > max_col {
        return None;
    }

    let shape = NativeOccupancyShape {
        slice_start: min_slice,
        row_start: min_row,
        col_start: min_col,
        slices: (max_slice - min_slice + 1) as usize,
        rows: (max_row - min_row + 1) as usize,
        cols: (max_col - min_col + 1) as usize,
    };
    let mut filled_cells = vec![0u8; shape.slices * shape.rows * shape.cols];
    let mut filled_count = 0usize;

    for (contour_idx, resolved) in resolved_contours.iter().enumerate() {
        if resolved.points_mm.len() < 3 {
            continue;
        }

        let poly_uv = project_points_to_plane_uv(&resolved.points_mm, ipp, row_dir, col_dir, ps_row, ps_col);

        if poly_uv.len() < 3 {
            continue;
        }

        let (slice_start, slice_end) = slice_fill_ranges[contour_idx];

        let (mut min_u, mut max_u, mut min_v, mut max_v) = (
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
        );
        for (u, v) in &poly_uv {
            min_u = min_u.min(*u);
            max_u = max_u.max(*u);
            min_v = min_v.min(*v);
            max_v = max_v.max(*v);
        }

        let u0 = min_u.floor() as i32;
        let u1 = max_u.ceil() as i32;
        let v0 = min_v.floor() as i32;
        let v1 = max_v.ceil() as i32;

        for vv in v0..=v1 {
            for uu in u0..=u1 {
                if point_in_polygon(uu as f32, vv as f32, &poly_uv) {
                    let row_local = (vv - shape.row_start) as usize;
                    let col_local = (uu - shape.col_start) as usize;
                    for slice_index in slice_start..=slice_end {
                        let slice_local = (slice_index - shape.slice_start) as usize;
                        let idx = slice_local * shape.rows * shape.cols
                            + row_local * shape.cols
                            + col_local;
                        if filled_cells[idx] == 0 {
                            filled_cells[idx] = 1;
                            filled_count += 1;
                        }
                    }
                }
            }
        }
    }

    Some(StructureOccupancy {
        lattice: OccupancyLattice::Native(native_lattice, shape),
        filled_cells,
        voxel_mm3: filled_count as f32 * ps_row * ps_col * slice_spacing,
    })
}

fn contour_slice_fill_ranges(
    resolved_contours: &[ResolvedContourSampling],
    slice_spacing: f32,
) -> Vec<(i32, i32)> {
    let mut contour_slice_indices: Vec<(usize, i32)> = resolved_contours
        .iter()
        .enumerate()
        .map(|(idx, resolved)| {
            (
                idx,
                (resolved.plane_offset_mm / slice_spacing).round() as i32,
            )
        })
        .collect();
    contour_slice_indices.sort_by_key(|&(_, slice_index)| slice_index);

    let mut grouped_planes: Vec<(i32, Vec<usize>)> = Vec::new();
    for (contour_idx, slice_index) in contour_slice_indices {
        match grouped_planes.last_mut() {
            Some((group_slice_index, contour_indices)) if *group_slice_index == slice_index => {
                contour_indices.push(contour_idx);
            }
            _ => grouped_planes.push((slice_index, vec![contour_idx])),
        }
    }

    let mut ranges = vec![(0, 0); resolved_contours.len()];
    for (group_idx, (slice_index, contour_indices)) in grouped_planes.iter().enumerate() {
        let start = if group_idx == 0 {
            *slice_index
        } else {
            midpoint_slice_index(grouped_planes[group_idx - 1].0, *slice_index) + 1
        };
        let end = if group_idx + 1 == grouped_planes.len() {
            *slice_index
        } else {
            midpoint_slice_index(*slice_index, grouped_planes[group_idx + 1].0)
        };
        for &contour_idx in contour_indices {
            ranges[contour_idx] = (start, end);
        }
    }

    ranges
}

fn midpoint_slice_index(a: i32, b: i32) -> i32 {
    (a + b).div_euclid(2)
}

fn rasterize_resolved_contours_to_target_occupancy(
    structure_label: &str,
    resolved_contours: &[ResolvedContourSampling],
    target_lattice: TargetCacheLattice,
) -> Option<StructureOccupancy> {
    let (nz, ny, nx) = target_lattice.dims;
    let (dz, dy, dx) = target_lattice.spacing;
    if nz == 0 || ny == 0 || nx == 0 || dz <= 0.0 || dy <= 0.0 || dx <= 0.0 {
        return None;
    }

    let mut mask = vec![0u8; nz * ny * nx];
    let mut voxel_count = 0usize;

    for resolved in resolved_contours {
        if resolved.points_mm.len() < 3 {
            continue;
        }
        rasterize_resolved_contour_into_target_mask(
            &mut mask,
            &mut voxel_count,
            target_lattice,
            structure_label,
            resolved,
        );
    }

    Some(StructureOccupancy {
        lattice: OccupancyLattice::Target(target_lattice),
        filled_cells: mask,
        voxel_mm3: voxel_count as f32 * dx * dy * dz,
    })
}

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

fn derive_structure_native_lattice(
    resolved_contours: &[ResolvedContourSampling],
) -> Option<StructureNativeLattice> {
    let first = resolved_contours.first()?;
    let image_orientation = first.geometry.image_orientation?;
    let image_position = first.geometry.image_position?;
    let pixel_spacing = first.geometry.pixel_spacing?;
    let slice_spacing = first.geometry.slice_spacing.filter(|&v| v > 0.0)?;

    let lattice = StructureNativeLattice {
        image_orientation,
        image_position,
        pixel_spacing,
        slice_spacing,
    };

    for resolved in resolved_contours.iter().skip(1) {
        let other_iop = resolved.geometry.image_orientation?;
        let other_spacing = resolved.geometry.pixel_spacing?;
        let other_slice_spacing = resolved.geometry.slice_spacing?;
        if !approx_eq_iop(lattice.image_orientation, other_iop)
            || !approx_eq2(lattice.pixel_spacing, other_spacing)
            || (lattice.slice_spacing - other_slice_spacing).abs() > 1e-3
        {
            return None;
        }
    }

    Some(lattice)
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

fn approx_eq_iop(a: [f32; 6], b: [f32; 6]) -> bool {
    a.into_iter()
        .zip(b)
        .all(|(left, right)| (left - right).abs() <= 1e-4)
}

fn approx_eq2(a: (f32, f32), b: (f32, f32)) -> bool {
    (a.0 - b.0).abs() <= 1e-4 && (a.1 - b.1).abs() <= 1e-4
}

fn rasterize_resolved_contour_into_target_mask(
    mask: &mut [u8],
    voxel_count: &mut usize,
    target_lattice: TargetCacheLattice,
    structure_label: &str,
    resolved: &ResolvedContourSampling,
) {
    let (nz, ny, nx) = target_lattice.dims;
    let (dz, dy, dx) = target_lattice.spacing;
    let Some(frame) = contour_plane_frame_from_resolved(resolved) else {
        return;
    };
    let poly_uv = project_points_to_plane_uv(
        &resolved.points_mm,
        frame.ipp,
        frame.row_dir,
        frame.col_dir,
        frame.ps_row,
        frame.ps_col,
    );
    if poly_uv.len() < 3 {
        return;
    }
    let is_oblique_source_plane = !is_identity_axial_iop(frame.iop);

    if is_oblique_source_plane {
        let first = resolved.points_mm[0];
        let mid = resolved.points_mm[resolved.points_mm.len() / 2];
        let (min_offset, max_offset) = contour_offset_range(&resolved.points_mm, frame.ipp, frame.normal);
        debug!(
            "RTSTRUCT oblique contour plane: label={} contour={} points={} ipp=[{:.4}, {:.4}, {:.4}] normal=[{:.6}, {:.6}, {:.6}] offset_mm[min={:.6}, avg={:.6}, max={:.6}] sample0=[{:.4}, {:.4}, {:.4}] sample_mid=[{:.4}, {:.4}, {:.4}]",
            structure_label,
            resolved.contour_index,
            resolved.points_mm.len(),
            frame.ipp[0],
            frame.ipp[1],
            frame.ipp[2],
            frame.normal[0],
            frame.normal[1],
            frame.normal[2],
            min_offset,
            frame.contour_offset_mm,
            max_offset,
            first[0],
            first[1],
            first[2],
            mid[0],
            mid[1],
            mid[2]
        );
    }

    // ── Bounding box in pixel coords ────────────────────────────────────
    let ((u0, u1), (v0, v1)) = polygon_bounds_i32(&poly_uv);
    let mut first_filled_patient: Option<[f32; 3]> = None;

    for vv in v0..=v1 {
        for uu in u0..=u1 {
            if !point_in_polygon(uu as f32, vv as f32, &poly_uv) {
                continue;
            }
            // Patient-XYZ mm for this SPPC pixel centre:
            let [px, py, pz] = plane_uv_to_patient_mm(uu, vv, frame);
            if first_filled_patient.is_none() {
                first_filled_patient = Some([px, py, pz]);
            }

            // Map patient-XYZ to CT voxel index.
            let xi = (px / dx).round() as isize;
            let yi = (py / dy).round() as isize;
            let zi = (pz / dz).round() as isize;
            if xi < 0 || yi < 0 || zi < 0 { continue; }
            let (xu, yu, zu) = (xi as usize, yi as usize, zi as usize);
            if zu >= nz || yu >= ny || xu >= nx { continue; }
            let idx = zu * ny * nx + yu * nx + xu;
            if let Some(v) = mask.get_mut(idx) {
                if *v == 0 {
                    *v = 1;
                    *voxel_count += 1;
                }
            }
        }
    }

    if is_oblique_source_plane {
        let original = resolved.points_mm[0];
        let original_offset = dot3(
            [original[0] - frame.ipp[0], original[1] - frame.ipp[1], original[2] - frame.ipp[2]],
            frame.normal,
        );
        if let Some(reconstructed) = first_filled_patient {
            let reconstructed_offset = dot3(
                [
                    reconstructed[0] - frame.ipp[0],
                    reconstructed[1] - frame.ipp[1],
                    reconstructed[2] - frame.ipp[2],
                ],
                frame.normal,
            );
            trace!(
                "RTSTRUCT oblique raster sample: label={} contour={} original=[{:.4}, {:.4}, {:.4}] original_offset_mm={:.6} reconstructed=[{:.4}, {:.4}, {:.4}] reconstructed_offset_mm={:.6}",
                structure_label,
                resolved.contour_index,
                original[0],
                original[1],
                original[2],
                original_offset,
                reconstructed[0],
                reconstructed[1],
                reconstructed[2],
                reconstructed_offset,
            );
        } else {
            trace!(
                "RTSTRUCT oblique raster sample: label={} contour={} original=[{:.4}, {:.4}, {:.4}] original_offset_mm={:.6} reconstructed=<none>",
                structure_label,
                resolved.contour_index,
                original[0],
                original[1],
                original[2],
                original_offset,
            );
        }
    }
}

fn contour_plane_frame_from_resolved(
    resolved: &ResolvedContourSampling,
) -> Option<ContourPlaneFrame> {
    let geometry = &resolved.geometry;
    let iop = geometry.image_orientation?;
    let ipp = geometry.image_position?;
    let (ps_row, ps_col) = geometry.pixel_spacing?;
    let row_dir = normalize3([iop[0], iop[1], iop[2]]);
    let col_dir = normalize3([iop[3], iop[4], iop[5]]);
    let normal = normalize3(cross3(row_dir, col_dir));
    Some(ContourPlaneFrame {
        iop,
        ipp,
        row_dir,
        col_dir,
        normal,
        ps_row,
        ps_col,
        contour_offset_mm: resolved.plane_offset_mm,
    })
}

fn project_points_to_plane_uv(
    points_mm: &[[f32; 3]],
    ipp: [f32; 3],
    row_dir: [f32; 3],
    col_dir: [f32; 3],
    ps_row: f32,
    ps_col: f32,
) -> Vec<(f32, f32)> {
    let mut poly_uv = Vec::with_capacity(points_mm.len());
    for point in points_mm {
        let delta = [point[0] - ipp[0], point[1] - ipp[1], point[2] - ipp[2]];
        let u = dot3(delta, col_dir) / ps_col;
        let v = dot3(delta, row_dir) / ps_row;
        poly_uv.push((u, v));
    }
    poly_uv
}

fn polygon_bounds_i32(poly_uv: &[(f32, f32)]) -> ((i32, i32), (i32, i32)) {
    let (mut min_u, mut max_u, mut min_v, mut max_v) = (
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
    );
    for (u, v) in poly_uv {
        min_u = min_u.min(*u);
        max_u = max_u.max(*u);
        min_v = min_v.min(*v);
        max_v = max_v.max(*v);
    }
    (
        (min_u.floor() as i32, max_u.ceil() as i32),
        (min_v.floor() as i32, max_v.ceil() as i32),
    )
}

fn plane_uv_to_patient_mm(uu: i32, vv: i32, frame: ContourPlaneFrame) -> [f32; 3] {
    let u = uu as f32 * frame.ps_col;
    let v = vv as f32 * frame.ps_row;
    [
        frame.ipp[0] + frame.col_dir[0] * u + frame.row_dir[0] * v + frame.normal[0] * frame.contour_offset_mm,
        frame.ipp[1] + frame.col_dir[1] * u + frame.row_dir[1] * v + frame.normal[1] * frame.contour_offset_mm,
        frame.ipp[2] + frame.col_dir[2] * u + frame.row_dir[2] * v + frame.normal[2] * frame.contour_offset_mm,
    ]
}

fn contour_offset_range(
    points_mm: &[[f32; 3]],
    ipp: [f32; 3],
    normal: [f32; 3],
) -> (f32, f32) {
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
    (min_offset, max_offset)
}

// ── Structure geometry estimates ─────────────────────────────────────────────

pub(super) fn estimate_structure_voxel_volume(structure: &RtStructure, (dz, dy, dx): (f32, f32, f32)) -> usize {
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

/// Sample the 3D occupancy mask on the beam's isocenter plane and return
/// boundary segments in beam (u, v) mm coordinates (u along `right`, v along
/// `up`, zero at `iso`).
///
/// `step` is the 2-D sampling grid resolution in mm; `extent` is the
/// half-width of the sampled square.  The function is fast enough to call
/// each frame for a handful of structures at typical field sizes.
pub(super) fn beam_plane_boundary_segments(
    occupancy: &StructureOccupancy,
    iso: [f32; 3],
    right: [f32; 3],
    up: [f32; 3],
    step: f32,
    extent: f32,
) -> Vec<([f32; 2], [f32; 2])> {
    if step <= 0.0 || extent <= 0.0 {
        return Vec::new();
    }
    let n = ((2.0 * extent / step).ceil() as usize + 1).max(2);
    let half = step * (n as f32 - 1.0) * 0.5;
    let mut plane_mask = vec![0u8; n * n];

    for vi in 0..n {
        let v = -half + vi as f32 * step;
        for ui in 0..n {
            let u = -half + ui as f32 * step;
            let px = iso[0] + u * right[0] + v * up[0];
            let py = iso[1] + u * right[1] + v * up[1];
            let pz = iso[2] + u * right[2] + v * up[2];
            if sample_occupancy_at_patient_mm(occupancy, [px, py, pz]) {
                plane_mask[vi * n + ui] = 1;
            }
        }
    }

    extract_boundary_segments_from_plane_mask(
        &plane_mask,
        n,
        n,
        step,
        step,
        -half + step * 0.5,
        -half + step * 0.5,
    )
}

fn sample_occupancy_at_patient_mm(occupancy: &StructureOccupancy, p: [f32; 3]) -> bool {
    match occupancy.lattice {
        OccupancyLattice::Target(lattice) => {
            let (nz, ny, nx) = lattice.dims;
            let (dz, dy, dx) = lattice.spacing;
            if dx <= 0.0 || dy <= 0.0 || dz <= 0.0 {
                return false;
            }
            let xi = (p[0] / dx).round();
            let yi = (p[1] / dy).round();
            let zi = (p[2] / dz).round();
            if xi < 0.0 || yi < 0.0 || zi < 0.0 {
                return false;
            }
            let (xu, yu, zu) = (xi as usize, yi as usize, zi as usize);
            if zu >= nz || yu >= ny || xu >= nx {
                return false;
            }
            occupancy.filled_cells[zu * ny * nx + yu * nx + xu] != 0
        }
        OccupancyLattice::Native(nl, shape) => {
            let iop = nl.image_orientation;
            let ipp = nl.image_position;
            let (ps_row, ps_col) = nl.pixel_spacing;
            let ss = nl.slice_spacing;
            if ps_row <= 0.0 || ps_col <= 0.0 || ss <= 0.0 {
                return false;
            }
            let row_dir = normalize3([iop[0], iop[1], iop[2]]);
            let col_dir = normalize3([iop[3], iop[4], iop[5]]);
            let normal = normalize3(cross3(row_dir, col_dir));
            let offset = [p[0] - ipp[0], p[1] - ipp[1], p[2] - ipp[2]];
            let uu = (dot3(offset, col_dir) / ps_col).round() as i64 - shape.col_start as i64;
            let vv = (dot3(offset, row_dir) / ps_row).round() as i64 - shape.row_start as i64;
            let sl = (dot3(offset, normal) / ss).round() as i64 - shape.slice_start as i64;
            if uu < 0 || vv < 0 || sl < 0 {
                return false;
            }
            let (c, r, s) = (uu as usize, vv as usize, sl as usize);
            if s >= shape.slices || r >= shape.rows || c >= shape.cols {
                return false;
            }
            occupancy.filled_cells[s * shape.rows * shape.cols + r * shape.cols + c] != 0
        }
    }
}
