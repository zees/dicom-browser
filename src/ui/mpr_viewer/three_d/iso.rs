// ── Iso-surface extraction ───────────────────────────────────────────────────
//
// Picks the extraction strategy for a volume and runs it on a background rayon
// thread (see `spawn_iso_build`). The mesher and the field helpers live in
// [`super::mesher`]; the MR mask pipeline in [`super::mr_surface`].

use std::sync::{Arc, mpsc};

use log::{info, warn};

use crate::model::{ImageVolume, MrAcquisition};

use super::IsoBuildResult;
use super::mesher::{
    IsoGrid, box_blur_3d, extract_iso_mesh, otsu_threshold, patient_basis, taubin_smooth,
};
use super::mr_surface::mr_anatomy_surfaces;

/// Modality-dependent threshold strategy for the iso-surface extraction.
///
/// * `Ct` uses fixed Hounsfield-Unit thresholds — reliable because CT data is
///   calibrated (water = 0 HU).
/// * `MrAnatomy` thresholds an Otsu split into a *mask*, cleans it and meshes
///   the mask's distance field, because MR intensities have interior
///   transitions everywhere (sinuses, ventricles, the cortical-bone void) and
///   meshing them directly emits a nested shell for each one (plan-38).
/// * `Otsu` meshes the Otsu level of the intensities themselves. Used for
///   everything else without a calibrated scale (PET, RTDOSE, unlabelled
///   data), where "largest connected component" and "interior cavity" do not
///   necessarily mean anything — a dose cloud is not anatomy.
#[derive(Clone, Copy, Debug)]
pub(super) enum IsoStrategy {
    Ct,
    MrAnatomy {
        /// What the probe made of the sequence. Defaulted (all `Unknown`) when
        /// no probe message reached the volume — every consumer of it already
        /// has to take a conservative branch for that.
        mr: MrAcquisition,
        /// Whether to attempt the experimental skull estimate as well.
        skull: bool,
    },
    Otsu,
}

impl IsoStrategy {
    fn from_modality(modality: Option<&str>, mr: Option<MrAcquisition>, skull: bool) -> Self {
        match modality.map(|s| s.trim().to_ascii_uppercase()) {
            Some(m) if m == "CT" => IsoStrategy::Ct,
            Some(m) if m == "MR" => IsoStrategy::MrAnatomy {
                mr: mr.unwrap_or_default(),
                skull,
            },
            _ => IsoStrategy::Otsu,
        }
    }
}

const SKIN_THRESHOLD_HU: f32 = -300.0;
const BONE_THRESHOLD_HU: f32 = 250.0;

/// Cap to keep extraction time bounded; the volume is downsampled until the
/// product of dimensions is below this. This is the budget of the MR and Otsu
/// paths, whose mask clean-up and distance transforms cost far more per voxel
/// than a threshold does.
const MAX_ISO_VOXELS: usize = 6_000_000;

/// The CT budget. CT only thresholds and meshes, so it can afford a much finer
/// grid — and needs one: bone is full of plates a millimetre or two thick.
/// 16M keeps a 512×512 series at 256×256 in-plane with every slice up to 244
/// slices.
const MAX_CT_ISO_VOXELS: usize = 16_000_000;

/// Taubin iterations run on the CT bone mesh for each level of the
/// Settings → 3D surface smoothing knob (which arrives here as 0 / 1 / 2 "blur
/// passes"): none, enough to take the noise out, enough to take the slice
/// staircase out.
fn bone_smooth_iterations(blur_passes: u32) -> u32 {
    match blur_passes {
        0 => 0,
        1 => 10,
        _ => 30,
    }
}

/// The (possibly downsampled) working grid, flat row-major:
/// `data[k * nx * ny + j * nx + i]`.
struct WorkGrid {
    data: Vec<f32>,
    dims: [usize; 3],
    /// Source voxels per working voxel, per axis (x, y, z).
    steps: [usize; 3],
    spacing: [f32; 3],
    /// Patient position of working voxel (0, 0, 0).
    origin: [f32; 3],
}

/// Per-axis downsample steps that bring `n` under `budget` voxels by always
/// halving the axis that is currently *finest* in millimetres.
///
/// A CT is typically ~1 mm in-plane and 2–3 mm between slices. Halving all
/// three axes together — what a single uniform step does — throws away slices
/// the series could least afford to lose while in-plane is still the
/// oversampled direction; this trades resolution where there is most of it and
/// converges on a roughly isotropic grid.
fn anisotropic_steps(n: [usize; 3], d: [f32; 3], budget: usize) -> [usize; 3] {
    let mut steps = [1usize; 3];
    loop {
        let voxels: usize = (0..3).map(|a| n[a].div_ceil(steps[a])).product();
        if voxels <= budget {
            return steps;
        }
        let finest = (0..3)
            .filter(|&a| n[a].div_ceil(steps[a]) > 2)
            .min_by(|&a, &b| (d[a] * steps[a] as f32).total_cmp(&(d[b] * steps[b] as f32)));
        match finest {
            Some(a) => steps[a] *= 2,
            None => return steps,
        }
    }
}

