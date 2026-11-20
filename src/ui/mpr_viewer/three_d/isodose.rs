// ── Isodose surface extraction ───────────────────────────────────────────────
//
// One closed iso-surface per dose level, meshed straight from the RT Dose grid
// on a background rayon thread (see `spawn_isodose_build`). The levels come
// from the dose-wash colour stops, so the 3D shells and the 2D wash can never
// disagree about what a given colour means (plan-40).
//
// **Frame note.** The dose grid is already in absolute patient LPS — its
// `origin` is the dose ImagePositionPatient and `iop` its orientation, exactly
// what the 2D compositor maps through. The skin/bone iso-surfaces live in the
// same absolute frame, so the shells need *no* origin shift. (RT structures do:
// their vertices are stored relative to the CT origin and are shifted back in
// `collect_structure_uploads`.)
//
// Colours are deliberately **not** part of the build: they are resolved from
// the current stops at upload time, so recolouring a stop never re-meshes.

use std::sync::{Arc, mpsc};

use log::info;

use crate::model::ImageVolume;

use super::SurfaceMesh;
use super::mesher::{box_blur_3d, extract_iso_mesh};

/// Cap to keep extraction time bounded; the dose grid is downsampled until the
/// product of dimensions is below this. Half the skin/bone budget
/// ([`super::iso`]) because this grid is meshed once per level, not twice.
const MAX_ISODOSE_VOXELS: usize = 3_000_000;

/// Upper bound on the number of shells, so a pathological stop list cannot
/// stall the build. The default dose palette has about six.
const MAX_LEVELS: usize = 12;

/// One meshed isodose level, in absolute patient LPS millimetres.
pub(in crate::ui::mpr_viewer) struct IsodoseShell {
    pub(in crate::ui::mpr_viewer) level_gy: f32,
    pub(in crate::ui::mpr_viewer) mesh: Arc<SurfaceMesh>,
}

pub(in crate::ui::mpr_viewer) struct IsodoseBuildResult {
    /// Ascending by `level_gy`; levels that produced no triangles are dropped.
    pub(in crate::ui::mpr_viewer) shells: Vec<IsodoseShell>,
    /// The geometry signature this build was started for. The UI accepts the
    /// result only while it still matches — same guard as the iso build's
    /// `generation`.
    pub(in crate::ui::mpr_viewer) signature: u64,
}

/// Spawn a rayon job that meshes `levels_gy` out of the dose grid.
///
/// `iop` is the dose grid's own orientation (`OverlayLayer::iop`), `blur_passes`
/// the *Settings → 3D surface smoothing* value, so dose shells smooth with the
/// same knob as skin and bone.
pub(in crate::ui::mpr_viewer) fn spawn_isodose_build(
    dose: Arc<ImageVolume>,
    iop: [f32; 6],
    levels_gy: Vec<f32>,
    blur_passes: u32,
    signature: u64,
) -> mpsc::Receiver<IsodoseBuildResult> {
    let (tx, rx) = mpsc::channel();
    rayon::spawn(move || {
        let shells = build_isodose_shells(&dose, iop, &levels_gy, blur_passes);
        let _ = tx.send(IsodoseBuildResult { shells, signature });
    });
    rx
}

