// ---------------------------------------------------------------------------
// 3D surface view of the patient — skin and bone iso-surfaces from the CT
// volume plus any visible RT structure meshes. Rendered with wgpu via an
// egui_wgpu paint callback so we get a real depth buffer (necessary for the
// transparent-skin-over-opaque-bone composition).
//
// Mesh extraction runs once per volume on a background rayon thread; the
// resulting vertex/index buffers are uploaded to the GPU and re-used until
// the volume is replaced.
// ---------------------------------------------------------------------------

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};

use eframe::egui_wgpu::{self, CallbackTrait};
use eframe::wgpu;
use eframe::wgpu::util::DeviceExt;
use egui::Color32;
use log::{debug, info, warn};

use crate::model::ImageVolume;

use super::structure_mesh::StructureMesh;

/// Monotonic, process-wide source of generation IDs. Used so every
/// `MprViewer` (and every successive build inside one) gets a value that's
/// distinct from every other one, ensuring the shared GPU cache always
/// detects a real change. Per-viewer counters collide when two tabs both
/// reach `generation == 1` and the cache then assumes its data is current.
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

/// Allocate the next globally-unique generation ID.
pub(super) fn fresh_generation() -> u64 {
    NEXT_GENERATION.fetch_add(1, Ordering::Relaxed)
}

// ── Public state owned by MprViewer ──────────────────────────────────────────

pub(super) struct ThreeDState {
    // Camera (orbit around `target`, distance `radius`).
    pub(super) azimuth_deg: f32,
    pub(super) elevation_deg: f32,
    pub(super) radius: f32,
    pub(super) target: [f32; 3],
    /// Initial radius set on first build (used to clamp zoom).
    pub(super) base_radius: f32,

    // CPU-side meshes — built lazily on a background thread.
    pub(super) skin: Option<SurfaceMesh>,
    pub(super) bone: Option<SurfaceMesh>,
    pub(super) pending: Option<mpsc::Receiver<IsoBuildResult>>,
    pub(super) build_started: bool,
    pub(super) build_failed: bool,
    /// Bumps every time the CT volume changes OR a visible RT structure mesh
    /// list changes — rendering uploads matching the current generation are
    /// cached on the GPU side.
    pub(super) generation: u64,
    /// Snapshot of the (mesh-id, visible) pairs that were uploaded last; used
    /// to detect structure visibility changes and bump `generation` so the
    /// next paint reuploads.
    pub(super) last_structures_signature: u64,
}

impl ThreeDState {
    pub(super) fn new() -> Self {
        Self {
            azimuth_deg: 30.0,
            elevation_deg: 15.0,
            radius: 600.0,
            target: [0.0, 0.0, 0.0],
            base_radius: 600.0,
            skin: None,
            bone: None,
            pending: None,
            build_started: false,
            build_failed: false,
            generation: fresh_generation(),
            last_structures_signature: 0,
        }
    }

    /// Discard cached meshes — called when a new CT volume is loaded.
    pub(super) fn invalidate(&mut self) {
        self.skin = None;
        self.bone = None;
        self.pending = None;
        self.build_started = false;
        self.build_failed = false;
        // Pull a fresh globally-unique generation — wrapping the previous
        // value is not enough because multiple `MprViewer` instances share
        // the same GPU cache, and two of them could end up with the same
        // counter (e.g. both at 1 after their first build).
        self.generation = fresh_generation();
        self.last_structures_signature = 0;
    }
}

#[derive(Clone)]
pub(super) struct SurfaceMesh {
    /// Patient-LPS millimetres.
    pub(super) vertices: Vec<[f32; 3]>,
    pub(super) normals: Vec<[f32; 3]>,
    pub(super) indices: Vec<u32>,
}

pub(super) struct IsoBuildResult {
    pub(super) skin: Option<SurfaceMesh>,
    pub(super) bone: Option<SurfaceMesh>,
    pub(super) generation: u64,
    pub(super) center_mm: [f32; 3],
    pub(super) radius_mm: f32,
}

// ── Iso-surface extraction ───────────────────────────────────────────────────

/// Modality-dependent threshold strategy for the iso-surface extraction.
///
/// * `Ct` uses fixed Hounsfield-Unit thresholds — reliable because CT data is
///   calibrated (water = 0 HU).
/// * `Otsu` derives the "skin" threshold from an Otsu histogram split and
///   places a second "dummy bone" threshold at a high percentile of the
///   foreground voxels. Used for non-CT data (MR, PET, …) where pixel values
///   are sequence-/scanner-dependent and have no universal scale.
#[derive(Clone, Copy, Debug)]
enum IsoStrategy {
    Ct,
    Otsu,
}

impl IsoStrategy {
    fn from_modality(modality: Option<&str>) -> Self {
        match modality.map(|s| s.trim().to_ascii_uppercase()) {
            Some(m) if m == "CT" => IsoStrategy::Ct,
            _ => IsoStrategy::Otsu,
        }
    }
}

const SKIN_THRESHOLD_HU: f32 = -300.0;
const BONE_THRESHOLD_HU: f32 = 250.0;
/// Cap to keep extraction time bounded; the volume is downsampled until the
/// product of dimensions is below this.
const MAX_ISO_VOXELS: usize = 6_000_000;