/// Downsample by **averaging** each `steps`-sized block.
///
/// Averaging is the anti-aliased choice: picking every n-th voxel instead keeps
/// or drops a thin structure depending on whether it happens to fall on the
/// sampling lattice, which is what punches holes into thin bone. A block's
/// sample sits at the block's centre, so the grid origin moves by
/// `(step − 1) / 2` source voxels along each axis.
///
/// `spacing = (dz, dy, dx)` of the (uniform) `volume`.
fn resample_averaged(
    volume: &ImageVolume,
    spacing: (f32, f32, f32),
    steps: [usize; 3],
    iop: [f32; 6],
) -> WorkGrid {
    use rayon::prelude::*;
    let (nz, ny, nx) = volume.data.dim();
    let (dz, dy, dx) = spacing;
    let src = volume.data.as_standard_layout();
    let src = src.as_slice().expect("standard layout is contiguous");
    let [stx, sty, stz] = steps;
    let (sx, sy, sz) = (nx.div_ceil(stx), ny.div_ceil(sty), nz.div_ceil(stz));

    let mut data = vec![0.0f32; sx * sy * sz];
    data.par_chunks_mut(sx * sy)
        .enumerate()
        .for_each(|(k, slab)| {
            let k_range = (k * stz)..((k + 1) * stz).min(nz);
            for j in 0..sy {
                let j_range = (j * sty)..((j + 1) * sty).min(ny);
                for i in 0..sx {
                    let i_range = (i * stx)..((i + 1) * stx).min(nx);
                    let mut sum = 0.0f32;
                    for kk in k_range.clone() {
                        for jj in j_range.clone() {
                            let row = (kk * ny + jj) * nx;
                            for v in &src[row + i_range.start..row + i_range.end] {
                                sum += v;
                            }
                        }
                    }
                    let count = k_range.len() * j_range.len() * i_range.len();
                    slab[j * sx + i] = sum / count as f32;
                }
            }
        });

    let basis = patient_basis(iop);
    let shift = [
        (stx - 1) as f32 * 0.5 * dx,
        (sty - 1) as f32 * 0.5 * dy,
        (stz - 1) as f32 * 0.5 * dz,
    ];
    let mut origin = volume.origin;
    for (axis, by) in basis.iter().zip(shift) {
        for c in 0..3 {
            origin[c] += axis[c] * by;
        }
    }
    WorkGrid {
        data,
        dims: [sx, sy, sz],
        steps,
        spacing: [dx * stx as f32, dy * sty as f32, dz * stz as f32],
        origin,
    }
}

/// The historical resampling the MR and Otsu paths are tuned on: one uniform
/// power-of-two step, taking every `step`-th voxel.
fn resample_uniform(volume: &ImageVolume, spacing: (f32, f32, f32), budget: usize) -> WorkGrid {
    let (nz, ny, nx) = volume.data.dim();
    let (dz, dy, dx) = spacing;
    let mut step: usize = 1;
    while (nx / step).max(1) * (ny / step).max(1) * (nz / step).max(1) > budget {
        step *= 2;
    }
    let sx = nx.div_ceil(step);
    let sy = ny.div_ceil(step);
    let sz = nz.div_ceil(step);
    let mut data = vec![0.0f32; sx * sy * sz];
    for k in 0..sz {
        let kk = (k * step).min(nz - 1);
        for j in 0..sy {
            let jj = (j * step).min(ny - 1);
            let row_dst_offset = k * sx * sy + j * sx;
            for i in 0..sx {
                let ii = (i * step).min(nx - 1);
                data[row_dst_offset + i] = volume.data[[kk, jj, ii]];
            }
        }
    }
    WorkGrid {
        data,
        dims: [sx, sy, sz],
        steps: [step; 3],
        spacing: [dx * step as f32, dy * step as f32, dz * step as f32],
        origin: volume.origin,
    }
}