/// Mesh every requested level out of `dose`. Returns the surviving shells in
/// ascending level order.
pub(super) fn build_isodose_shells(
    dose: &ImageVolume,
    iop: [f32; 6],
    levels_gy: &[f32],
    blur_passes: u32,
) -> Vec<IsodoseShell> {
    // Ascending, de-duplicated, positive, capped.
    let mut levels: Vec<f32> = levels_gy.iter().copied().filter(|l| *l > 0.0).collect();
    levels.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    levels.dedup_by(|a, b| (*a - *b).abs() < 1e-4);
    levels.truncate(MAX_LEVELS);
    if levels.is_empty() {
        return Vec::new();
    }

    // Marching cubes needs a uniform lattice: an uneven dose grid is meshed
    // from a uniform resampling of it (plan-76 §3.5).
    let resampled = dose.uniform_resampled();
    let dose = resampled.as_ref().unwrap_or(dose);
    let (nz, ny, nx) = (dose.n_slices(), dose.rows(), dose.cols());
    if nx < 2 || ny < 2 || nz < 2 {
        return Vec::new();
    }
    let Some((dz, dy, dx)) = dose.geometry.uniform_spacing() else {
        return Vec::new();
    };
    let origin = dose.origin;

    // Pick a downsample factor that keeps the working grid below the budget.
    let mut step: usize = 1;
    while (nx / step).max(1) * (ny / step).max(1) * (nz / step).max(1) > MAX_ISODOSE_VOXELS {
        step *= 2;
    }
    let sx = nx.div_ceil(step);
    let sy = ny.div_ceil(step);
    let sz = nz.div_ceil(step);
    if sx < 2 || sy < 2 || sz < 2 {
        return Vec::new();
    }
    let spacing = [dx * step as f32, dy * step as f32, dz * step as f32];

    // Re-pack the (possibly downsampled) grid into a flat row-major buffer
    // indexed as data[k*sx*sy + j*sx + i] — the layout `extract_iso_mesh` wants.
    let mut data = vec![0.0f32; sx * sy * sz];
    for k in 0..sz {
        let kk = (k * step).min(nz - 1);
        for j in 0..sy {
            let jj = (j * step).min(ny - 1);
            let row_dst_offset = k * sx * sy + j * sx;
            for i in 0..sx {
                let ii = (i * step).min(nx - 1);
                data[row_dst_offset + i] = dose.data[[kk, jj, ii]];
            }
        }
    }

    let dims = [sx, sy, sz];
    info!(
        "[3D] isodose build start: grid=({nx}x{ny}x{nz}) downsample_step={step} -> \
         ({sx}x{sy}x{sz}) spacing_mm=({:.2},{:.2},{:.2}) origin_mm=({:.2},{:.2},{:.2}) \
         iop={iop:?} blur_passes={blur_passes} levels={levels:?}",
        spacing[0], spacing[1], spacing[2], origin[0], origin[1], origin[2],
    );

    for _ in 0..blur_passes {
        data = box_blur_3d(&data, dims);
    }

    // Sequential over levels on purpose: `extract_iso_mesh` is already
    // rayon-parallel over z-slabs, so a `par_iter` here would only fight it
    // for the pool.
    let mut shells = Vec::with_capacity(levels.len());
    for level in levels {
        match extract_iso_mesh(&data, dims, spacing, origin, iop, level) {
            Some(mesh) if !mesh.indices.is_empty() => {
                shells.push(IsodoseShell {
                    level_gy: level,
                    mesh: Arc::new(mesh),
                });
            }
            // A level above the grid maximum simply has no surface — the same
            // silence the 2D wash shows for it.
            _ => info!("[3D] isodose level {level:.2} Gy: no surface"),
        }
    }
    info!(
        "[3D] isodose build done: {} shell(s) [{}]",
        shells.len(),
        shells
            .iter()
            .map(|s| format!("{:.2}Gy:{}tris", s.level_gy, s.mesh.indices.len() / 3))
            .collect::<Vec<_>>()
            .join(" "),
    );
    shells
}

#[cfg(test)]
mod tests {
    use super::*;
    use ndarray::Array3;

    fn aabb(mesh: &SurfaceMesh) -> ([f32; 3], [f32; 3]) {
        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        for v in &mesh.vertices {
            for ax in 0..3 {
                min[ax] = min[ax].min(v[ax]);
                max[ax] = max[ax].max(v[ax]);
            }
        }
        (min, max)
    }

    /// Gaussian dose blob peaking at 10 Gy in the middle of a 40³ 2 mm grid.
    fn blob_volume() -> ImageVolume {
        let n = 40usize;
        let c = 19.5f32;
        let sigma = 7.0f32;
        let mut data = Array3::zeros((n, n, n));
        for z in 0..n {
            for y in 0..n {
                for x in 0..n {
                    let d2 =
                        (x as f32 - c).powi(2) + (y as f32 - c).powi(2) + (z as f32 - c).powi(2);
                    data[[z, y, x]] = 10.0 * (-d2 / (2.0 * sigma * sigma)).exp();
                }
            }
        }
        ImageVolume::uniform(
            data,
            (2.0, 2.0, 2.0),
            [-40.0, -40.0, -40.0],
            Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
            Some("RTDOSE".to_owned()),
        )
    }

