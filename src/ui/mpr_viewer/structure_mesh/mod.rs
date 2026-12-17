// ---------------------------------------------------------------------------
// Smoothed structure reconstruction: build a 3D signed distance field from RT
// structure contours, extract a triangle mesh via marching tetrahedra, and
// slice the mesh against arbitrary planes to draw MPR / BEV overlays.
//
// The mesh-based pipeline replaces the previous binary voxel occupancy mask,
// removing the stair-step appearance of contours in coronal / sagittal views.
// ---------------------------------------------------------------------------

mod bvh;
mod marching;
mod query;
mod sdf_contour;
mod sdf_mask;
mod shadow;
mod types;

use crate::model::SegMask;

use bvh::build_bvh;
use marching::marching_tetrahedra;
use sdf_contour::build_sdf;
use sdf_mask::build_sdf_from_mask;
// The exact anisotropic EDT is the substrate the MR mask pipeline
// (`three_d::mask`) does its morphology on — same transform, no second copy.
pub(in crate::ui::mpr_viewer) use sdf_mask::euclidean_distance_transform;
use types::SignedDistanceField;

use super::types::ResolvedContourSampling;

pub(super) use query::{intersect_mesh_with_oblique_plane, point_in_mesh, ray_mesh_crossings};
pub(super) use shadow::beam_shadow_outline;
pub(super) use types::StructureMesh;

#[cfg(test)]
use super::types::Plane;
#[cfg(test)]
use query::intersect_mesh_with_axis_plane;
#[cfg(test)]
use sdf_contour::{MAX_SDF_VOXELS, build_sdf_with_budget};

// ── Orchestrator ─────────────────────────────────────────────────────────────

/// Build a smoothed triangle mesh for one RT structure.
///
/// `ct_spacing` is `(dz, dy, dx)` — the SDF grid uses the in-plane spacings
/// directly and oversamples along z to recover sub-slice smoothness.
#[tracing::instrument(name = "structure.mesh", skip_all, fields(source = "contours"))]
pub(super) fn build_structure_mesh(
    resolved: &[ResolvedContourSampling],
    ct_spacing: (f32, f32, f32),
) -> Option<StructureMesh> {
    let sdf = build_sdf(resolved, ct_spacing)?;
    mesh_from_sdf(sdf)
}

/// Build a smoothed triangle mesh for one DICOM Segmentation segment from its
/// binary voxel occupancy grid.
#[tracing::instrument(name = "structure.mesh", skip_all, fields(source = "mask"))]
pub(super) fn build_structure_mesh_from_mask(mask: &SegMask) -> Option<StructureMesh> {
    let sdf = build_sdf_from_mask(mask)?;
    mesh_from_sdf(sdf)
}

/// Shared tail of the mesh pipeline: iso-surface extraction, AABB, BVH, volume.
fn mesh_from_sdf(sdf: SignedDistanceField) -> Option<StructureMesh> {
    let (mut vertices, triangles) = marching_tetrahedra(&sdf);
    if triangles.is_empty() {
        return None;
    }

    // Tilted contour stacks were reconstructed in their own (u, v, w) frame;
    // rotate the mesh back into volume-local mm before AABB / BVH / volume so
    // every downstream consumer stays in world space. Axial stacks have no
    // frame and skip this entirely.
    if let Some(f) = sdf.frame {
        for p in vertices.iter_mut() {
            let [a, b, c] = *p;
            *p = [
                a * f.u[0] + b * f.v[0] + c * f.w[0],
                a * f.u[1] + b * f.v[1] + c * f.w[1],
                a * f.u[2] + b * f.v[2] + c * f.w[2],
            ];
        }
    }

    let (aabb_min, aabb_max) = compute_aabb(&vertices);
    let bvh = build_bvh(&vertices, &triangles);
    let voxel_mm3 = mesh_volume_mm3(&vertices, &triangles);

    Some(StructureMesh {
        vertices,
        triangles,
        aabb_min,
        aabb_max,
        bvh,
        voxel_mm3,
    })
}

// ── Volume (divergence theorem) ──────────────────────────────────────────────

/// Closed-surface volume as the sum of signed tetrahedra (apex, a, b, c).
///
/// The apex is a mesh vertex, not the coordinate origin, and the arithmetic is
/// f64: mesh coordinates are MPR-local, often ~250 mm from the origin, where
/// each tetrahedron against the origin is ~10⁷ mm³ while the whole ROI may be
/// 15 mm³. In f32 that cancellation turned a 3 mm sphere into 6–23 mm³.
fn mesh_volume_mm3(vertices: &[[f32; 3]], triangles: &[[u32; 3]]) -> f32 {
    let Some(apex) = vertices.first() else {
        return 0.0;
    };
    let rel = |i: u32| -> [f64; 3] {
        let v = vertices[i as usize];
        std::array::from_fn(|k| v[k] as f64 - apex[k] as f64)
    };
    let mut sum = 0.0f64;
    for t in triangles {
        let (a, b, c) = (rel(t[0]), rel(t[1]), rel(t[2]));
        // Signed volume of tet (apex, a, b, c) = (a · (b × c)) / 6.
        let bxc = [
            b[1] * c[2] - b[2] * c[1],
            b[2] * c[0] - b[0] * c[2],
            b[0] * c[1] - b[1] * c[0],
        ];
        sum += (a[0] * bxc[0] + a[1] * bxc[1] + a[2] * bxc[2]) / 6.0;
    }
    sum.abs() as f32
}

// ── Helpers ──────────────────────────────────────────────────────────────────

fn compute_aabb(vertices: &[[f32; 3]]) -> ([f32; 3], [f32; 3]) {
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for v in vertices {
        for ax in 0..3 {
            if v[ax] < min[ax] {
                min[ax] = v[ax];
            }
            if v[ax] > max[ax] {
                max[ax] = v[ax];
            }
        }
    }
    (min, max)
}