/// Spawn a rayon job that extracts skin and bone iso-surfaces from the image
/// volume. `blur_passes` is the number of 3×3×3 box-blur iterations applied
/// before iso-surfacing — higher means a smoother mesh. `modality` selects the
/// thresholding strategy (HU for CT, a cleaned mask for MR, Otsu for everything
/// else); `mr` and `mr_bone_surface` only matter on the MR path.
pub(in crate::ui::mpr_viewer) fn spawn_iso_build(
    volume: Arc<ImageVolume>,
    generation: u64,
    blur_passes: u32,
    modality: Option<String>,
    mr: Option<MrAcquisition>,
    mr_bone_surface: bool,
) -> mpsc::Receiver<IsoBuildResult> {
    let (tx, rx) = mpsc::channel();
    rayon::spawn(move || {
        let strategy = IsoStrategy::from_modality(modality.as_deref(), mr, mr_bone_surface);
        let result = build_iso_surfaces(&volume, generation, blur_passes, strategy);
        let _ = tx.send(result);
    });
    rx
}

pub(super) fn build_iso_surfaces(
    volume: &ImageVolume,
    generation: u64,
    blur_passes: u32,
    strategy: IsoStrategy,
) -> IsoBuildResult {
    // Marching cubes needs a uniform lattice: a non-uniform stack is meshed
    // from a uniform resampling of it — a derived surface, never shown as the
    // acquired images (plan-76 §3.5).
    let resampled = volume.uniform_resampled();
    let volume = resampled.as_ref().unwrap_or(volume);
    let Some(vol_spacing) = volume.geometry.uniform_spacing() else {
        return IsoBuildResult {
            skin: None,
            bone: None,
            generation,
            center_mm: volume.origin,
            radius_mm: 0.0,
        };
    };
    let (nz, ny, nx) = (
        volume.data.shape()[0],
        volume.data.shape()[1],
        volume.data.shape()[2],
    );
    // Voxel-index → patient-LPS basis. Identity when IOP is absent, which
    // reproduces the historical axis-aligned placement.
    let iop = volume.iop.unwrap_or([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);

    let grid = match strategy {
        IsoStrategy::Ct => {
            let (dz, dy, dx) = vol_spacing;
            let steps = anisotropic_steps([nx, ny, nz], [dx, dy, dz], MAX_CT_ISO_VOXELS);
            resample_averaged(volume, vol_spacing, steps, iop)
        }
        _ => resample_uniform(volume, vol_spacing, MAX_ISO_VOXELS),
    };
    let WorkGrid {
        mut data,
        dims,
        steps,
        spacing,
        origin,
    } = grid;
    let [sx, sy, sz] = dims;
    info!(
        "[3D] iso-build start: vol=({nx}x{ny}x{nz}) downsample_steps={steps:?} -> grid=({sx}x{sy}x{sz}) \
         spacing_mm=({:.2},{:.2},{:.2}) origin_mm=({:.2},{:.2},{:.2}) iop={iop:?} blur_passes={blur_passes} strategy={strategy:?}",
        spacing[0], spacing[1], spacing[2], origin[0], origin[1], origin[2],
    );
    // Optional pre-blur of the volume before iso-surfacing. Each 3×3×3
    // box-blur pass approximates a small Gaussian and softens the stairstep
    // artefacts from coarse slice spacing. The pass count is exposed in
    // Settings → 3D surface smoothing.
    //
    // The MR arm is deliberately excluded: it thresholds the *raw* buffer,
    // because blurring first smears the air/tissue edge outward and thickens
    // the body, and then does its smoothing on the mask's distance field —
    // where a pass is isotropic in millimetres rather than in voxels.
    //
    // CT bone is excluded for the same reason, only worse: its level sits far
    // below the bone/soft-tissue midpoint, so a blur inflates thick bone,
    // fuses neighbours and erases thin plates. It is meshed from the unblurred
    // grid here, before the blur, and smoothed as a mesh instead.
    let ct_bone = matches!(strategy, IsoStrategy::Ct).then(|| {
        let mut bone = extract_iso_mesh(&data, dims, spacing, origin, iop, BONE_THRESHOLD_HU);
        if let Some(mesh) = bone.as_mut() {
            taubin_smooth(mesh, bone_smooth_iterations(blur_passes));
        }
        bone
    });
    if !matches!(strategy, IsoStrategy::MrAnatomy { .. }) {
        for _ in 0..blur_passes {
            data = box_blur_3d(&data, dims);
        }
    }

    // Pick thresholds and which surfaces to extract, based on modality.
    let (skin, bone) = match strategy {
        IsoStrategy::Ct => {
            // CT: calibrated HU thresholds — skin is the body envelope
            // (translucent) and bone is the cortical/trabecular bone surface
            // (opaque cream) sitting *inside* the body.
            let skin = extract_iso_mesh(&data, dims, spacing, origin, iop, SKIN_THRESHOLD_HU);
            let bone = ct_bone.flatten();
            info!(
                "[3D] iso-build (CT): skin_thr={SKIN_THRESHOLD_HU} bone_thr={BONE_THRESHOLD_HU} \
                 skin_verts={} bone_verts={}",
                skin.as_ref().map(|m| m.vertices.len()).unwrap_or(0),
                bone.as_ref().map(|m| m.vertices.len()).unwrap_or(0),
            );
            (skin, bone)
        }
        IsoStrategy::MrAnatomy { mr, skull } => {
            // A blank slice severs the body; the component floor is what keeps
            // both halves, but the render is easier to explain if the log says
            // the series had holes in it.
            let gaps = volume.slice_source.as_ref().map_or(0, |slots| {
                slots.iter().filter(|s| s.instance().is_none()).count()
            });
            if gaps > 0 {
                warn!(
                    "[3D] MR: series is missing {gaps} slice(s) — the body is expected to arrive \
                     in more than one component"
                );
            }
            let grid = IsoGrid {
                dims,
                spacing,
                origin,
                iop,
            };
            mr_anatomy_surfaces(&data, grid, blur_passes, mr, skull)
        }
        IsoStrategy::Otsu => {
            // PET, RTDOSE, unlabelled data: pixel values aren't calibrated,
            // so the level comes from an Otsu split of the intensities and
            // only the outer envelope is rendered (translucent skin material).
            //
            // MR used to land here too and no longer does; it gets the mask
            // pipeline instead. This arm deliberately keeps meshing the raw
            // intensities, because the mask cleanup is *anatomical* reasoning
            // — largest component, interior cavity — and a dose cloud is not
            // anatomy.
            let thr = otsu_threshold(&data);
            let envelope = extract_iso_mesh(&data, dims, spacing, origin, iop, thr);
            info!(
                "[3D] iso-build (Otsu): body-envelope thr={thr:.2} verts={}",
                envelope.as_ref().map(|m| m.vertices.len()).unwrap_or(0),
            );
            (envelope, None)
        }
    };

    // Compute an AABB for the camera target / radius.
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for m in skin.iter().chain(bone.iter()) {
        for v in &m.vertices {
            for ax in 0..3 {
                if v[ax] < min[ax] {
                    min[ax] = v[ax];
                }
                if v[ax] > max[ax] {
                    max[ax] = v[ax];
                }
            }
        }
    }
    let (center_mm, radius_mm) = if min[0].is_finite() {
        let c = [
            (min[0] + max[0]) * 0.5,
            (min[1] + max[1]) * 0.5,
            (min[2] + max[2]) * 0.5,
        ];
        let r = ((max[0] - min[0]).powi(2) + (max[1] - min[1]).powi(2) + (max[2] - min[2]).powi(2))
            .sqrt()
            * 0.5;
        (c, r.max(50.0))
    } else {
        warn!("[3D] iso-build: no finite AABB — both meshes are empty");
        ([0.0; 3], 200.0)
    };
    info!(
        "[3D] iso-build done: center_mm=({:.1},{:.1},{:.1}) radius_mm={:.1}",
        center_mm[0], center_mm[1], center_mm[2], radius_mm,
    );

    IsoBuildResult {
        skin,
        bone,
        generation,
        center_mm,
        radius_mm,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ImageVolume;
    use ndarray::Array3;

    /// Synthetic CT: air background (−1000 HU) with a 0-HU sphere — above the
    /// skin threshold, below bone — centred on voxel index (12, 12, 12).
    fn sphere_volume(iop: Option<[f32; 6]>) -> ImageVolume {
        let n = 24usize;
        let c = 12.0f32;
        let r = 6.0f32;
        let mut data = Array3::from_elem((n, n, n), -1000.0f32);
        for z in 0..n {
            for y in 0..n {
                for x in 0..n {
                    let d2 =
                        (x as f32 - c).powi(2) + (y as f32 - c).powi(2) + (z as f32 - c).powi(2);
                    if d2 <= r * r {
                        data[[z, y, x]] = 0.0;
                    }
                }
            }
        }
        ImageVolume::uniform(
            data,
            (1.0, 1.0, 1.0),
            [10.0, 20.0, 30.0],
            iop,
            Some("CT".to_owned()),
        )
    }

    fn assert_center_near(actual: [f32; 3], expected: [f32; 3]) {
        for ax in 0..3 {
            assert!(
                (actual[ax] - expected[ax]).abs() < 1.0,
                "axis {ax}: iso-surface centre {actual:?} not at expected {expected:?}"
            );
        }
    }

    /// HFS regression pin: identity IOP keeps the historical placement
    /// `origin + index · spacing`.
    #[test]
    fn iso_surface_center_identity_iop() {
        let vol = sphere_volume(None);
        let result = build_iso_surfaces(&vol, 1, 0, IsoStrategy::Ct);
        assert!(result.skin.is_some(), "skin surface missing");
        assert_center_near(result.center_mm, [22.0, 32.0, 42.0]);
    }

    /// FFS IOP (col → −x, normal → −z): the surface must land at the true
    /// patient position `origin + (−12, +12, −12)`, not the mirrored one.
    #[test]
    fn iso_surface_center_ffs_iop() {
        let vol = sphere_volume(Some([-1.0, 0.0, 0.0, 0.0, 1.0, 0.0]));
        let result = build_iso_surfaces(&vol, 1, 0, IsoStrategy::Ct);
        assert!(result.skin.is_some(), "skin surface missing");
        assert_center_near(result.center_mm, [-2.0, 32.0, 18.0]);
    }

    /// A 512² planning CT keeps every slice and halves in-plane only; the old
    /// uniform step took it to 128×128×50.
    #[test]
    fn anisotropic_steps_spare_the_coarse_axis() {
        let steps = anisotropic_steps([512, 512, 200], [1.0, 1.0, 2.5], MAX_CT_ISO_VOXELS);
        assert_eq!(steps, [2, 2, 1]);
        let steps = anisotropic_steps([512, 512, 60], [1.0, 1.0, 3.0], MAX_CT_ISO_VOXELS);
        assert_eq!(steps, [1, 1, 1]);
        // Thin slices: Z is the fine axis and is the one that gives.
        let steps = anisotropic_steps([512, 512, 800], [1.0, 1.0, 0.5], MAX_CT_ISO_VOXELS);
        assert_eq!(steps, [2, 2, 4]);
    }

    /// Block averaging puts each sample at its block's centre; forgetting the
    /// half-step origin shift would move the whole surface.
    #[test]
    fn averaged_resampling_keeps_the_surface_in_place() {
        for (iop, expected) in [
            (None, [22.0, 32.0, 42.0]),
            (Some([-1.0, 0.0, 0.0, 0.0, 1.0, 0.0]), [-2.0, 32.0, 18.0]),
        ] {
            let vol = sphere_volume(iop);
            let iop = iop.unwrap_or([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
            let spacing = vol.geometry.uniform_spacing().expect("uniform");
            let grid = resample_averaged(&vol, spacing, [2, 2, 1], iop);
            assert_eq!(grid.dims, [12, 12, 24]);
            let mesh = extract_iso_mesh(
                &grid.data,
                grid.dims,
                grid.spacing,
                grid.origin,
                iop,
                SKIN_THRESHOLD_HU,
            )
            .expect("surface");
            let mut min = [f32::INFINITY; 3];
            let mut max = [f32::NEG_INFINITY; 3];
            for v in &mesh.vertices {
                for ax in 0..3 {
                    min[ax] = min[ax].min(v[ax]);
                    max[ax] = max[ax].max(v[ax]);
                }
            }
            for ax in 0..3 {
                let c = (min[ax] + max[ax]) * 0.5;
                assert!(
                    (c - expected[ax]).abs() < 0.5,
                    "axis {ax}: centre {c} not at {}",
                    expected[ax]
                );
            }
        }
    }

    /// A one-voxel plate of moderately dense bone in soft tissue. One box-blur
    /// pass averages it to (500 + 2·50) / 3 = 200 HU, under the bone level, so
    /// with the default smoothing it used to vanish entirely.
    #[test]
    fn thin_bone_plate_survives_smoothing() {
        let n = 32usize;
        let mut data = Array3::from_elem((n, n, n), 50.0f32);
        for y in 6..26 {
            for x in 6..26 {
                data[[16, y, x]] = 500.0;
            }
        }
        let vol =
            ImageVolume::uniform(data, (1.0, 1.0, 1.0), [0.0; 3], None, Some("CT".to_owned()));
        let result = build_iso_surfaces(&vol, 1, 1, IsoStrategy::Ct);
        let bone = result.bone.expect("thin plate lost");
        let (lo, hi) = bone
            .vertices
            .iter()
            .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), v| {
                (lo.min(v[0]), hi.max(v[0]))
            });
        assert!(hi - lo > 17.0, "plate spans only {lo}..{hi} mm");
    }
}