/// Spawn a rayon job that extracts skin and bone iso-surfaces from the CT
/// volume. `blur_passes` is the number of 3×3×3 box-blur iterations applied
/// to the HU volume before iso-surfacing — higher means a smoother mesh.
/// `modality` selects the thresholding strategy (HU for CT, Otsu for everything
/// else).
pub(super) fn spawn_iso_build(
    volume: Arc<ImageVolume>,
    generation: u64,
    blur_passes: u32,
    modality: Option<String>,
) -> mpsc::Receiver<IsoBuildResult> {
    let (tx, rx) = mpsc::channel();
    rayon::spawn(move || {
        let strategy = IsoStrategy::from_modality(modality.as_deref());
        let result = build_iso_surfaces(&volume, generation, blur_passes, strategy);
        let _ = tx.send(result);
    });
    rx
}

fn build_iso_surfaces(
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
    for _ in 0..blur_passes {
        data = box_blur_3d(&data, dims);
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
        IsoStrategy::Otsu => {
            // Non-CT (MR, PET, …): MR pixel values aren't calibrated, and
            // cortical bone is a *signal void* in MR — indistinguishable
            // from background air by any single threshold. Various tricks
            // (intensity percentile, morphological erosion, mask-closing)
            // were tried and all produce unreliable inner surfaces because
            // the signal voids inside the skull poke holes through the mask
            // in inconsistent places. For now we render *only* the outer
            // body envelope (translucent skin material) and leave it at that.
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

/// One pass of a 3×3×3 mean box filter over a row-major (x, y, z) volume.
/// Boundary samples clamp to the nearest in-bounds voxel.
fn box_blur_3d(input: &[f32], dims: [usize; 3]) -> Vec<f32> {
    use rayon::prelude::*;
    let [nx, ny, nz] = dims;
    let mut out = vec![0.0f32; nx * ny * nz];
    let at = |i: isize, j: isize, k: isize| -> f32 {
        let ic = i.clamp(0, nx as isize - 1) as usize;
        let jc = j.clamp(0, ny as isize - 1) as usize;
        let kc = k.clamp(0, nz as isize - 1) as usize;
        input[kc * nx * ny + jc * nx + ic]
    };
    out.par_chunks_mut(nx * ny)
        .enumerate()
        .for_each(|(k, slice)| {
            let k_i = k as isize;
            for j in 0..ny {
                let j_i = j as isize;
                for i in 0..nx {
                    let i_i = i as isize;
                    let mut sum = 0.0f32;
                    for dk in -1..=1 {
                        for dj in -1..=1 {
                            for di in -1..=1 {
                                sum += at(i_i + di, j_i + dj, k_i + dk);
                            }
                        }
                    }
                    slice[j * nx + i] = sum * (1.0 / 27.0);
                }
            }
        });
    out
}

/// Compute an Otsu threshold over `data`. Returns the value that maximizes the
/// between-class variance of the bimodal foreground/background histogram —
/// the right cut to separate dark background (air, signal void) from tissue
/// for modalities without a calibrated scale (MR, PET, …).
fn otsu_threshold(data: &[f32]) -> f32 {
    if data.is_empty() {
        return 0.0;
    }

    // Find min/max in a single pass.
    let mut min = f32::INFINITY;
    let mut max = f32::NEG_INFINITY;
    for &v in data {
        if v.is_finite() {
            if v < min {
                min = v;
            }
            if v > max {
                max = v;
            }
        }
    }
    if !min.is_finite() || !max.is_finite() || max <= min {
        return 0.0;
    }

    const BINS: usize = 256;
    let range = max - min;
    let scale = (BINS - 1) as f32 / range;
    let mut hist = [0u64; BINS];
    let mut n: u64 = 0;
    for &v in data {
        if !v.is_finite() {
            continue;
        }
        let b = ((v - min) * scale).round().clamp(0.0, (BINS - 1) as f32) as usize;
        hist[b] += 1;
        n += 1;
    }
    if n == 0 {
        return 0.0;
    }

    // Total intensity (weighted sum of bin indices) and incremental Otsu loop.
    let total_mu: f64 = hist
        .iter()
        .enumerate()
        .map(|(i, &c)| i as f64 * c as f64)
        .sum();
    let n_f = n as f64;

    let mut w_b: f64 = 0.0; // weight of background class
    let mut sum_b: f64 = 0.0; // weighted sum of background class
    let mut best_var: f64 = -1.0;
    let mut best_bin: usize = 0;
    for (i, &c) in hist.iter().enumerate() {
        w_b += c as f64;
        if w_b <= 0.0 || w_b >= n_f {
            continue;
        }
        sum_b += i as f64 * c as f64;
        let w_f = n_f - w_b;
        let mu_b = sum_b / w_b;
        let mu_f = (total_mu - sum_b) / w_f;
        let between = w_b * w_f * (mu_b - mu_f).powi(2);
        if between > best_var {
            best_var = between;
            best_bin = i;
        }
    }
    min + (best_bin as f32 / scale)
}

fn extract_iso_mesh(
    data: &[f32],
    dims: [usize; 3],
    spacing: [f32; 3],
    origin: [f32; 3],
    iop: [f32; 6],
    threshold: f32,
) -> Option<SurfaceMesh> {
    let [nx, ny, nz] = dims;
    if nx < 2 || ny < 2 || nz < 2 {
        return None;
    }

    // Voxel-index → patient-LPS basis (same convention as
    // geometry::voxel_to_patient): iop[0..3] is the direction of increasing
    // column index, iop[3..6] of increasing row index. (col, row, normal) is
    // right-handed by construction, so triangle winding is preserved.
    let col_dir = normalize([iop[0], iop[1], iop[2]]);
    let row_dir = normalize([iop[3], iop[4], iop[5]]);
    let plane_normal = cross(col_dir, row_dir);
    let (col_dir, row_dir, plane_normal) = if dot(plane_normal, plane_normal) < 0.5 {
        ([1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0])
    } else {
        (col_dir, row_dir, plane_normal)
    };

    // Marching tetrahedra: each cube split into 6 tets around the (0,0,0)↔(1,1,1)
    // diagonal. Identical decomposition to structure_mesh::marching_tetrahedra,
    // but operating on threshold-shifted HU samples instead of a precomputed SDF.
    const TETS: [[u8; 4]; 6] = [
        [0, 6, 1, 5],
        [0, 6, 1, 2],
        [0, 6, 2, 3],
        [0, 6, 3, 7],
        [0, 6, 7, 4],
        [0, 6, 4, 5],
    ];
    const CORNERS: [[u8; 3]; 8] = [
        [0, 0, 0],
        [1, 0, 0],
        [1, 1, 0],
        [0, 1, 0],
        [0, 0, 1],
        [1, 0, 1],
        [1, 1, 1],
        [0, 1, 1],
    ];

    use rayon::prelude::*;
    type CellMesh = (Vec<[f32; 3]>, Vec<u32>);
    let per_slab: Vec<CellMesh> = (0..(nz - 1))
        .into_par_iter()
        .map(|k| {
            let mut verts: Vec<[f32; 3]> = Vec::new();
            let mut idx: Vec<u32> = Vec::new();
            for j in 0..(ny - 1) {
                for i in 0..(nx - 1) {
                    let mut corner_pos = [[0.0f32; 3]; 8];
                    let mut corner_val = [0.0f32; 8];
                    for c in 0..8 {
                        let [di, dj, dk] = CORNERS[c];
                        let ii = i + di as usize;
                        let jj = j + dj as usize;
                        let kk = k + dk as usize;
                        let u = ii as f32 * spacing[0];
                        let v = jj as f32 * spacing[1];
                        let w = kk as f32 * spacing[2];
                        corner_pos[c] = [
                            origin[0] + u * col_dir[0] + v * row_dir[0] + w * plane_normal[0],
                            origin[1] + u * col_dir[1] + v * row_dir[1] + w * plane_normal[1],
                            origin[2] + u * col_dir[2] + v * row_dir[2] + w * plane_normal[2],
                        ];
                        // threshold-shifted so the iso-surface is at s = 0.
                        corner_val[c] = data[kk * nx * ny + jj * nx + ii] - threshold;
                    }
                    for tet in &TETS {
                        let p = [
                            corner_pos[tet[0] as usize],
                            corner_pos[tet[1] as usize],
                            corner_pos[tet[2] as usize],
                            corner_pos[tet[3] as usize],
                        ];
                        let s = [
                            corner_val[tet[0] as usize],
                            corner_val[tet[1] as usize],
                            corner_val[tet[2] as usize],
                            corner_val[tet[3] as usize],
                        ];
                        // The bone iso-surface has positive=inside (HU above threshold
                        // is bone), so we invert the sign convention compared to the
                        // structure_mesh marching code (which uses negative=inside).
                        let s = [-s[0], -s[1], -s[2], -s[3]];
                        emit_tet_triangles(&p, &s, &mut verts, &mut idx);
                    }
                }
            }
            (verts, idx)
        })
        .collect();

    let mut vertices: Vec<[f32; 3]> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    for (v, t) in per_slab {
        let base = vertices.len() as u32;
        vertices.extend(v);
        indices.extend(t.into_iter().map(|i| i + base));
    }
    if indices.is_empty() {
        return None;
    }

    // Per-vertex smooth normals via accumulated face normals.
    let mut normals = vec![[0.0f32; 3]; vertices.len()];
    for tri in indices.chunks_exact(3) {
        let a = vertices[tri[0] as usize];
        let b = vertices[tri[1] as usize];
        let c = vertices[tri[2] as usize];
        let e1 = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let e2 = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
        let n = [
            e1[1] * e2[2] - e1[2] * e2[1],
            e1[2] * e2[0] - e1[0] * e2[2],
            e1[0] * e2[1] - e1[1] * e2[0],
        ];
        for &vi in tri.iter() {
            let vi = vi as usize;
            normals[vi][0] += n[0];
            normals[vi][1] += n[1];
            normals[vi][2] += n[2];
        }
    }
    for n in normals.iter_mut() {
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        if len > 1e-6 {
            n[0] /= len;
            n[1] /= len;
            n[2] /= len;
        }
    }

    Some(SurfaceMesh {
        vertices,
        normals,
        indices,
    })
}

fn emit_tet_triangles(
    p: &[[f32; 3]; 4],
    s: &[f32; 4],
    verts: &mut Vec<[f32; 3]>,
    idx: &mut Vec<u32>,
) {
    // Negative = inside (matches structure_mesh convention after sign-flip above).
    let mask: u8 = (if s[0] < 0.0 { 1 } else { 0 })
        | (if s[1] < 0.0 { 2 } else { 0 })
        | (if s[2] < 0.0 { 4 } else { 0 })
        | (if s[3] < 0.0 { 8 } else { 0 });
    if mask == 0 || mask == 0b1111 {
        return;
    }

    let interp = |a: usize, b: usize| -> [f32; 3] {
        let sa = s[a];
        let sb = s[b];
        let denom = sa - sb;
        let t = if denom.abs() > 1e-8 { sa / denom } else { 0.5 };
        let t = t.clamp(0.0, 1.0);
        [
            p[a][0] + t * (p[b][0] - p[a][0]),
            p[a][1] + t * (p[b][1] - p[a][1]),
            p[a][2] + t * (p[b][2] - p[a][2]),
        ]
    };

    let inside_corner = (0..4).find(|&i| s[i] < 0.0).unwrap_or(0);
    let inside_pos = p[inside_corner];

    let push_oriented =
        |a: [f32; 3], b: [f32; 3], c: [f32; 3], v: &mut Vec<[f32; 3]>, i: &mut Vec<u32>| {
            let nx = (b[1] - a[1]) * (c[2] - a[2]) - (b[2] - a[2]) * (c[1] - a[1]);
            let ny = (b[2] - a[2]) * (c[0] - a[0]) - (b[0] - a[0]) * (c[2] - a[2]);
            let nz = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
            let cx = (a[0] + b[0] + c[0]) / 3.0 - inside_pos[0];
            let cy = (a[1] + b[1] + c[1]) / 3.0 - inside_pos[1];
            let cz = (a[2] + b[2] + c[2]) / 3.0 - inside_pos[2];
            let outward = nx * cx + ny * cy + nz * cz;
            let base = v.len() as u32;
            if outward >= 0.0 {
                v.push(a);
                v.push(b);
                v.push(c);
            } else {
                v.push(a);
                v.push(c);
                v.push(b);
            }
            i.push(base);
            i.push(base + 1);
            i.push(base + 2);
        };

    match mask {
        0b0001 => push_oriented(interp(0, 1), interp(0, 2), interp(0, 3), verts, idx),
        0b0010 => push_oriented(interp(1, 0), interp(1, 2), interp(1, 3), verts, idx),
        0b0100 => push_oriented(interp(2, 0), interp(2, 1), interp(2, 3), verts, idx),
        0b1000 => push_oriented(interp(3, 0), interp(3, 1), interp(3, 2), verts, idx),
        0b1110 => push_oriented(interp(0, 1), interp(0, 2), interp(0, 3), verts, idx),
        0b1101 => push_oriented(interp(1, 0), interp(1, 2), interp(1, 3), verts, idx),
        0b1011 => push_oriented(interp(2, 0), interp(2, 1), interp(2, 3), verts, idx),
        0b0111 => push_oriented(interp(3, 0), interp(3, 1), interp(3, 2), verts, idx),
        0b0011 => {
            let q0 = interp(0, 2);
            let q1 = interp(1, 2);
            let q2 = interp(1, 3);
            let q3 = interp(0, 3);
            push_oriented(q0, q1, q2, verts, idx);
            push_oriented(q0, q2, q3, verts, idx);
        }
        0b0101 => {
            let q0 = interp(0, 1);
            let q1 = interp(2, 1);
            let q2 = interp(2, 3);
            let q3 = interp(0, 3);
            push_oriented(q0, q1, q2, verts, idx);
            push_oriented(q0, q2, q3, verts, idx);
        }
        0b1001 => {
            let q0 = interp(0, 1);
            let q1 = interp(0, 2);
            let q2 = interp(3, 2);
            let q3 = interp(3, 1);
            push_oriented(q0, q1, q2, verts, idx);
            push_oriented(q0, q2, q3, verts, idx);
        }
        0b0110 => {
            let q0 = interp(1, 0);
            let q1 = interp(2, 0);
            let q2 = interp(2, 3);
            let q3 = interp(1, 3);
            push_oriented(q0, q1, q2, verts, idx);
            push_oriented(q0, q2, q3, verts, idx);
        }
        0b1010 => {
            let q0 = interp(1, 0);
            let q1 = interp(1, 2);
            let q2 = interp(3, 2);
            let q3 = interp(3, 0);
            push_oriented(q0, q1, q2, verts, idx);
            push_oriented(q0, q2, q3, verts, idx);
        }
        0b1100 => {
            let q0 = interp(2, 0);
            let q1 = interp(2, 1);
            let q2 = interp(3, 1);
            let q3 = interp(3, 0);
            push_oriented(q0, q1, q2, verts, idx);
            push_oriented(q0, q2, q3, verts, idx);
        }
        _ => {}
    }
}

// ── GPU resources / paint callback ───────────────────────────────────────────

#[repr(C)]
#[derive(Copy, Clone, bytemuck::Pod, bytemuck::Zeroable)]
struct Vertex {
    position: [f32; 3],
    _pad0: f32,
    normal: [f32; 3],
    _pad1: f32,
}

#[repr(C)]
#[derive(Copy, Clone, bytemuck::Pod, bytemuck::Zeroable)]
struct CameraUniform {
    view_proj: [[f32; 4]; 4],
    camera_pos: [f32; 4],
    light_dir: [f32; 4],
}

#[repr(C)]
#[derive(Copy, Clone, bytemuck::Pod, bytemuck::Zeroable)]
struct MaterialUniform {
    /// base_color.rgb, base_color.a = alpha for blending.
    base_color: [f32; 4],
    /// .x = ambient, .y = diffuse, .z = specular (currently unused), .w = unused.
    params: [f32; 4],
}

/// Persistent GPU state, stashed in egui_wgpu callback resources so it survives
/// across frames. Created once via `ensure_renderer`.
pub(super) struct GpuRenderer {
    pipeline_opaque: wgpu::RenderPipeline,
    pipeline_blend: wgpu::RenderPipeline,
    camera_buf: wgpu::Buffer,
    camera_bg: wgpu::BindGroup,
    material_bg_layout: wgpu::BindGroupLayout,

    // Per-mesh GPU state, indexed by generation; rebuilt when gen changes.
    cached: Option<GpuMeshes>,
    /// Generation that `cached` was built for; mismatches force re-upload.
    cached_generation: u64,

    // Offscreen targets for depth-tested rendering.
    offscreen: Option<OffscreenTargets>,
    /// Last requested offscreen size (logical pixels).
    last_size: (u32, u32),

    // Blit (sample offscreen into egui's render pass).
    blit_pipeline: wgpu::RenderPipeline,
    blit_sampler: wgpu::Sampler,
    blit_bg_layout: wgpu::BindGroupLayout,
    blit_bg: Option<wgpu::BindGroup>,
}

struct OffscreenTargets {
    /// Color texture is referenced via `color_view` for the render pass and
    /// via the blit bind group for sampling; the handle is retained so the GPU
    /// resource lives for the lifetime of the views that point at it.
    #[allow(dead_code)]
    color_tex: wgpu::Texture,
    color_view: wgpu::TextureView,
    depth_view: wgpu::TextureView,
}

struct GpuMeshes {
    skin: Option<GpuMesh>,
    bone: Option<GpuMesh>,
    structures: Vec<StructureGpuMesh>,
}

struct GpuMesh {
    vbuf: wgpu::Buffer,
    ibuf: wgpu::Buffer,
    nidx: u32,
    material_bg: wgpu::BindGroup,
}

struct StructureGpuMesh {
    mesh: GpuMesh,
}

const OFFSCREEN_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;
const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

pub(super) fn ensure_renderer(render_state: &egui_wgpu::RenderState) {
    let mut writer = render_state.renderer.write();
    if writer.callback_resources.get::<GpuRenderer>().is_some() {
        return;
    }
    let device = &render_state.device;
    let target_format = render_state.target_format;

    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("three_d.mesh.wgsl"),
        source: wgpu::ShaderSource::Wgsl(MESH_WGSL.into()),
    });
    let blit_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("three_d.blit.wgsl"),
        source: wgpu::ShaderSource::Wgsl(BLIT_WGSL.into()),
    });

    let camera_bg_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("three_d.camera.layout"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }],
    });
    let material_bg_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("three_d.material.layout"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }],
    });
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("three_d.pipeline_layout"),
        bind_group_layouts: &[Some(&camera_bg_layout), Some(&material_bg_layout)],
        immediate_size: 0,
    });

    let vertex_layout = wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<Vertex>() as u64,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &[
            wgpu::VertexAttribute {
                shader_location: 0,
                offset: 0,
                format: wgpu::VertexFormat::Float32x3,
            },
            wgpu::VertexAttribute {
                shader_location: 1,
                offset: 16,
                format: wgpu::VertexFormat::Float32x3,
            },
        ],
    };

    let pipeline_opaque = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("three_d.opaque"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            buffers: std::slice::from_ref(&vertex_layout),
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            targets: &[Some(wgpu::ColorTargetState {
                format: OFFSCREEN_FORMAT,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: Default::default(),
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            cull_mode: None,
            ..Default::default()
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: DEPTH_FORMAT,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::Less),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    });

    let pipeline_blend = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("three_d.blend"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            buffers: &[vertex_layout],
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            targets: &[Some(wgpu::ColorTargetState {
                format: OFFSCREEN_FORMAT,
                blend: Some(wgpu::BlendState {
                    color: wgpu::BlendComponent {
                        src_factor: wgpu::BlendFactor::SrcAlpha,
                        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                        operation: wgpu::BlendOperation::Add,
                    },
                    alpha: wgpu::BlendComponent::OVER,
                }),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: Default::default(),
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            cull_mode: None,
            ..Default::default()
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: DEPTH_FORMAT,
            // Test against depth so bone occludes back-facing skin, but do not
            // write — keeps order-independence within the transparent pass.
            depth_write_enabled: Some(false),
            depth_compare: Some(wgpu::CompareFunction::Less),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    });

    let camera_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("three_d.camera_buf"),
        size: std::mem::size_of::<CameraUniform>() as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let camera_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("three_d.camera_bg"),
        layout: &camera_bg_layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: camera_buf.as_entire_binding(),
        }],
    });

    // Blit pipeline: samples the offscreen color into egui's render pass.
    let blit_bg_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("three_d.blit.layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    });
    let blit_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("three_d.blit.pipeline_layout"),
        bind_group_layouts: &[Some(&blit_bg_layout)],
        immediate_size: 0,
    });
    let blit_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("three_d.blit.pipeline"),
        layout: Some(&blit_layout),
        vertex: wgpu::VertexState {
            module: &blit_shader,
            entry_point: Some("vs_main"),
            buffers: &[],
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &blit_shader,
            entry_point: Some("fs_main"),
            targets: &[Some(wgpu::ColorTargetState {
                format: target_format,
                blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: Default::default(),
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleStrip,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    });
    let blit_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("three_d.blit.sampler"),
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        ..Default::default()
    });

    let renderer = GpuRenderer {
        pipeline_opaque,
        pipeline_blend,
        camera_buf,
        camera_bg,
        material_bg_layout,
        cached: None,
        cached_generation: u64::MAX,
        offscreen: None,
        last_size: (0, 0),
        blit_pipeline,
        blit_sampler,
        blit_bg_layout,
        blit_bg: None,
    };
    writer.callback_resources.insert(renderer);
}