    const IDENTITY_IOP: [f32; 6] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];

    /// Higher dose levels sit strictly inside lower ones — the sanity check
    /// that the shells really are nested isodose surfaces.
    #[test]
    fn nested_levels_are_nested() {
        let vol = blob_volume();
        let shells = build_isodose_shells(&vol, IDENTITY_IOP, &[2.0, 6.0], 0);
        assert_eq!(shells.len(), 2, "both levels must produce a surface");
        assert_eq!(shells[0].level_gy, 2.0, "shells must be ascending");

        let (lo_min, lo_max) = aabb(&shells[0].mesh);
        let (hi_min, hi_max) = aabb(&shells[1].mesh);
        for ax in 0..3 {
            assert!(
                hi_min[ax] > lo_min[ax] && hi_max[ax] < lo_max[ax],
                "axis {ax}: 6 Gy shell [{}, {}] not inside the 2 Gy shell [{}, {}]",
                hi_min[ax],
                hi_max[ax],
                lo_min[ax],
                lo_max[ax],
            );
        }
    }

    /// A level above the grid maximum is dropped, and the survivors keep their
    /// ascending order.
    #[test]
    fn level_above_maximum_is_dropped() {
        let vol = blob_volume();
        let shells = build_isodose_shells(&vol, IDENTITY_IOP, &[50.0, 3.0, 1.0], 0);
        assert_eq!(shells.len(), 2, "the 50 Gy level has no surface");
        assert!(shells[0].level_gy < shells[1].level_gy);
        assert!(shells.iter().all(|s| s.level_gy < 11.0));
    }

    /// Every shell vertex must carry (within one voxel) the dose it was asked
    /// for. This is the check that catches an origin / spacing / IOP mix-up:
    /// a shifted mesh samples the wrong dose everywhere.
    #[test]
    fn shell_sits_at_the_requested_isolevel() {
        // Linear ramp along +x: dose = 0.5 Gy per voxel column.
        let n = 24usize;
        let mut data = Array3::zeros((n, n, n));
        for z in 0..n {
            for y in 0..n {
                for x in 0..n {
                    data[[z, y, x]] = 0.5 * x as f32;
                }
            }
        }
        let vol = ImageVolume::uniform(
            data,
            (1.0, 1.0, 1.0),
            [100.0, -50.0, 7.0],
            Some(IDENTITY_IOP),
            Some("RTDOSE".to_owned()),
        );

        let level = 4.0f32; // ⇒ x index 8 ⇒ patient x = 100 + 8 = 108 mm
        let shells = build_isodose_shells(&vol, IDENTITY_IOP, &[level], 0);
        assert_eq!(shells.len(), 1, "ramp must cross the level");

        for v in &shells[0].mesh.vertices {
            let x_index = v[0] - vol.origin[0];
            let dose_here = 0.5 * x_index;
            assert!(
                (dose_here - level).abs() < 0.5,
                "vertex {v:?} carries {dose_here} Gy, not the requested {level} Gy",
            );
        }
    }

    /// A non-identity IOP must place the shell at the true patient position,
    /// mirroring the FFS pin the skin/bone build carries.
    #[test]
    fn ffs_iop_places_shell_on_the_mirrored_side() {
        let n = 24usize;
        let mut data = Array3::zeros((n, n, n));
        for z in 0..n {
            for y in 0..n {
                for x in 0..n {
                    data[[z, y, x]] = 0.5 * x as f32;
                }
            }
        }
        let vol = ImageVolume::uniform(
            data,
            (1.0, 1.0, 1.0),
            [100.0, -50.0, 7.0],
            Some([-1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
            Some("RTDOSE".to_owned()),
        );

        // Column index grows toward −x now, so the 4 Gy level (index 8) lands
        // at patient x = 100 − 8 = 92 mm.
        let shells = build_isodose_shells(&vol, [-1.0, 0.0, 0.0, 0.0, 1.0, 0.0], &[4.0], 0);
        assert_eq!(shells.len(), 1);
        for v in &shells[0].mesh.vertices {
            assert!(
                (v[0] - 92.0).abs() < 1.0,
                "vertex {v:?} not on the mirrored 4 Gy plane at x = 92 mm",
            );
        }
    }
}
