// ---------------------------------------------------------------------------
// Cumulative Dose-Volume Histogram (DVH) computation.
//
// For each visible structure mesh, walk the dose volume's voxel grid, test
// which voxels lie inside the mesh (BVH ray cast), and bin their dose values
// into a cumulative histogram. The plot pane renders one curve per structure.
// ---------------------------------------------------------------------------

use rayon::prelude::*;

use crate::model::ImageVolume;

use super::geometry::{cross3, normalize3};
use super::structure_mesh::{StructureMesh, point_in_mesh};

/// One cumulative DVH curve.
pub(super) struct Dvh {
    /// `(dose_gy, volume_fraction)` pairs. Sorted by ascending dose.
    /// `volume_fraction` is monotonically non-increasing and in `[0, 1]`.
    pub(super) points: Vec<(f32, f32)>,
    /// Total structure volume in mm³ (dose-voxel-counted; differs slightly
    /// from the analytical mesh volume because of the dose-grid discretisation).
    pub(super) total_volume_mm3: f32,
    /// Maximum dose value encountered inside the structure (Gy).
    pub(super) max_dose_gy: f32,
}

const DEFAULT_BINS: usize = 256;

/// Build a DVH from a single dose overlay. `mesh_frame_origin` is the CT
/// volume's `ImagePositionPatient` — RT structure contours and the resulting
/// mesh are stored relative to it (see `rtstruct_worker::materialize_structures`),
/// so dose voxel positions must be shifted into the same frame before the
/// inside-mesh test.
pub(super) fn compute_dvh(
    mesh: &StructureMesh,
    dose: &ImageVolume,
    dose_iop: [f32; 6],
    mesh_frame_origin: [f32; 3],
) -> Dvh {
    let (dz, dy, dx) = dose.spacing;
    let dose_origin_rel = [
        dose.origin[0] - mesh_frame_origin[0],
        dose.origin[1] - mesh_frame_origin[1],
        dose.origin[2] - mesh_frame_origin[2],
    ];
    let row_dir = [dose_iop[0], dose_iop[1], dose_iop[2]];
    let col_dir = [dose_iop[3], dose_iop[4], dose_iop[5]];
    let normal = normalize3(cross3(row_dir, col_dir));
    let voxel_mm3 = dz.abs() * dy.abs() * dx.abs();

    let nz = dose.n_slices();
    let nr = dose.rows();
    let nc = dose.cols();

    // Collect dose values for dose voxels whose centre lies inside the mesh.
    // Parallel over slices.
    let inside_doses: Vec<f32> = (0..nz)
        .into_par_iter()
        .flat_map_iter(|k| {
            let slice = dose.axial_slice(k);
            let mut out: Vec<f32> = Vec::new();
            for j in 0..nr {
                for i in 0..nc {
                    let p = [
                        dose_origin_rel[0]
                            + i as f32 * dx * row_dir[0]
                            + j as f32 * dy * col_dir[0]
                            + k as f32 * dz * normal[0],
                        dose_origin_rel[1]
                            + i as f32 * dx * row_dir[1]
                            + j as f32 * dy * col_dir[1]
                            + k as f32 * dz * normal[1],
                        dose_origin_rel[2]
                            + i as f32 * dx * row_dir[2]
                            + j as f32 * dy * col_dir[2]
                            + k as f32 * dz * normal[2],
                    ];
                    if point_in_mesh(mesh, p) {
                        out.push(slice[[j, i]]);
                    }
                }
            }
            out.into_iter()
        })
        .collect();

    let n_voxels = inside_doses.len();
    if n_voxels == 0 {
        return Dvh {
            points: Vec::new(),
            total_volume_mm3: 0.0,
            max_dose_gy: 0.0,
        };
    }

    let max_dose_gy = inside_doses
        .iter()
        .copied()
        .fold(0.0_f32, f32::max)
        .max(1e-6);
    let total_volume_mm3 = n_voxels as f32 * voxel_mm3;

    // Histogram with one bin per `(max_dose / DEFAULT_BINS)` step.
    let mut counts = vec![0_u32; DEFAULT_BINS];
    let scale = DEFAULT_BINS as f32 / max_dose_gy;
    for d in &inside_doses {
        let mut idx = (*d * scale) as usize;
        if idx >= DEFAULT_BINS {
            idx = DEFAULT_BINS - 1;
        }
        counts[idx] += 1;
    }

    // Cumulative from the top: cum[i] = count of voxels with dose >= bin_i_lower_edge.
    let mut cum: Vec<u32> = vec![0; DEFAULT_BINS + 1];
    for i in (0..DEFAULT_BINS).rev() {
        cum[i] = cum[i + 1] + counts[i];
    }

    // Emit (dose_lower_edge, fraction) at each bin edge. The curve starts at
    // (0, 1.0) and ends at (max_dose, ~0).
    let inv_total = 1.0 / n_voxels as f32;
    let bin_width = max_dose_gy / DEFAULT_BINS as f32;
    let mut points = Vec::with_capacity(DEFAULT_BINS + 1);
    for (i, &c) in cum.iter().enumerate() {
        let d = i as f32 * bin_width;
        let f = c as f32 * inv_total;
        points.push((d, f));
    }

    Dvh {
        points,
        total_volume_mm3,
        max_dose_gy,
    }
}