fn build_gpu_mesh(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    mesh: &SurfaceMesh,
    material: MaterialUniform,
    label: &str,
) -> Option<GpuMesh> {
    if mesh.indices.is_empty() {
        return None;
    }
    let verts: Vec<Vertex> = mesh
        .vertices
        .iter()
        .zip(mesh.normals.iter())
        .map(|(p, n)| Vertex {
            position: *p,
            _pad0: 0.0,
            normal: *n,
            _pad1: 0.0,
        })
        .collect();
    let vbuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some(&format!("three_d.{label}.vbuf")),
        contents: bytemuck::cast_slice(&verts),
        usage: wgpu::BufferUsages::VERTEX,
    });
    let ibuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some(&format!("three_d.{label}.ibuf")),
        contents: bytemuck::cast_slice(&mesh.indices),
        usage: wgpu::BufferUsages::INDEX,
    });
    let mat_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some(&format!("three_d.{label}.mat")),
        contents: bytemuck::bytes_of(&material),
        usage: wgpu::BufferUsages::UNIFORM,
    });
    let material_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some(&format!("three_d.{label}.material_bg")),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: mat_buf.as_entire_binding(),
        }],
    });
    Some(GpuMesh {
        vbuf,
        ibuf,
        nidx: mesh.indices.len() as u32,
        material_bg,
    })
}

