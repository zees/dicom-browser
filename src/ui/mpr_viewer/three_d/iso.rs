// ── Iso-surface extraction ───────────────────────────────────────────────────
//
// Picks the extraction strategy for a volume and runs it on a background rayon
// thread (see `spawn_iso_build`). The mesher and the field helpers live in
// [`super::mesher`]; the MR mask pipeline in [`super::mr_surface`].

use std::sync::{Arc, mpsc};

use log::{info, warn};

use crate::model::{ImageVolume, MrAcquisition};

use super::IsoBuildResult;
use super::mesher::{IsoGrid, box_blur_3d, extract_iso_mesh, otsu_threshold};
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
/// product of dimensions is below this.
const MAX_ISO_VOXELS: usize = 6_000_000;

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
    let (nz, ny, nx) = (
        volume.data.shape()[0],
        volume.data.shape()[1],
        volume.data.shape()[2],
    );
    let (dz, dy, dx) = volume.spacing;
    let origin = volume.origin;
    // Voxel-index → patient-LPS basis. Identity when IOP is absent, which
    // reproduces the historical axis-aligned placement.
    let iop = volume.iop.unwrap_or([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);

    // Pick a downsample factor that keeps the working grid below MAX_ISO_VOXELS.
    let mut step: usize = 1;
    while (nx / step).max(1) * (ny / step).max(1) * (nz / step).max(1) > MAX_ISO_VOXELS {
        step *= 2;
    }
    let sx = nx.div_ceil(step);
    let sy = ny.div_ceil(step);
    let sz = nz.div_ceil(step);
    let spacing = [dx * step as f32, dy * step as f32, dz * step as f32];

    // Re-pack the (possibly downsampled) volume into a flat row-major buffer
    // indexed as data[k*sx*sy + j*sx + i].
    let total = sx * sy * sz;
    let mut data = vec![0.0f32; total];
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

    let dims = [sx, sy, sz];
    info!(
        "[3D] iso-build start: vol=({nx}x{ny}x{nz}) downsample_step={step} -> grid=({sx}x{sy}x{sz}) \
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
            let bone = extract_iso_mesh(&data, dims, spacing, origin, iop, BONE_THRESHOLD_HU);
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
        ImageVolume {
            data,
            spacing: (1.0, 1.0, 1.0),
            origin: [10.0, 20.0, 30.0],
            iop,
            modality: Some("CT".to_owned()),
            slice_source: None,
            mr: None,
        }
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
}
