// ── MR body envelope and the experimental skull estimate (plan-38) ──────────
//
// MR intensities have no calibrated scale *and* no shortage of interior
// transitions: sinuses, ventricles, the cortical-bone void. Meshing them
// directly — which is what the MR 3-D view used to do — emits a closed surface
// for every one of them, and the result reads as bone-shaped clutter behind the
// translucent skin.
//
// So the envelope is built from a *mask* instead:
//
//     intensity ──Otsu──> mask ──components──> fill cavities ──> SDF ──> mesh
//
// A mask has no interior transitions, so its zero level is one surface. The
// operations live in [`super::mask`]; this module is the sequence they are
// applied in, the constants they are applied with, and the log line that
// explains the result afterwards.

use log::{info, warn};

use crate::model::{MrAcquisition, SequenceWeighting};

use super::SurfaceMesh;
use super::mask::{self, Sandwich};
use super::mesher::{IsoGrid, box_blur_3d, otsu_threshold, otsu_threshold_below};

// ── MrAnatomy tuning (plan-38) ───────────────────────────────────────────────
//
// One block, so tuning against real data is a one-line edit. Distances are
// millimetres and are meant as millimetres: every morphological step goes
// through the anisotropic distance transform, not an index neighbourhood.

/// Keep every body component at least this fraction of the largest one.
/// **Not** "keep the largest": a missing instance blanks a slice and severs the
/// body in two, and a largest-only rule would delete half the patient. Speckle
/// and ghosting are orders of magnitude below this floor.
const BODY_COMPONENT_FRACTION: f32 = 0.05;
/// A foreground share outside this range means the histogram split landed
/// wrong — worth a warning, not worth refusing to render.
const FOREGROUND_FRACTION_MIN: f32 = 0.01;
const FOREGROUND_FRACTION_MAX: f32 = 0.60;

/// Skull candidates start just below the skin, not at it.
const SKULL_DEPTH_MIN_MM: f32 = 2.0;
/// How deep the dark band may run. T2's bright CSF bounds the inner table
/// sharply, so a tight band is more selective there; T1's dark CSF merges with
/// the skull and needs a wider one. `Unknown` takes the wide, conservative
/// value.
const SKULL_BAND_MAX_TIGHT_MM: f32 = 10.0;
const SKULL_BAND_MAX_WIDE_MM: f32 = 14.0;
/// Opening radius separating shells (the skull tables) from blobs (the frontal
/// sinus, the mastoid air cells, the ear canals) — all dark, all at the same
/// depth, and only the tables are thin.
const SKULL_OPENING_MM: f32 = 4.0;
/// How far to either side the bright–dark–bright test looks.
const SKULL_PROBE_MM: f32 = 3.0;
/// Closing radius that bridges pinholes in the finished shell.
const SKULL_CLOSE_MM: f32 = 1.5;
/// A mask this large is not a body, it is the whole field of view — the split
/// that produced it was wrong, so the previous one is used instead.
const BODY_FRACTION_IMPLAUSIBLE: f32 = 0.95;

/// The intensity separating the patient from the air around them.
///
/// **A single Otsu split does not find this on MR.** Otsu assumes two modes;
/// an MR image has at least three — air, mid-grey tissue (muscle, cord, discs,
/// grey matter) and bright signal (fat, CSF, marrow, fluid). When the patient
/// fills most of the field of view, as in any spine or abdomen acquisition, the
/// largest between-class variance is the one that splits *tissue from tissue*,
/// and the resulting "body" is a scatter of bright ribbons — fat planes and
/// fluid — instead of an outline. That is what the first version of this code
/// meshed, and what it looked like.
///
/// So Otsu is applied twice: once over everything, which lands somewhere inside
/// the patient, and again over the darker class alone, which is then a genuinely
/// two-mode histogram — air against dark tissue. The lower boundary is the body
/// boundary.
///
/// Returns `(body, global)` — the split to use, and the whole-volume one it was
/// derived from, which is only carried out for the log.
fn body_threshold(data: &[f32]) -> (f32, f32) {
    let global = otsu_threshold(data);
    let body = otsu_threshold_below(data, global);
    if body >= global {
        // Degenerate: fewer than two modes below the first split (a mask
        // volume, a synthetic phantom). Nothing to refine.
        return (global, global);
    }
    let fraction = data.iter().filter(|&&v| v > body).count() as f32 / data.len().max(1) as f32;
    if fraction > BODY_FRACTION_IMPLAUSIBLE {
        warn!(
            "[3D] MR: air/tissue split {body:.2} would call {:.1}% of the volume body — falling \
             back to the single split at {global:.2}",
            fraction * 100.0
        );
        return (global, global);
    }
    (body, global)
}