fn log_mesh_aabb(label: &str, verts: Option<&[[f32; 3]]>) {
    let Some(v) = verts else {
        return;
    };
    if v.is_empty() {
        info!("[3D] aabb {label}: <empty>");
        return;
    }
    let mut mn = [f32::INFINITY; 3];
    let mut mx = [f32::NEG_INFINITY; 3];
    for p in v {
        for ax in 0..3 {
            if p[ax] < mn[ax] {
                mn[ax] = p[ax];
            }
            if p[ax] > mx[ax] {
                mx[ax] = p[ax];
            }
        }
    }
    info!(
        "[3D] aabb {label}: x=[{:.1},{:.1}] y=[{:.1},{:.1}] z=[{:.1},{:.1}] n_verts={}",
        mn[0],
        mx[0],
        mn[1],
        mx[1],
        mn[2],
        mx[2],
        v.len()
    );
}

// ── Paint callback ──────────────────────────────────────────────────────────

pub(super) struct ThreeDPaintCallback {
    pub(super) view_proj: [[f32; 4]; 4],
    pub(super) camera_pos: [f32; 3],
    pub(super) light_dir: [f32; 3],
    pub(super) generation: u64,
    pub(super) viewport_size: (u32, u32),
    /// Snapshot of the CPU meshes — moved into the callback for upload when
    /// the GPU cache is out of date. `None` means "use whatever is cached".
    pub(super) upload: Option<MeshUpload>,
}

