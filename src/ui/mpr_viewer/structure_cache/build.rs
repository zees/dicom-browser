use log::{debug, warn};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};

use rayon::prelude::*;

use crate::model::{ContourGeometry, SamplingGeometry, Structure3D, StructureGeometry};

use super::super::geometry::{cross3, dot3, normalize3};
use super::super::structure_mesh;
use super::super::types::{ResolvedContourSampling, StructureBuildMsg};

// ── Structure mesh build pipeline ────────────────────────────────────────────

/// `index` is simply the position of each structure within the `structures`
/// slice passed in by the caller — this function derives it purely from
/// `structures.par_iter().enumerate()` on its own parameter. The caller
/// (`structure_masks.rs`) owns keeping that slice aligned and unfiltered
/// against `MprViewer.structures`; see the "Structure index `i` is identity"
/// invariant in the crate root `CLAUDE.md`.
pub(in crate::ui::mpr_viewer) fn build_structure_slice_cache_with_progress(
    structures: &[Structure3D],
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

                let mesh = match &structure.geometry {
                    StructureGeometry::Contours(cg) => {
                        let resolved = resolve_contour_sampling(cg, &structure.name);
                        if resolved.is_empty() {
                            None
                        } else {
                            structure_mesh::build_structure_mesh(&resolved, spacing)
                        }
                    }
                    StructureGeometry::VoxelMask(mask) => {
                        structure_mesh::build_structure_mesh_from_mask(mask)
                    }
                };

                if let Some(mesh) = mesh {
                    let _ = tx_local.send(StructureBuildMsg::RoiReady {
                        generation,
                        index: idx,
                        mesh,
                    });
                } else {
                    warn!(
                        "structure mesh build produced no mesh for '{}' (index {idx}) — the MPR \
                         overlay stays on the raw per-contour fallback for this ROI",
                        structure.name,
                    );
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

/// The closed contours of `cg` that form the ROI's solid, with their sampling
/// geometry resolved. Open and point contours (Contour Geometric Type) are left
/// out — they bound no area and must not carve holes under the even-odd rule
/// the SDF applies per plane. Exact duplicates are dropped too (see
/// [`drop_duplicate_contours`]); `roi_name` only labels the log.
pub(in crate::ui::mpr_viewer) fn resolve_contour_sampling(
    cg: &ContourGeometry,
    roi_name: &str,
) -> Vec<ResolvedContourSampling> {
    let mut resolved = Vec::new();

    for (contour_index, points_mm) in cg.contours.iter().enumerate() {
        if !cg
            .contour_sampling
            .get(contour_index)
            .is_none_or(|meta| meta.geometric_type.is_closed())
        {
            continue;
        }
        let Some(geometry) = cg.effective_sampling_geometry(contour_index).cloned() else {
            continue;
        };
        if points_mm.len() < 3 {
            continue;
        }

        let Some(plane_offset_mm) = cg
            .contour_sampling
            .get(contour_index)
            .and_then(|meta| meta.plane_offset_mm)
            .or_else(|| compute_contour_plane_offset_mm(points_mm, &geometry))
        else {
            debug!(
                "RTSTRUCT: contour resolution skipped for contour={} due to incomplete sampling geometry",
                contour_index,
            );
            continue;
        };

        if let Some(normal_span_mm) = contour_normal_span_mm(points_mm, &geometry)
            && normal_span_mm > 0.5
        {
            debug!(
                "RTSTRUCT: contour plane residual for contour={} is {:.6} mm",
                contour_index, normal_span_mm,
            );
        }

        resolved.push(ResolvedContourSampling {
            contour_index,
            points_mm: points_mm.clone(),
            geometry,
            plane_offset_mm,
        });
    }

    let dropped = drop_duplicate_contours(&mut resolved);
    if dropped > 0 {
        warn!(
            "RTSTRUCT: '{roi_name}': dropped {dropped} duplicate contour(s) — identical polygons              on one plane would cancel each other under XOR"
        );
    }

    resolved
}

/// Tolerance (mm) within which two contour vertices count as the same point.
const DUPLICATE_VERTEX_TOL_MM: f32 = 0.01;

/// Remove contours that repeat an earlier one exactly (same vertex count, every
/// vertex within [`DUPLICATE_VERTEX_TOL_MM`], allowing a cyclic shift of the
/// start point and reversed winding). Closed contours on a plane are combined
/// by XOR, so a duplicated polygon would cancel itself out and erase that part
/// of the ROI; some exporters write such duplicates. Returns how many were
/// dropped; the first occurrence is kept, so the order is otherwise unchanged.
fn drop_duplicate_contours(resolved: &mut Vec<ResolvedContourSampling>) -> usize {
    let before = resolved.len();
    let mut kept: Vec<ResolvedContourSampling> = Vec::with_capacity(before);
    for r in resolved.drain(..) {
        let duplicate = kept.iter().any(|k| {
            (k.plane_offset_mm - r.plane_offset_mm).abs() <= DUPLICATE_VERTEX_TOL_MM
                && same_polygon(&k.points_mm, &r.points_mm)
        });
        if !duplicate {
            kept.push(r);
        }
    }
    *resolved = kept;
    before - resolved.len()
}

/// Whether two polygons have the same vertices in the same cyclic order,
/// either direction, from any start point.
fn same_polygon(a: &[[f32; 3]], b: &[[f32; 3]]) -> bool {
    let n = a.len();
    if n == 0 || n != b.len() {
        return false;
    }
    let close =
        |p: [f32; 3], q: [f32; 3]| (0..3).all(|i| (p[i] - q[i]).abs() <= DUPLICATE_VERTEX_TOL_MM);
    (0..n).filter(|&s| close(a[0], b[s])).any(|s| {
        (0..n).all(|i| close(a[i], b[(s + i) % n]))
            || (0..n).all(|i| close(a[i], b[(s + n - i) % n]))
    })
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