// ── Test fixtures ────────────────────────────────────────────────────────────
//
// The synthetic sphere is shared with the DVH tests (`super::dvh`), which need
// a mesh with a known analytic volume to integrate a dose gradient over.

/// Stack of axial circles approximating a sphere, as resolved contours.
#[cfg(test)]
pub(in crate::ui::mpr_viewer) fn synthetic_sphere(
    center: [f32; 3],
    radius: f32,
    n_slices: usize,
    n_vertices: usize,
) -> Vec<ResolvedContourSampling> {
    use crate::model::{SamplingGeometry, SamplingGeometrySource};

    let mut out = Vec::new();
    let geometry = SamplingGeometry {
        source: SamplingGeometrySource::ReferencedImage,
        image_orientation: Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
        image_position: Some([0.0, 0.0, 0.0]),
        pixel_spacing: Some((1.0, 1.0)),
        slice_spacing: Some(2.0 * radius / n_slices as f32),
    };
    for i in 0..n_slices {
        // Skip the polar caps (radius would be ~0); start one step in.
        let t = (i as f32 + 0.5) / n_slices as f32; // 0..1
        let z = center[2] - radius + 2.0 * radius * t;
        let r = (radius * radius - (z - center[2]).powi(2)).max(0.0).sqrt();
        if r < 1e-3 {
            continue;
        }
        let mut points = Vec::with_capacity(n_vertices);
        for k in 0..n_vertices {
            let a = (k as f32) * (std::f32::consts::TAU / n_vertices as f32);
            points.push([center[0] + r * a.cos(), center[1] + r * a.sin(), z]);
        }
        out.push(ResolvedContourSampling {
            contour_index: i,
            points_mm: points,
            geometry: geometry.clone(),
            plane_offset_mm: z,
        });
    }
    out
}