pub(super) struct MeshUpload {
    pub(super) skin: Option<SurfaceMesh>,
    pub(super) bone: Option<SurfaceMesh>,
    pub(super) structures: Vec<(SurfaceMesh, Color32)>,
}

impl CallbackTrait for ThreeDPaintCallback {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _screen_descriptor: &egui_wgpu::ScreenDescriptor,
        encoder: &mut wgpu::CommandEncoder,
        callback_resources: &mut egui_wgpu::CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        let Some(renderer) = callback_resources.get_mut::<GpuRenderer>() else {
            return Vec::new();
        };

        // Upload fresh meshes if the generation moved on.
        if let Some(upload) = &self.upload
            && renderer.cached_generation != self.generation
        {
            info!(
                "[3D] gpu upload gen {} -> {}: skin_v={} bone_v={} structures={}",
                renderer.cached_generation,
                self.generation,
                upload.skin.as_ref().map(|m| m.vertices.len()).unwrap_or(0),
                upload.bone.as_ref().map(|m| m.vertices.len()).unwrap_or(0),
                upload.structures.len(),
            );
            log_mesh_aabb("skin", upload.skin.as_ref().map(|m| m.vertices.as_slice()));
            log_mesh_aabb("bone", upload.bone.as_ref().map(|m| m.vertices.as_slice()));
            for (i, (m, _)) in upload.structures.iter().enumerate() {
                log_mesh_aabb(&format!("struct[{i}]"), Some(m.vertices.as_slice()));
            }
            let skin = upload.skin.as_ref().and_then(|m| {
                build_gpu_mesh(
                    device,
                    &renderer.material_bg_layout,
                    m,
                    MaterialUniform {
                        base_color: [0.95, 0.78, 0.66, 0.28],
                        params: [0.18, 0.9, 0.0, 0.0],
                    },
                    "skin",
                )
            });
            let bone = upload.bone.as_ref().and_then(|m| {
                build_gpu_mesh(
                    device,
                    &renderer.material_bg_layout,
                    m,
                    MaterialUniform {
                        base_color: [0.94, 0.92, 0.85, 1.0],
                        params: [0.22, 0.9, 0.0, 0.0],
                    },
                    "bone",
                )
            });
            let mut structures = Vec::with_capacity(upload.structures.len());
            for (i, (mesh, color)) in upload.structures.iter().enumerate() {
                let r = color.r() as f32 / 255.0;
                let g = color.g() as f32 / 255.0;
                let b = color.b() as f32 / 255.0;
                let material = MaterialUniform {
                    base_color: [r, g, b, 0.55],
                    params: [0.25, 0.85, 0.0, 0.0],
                };
                if let Some(gpu) = build_gpu_mesh(
                    device,
                    &renderer.material_bg_layout,
                    mesh,
                    material,
                    &format!("structure_{i}"),
                ) {
                    structures.push(StructureGpuMesh { mesh: gpu });
                }
            }
            renderer.cached = Some(GpuMeshes {
                skin,
                bone,
                structures,
            });
            renderer.cached_generation = self.generation;
        }