/// What counts as *bright* **inside the patient** — the split the skull test
/// measures dark against.
///
/// Deliberately computed over the body voxels alone. A split taken over the
/// whole volume answers a different question every time, because it depends on
/// how much air the field of view happens to contain: on a head, where air
/// dominates, it lands at the air/tissue boundary; on a spine, where it does
/// not, it lands between tissue and fat. Neither is "brighter than the tissue
/// around it", which is the only thing the sandwich test means by bright.
fn in_body_threshold(data: &[f32], body: &[bool]) -> f32 {
    let inside: Vec<f32> = data
        .iter()
        .zip(body.iter())
        .filter(|&(_, &b)| b)
        .map(|(&v, _)| v)
        .collect();
    otsu_threshold(&inside)
}

/// Body envelope — and optionally an experimental skull — from an MR volume.
///
/// The envelope is the actual fix for the nested-shell rendering: threshold to
/// a mask, keep the body components, fill the cavities the outside cannot
/// reach, and mesh the mask's distance field. A mask has no interior
/// transitions, so its zero level is one closed surface.
pub(super) fn mr_anatomy_surfaces(
    data: &[f32],
    grid: IsoGrid,
    blur_passes: u32,
    mr: MrAcquisition,
    skull: bool,
) -> (Option<SurfaceMesh>, Option<SurfaceMesh>) {
    let t_start = std::time::Instant::now();
    let dims = grid.dims;
    let spacing = grid.spacing;
    info!("[3D] MR probe: {}", mr.summary());

    // 1 — the body threshold, from the unblurred buffer.
    let (thr, thr_global) = body_threshold(data);
    let mask = mask::binarize(data, thr);
    let fg = mask.iter().filter(|&&m| m).count();
    let frac = fg as f32 / mask.len().max(1) as f32;
    if !(FOREGROUND_FRACTION_MIN..=FOREGROUND_FRACTION_MAX).contains(&frac) {
        warn!(
            "[3D] MR: Otsu foreground is {:.1}% of the volume (thr={thr:.2}) — the histogram \
             split probably landed wrong; the envelope will be unreliable",
            frac * 100.0,
        );
    }

    // 2 — components. Keeping a fraction of the largest, never the largest
    // alone: a blank slice from a missing instance severs the body in two.
    let comps = mask::components_above_fraction(&mask, dims, BODY_COMPONENT_FRACTION);
    let shown: Vec<usize> = comps.sizes.iter().copied().take(6).collect();
    info!(
        "[3D] MR: thr_body={thr:.2} (whole-volume split was {thr_global:.2}) foreground={fg} \
         ({:.1}%) components={} kept={} sizes={shown:?}",
        frac * 100.0,
        comps.sizes.len(),
        comps.kept,
    );

    // 3 — fill the cavities the outside air cannot reach: sinuses, oral
    // cavity, ventricles. This is what stops them puncturing the envelope.
    let body = mask::fill_cavities(&comps.mask, dims);
    let body_voxels = body.iter().filter(|&&m| m).count();

    // 4 — distance field, smoothed *as a field*, then meshed at zero. Blurring
    // the SDF is what keeps Settings → Surface smoothing meaningful here.
    let sdf = mask::mask_to_sdf(&body, dims, spacing);
    let mut smoothed = sdf.clone();
    for _ in 0..blur_passes {
        smoothed = box_blur_3d(&smoothed, dims);
    }
    let skin = grid.mesh_sdf(&smoothed);
    info!(
        "[3D] MR envelope: body_voxels={body_voxels} ({:.1}%) blur_passes={blur_passes} verts={} \
         in {:?}",
        body_voxels as f32 / mask.len().max(1) as f32 * 100.0,
        skin.as_ref().map(|m| m.vertices.len()).unwrap_or(0),
        t_start.elapsed(),
    );

    // The skull rides on the *unsmoothed* field: it measures depth in
    // millimetres, and a blurred distance field is no longer a distance.
    let bone = if skull {
        // Bright and dark are only meaningful relative to the tissue around
        // them, so this split is taken inside the body, not over the volume.
        let thr_bright = in_body_threshold(data, &body);
        info!("[3D] MR skull: in-body bright/dark split at {thr_bright:.2}");
        mr_skull_surface(data, grid, &body, &sdf, thr_bright, mr)
    } else {
        None
    };
    (skin, bone)
}