/// [`synthetic_sphere`] reconstructed into a mesh. Panics if the mesh cannot
/// be built — a test fixture with no valid fallback.
#[cfg(test)]
pub(in crate::ui::mpr_viewer) fn synthetic_sphere_mesh(
    center: [f32; 3],
    radius: f32,
    ct_spacing: (f32, f32, f32),
    n_slices: usize,
    n_vertices: usize,
) -> StructureMesh {
    let resolved = synthetic_sphere(center, radius, n_slices, n_vertices);
    build_structure_mesh(&resolved, ct_spacing).expect("synthetic sphere mesh")
}

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{SamplingGeometry, SamplingGeometrySource};

    fn segment_endpoints_2d(segments: &[([f32; 2], [f32; 2])]) -> Vec<[f32; 2]> {
        let mut out = Vec::with_capacity(segments.len() * 2);
        for (a, b) in segments {
            out.push(*a);
            out.push(*b);
        }
        out
    }

    #[test]
    fn sphere_axial_slice_is_near_circle() {
        let center = [50.0, 60.0, 70.0];
        let radius = 20.0;
        let resolved = synthetic_sphere(center, radius, 21, 64);
        let mesh = build_structure_mesh(&resolved, (2.0, 1.0, 1.0)).expect("sphere mesh");

        let segments = intersect_mesh_with_axis_plane(&mesh, Plane::Axial, center[2]);
        assert!(!segments.is_empty(), "axial slice produced no segments");

        let mut max_dev: f32 = 0.0;
        for p in segment_endpoints_2d(&segments) {
            let d = ((p[0] - center[0]).powi(2) + (p[1] - center[1]).powi(2)).sqrt();
            let dev = (d - radius).abs();
            if dev > max_dev {
                max_dev = dev;
            }
        }
        // Bound accounts for: 64-gon vs. circle approximation in the source
        // contour (~0.05 mm), 1 mm SDF grid quantization (~0.5 mm), and
        // marching-tetrahedra reconstruction error (~0.5–1 mm).
        assert!(
            max_dev < 2.0,
            "axial slice max radial deviation {} mm > 2.0",
            max_dev,
        );
    }

    #[test]
    fn sphere_coronal_slice_is_smooth_circle() {
        // The stair-step regression check: with the old binary-mask pipeline,
        // a coronal slice through stacked-circle contours produced 1-voxel
        // jumps between z-slices. After SDF + marching tetrahedra, the slice
        // should be a smooth (x, z) circle.
        let center = [50.0, 60.0, 70.0];
        let radius = 20.0;
        let resolved = synthetic_sphere(center, radius, 21, 64);
        let mesh = build_structure_mesh(&resolved, (2.0, 1.0, 1.0)).expect("sphere mesh");

        let segments = intersect_mesh_with_axis_plane(&mesh, Plane::Coronal, center[1]);
        assert!(!segments.is_empty(), "coronal slice produced no segments");

        let mut max_dev: f32 = 0.0;
        for p in segment_endpoints_2d(&segments) {
            let d = ((p[0] - center[0]).powi(2) + (p[1] - center[2]).powi(2)).sqrt();
            let dev = (d - radius).abs();
            if dev > max_dev {
                max_dev = dev;
            }
        }
        // Coronal smoothness target: < 2 mm. The old stair-step code would
        // typically show deviations on the order of the slice spacing (2 mm
        // here) on every alternating step — much larger than this bound when
        // measured as max radial deviation around the full circle.
        assert!(
            max_dev < 2.0,
            "coronal slice max radial deviation {} mm > 2.0",
            max_dev,
        );
    }

    #[test]
    fn sphere_mesh_volume_within_five_percent() {
        let center = [50.0, 60.0, 70.0];
        let radius = 20.0;
        let resolved = synthetic_sphere(center, radius, 21, 64);
        let mesh = build_structure_mesh(&resolved, (2.0, 1.0, 1.0)).expect("sphere mesh");

        let expected = (4.0 / 3.0) * std::f32::consts::PI * radius.powi(3);
        let ratio = mesh.voxel_mm3 / expected;
        assert!(
            (0.95..=1.05).contains(&ratio),
            "mesh volume {} mm³ outside 5% of analytical {} mm³ (ratio {})",
            mesh.voxel_mm3,
            expected,
            ratio,
        );
    }

    /// A structure a few image pixels across gets a finer SDF grid instead of
    /// being rounded away: a 3 mm sphere on 1 mm pixels used to lose a quarter
    /// of its volume. What remains is the flat caps at the end contours.
    #[test]
    fn small_sphere_mesh_keeps_its_volume() {
        let radius = 1.5;
        let resolved = synthetic_sphere([5.0, 5.0, 5.0], radius, 12, 64);
        let mesh = build_structure_mesh(&resolved, (2.0, 1.0, 1.0)).expect("sphere mesh");

        let expected = (4.0 / 3.0) * std::f32::consts::PI * radius.powi(3);
        let ratio = mesh.voxel_mm3 / expected;
        assert!(
            (0.95..=1.02).contains(&ratio),
            "mesh volume {} mm³ vs analytical {} mm³ (ratio {})",
            mesh.voxel_mm3,
            expected,
            ratio,
        );
    }

    /// The volume must not depend on where the mesh sits. MPR-local
    /// coordinates are often ~250 mm from the origin, where the signed
    /// tetrahedra against the origin cancelled catastrophically in f32 and a
    /// 3 mm sphere measured anywhere from 6 to 23 mm³.
    #[test]
    fn mesh_volume_is_translation_invariant() {
        let near = build_structure_mesh(&synthetic_sphere([5.0; 3], 1.5, 12, 64), (2.0, 1.0, 1.0))
            .expect("sphere mesh");
        for c in [[255.5, 255.5, 255.0], [-240.0, 310.0, -600.0]] {
            let far = build_structure_mesh(&synthetic_sphere(c, 1.5, 12, 64), (2.0, 1.0, 1.0))
                .expect("sphere mesh");
            let ratio = far.voxel_mm3 / near.voxel_mm3;
            assert!(
                (0.99..=1.01).contains(&ratio),
                "at {c:?}: {} mm³ vs {} mm³ near the origin",
                far.voxel_mm3,
                near.voxel_mm3,
            );
        }
    }

    /// Fill a padded occupancy grid with a solid sphere and check the SEG
    /// voxel-mask reconstruction recovers a mesh with ~correct volume — the
    /// counterpart to `sphere_mesh_volume_within_five_percent` for the SEG path.
    fn synthetic_sphere_mask(radius: f32, spacing: (f32, f32, f32)) -> SegMask {
        let (dz, dy, dx) = spacing;
        // Grid comfortably brackets the sphere, centred, with an empty border.
        let nx = (2.0 * radius / dx).ceil() as usize + 5;
        let ny = (2.0 * radius / dy).ceil() as usize + 5;
        let nz = (2.0 * radius / dz).ceil() as usize + 5;
        let origin = [0.0f32, 0.0, 0.0];
        let center = [
            origin[0] + (nx as f32 - 1.0) * 0.5 * dx,
            origin[1] + (ny as f32 - 1.0) * 0.5 * dy,
            origin[2] + (nz as f32 - 1.0) * 0.5 * dz,
        ];
        let mut occupancy = vec![false; nx * ny * nz];
        for z in 0..nz {
            for y in 0..ny {
                for x in 0..nx {
                    let p = [
                        origin[0] + x as f32 * dx,
                        origin[1] + y as f32 * dy,
                        origin[2] + z as f32 * dz,
                    ];
                    let d2 = (p[0] - center[0]).powi(2)
                        + (p[1] - center[1]).powi(2)
                        + (p[2] - center[2]).powi(2);
                    if d2 <= radius * radius {
                        occupancy[z * ny * nx + y * nx + x] = true;
                    }
                }
            }
        }
        SegMask {
            origin_mm: origin,
            spacing,
            dims: (nz, ny, nx),
            occupancy,
        }
    }

    #[test]
    fn seg_mask_sphere_volume_within_ten_percent() {
        let radius = 20.0;
        let mask = synthetic_sphere_mask(radius, (1.0, 1.0, 1.0));
        let mesh = build_structure_mesh_from_mask(&mask).expect("seg sphere mesh");

        let expected = (4.0 / 3.0) * std::f32::consts::PI * radius.powi(3);
        let ratio = mesh.voxel_mm3 / expected;
        // Slightly looser than the contour path: voxelizing a sphere onto a
        // 1 mm grid quantizes the boundary before reconstruction.
        assert!(
            (0.90..=1.10).contains(&ratio),
            "seg mask mesh volume {} mm³ outside 10% of analytical {} mm³ (ratio {})",
            mesh.voxel_mm3,
            expected,
            ratio,
        );
    }

    #[test]
    fn seg_mask_sphere_axial_slice_is_near_circle() {
        let radius = 20.0;
        let mask = synthetic_sphere_mask(radius, (1.0, 1.0, 1.0));
        let (nz, ny, nx) = mask.dims;
        let center = [
            (nx as f32 - 1.0) * 0.5,
            (ny as f32 - 1.0) * 0.5,
            (nz as f32 - 1.0) * 0.5,
        ];
        let mesh = build_structure_mesh_from_mask(&mask).expect("seg sphere mesh");
        let segments = intersect_mesh_with_axis_plane(&mesh, Plane::Axial, center[2]);
        assert!(!segments.is_empty(), "axial seg slice produced no segments");

        let mut max_dev: f32 = 0.0;
        for (a, b) in &segments {
            for p in [a, b] {
                let d = ((p[0] - center[0]).powi(2) + (p[1] - center[1]).powi(2)).sqrt();
                max_dev = max_dev.max((d - radius).abs());
            }
        }
        assert!(
            max_dev < 2.5,
            "axial seg slice max radial deviation {max_dev} mm > 2.5",
        );
    }

    /// The structure overlay renders through the oblique slicer for every
    /// orientation, so an identity-IOP (canonical) basis must reproduce the
    /// axis-plane slicer exactly — the HFS regression pin.
    #[test]
    fn oblique_slice_with_canonical_basis_matches_axis_slice() {
        let center = [50.0, 60.0, 70.0];
        let resolved = synthetic_sphere(center, 20.0, 21, 64);
        let mesh = build_structure_mesh(&resolved, (2.0, 1.0, 1.0)).expect("sphere mesh");

        let axis = intersect_mesh_with_axis_plane(&mesh, Plane::Axial, center[2]);
        let oblique = intersect_mesh_with_oblique_plane(
            &mesh,
            [0.0, 0.0, center[2]],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
        );
        assert_eq!(axis.len(), oblique.len());
        for ((a0, a1), (b0, b1)) in axis.iter().zip(oblique.iter()) {
            for (a, b) in [(a0, b0), (a1, b1)] {
                assert!(
                    (a[0] - b[0]).abs() < 1e-4 && (a[1] - b[1]).abs() < 1e-4,
                    "axis {a:?} vs oblique {b:?}"
                );
            }
        }
    }

    /// FFS axial basis (`fixed = −z`, `u = −x`): slicing the sphere with the
    /// projected plane offset must land the circle at the mirrored-correct
    /// voxel-grid coordinates.
    #[test]
    fn ffs_basis_slice_of_sphere_is_mirrored_circle() {
        let center = [50.0, 60.0, 70.0];
        let radius = 20.0;
        let resolved = synthetic_sphere(center, radius, 21, 64);
        let mesh = build_structure_mesh(&resolved, (2.0, 1.0, 1.0)).expect("sphere mesh");

        // iso = fixed · plane_mm with fixed = [0,0,−1], plane_mm = −center.z.
        let segments = intersect_mesh_with_oblique_plane(
            &mesh,
            [0.0, 0.0, center[2]],
            [-1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
        );
        assert!(!segments.is_empty(), "FFS basis slice produced no segments");

        let (cu, cv) = (-center[0], center[1]);
        for p in segment_endpoints_2d(&segments) {
            let d = ((p[0] - cu).powi(2) + (p[1] - cv).powi(2)).sqrt();
            assert!(
                (d - radius).abs() < 2.0,
                "point {p:?} not on the mirrored circle around ({cu}, {cv})"
            );
        }
    }

    /// A contour set whose SDF grid exceeds the voxel budget must yield a
    /// coarsened mesh instead of `None` (the old behaviour silently dropped
    /// the mesh, leaving large ROIs like BODY on the layered per-contour
    /// fallback forever).
    #[test]
    fn oversized_sdf_grid_coarsens_instead_of_failing() {
        let center = [50.0, 60.0, 70.0];
        let radius = 20.0;
        let resolved = synthetic_sphere(center, radius, 21, 64);

        // This sphere needs a ~48×48×24 grid at full (2,1,1) mm spacing —
        // well past a 20k budget, which the old code answered with None.
        let sdf = build_sdf_with_budget(&resolved, (2.0, 1.0, 1.0), 20_000)
            .expect("coarsened SDF must build");
        assert!(
            sdf.dims[0] * sdf.dims[1] * sdf.dims[2] <= 20_000,
            "coarsened grid {:?} still over budget",
            sdf.dims
        );

        let mesh = mesh_from_sdf(sdf).expect("mesh from coarsened SDF");
        for (ax, &expected) in center.iter().enumerate() {
            let c = (mesh.aabb_min[ax] + mesh.aabb_max[ax]) * 0.5;
            assert!(
                (c - expected).abs() < 3.0,
                "axis {ax}: coarsened mesh centre {c} not near {expected}"
            );
        }
    }

    /// A mask cropped to its occupied voxels touches its own edge on every
    /// side (the phantom's ROI masks are cropped like that). The mesh must
    /// still close there: no holes at the six poles of a sphere.
    #[test]
    fn tightly_cropped_seg_mask_gives_a_closed_mesh() {
        let radius = 8.0;
        let full = synthetic_sphere_mask(radius, (1.0, 1.0, 1.0));
        let (nz, ny, nx) = full.dims;
        let at = |z: usize, y: usize, x: usize| full.occupancy[z * ny * nx + y * nx + x];
        // Crop to the occupied bounding box.
        let (mut lo, mut hi) = ([usize::MAX; 3], [0usize; 3]);
        for z in 0..nz {
            for y in 0..ny {
                for x in 0..nx {
                    if at(z, y, x) {
                        for (a, v) in [x, y, z].into_iter().enumerate() {
                            lo[a] = lo[a].min(v);
                            hi[a] = hi[a].max(v);
                        }
                    }
                }
            }
        }
        let [cx, cy, cz] = [0, 1, 2].map(|a| hi[a] - lo[a] + 1);
        let mut occupancy = Vec::with_capacity(cx * cy * cz);
        for z in lo[2]..=hi[2] {
            for y in lo[1]..=hi[1] {
                for x in lo[0]..=hi[0] {
                    occupancy.push(at(z, y, x));
                }
            }
        }
        let mask = SegMask {
            origin_mm: [lo[0] as f32, lo[1] as f32, lo[2] as f32],
            spacing: (1.0, 1.0, 1.0),
            dims: (cz, cy, cx),
            occupancy,
        };
        let mesh = build_structure_mesh_from_mask(&mask).expect("cropped sphere mesh");

        // The surface lies beyond the outermost voxel centres on every side.
        let last = [cx, cy, cz].map(|n| n as f32 - 1.0);
        for (a, last) in last.iter().enumerate() {
            assert!(
                mesh.aabb_min[a] < mask.origin_mm[a],
                "axis {a}: open at the low pole"
            );
            assert!(
                mesh.aabb_max[a] > mask.origin_mm[a] + last,
                "axis {a}: open at the high pole"
            );
        }
        // Closed: every edge is shared by exactly two triangles.
        let q = |i: u32| mesh.vertices[i as usize].map(|v| (v * 1000.0).round() as i64);
        let mut edges = std::collections::HashMap::<_, u32>::new();
        for t in &mesh.triangles {
            for (a, b) in [(t[0], t[1]), (t[1], t[2]), (t[2], t[0])] {
                let (a, b) = (q(a), q(b));
                if a == b {
                    continue; // degenerate edge of a sliver triangle
                }
                *edges
                    .entry(if a < b { (a, b) } else { (b, a) })
                    .or_default() += 1;
            }
        }
        let open = edges.values().filter(|n| **n != 2).count();
        assert_eq!(
            open,
            0,
            "{open} of {} edges not shared by two triangles",
            edges.len()
        );
    }

    /// A SEG occupancy grid above the SDF budget must be downsampled into a
    /// usable mesh rather than silently rendering nothing.
    #[test]
    fn oversized_seg_mask_downsamples_instead_of_failing() {
        let radius = 90.0;
        // ~185³ ≈ 6.3M voxels > MAX_SDF_VOXELS → downsample step 2.
        let mask = synthetic_sphere_mask(radius, (1.0, 1.0, 1.0));
        let (nz, ny, nx) = mask.dims;
        assert!(
            nx * ny * nz > MAX_SDF_VOXELS,
            "test mask must exceed budget"
        );

        let mesh = build_structure_mesh_from_mask(&mask).expect("downsampled SEG mesh");
        let (dz, dy, dx) = mask.spacing;
        let center = [
            mask.origin_mm[0] + (nx as f32 - 1.0) * 0.5 * dx,
            mask.origin_mm[1] + (ny as f32 - 1.0) * 0.5 * dy,
            mask.origin_mm[2] + (nz as f32 - 1.0) * 0.5 * dz,
        ];
        for (ax, &expected) in center.iter().enumerate() {
            let c = (mesh.aabb_min[ax] + mesh.aabb_max[ax]) * 0.5;
            assert!(
                (c - expected).abs() < 3.0,
                "axis {ax}: downsampled mesh centre {c} not near {expected}"
            );
        }
        let expected = (4.0 / 3.0) * std::f32::consts::PI * radius.powi(3);
        let ratio = mesh.voxel_mm3 / expected;
        assert!(
            (0.85..=1.15).contains(&ratio),
            "downsampled mesh volume ratio {ratio} outside 15% of analytical"
        );
    }

    /// Stack of `n_slices` circular contours of radius `r`, tilted by `theta`
    /// radians about the row (x) axis: the stack normal is `w = [0, −sinθ, cosθ]`
    /// and the contour plane is spanned by `u = [1,0,0]`, `v = [0, cosθ, sinθ]`.
    /// Planes are spaced `step` mm apart along `w`. The sampling geometry carries
    /// the matching IOP so `derive_stack_frame` recovers the tilt.
    fn synthetic_tilted_cylinder(
        theta: f32,
        r: f32,
        n_slices: usize,
        step: f32,
        n_vertices: usize,
    ) -> Vec<ResolvedContourSampling> {
        let (s, c) = theta.sin_cos();
        let u = [1.0, 0.0, 0.0];
        let v = [0.0, c, s];
        let w = [0.0, -s, c];
        let c0 = [40.0, 40.0, 40.0];
        let geometry = SamplingGeometry {
            source: SamplingGeometrySource::SourcePixelPlanes,
            image_orientation: Some([u[0], u[1], u[2], v[0], v[1], v[2]]),
            image_position: Some(c0),
            pixel_spacing: Some((1.0, 1.0)),
            slice_spacing: Some(step),
        };
        let mut out = Vec::new();
        for k in 0..n_slices {
            let center = [
                c0[0] + k as f32 * step * w[0],
                c0[1] + k as f32 * step * w[1],
                c0[2] + k as f32 * step * w[2],
            ];
            let mut points = Vec::with_capacity(n_vertices);
            for j in 0..n_vertices {
                let a = j as f32 * (std::f32::consts::TAU / n_vertices as f32);
                let (sa, ca) = a.sin_cos();
                points.push([
                    center[0] + r * (ca * u[0] + sa * v[0]),
                    center[1] + r * (ca * u[1] + sa * v[1]),
                    center[2] + r * (ca * u[2] + sa * v[2]),
                ]);
            }
            out.push(ResolvedContourSampling {
                contour_index: k,
                points_mm: points,
                geometry: geometry.clone(),
                plane_offset_mm: k as f32 * step,
            });
        }
        out
    }

    /// A tilted cylinder must reconstruct with the right volume AND a tilted
    /// bounding box — a flattened (axial) reconstruction would collapse the
    /// z-extent toward the stack length. Pins that the mesh honours the tilt.
    #[test]
    fn tilted_cylinder_volume_and_extent() {
        let theta = 30.0_f32.to_radians();
        let (r, step, n) = (15.0_f32, 2.0_f32, 21usize);
        let resolved = synthetic_tilted_cylinder(theta, r, n, step, 96);
        let mesh = build_structure_mesh(&resolved, (2.0, 1.0, 1.0)).expect("tilted cylinder mesh");

        let length = (n as f32 - 1.0) * step;
        let expected_vol = std::f32::consts::PI * r * r * length;
        let ratio = mesh.voxel_mm3 / expected_vol;
        assert!(
            (0.90..=1.08).contains(&ratio),
            "tilted cylinder volume {} mm³ outside tolerance of analytic {expected_vol} (ratio {ratio})",
            mesh.voxel_mm3,
        );

        let (s, c) = theta.sin_cos();
        let z_extent = mesh.aabb_max[2] - mesh.aabb_min[2];
        let expected_z = length * c + 2.0 * r * s;
        assert!(
            (z_extent - expected_z).abs() < 3.5,
            "z-extent {z_extent} mm not near tilted analytic {expected_z} \
             (a flattened reconstruction would give ≈ {length})",
        );
    }

    /// Slicing the tilted cylinder with a plane through one recorded ring, in
    /// that ring's own plane, must return a clean circle of the recorded radius.
    #[test]
    fn tilted_cylinder_slice_in_contour_plane_is_circle() {
        let theta = 30.0_f32.to_radians();
        let (r, step, n) = (15.0_f32, 2.0_f32, 21usize);
        let resolved = synthetic_tilted_cylinder(theta, r, n, step, 96);
        let mesh = build_structure_mesh(&resolved, (2.0, 1.0, 1.0)).expect("tilted cylinder mesh");

        let (s, c) = theta.sin_cos();
        let u = [1.0, 0.0, 0.0];
        let v = [0.0, c, s];
        let w = [0.0, -s, c];
        let c0 = [40.0, 40.0, 40.0];
        let mid = (n / 2) as f32;
        let iso = [
            c0[0] + mid * step * w[0],
            c0[1] + mid * step * w[1],
            c0[2] + mid * step * w[2],
        ];
        let segments = intersect_mesh_with_oblique_plane(&mesh, iso, u, v);
        assert!(
            !segments.is_empty(),
            "contour-plane slice produced no segments"
        );

        // Segments are measured from `iso` in (u, v), so the ring is a circle of
        // radius r centred at the origin.
        let mut max_dev = 0.0_f32;
        for p in segment_endpoints_2d(&segments) {
            let d = (p[0] * p[0] + p[1] * p[1]).sqrt();
            max_dev = max_dev.max((d - r).abs());
        }
        assert!(
            max_dev < 2.5,
            "contour-plane slice radial deviation {max_dev} mm > 2.5 (tilt lost → not a circle)",
        );
    }

    /// A sub-degree tilt is treated as axial: the world-axis fast path is used
    /// so ordinary near-axial data reconstructs bit-identically to before.
    #[test]
    fn near_axial_stack_uses_identity_frame() {
        let theta = 0.3_f32.to_radians();
        let resolved = synthetic_tilted_cylinder(theta, 15.0, 11, 2.0, 64);
        let sdf = build_sdf_with_budget(&resolved, (2.0, 1.0, 1.0), MAX_SDF_VOXELS)
            .expect("near-axial SDF");
        assert!(
            sdf.frame.is_none(),
            "a 0.3° tilt must take the world-axis fast path",
        );
    }

    // ── Holes: even-odd (XOR) combination of nested contours (plan 48) ──────

    fn axial_geometry() -> SamplingGeometry {
        SamplingGeometry {
            source: SamplingGeometrySource::ReferencedImage,
            image_orientation: Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
            image_position: Some([0.0, 0.0, 0.0]),
            pixel_spacing: Some((1.0, 1.0)),
            slice_spacing: Some(2.0),
        }
    }

    /// Axial circle of radius `r` around `(cx, cy)` at height `z`.
    fn circle_points(cx: f32, cy: f32, r: f32, z: f32, n: usize) -> Vec<[f32; 3]> {
        (0..n)
            .map(|k| {
                let a = k as f32 * (std::f32::consts::TAU / n as f32);
                [cx + r * a.cos(), cy + r * a.sin(), z]
            })
            .collect()
    }

    /// One axial circle per `(z, r)` entry, as resolved contours.
    fn circles(cx: f32, cy: f32, rings: &[(f32, f32)]) -> Vec<ResolvedContourSampling> {
        rings
            .iter()
            .enumerate()
            .map(|(k, &(z, r))| ResolvedContourSampling {
                contour_index: k,
                points_mm: circle_points(cx, cy, r, z, 96),
                geometry: axial_geometry(),
                plane_offset_mm: z,
            })
            .collect()
    }

    /// Planes `z = 0, 2, …, 2·(n−1)`, each carrying one circle per radius.
    fn nested_stack(n: usize, radii: &[f32]) -> Vec<(f32, f32)> {
        (0..n)
            .flat_map(|k| radii.iter().map(move |&r| (k as f32 * 2.0, r)))
            .collect()
    }

    const C: [f32; 2] = [50.0, 50.0];

    fn assert_ratio(actual: f32, expected: f32, what: &str) {
        let ratio = actual / expected;
        assert!(
            (0.90..=1.08).contains(&ratio),
            "{what}: volume {actual} mm³ vs analytic {expected} mm³ (ratio {ratio})",
        );
    }

    /// A ring on every plane is a pipe: its volume is the annulus times the
    /// height, not the full disc. The same stack without the inner ring still
    /// gives the solid cylinder.
    #[test]
    fn pipe_volume_excludes_the_hole() {
        let (big_r, small_r, n) = (20.0_f32, 10.0_f32, 11usize);
        let h = (n as f32 - 1.0) * 2.0;
        let pi = std::f32::consts::PI;

        let pipe = circles(C[0], C[1], &nested_stack(n, &[big_r, small_r]));
        let mesh = build_structure_mesh(&pipe, (2.0, 1.0, 1.0)).expect("pipe mesh");
        assert_ratio(
            mesh.voxel_mm3,
            pi * (big_r * big_r - small_r * small_r) * h,
            "pipe",
        );
        assert!(
            !point_in_mesh(&mesh, [C[0], C[1], 10.0]),
            "pipe axis is outside"
        );
        assert!(
            point_in_mesh(&mesh, [C[0] + 15.0, C[1], 10.0]),
            "pipe wall is inside"
        );

        let solid = circles(C[0], C[1], &nested_stack(n, &[big_r]));
        let mesh = build_structure_mesh(&solid, (2.0, 1.0, 1.0)).expect("cylinder mesh");
        assert_ratio(mesh.voxel_mm3, pi * big_r * big_r * h, "cylinder");
        assert!(
            point_in_mesh(&mesh, [C[0], C[1], 10.0]),
            "cylinder axis is inside"
        );
    }

    /// A hole only on the middle planes is an enclosed cavity. Its surface must
    /// be oriented consistently with the outer one, or the signed-sum volume
    /// would come out *above* the solid cylinder's.
    #[test]
    fn enclosed_cavity_is_hollow() {
        let mut rings: Vec<(f32, f32)> = (0..11).map(|k| (k as f32 * 2.0, 20.0)).collect();
        rings.extend((3..=7).map(|k| (k as f32 * 2.0, 10.0)));
        let mesh = build_structure_mesh(&circles(C[0], C[1], &rings), (2.0, 1.0, 1.0))
            .expect("cavity mesh");

        assert!(
            !point_in_mesh(&mesh, [C[0], C[1], 10.0]),
            "cavity centre is outside"
        );
        assert!(
            point_in_mesh(&mesh, [C[0] + 15.0, C[1], 10.0]),
            "wall is inside"
        );
        assert!(
            point_in_mesh(&mesh, [C[0], C[1], 1.0]),
            "floor below the cavity is inside"
        );

        let solid = circles(C[0], C[1], &nested_stack(11, &[20.0]));
        let solid = build_structure_mesh(&solid, (2.0, 1.0, 1.0)).expect("cylinder mesh");
        assert!(
            mesh.voxel_mm3 < solid.voxel_mm3 * 0.95,
            "cavity volume {} must be below the solid cylinder's {}",
            mesh.voxel_mm3,
            solid.voxel_mm3,
        );
    }

    /// Three nested rings: solid, hole, solid again.
    #[test]
    fn island_in_hole_is_solid() {
        let rings = nested_stack(11, &[20.0, 12.0, 5.0]);
        let mesh = build_structure_mesh(&circles(C[0], C[1], &rings), (2.0, 1.0, 1.0))
            .expect("island mesh");
        assert!(point_in_mesh(&mesh, [C[0], C[1], 10.0]), "island at r=0");
        assert!(
            !point_in_mesh(&mesh, [C[0] + 8.5, C[1], 10.0]),
            "hole at r=8.5"
        );
        assert!(
            point_in_mesh(&mesh, [C[0] + 16.0, C[1], 10.0]),
            "outer wall at r=16"
        );
    }

    /// Disjoint islands on one plane are unaffected by the XOR rule.
    #[test]
    fn disjoint_islands_keep_their_volume() {
        let mut resolved = circles(30.0, 50.0, &nested_stack(11, &[10.0]));
        resolved.extend(circles(80.0, 50.0, &nested_stack(11, &[10.0])));
        let mesh = build_structure_mesh(&resolved, (2.0, 1.0, 1.0)).expect("islands mesh");
        let expected = 2.0 * std::f32::consts::PI * 100.0 * 20.0;
        assert_ratio(mesh.voxel_mm3, expected, "two islands");
    }

    /// A single keyhole polygon — around the outer boundary, down a narrow
    /// channel, around the inner boundary the other way and back — encodes the
    /// same ring as two nested contours.
    #[test]
    fn keyhole_contour_matches_ring() {
        let (big_r, small_r, n) = (20.0_f32, 10.0_f32, 96usize);
        let gap = 0.02_f32; // half-angle of the channel, rad
        let sweep = std::f32::consts::TAU - 2.0 * gap;
        let keyhole = |z: f32| -> Vec<[f32; 3]> {
            let mut pts = Vec::new();
            for k in 0..=n {
                let a = gap + sweep * k as f32 / n as f32;
                pts.push([C[0] + big_r * a.cos(), C[1] + big_r * a.sin(), z]);
            }
            for k in 0..=n {
                let a = std::f32::consts::TAU - gap - sweep * k as f32 / n as f32;
                pts.push([C[0] + small_r * a.cos(), C[1] + small_r * a.sin(), z]);
            }
            pts
        };
        let resolved: Vec<ResolvedContourSampling> = (0..11)
            .map(|k| {
                let z = k as f32 * 2.0;
                ResolvedContourSampling {
                    contour_index: k,
                    points_mm: keyhole(z),
                    geometry: axial_geometry(),
                    plane_offset_mm: z,
                }
            })
            .collect();
        let mesh = build_structure_mesh(&resolved, (2.0, 1.0, 1.0)).expect("keyhole mesh");
        let expected = std::f32::consts::PI * (big_r * big_r - small_r * small_r) * 20.0;
        assert_ratio(mesh.voxel_mm3, expected, "keyhole");
        assert!(
            !point_in_mesh(&mesh, [C[0], C[1], 10.0]),
            "keyhole centre is outside"
        );
    }

    /// Contour planes denser than the CT slices (0.5 mm under 3 mm) must stay
    /// separate planes: grouped by the CT spacing alone, a disc and its
    /// neighbour's slightly smaller disc would be XOR-ed into a thin ring.
    #[test]
    fn dense_contour_planes_are_not_merged() {
        // A cone: the radius shrinks by 0.2 mm per 0.5 mm plane.
        let rings: Vec<(f32, f32)> = (0..41)
            .map(|k| (k as f32 * 0.5, 20.0 - k as f32 * 0.2))
            .collect();
        let mesh =
            build_structure_mesh(&circles(C[0], C[1], &rings), (3.0, 1.0, 1.0)).expect("cone mesh");
        for z in [2.0, 7.25, 10.0, 15.5, 18.0] {
            assert!(
                point_in_mesh(&mesh, [C[0], C[1], z]),
                "cone axis is inside at z={z}"
            );
        }
        // Merged planes would leave a sub-millimetre shell. The coarse 3 mm grid
        // (1.5 mm z-step, blurred) inflates the flat caps, hence the wider band.
        let (r0, r1, h) = (20.0_f32, 12.0_f32, 20.0_f32);
        let expected = std::f32::consts::PI * h * (r0 * r0 + r0 * r1 + r1 * r1) / 3.0;
        let ratio = mesh.voxel_mm3 / expected;
        assert!((0.9..=1.2).contains(&ratio), "cone volume ratio {ratio}");
    }

    /// A tilted (HDSS) pipe keeps its hole: the stack-frame path feeds the same
    /// even-odd slice builder.
    #[test]
    fn tilted_pipe_keeps_its_hole() {
        let theta = 30.0_f32.to_radians();
        let mut resolved = synthetic_tilted_cylinder(theta, 15.0, 21, 2.0, 96);
        let inner = synthetic_tilted_cylinder(theta, 7.0, 21, 2.0, 96);
        let offset = resolved.len();
        resolved.extend(inner.into_iter().map(|mut r| {
            r.contour_index += offset;
            r
        }));
        let mesh = build_structure_mesh(&resolved, (2.0, 1.0, 1.0)).expect("tilted pipe mesh");

        // Mid-plane centre and a wall point, in the stack frame (see
        // `synthetic_tilted_cylinder`).
        let (s, c) = theta.sin_cos();
        let w = [0.0, -s, c];
        let v = [0.0, c, s];
        let mid = 10.0 * 2.0;
        let centre = [40.0, 40.0 + mid * w[1], 40.0 + mid * w[2]];
        let wall = [centre[0], centre[1] + 11.0 * v[1], centre[2] + 11.0 * v[2]];
        assert!(!point_in_mesh(&mesh, centre), "tilted pipe axis is outside");
        assert!(point_in_mesh(&mesh, wall), "tilted pipe wall is inside");

        let expected = std::f32::consts::PI * (15.0 * 15.0 - 7.0 * 7.0) * 40.0;
        assert_ratio(mesh.voxel_mm3, expected, "tilted pipe");
    }

    /// End to end through `resolve_contour_sampling`: an exact duplicate of a
    /// contour (another start point, reversed winding) must not cancel it, and
    /// an open contour inside a closed one must not carve a hole.
    #[test]
    fn duplicates_and_open_contours_do_not_carve() {
        use super::super::structure_cache::resolve_contour_sampling;
        use crate::model::{ContourGeometricType, ContourGeometry, ContourSamplingMetadata};

        let meta = |t: ContourGeometricType| ContourSamplingMetadata {
            geometric_type: t,
            ..Default::default()
        };
        let mut contours = Vec::new();
        let mut contour_sampling = Vec::new();
        for k in 0..11 {
            let z = k as f32 * 2.0;
            let disc = circle_points(C[0], C[1], 20.0, z, 96);
            let mut dup = disc.clone();
            dup.rotate_left(17);
            dup.reverse();
            contours.push(disc);
            contour_sampling.push(meta(ContourGeometricType::ClosedPlanar));
            contours.push(dup);
            contour_sampling.push(meta(ContourGeometricType::ClosedPlanar));
            contours.push(circle_points(C[0], C[1], 10.0, z, 96));
            contour_sampling.push(meta(ContourGeometricType::OpenPlanar));
        }
        let cg = ContourGeometry {
            sampling_geometry: Some(axial_geometry()),
            contours,
            contour_sampling,
        };

        let resolved = resolve_contour_sampling(&cg, "test");
        assert_eq!(resolved.len(), 11, "one closed disc per plane survives");
        let mesh = build_structure_mesh(&resolved, (2.0, 1.0, 1.0)).expect("disc mesh");
        assert_ratio(mesh.voxel_mm3, std::f32::consts::PI * 400.0 * 20.0, "disc");
        assert!(
            point_in_mesh(&mesh, [C[0], C[1], 10.0]),
            "centre stays inside"
        );
    }
}