        // (Re)allocate offscreen targets to match the viewport.
        // Access the egui_wgpu renderer to register/free our color view as a
        // texture. We need the renderer reference outside of callback_resources;
        // unfortunately it isn't passed in here. As a workaround we re-create the
        // offscreen targets via the device and store the views — we don't expose
        // them as egui textures, since we composite via the blit pipeline in
        // `paint()` below.
        let size = self.viewport_size;
        if renderer.offscreen.is_none() || renderer.last_size != size {
            renderer.last_size = (size.0.max(1), size.1.max(1));
            let color_tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("three_d.offscreen.color"),
                size: wgpu::Extent3d {
                    width: renderer.last_size.0,
                    height: renderer.last_size.1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: OFFSCREEN_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let color_view = color_tex.create_view(&wgpu::TextureViewDescriptor::default());
            let depth_tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("three_d.offscreen.depth"),
                size: wgpu::Extent3d {
                    width: renderer.last_size.0,
                    height: renderer.last_size.1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: DEPTH_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
            let depth_view = depth_tex.create_view(&wgpu::TextureViewDescriptor::default());

            renderer.blit_bg = Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("three_d.blit.bg"),
                layout: &renderer.blit_bg_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&color_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&renderer.blit_sampler),
                    },
                ],
            }));

            renderer.offscreen = Some(OffscreenTargets {
                color_tex,
                color_view,
                depth_view,
            });
        }

        // Update camera uniform.
        let camera = CameraUniform {
            view_proj: self.view_proj,
            camera_pos: [
                self.camera_pos[0],
                self.camera_pos[1],
                self.camera_pos[2],
                1.0,
            ],
            light_dir: [self.light_dir[0], self.light_dir[1], self.light_dir[2], 0.0],
        };
        queue.write_buffer(&renderer.camera_buf, 0, bytemuck::bytes_of(&camera));

        // Render to offscreen. Black background matches the BEV / MPR slice
        // panels.
        let have_meshes = renderer.cached.is_some();
        if let (Some(off), Some(meshes)) = (renderer.offscreen.as_ref(), renderer.cached.as_ref()) {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("three_d.offscreen.pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &off.color_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &off.depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });

            pass.set_bind_group(0, &renderer.camera_bg, &[]);

            // Opaque pass: bone first.
            pass.set_pipeline(&renderer.pipeline_opaque);
            if let Some(b) = meshes.bone.as_ref() {
                pass.set_bind_group(1, &b.material_bg, &[]);
                pass.set_vertex_buffer(0, b.vbuf.slice(..));
                pass.set_index_buffer(b.ibuf.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..b.nidx, 0, 0..1);
            }
            // RT structures: render in opaque pass with alpha blend disabled would
            // require their own pipeline. Treat them as translucent so the user
            // can see internal structures through skin/bone.
            pass.set_pipeline(&renderer.pipeline_blend);
            for s in &meshes.structures {
                pass.set_bind_group(1, &s.mesh.material_bg, &[]);
                pass.set_vertex_buffer(0, s.mesh.vbuf.slice(..));
                pass.set_index_buffer(s.mesh.ibuf.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..s.mesh.nidx, 0, 0..1);
            }
            // Skin last, blended on top of everything.
            if let Some(s) = meshes.skin.as_ref() {
                pass.set_bind_group(1, &s.material_bg, &[]);
                pass.set_vertex_buffer(0, s.vbuf.slice(..));
                pass.set_index_buffer(s.ibuf.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..s.nidx, 0, 0..1);
            }
            let bone_n = meshes.bone.as_ref().map(|b| b.nidx).unwrap_or(0);
            let skin_n = meshes.skin.as_ref().map(|s| s.nidx).unwrap_or(0);
            debug!(
                "[3D] offscreen pass drew bone={} skin={} structures={} viewport={}x{} cam=({:.1},{:.1},{:.1})",
                bone_n,
                skin_n,
                meshes.structures.len(),
                self.viewport_size.0,
                self.viewport_size.1,
                self.camera_pos[0],
                self.camera_pos[1],
                self.camera_pos[2],
            );
        } else if !have_meshes {
            debug!("[3D] prepare: no cached meshes yet (offscreen render skipped)");
        }
        Vec::new()
    }

    fn paint(
        &self,
        info: egui::PaintCallbackInfo,
        render_pass: &mut wgpu::RenderPass<'static>,
        callback_resources: &egui_wgpu::CallbackResources,
    ) {
        let Some(renderer) = callback_resources.get::<GpuRenderer>() else {
            debug!("[3D] paint: GpuRenderer missing from callback_resources");
            return;
        };
        let Some(blit_bg) = renderer.blit_bg.as_ref() else {
            debug!("[3D] paint: blit_bg missing (no offscreen target yet)");
            return;
        };
        // Explicitly set the viewport to the egui-requested pixel rect so the
        // NDC [-1,1] fullscreen quad maps to exactly our pane area, regardless
        // of how egui-wgpu has set up the surrounding render pass.
        let v = info.viewport_in_pixels();
        render_pass.set_viewport(
            v.left_px as f32,
            v.top_px as f32,
            v.width_px as f32,
            v.height_px as f32,
            0.0,
            1.0,
        );
        render_pass.set_pipeline(&renderer.blit_pipeline);
        render_pass.set_bind_group(0, blit_bg, &[]);
        render_pass.draw(0..4, 0..1);
    }
}