/// Experimental calvarial estimate. `None` whenever the evidence does not
/// support one — which is a result, not a failure, and is always logged.
///
/// A voxel is skull when it is dark, inside the body, shallow, thin, and
/// sandwiched between bright tissue on both sides. Criteria 1-3 are lookups;
/// 4 is an opening (it keeps blobs, so subtracting it isolates shells); 5 is
/// the bright-dark-bright probe along the body's inward normal.
fn mr_skull_surface(
    data: &[f32],
    grid: IsoGrid,
    body: &[bool],
    sdf: &[f32],
    // `thr` is the tissue/bright split, **not** the air/tissue one the body
    // mask was built from: inside the patient, "dark" means darker than tissue.
    thr: f32,
    mr: MrAcquisition,
) -> Option<SurfaceMesh> {
    let t_start = std::time::Instant::now();
    let dims = grid.dims;
    let spacing = grid.spacing;

    // Never attempt it on a spine, a knee or an abdomen: the shell model is
    // about a calvarium and means nothing there.
    if !mr.region.allows_skull_estimate() {
        info!(
            "[3D] MR skull: refused — region is {}, not a head",
            mr.region.label()
        );
        return None;
    }
    let band_max = match mr.weighting {
        // Bright CSF bounds the inner table sharply.
        SequenceWeighting::T2 | SequenceWeighting::ProtonDensity => SKULL_BAND_MAX_TIGHT_MM,
        // Dark CSF merges with the skull, so the dark band runs deeper.
        _ => SKULL_BAND_MAX_WIDE_MM,
    };
    if mr.fat_suppressed {
        warn!(
            "[3D] MR skull: fat-suppressed series — the scalp is dark, so the outer half of the \
             sandwich test is relaxed and the result is low confidence"
        );
    }

    // 1-2 — dark and inside the body. Being inside is what makes a dark voxel
    // interpretable at all: outside, bone and air are the same signal void.
    let dark_inside: Vec<bool> = (0..body.len()).map(|v| body[v] && data[v] <= thr).collect();
    let n_dark = dark_inside.iter().filter(|&&m| m).count();

    // 4 — thin. Opening keeps fat structures, so what it drops is the shell.
    //
    // Applied to the *whole* dark-inside mask and not to the depth band: the
    // band is only ~10 mm deep, so clipping first would cap every blob's
    // thickness at the band and the opening would find nothing fat anywhere.
    // A sinus has to be measured as the sinus it is.
    let opened = mask::open_at_radius(&dark_inside, dims, spacing, SKULL_OPENING_MM);

    // 3 — shallow. Depth is -sdf, so the body's own distance field answers it
    // for free.
    let shell: Vec<bool> = (0..body.len())
        .map(|v| {
            let depth = -sdf[v];
            dark_inside[v] && !opened[v] && (SKULL_DEPTH_MIN_MM..=band_max).contains(&depth)
        })
        .collect();
    let n_shell = shell.iter().filter(|&&m| m).count();

    // 5 — bright-dark-bright across the candidate. Over the sinuses and the
    // skull base one side is air, so this fails and the surface stops there
    // rather than inventing bone across the face.
    let sandwiched = mask::sandwich_test(
        data,
        sdf,
        &shell,
        dims,
        spacing,
        &Sandwich {
            bright_threshold: thr,
            probe_mm: SKULL_PROBE_MM,
            require_outer_bright: !mr.fat_suppressed,
        },
    );
    let n_sandwiched = sandwiched.iter().filter(|&&m| m).count();
    if n_sandwiched == 0 {
        info!(
            "[3D] MR skull: nothing survived (band=[{SKULL_DEPTH_MIN_MM},{band_max}]mm \
             dark={n_dark} shell={n_shell} sandwiched=0)"
        );
        return None;
    }

    // The calvarium is one connected shell; anything detached from it is not
    // part of the estimate.
    let largest = mask::components_above_fraction(&sandwiched, dims, 1.0);
    let closed = mask::close_at_radius(&largest.mask, dims, spacing, SKULL_CLOSE_MM);
    let n_final = closed.iter().filter(|&&m| m).count();
    let sdf_skull = mask::mask_to_sdf(&closed, dims, spacing);
    let mesh = grid.mesh_sdf(&sdf_skull);
    info!(
        "[3D] MR skull: band=[{SKULL_DEPTH_MIN_MM},{band_max}]mm dark={n_dark} shell={n_shell} \
         sandwiched={n_sandwiched} largest={} final={n_final} verts={} in {:?}",
        largest.sizes.first().copied().unwrap_or(0),
        mesh.as_ref().map(|m| m.vertices.len()).unwrap_or(0),
        t_start.elapsed(),
    );
    mesh
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AnatomicRegion, ImageVolume};
    use crate::ui::mpr_viewer::three_d::iso::{IsoStrategy, build_iso_surfaces};
    use ndarray::Array3;

    /// Synthetic MR head phantom, all in voxel units on a 1 mm isotropic grid:
    /// a bright ball (the head), a one-voxel-thick dark shell inside it (the
    /// skull table) and one fat dark ball (a sinus) that overlaps the shell.
    ///
    /// This is the shape the old code failed on: meshing the intensities
    /// directly emits a surface for the outer ball, another for each side of
    /// the shell and another around the sinus — the "nested clutter behind the
    /// translucent skin" the 3-D pane used to show on MR.
    const PH_N: usize = 48;
    const PH_C: f32 = 24.0;
    const PH_BODY_R: f32 = 16.0;
    const PH_SHELL_R: f32 = 11.0;
    const PH_SINUS_C: [f32; 3] = [24.0, 24.0, 16.0];
    const PH_SINUS_R: f32 = 6.0;

    fn head_phantom() -> ImageVolume {
        let n = PH_N;
        let mut data = Array3::from_elem((n, n, n), 0.0f32);
        for z in 0..n {
            for y in 0..n {
                for x in 0..n {
                    let d = ((x as f32 - PH_C).powi(2)
                        + (y as f32 - PH_C).powi(2)
                        + (z as f32 - PH_C).powi(2))
                    .sqrt();
                    let ds = ((x as f32 - PH_SINUS_C[0]).powi(2)
                        + (y as f32 - PH_SINUS_C[1]).powi(2)
                        + (z as f32 - PH_SINUS_C[2]).powi(2))
                    .sqrt();
                    let bright = d <= PH_BODY_R;
                    let table = (d - PH_SHELL_R).abs() <= 0.5;
                    let sinus = ds <= PH_SINUS_R;
                    data[[z, y, x]] = if bright && !table && !sinus {
                        100.0
                    } else {
                        0.0
                    };
                }
            }
        }
        ImageVolume {
            data,
            spacing: (1.0, 1.0, 1.0),
            origin: [0.0, 0.0, 0.0],
            iop: None,
            modality: Some("MR".to_owned()),
            slice_source: None,
            mr: None,
        }
    }

    /// Distance of a vertex from the phantom centre in mm (origin is zero and
    /// spacing is 1 mm, so patient mm and voxel index coincide here).
    fn radius_of(v: [f32; 3]) -> f32 {
        ((v[0] - PH_C).powi(2) + (v[1] - PH_C).powi(2) + (v[2] - PH_C).powi(2)).sqrt()
    }

    fn head_mr(region: AnatomicRegion) -> MrAcquisition {
        MrAcquisition {
            weighting: SequenceWeighting::T2,
            region,
            ..MrAcquisition::default()
        }
    }

    /// Air, mid-grey tissue and bright fat/fluid, with the patient filling
    /// three quarters of the field of view — the histogram of any spine or
    /// abdomen MR, and the one that broke the first version of this code.
    /// Every mode carries a little spread, because real air is noise and not a
    /// constant, and a threshold has to land in the gap between modes rather
    /// than on a single exact value.
    const TM_AIR: f32 = 5.0;
    const TM_TISSUE: f32 = 100.0;
    const TM_BRIGHT: f32 = 250.0;
    const TM_SPREAD: f32 = 5.0;

    fn three_mode_data() -> Vec<f32> {
        let (nx, ny, nz) = (40usize, 40usize, 40usize);
        let mut data = vec![0.0f32; nx * ny * nz];
        // Deterministic spread, so the test cannot flake.
        let mut seed = 0x2545_F491u32;
        let mut jitter = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((seed >> 16) as f32 / 32768.0 - 1.0) * TM_SPREAD
        };
        for k in 0..nz {
            for j in 0..ny {
                for i in 0..nx {
                    let level = if k < 10 {
                        TM_AIR
                    } else if (14..22).contains(&k) {
                        // Bright fat planes and fluid inside the body, a fifth
                        // of the volume — enough to outweigh the air.
                        TM_BRIGHT
                    } else {
                        TM_TISSUE
                    };
                    data[k * nx * ny + j * nx + i] = level + jitter();
                }
            }
        }
        data
    }

    #[test]
    fn body_threshold_splits_air_from_tissue_not_tissue_from_fat() {
        let data = three_mode_data();
        let air = data
            .iter()
            .filter(|&&v| v < TM_TISSUE - 4.0 * TM_SPREAD)
            .count();
        let body = data.len() - air;

        // The trap: with the patient filling the frame, the largest
        // between-class variance is tissue against fat, so a single Otsu split
        // lands *inside* the patient and calls only the bright planes "body".
        let single = otsu_threshold(&data);
        let single_kept = mask::binarize(&data, single).iter().filter(|&&m| m).count();
        assert!(
            single_kept * 3 < body,
            "a single split kept {single_kept} of {body} body voxels — the phantom no longer \
             reproduces the failure it exists for"
        );

        let (thr_body, thr_global) = body_threshold(&data);
        assert_eq!(
            thr_global, single,
            "the whole-volume split is the plain Otsu one"
        );
        // Somewhere in the gap between the two modes. The exact value lands on
        // a histogram bin edge at the top of the air class, so the mask below
        // is the assertion that matters.
        assert!(
            thr_body > TM_AIR && thr_body < TM_TISSUE - 4.0 * TM_SPREAD,
            "body threshold {thr_body} is not in the gap between air and tissue"
        );

        // And the mask that follows is the patient, not a scatter of ribbons.
        let kept = mask::binarize(&data, thr_body)
            .iter()
            .filter(|&&m| m)
            .count();
        assert!(kept >= body, "every tissue voxel is in the body");
        // A little noise above the split is normal — the component filter is
        // what removes it — but it must be a trickle, not a second body.
        let leak = kept - body;
        assert!(
            leak * 50 < air,
            "{leak} of {air} air voxels leaked past the split"
        );
    }

    #[test]
    fn mr_envelope_is_a_single_closed_surface() {
        let vol = head_phantom();
        let mr_result = build_iso_surfaces(
            &vol,
            1,
            0,
            IsoStrategy::MrAnatomy {
                mr: MrAcquisition::default(),
                skull: false,
            },
        );
        let skin = mr_result.skin.expect("MR envelope missing");
        assert!(mr_result.bone.is_none(), "no skull was asked for");

        // Every vertex sits on the outer ball: nothing from the shell, the
        // sinus or any other interior transition made it into the mesh.
        let (mut lo, mut hi) = (f32::INFINITY, 0.0f32);
        for v in &skin.vertices {
            let r = radius_of(*v);
            lo = lo.min(r);
            hi = hi.max(r);
        }
        assert!(
            lo > PH_BODY_R - 1.5 && hi < PH_BODY_R + 1.5,
            "envelope radii span {lo:.1}..{hi:.1} mm, expected a shell at {PH_BODY_R}"
        );
        for ax in 0..3 {
            assert!(
                (mr_result.center_mm[ax] - PH_C).abs() < 1.0,
                "camera centre {:?} is not the phantom's",
                mr_result.center_mm
            );
        }

        // And it is far cheaper than meshing the intensities, which is what
        // the old MR path did: on this phantom that emits the outer ball, both
        // faces of the table and the sinus — roughly twice the area.
        let otsu = build_iso_surfaces(&vol, 1, 0, IsoStrategy::Otsu);
        let otsu_tris = otsu.skin.expect("Otsu envelope missing").indices.len() / 3;
        let mr_tris = skin.indices.len() / 3;
        assert!(
            mr_tris * 5 < otsu_tris * 3,
            "MR envelope has {mr_tris} triangles, Otsu {otsu_tris} — the nested shells are still \
             there"
        );
    }

    #[test]
    fn mr_envelope_is_not_inside_out() {
        // Pins the SDF polarity: an SDF is negative inside and the mesher
        // treats above-threshold as inside, so the field has to be negated.
        // Get it backwards and the surface renders happily, lit from within.
        let vol = head_phantom();
        let skin = build_iso_surfaces(
            &vol,
            1,
            0,
            IsoStrategy::MrAnatomy {
                mr: MrAcquisition::default(),
                skull: false,
            },
        )
        .skin
        .expect("MR envelope missing");

        let outward = skin
            .vertices
            .iter()
            .zip(skin.normals.iter())
            .filter(|(v, n)| {
                let radial = [v[0] - PH_C, v[1] - PH_C, v[2] - PH_C];
                radial[0] * n[0] + radial[1] * n[1] + radial[2] * n[2] > 0.0
            })
            .count();
        let frac = outward as f32 / skin.vertices.len() as f32;
        assert!(
            frac > 0.95,
            "only {:.0}% of normals point away from the centre — the mesh is inside out",
            frac * 100.0
        );
    }

    #[test]
    fn mr_skull_finds_the_shell_and_not_the_sinus() {
        let vol = head_phantom();
        let bone = build_iso_surfaces(
            &vol,
            1,
            0,
            IsoStrategy::MrAnatomy {
                mr: head_mr(AnatomicRegion::Head),
                skull: true,
            },
        )
        .bone
        .expect("skull estimate missing");

        // The sinus is dark and at the same depth as the table, and it touches
        // it — only "thin vs fat" tells them apart. Had it come along, the
        // mask would reach far inside the shell radius and the mesh with it.
        let (mut lo, mut hi) = (f32::INFINITY, 0.0f32);
        for v in &bone.vertices {
            let r = radius_of(*v);
            lo = lo.min(r);
            hi = hi.max(r);
        }
        assert!(
            lo > PH_SHELL_R - 2.5 && hi < PH_SHELL_R + 2.5,
            "skull radii span {lo:.1}..{hi:.1} mm, expected a shell at {PH_SHELL_R} — the sinus \
             was swept in"
        );
    }

    #[test]
    fn skull_is_not_attempted_outside_the_head() {
        let vol = head_phantom();
        for region in [
            AnatomicRegion::Spine,
            AnatomicRegion::Neck,
            AnatomicRegion::Other,
        ] {
            let result = build_iso_surfaces(
                &vol,
                1,
                0,
                IsoStrategy::MrAnatomy {
                    mr: head_mr(region),
                    skull: true,
                },
            );
            assert!(
                result.bone.is_none(),
                "skull attempted on a {} series",
                region.label()
            );
            assert!(result.skin.is_some(), "the envelope is built regardless");
        }
    }
}