#[cfg(test)]
mod torus_probe {
    use super::*;
    use crate::model::{SamplingGeometry, SamplingGeometrySource};

    /// Annulus cross-sections of a torus (R, r) at planes z = phase + n·dz,
    /// as polygons of `nv` vertices (outer + inner ring).
    fn torus(
        major: f32,
        minor: f32,
        phase: f32,
        dz: f32,
        nv: usize,
        grow: f32,
    ) -> Vec<ResolvedContourSampling> {
        let geometry = SamplingGeometry {
            source: SamplingGeometrySource::ReferencedImage,
            image_orientation: Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
            image_position: Some([0.0, 0.0, 0.0]),
            pixel_spacing: Some((1.0, 1.0)),
            slice_spacing: Some(dz),
        };
        let mut out = Vec::new();
        for n in -5..=5 {
            let z = phase + n as f32 * dz;
            if z.abs() >= minor {
                continue;
            }
            let w = (minor * minor - z * z).sqrt() + grow;
            for r in [major + w, major - w] {
                let points = (0..nv)
                    .map(|k| {
                        let a = k as f32 * std::f32::consts::TAU / nv as f32;
                        [r * a.cos(), r * a.sin(), z]
                    })
                    .collect();
                out.push(ResolvedContourSampling {
                    contour_index: out.len(),
                    points_mm: points,
                    geometry: geometry.clone(),
                    plane_offset_mm: z,
                });
            }
        }
        out
    }