// ── WGSL shaders ────────────────────────────────────────────────────────────

const MESH_WGSL: &str = r#"
struct Camera {
    view_proj: mat4x4<f32>,
    camera_pos: vec4<f32>,
    light_dir: vec4<f32>,
};

struct Material {
    base_color: vec4<f32>,
    params: vec4<f32>,
};

@group(0) @binding(0) var<uniform> camera: Camera;
@group(1) @binding(0) var<uniform> material: Material;

struct VsIn {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
};
struct VsOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world_pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
};

@vertex
fn vs_main(in: VsIn) -> VsOut {
    var out: VsOut;
    out.clip = camera.view_proj * vec4<f32>(in.position, 1.0);
    out.world_pos = in.position;
    out.normal = in.normal;
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let n = normalize(in.normal);
    let l = normalize(-camera.light_dir.xyz);
    // Two-sided lighting so back-facing transparent skin still lights up.
    let ndotl = max(abs(dot(n, l)), 0.0);
    let ambient = material.params.x;
    let diffuse_k = material.params.y;
    let lit = ambient + diffuse_k * ndotl;
    let color = material.base_color.rgb * lit;
    return vec4<f32>(color, material.base_color.a);
}
"#;

const BLIT_WGSL: &str = r#"
@group(0) @binding(0) var t_color: texture_2d<f32>;
@group(0) @binding(1) var s_color: sampler;