    #[test]
    fn probe() {
        for (phase, grow) in [(0.0, 0.0), (0.5, 0.0), (0.25, 0.0), (0.0, 0.5), (0.5, 0.5)] {
            let resolved = torus(20.0, 1.0, phase, 1.0, 256, grow);
            let planes: Vec<f32> = resolved
                .iter()
                .step_by(2)
                .map(|r| r.plane_offset_mm)
                .collect();
            let Some(mesh) = build_structure_mesh(&resolved, (1.0, 1.0, 1.0)) else {
                println!("phase {phase} grow {grow}: planes {planes:?}: no mesh");
                continue;
            };
            let seg = query::intersect_mesh_with_axis_plane(
                &mesh,
                crate::ui::mpr_viewer::types::Plane::Coronal,
                0.0,
            );
            let (mut x0, mut x1, mut z0, mut z1) = (f32::MAX, f32::MIN, f32::MAX, f32::MIN);
            for (a, b) in &seg {
                for p in [a, b] {
                    if p[0] > 10.0 {
                        x0 = x0.min(p[0]);
                        x1 = x1.max(p[0]);
                        z0 = z0.min(p[1]);
                        z1 = z1.max(p[1]);
                    }
                }
            }
            println!(
                "phase {phase} grow {grow}: planes {planes:?}: coronal x {x0:.2}..{x1:.2} ({:.2}), z {z0:.2}..{z1:.2} ({:.2})",
                x1 - x0,
                z1 - z0
            );
        }
    }
}