struct VsOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vi: u32) -> VsOut {
    // Triangle-strip fullscreen quad.
    var positions = array<vec2<f32>, 4>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 1.0, -1.0),
        vec2<f32>(-1.0,  1.0),
        vec2<f32>( 1.0,  1.0),
    );
    var uvs = array<vec2<f32>, 4>(
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
    );
    var out: VsOut;
    out.clip = vec4<f32>(positions[vi], 0.0, 1.0);
    out.uv = uvs[vi];
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    return textureSample(t_color, s_color, in.uv);
}
"#;

// ── Camera math ──────────────────────────────────────────────────────────────

/// Build a column-major view-projection matrix from orbit angles.
pub(super) fn build_view_proj(
    target: [f32; 3],
    azimuth_deg: f32,
    elevation_deg: f32,
    radius: f32,
    aspect: f32,
) -> ([[f32; 4]; 4], [f32; 3]) {
    let az = azimuth_deg.to_radians();
    let el = elevation_deg.to_radians().clamp(-1.5, 1.5);
    let cam = [
        target[0] + radius * el.cos() * az.sin(),
        target[1] + radius * el.cos() * az.cos(),
        target[2] + radius * el.sin(),
    ];
    let up = [0.0, 0.0, 1.0]; // patient superior is +z in patient LPS.
    let view = look_at_rh(cam, target, up);
    let near = (radius * 0.02).max(1.0);
    let far = (radius * 4.0).max(near + 1.0);
    let fov_y = 35.0_f32.to_radians();
    let proj = perspective_rh(fov_y, aspect.max(0.001), near, far);
    let view_proj = mat_mul(proj, view);
    (view_proj, cam)
}

fn look_at_rh(eye: [f32; 3], target: [f32; 3], up: [f32; 3]) -> [[f32; 4]; 4] {
    let f = normalize([target[0] - eye[0], target[1] - eye[1], target[2] - eye[2]]);
    let s = normalize(cross(f, up));
    let u = cross(s, f);
    [
        [s[0], u[0], -f[0], 0.0],
        [s[1], u[1], -f[1], 0.0],
        [s[2], u[2], -f[2], 0.0],
        [-dot(s, eye), -dot(u, eye), dot(f, eye), 1.0],
    ]
}

fn perspective_rh(fov_y: f32, aspect: f32, near: f32, far: f32) -> [[f32; 4]; 4] {
    let f = 1.0 / (fov_y * 0.5).tan();
    let nf = 1.0 / (near - far);
    [
        [f / aspect, 0.0, 0.0, 0.0],
        [0.0, f, 0.0, 0.0],
        [0.0, 0.0, far * nf, -1.0],
        [0.0, 0.0, far * near * nf, 0.0],
    ]
}

fn mat_mul(a: [[f32; 4]; 4], b: [[f32; 4]; 4]) -> [[f32; 4]; 4] {
    let mut r = [[0.0f32; 4]; 4];
    for i in 0..4 {
        for j in 0..4 {
            let mut s = 0.0;
            for k in 0..4 {
                s += a[k][j] * b[i][k];
            }
            r[i][j] = s;
        }
    }
    r
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn normalize(v: [f32; 3]) -> [f32; 3] {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt().max(1e-8);
    [v[0] / len, v[1] / len, v[2] / len]
}

/// Convert a `StructureMesh` to a `SurfaceMesh` while translating every vertex
/// by `offset`. RT structure contours are stored relative to the CT origin, so
/// the renderer (which lives in absolute patient LPS) needs `offset = vol.origin`.
pub(super) fn structure_to_surface_with_offset(
    mesh: &StructureMesh,
    offset: [f32; 3],
) -> SurfaceMesh {
    let mut normals = vec![[0.0f32; 3]; mesh.vertices.len()];
    for tri in &mesh.triangles {
        let a = mesh.vertices[tri[0] as usize];
        let b = mesh.vertices[tri[1] as usize];
        let c = mesh.vertices[tri[2] as usize];
        let e1 = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let e2 = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
        let n = [
            e1[1] * e2[2] - e1[2] * e2[1],
            e1[2] * e2[0] - e1[0] * e2[2],
            e1[0] * e2[1] - e1[1] * e2[0],
        ];
        for &vi in tri.iter() {
            let vi = vi as usize;
            normals[vi][0] += n[0];
            normals[vi][1] += n[1];
            normals[vi][2] += n[2];
        }
    }
    for n in normals.iter_mut() {
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        if len > 1e-6 {
            n[0] /= len;
            n[1] /= len;
            n[2] /= len;
        }
    }
    let vertices: Vec<[f32; 3]> = mesh
        .vertices
        .iter()
        .map(|p| [p[0] + offset[0], p[1] + offset[1], p[2] + offset[2]])
        .collect();
    let indices: Vec<u32> = mesh
        .triangles
        .iter()
        .flat_map(|t| [t[0], t[1], t[2]])
        .collect();
    SurfaceMesh {
        vertices,
        normals,
        indices,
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
                    let d2 = (x as f32 - c).powi(2)
                        + (y as f32 - c).powi(2)
                        + (z as f32 - c).powi(2);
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
