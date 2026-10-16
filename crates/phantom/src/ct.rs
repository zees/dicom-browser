//! CT renderer: anatomy → Hounsfield units (plan-58 §5).
//!
//! ```text
//! anatomy + grid ─► voxelise (bricks, adaptive supersampling) ─► labels
//!                      └─► mean HU of the samples (partial volume)
//!                            ─► PSF blur ─► correlated noise ─► i16
//! ```

use std::ops::ControlFlow;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use glam::Vec3;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::grid::Grid;
use crate::model::Phantom;
use crate::noise::{NoiseKind, NoiseSpec};
use crate::rng::{gaussian_from_key, hash3, mix32, mix64};
use crate::tissue::Tissue;
use crate::tree::{StructureId, StructureInfo, StructureTree};
use crate::volume::Volume;

/// Edge length of a voxelisation brick, in voxels.
const BRICK: usize = 8;

/// Lowest and highest value a CT image holds.
pub const HU_MIN: i16 = -1024;
pub const HU_MAX: i16 = 3071;

/// Progress callback: called with the fraction done (0–1), from worker
/// threads. Returning `Break` cancels the render.
pub type Progress<'a> = &'a (dyn Fn(f32) -> ControlFlow<()> + Sync);

/// Reconstruction kernel, modelled as a Gaussian point spread function.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kernel {
    Soft,
    #[default]
    Standard,
    Bone,
    /// No point spread at all: edges as sharp as the partial volume leaves
    /// them (the geometric phantom's default, plan-61 §4.4).
    None,
}

impl Kernel {
    pub const ALL: [Kernel; 4] = [Kernel::Soft, Kernel::Standard, Kernel::Bone, Kernel::None];

    /// PSF standard deviation in mm.
    pub fn sigma_mm(self) -> f64 {
        match self {
            Kernel::Soft => 0.7,
            Kernel::Standard => 0.5,
            Kernel::Bone => 0.3,
            Kernel::None => 0.0,
        }
    }

    /// Generic kernel name, as written to ConvolutionKernel.
    pub fn name(self) -> &'static str {
        match self {
            Kernel::Soft => "SOFT",
            Kernel::Standard => "STANDARD",
            Kernel::Bone => "BONE",
            Kernel::None => "NONE",
        }
    }
}

/// How a voxel a boundary passes through is sampled for its partial volume.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Supersample {
    /// 2 × 2 in-plane and as many through the slab as keep the samples about
    /// as dense, stratified with a small jitter (plan-58 §13).
    #[default]
    Auto,
    /// `n³` on a regular lattice, without jitter: virtual-ct's sampling, so
    /// partial-volume values agree with it (plan-61 §4.4).
    Regular(u8),
}

impl Supersample {
    pub fn is_auto(&self) -> bool {
        *self == Supersample::Auto
    }
}

/// The CT value of one tissue.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct TissueHu {
    pub mean: f32,
    /// Texture amplitude in HU (0 = flat).
    pub texture: f32,
    pub texture_kind: NoiseKind,
    /// Texture frequency in cycles per mm.
    pub texture_frequency: f32,
}

impl TissueHu {
    const fn flat(mean: f32) -> Self {
        Self {
            mean,
            texture: 0.0,
            texture_kind: NoiseKind::Fbm,
            texture_frequency: 0.0,
        }
    }

    const fn textured(mean: f32, texture: f32, kind: NoiseKind, frequency: f32) -> Self {
        Self {
            mean,
            texture,
            texture_kind: kind,
            texture_frequency: frequency,
        }
    }
}

/// HU per tissue, indexed by [`Tissue::index`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TissueTable {
    #[serde(deserialize_with = "entries_or_defaults")]
    pub entries: [TissueHu; Tissue::COUNT],
}

/// A table saved before a tissue was added is shorter: its entries keep
/// their positions (new tissues go at the end) and the rest take their
/// defaults.
fn entries_or_defaults<'de, D>(d: D) -> Result<[TissueHu; Tissue::COUNT], D::Error>
where
    D: serde::Deserializer<'de>,
{
    let saved = Vec::<TissueHu>::deserialize(d)?;
    let mut entries = TissueTable::default().entries;
    for (e, s) in entries.iter_mut().zip(saved) {
        *e = s;
    }
    Ok(entries)
}

impl TissueTable {
    pub fn get(&self, t: Tissue) -> &TissueHu {
        &self.entries[t.index()]
    }

    pub fn set(&mut self, t: Tissue, hu: TissueHu) {
        self.entries[t.index()] = hu;
    }
}

impl Default for TissueTable {
    fn default() -> Self {
        use NoiseKind::{Fbm, Ridged};
        let entries = Tissue::ALL.map(|t| match t {
            Tissue::Air => TissueHu::flat(-1000.0),
            Tissue::Fat => TissueHu::flat(-100.0),
            Tissue::Csf => TissueHu::flat(8.0),
            Tissue::WhiteMatter => TissueHu::textured(28.0, 2.0, Fbm, 0.08),
            Tissue::GrayMatter => TissueHu::textured(38.0, 2.0, Fbm, 0.08),
            Tissue::DeepGrayMatter => TissueHu::flat(36.0),
            Tissue::Blood => TissueHu::flat(45.0),
            Tissue::Muscle => TissueHu::textured(50.0, 3.0, Fbm, 0.1),
            Tissue::Skin => TissueHu::flat(40.0),
            Tissue::Fibrous => TissueHu::flat(50.0),
            Tissue::Vitreous => TissueHu::flat(10.0),
            Tissue::Lens => TissueHu::flat(120.0),
            Tissue::Cartilage => TissueHu::flat(120.0),
            Tissue::Disc => TissueHu::flat(80.0),
            Tissue::CancellousBone => TissueHu::textured(450.0, 150.0, Ridged, 0.35),
            Tissue::CorticalBone => TissueHu::textured(1500.0, 150.0, Fbm, 0.05),
            Tissue::Enamel => TissueHu::flat(2500.0),
            Tissue::SoftTissue => TissueHu::flat(45.0),
            Tissue::FattyGland => TissueHu::flat(15.0),
            Tissue::Thyroid => TissueHu::flat(100.0),
            Tissue::Tumor => TissueHu::textured(40.0, 3.0, Fbm, 0.15),
            Tissue::Necrosis => TissueHu::flat(15.0),
            Tissue::Hemorrhage => TissueHu::textured(65.0, 4.0, Fbm, 0.15),
            Tissue::Edema => TissueHu::flat(18.0),
        });
        Self { entries }
    }
}

/// How the CT is rendered.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CtParams {
    pub kernel: Kernel,
    /// Standard deviation of the image noise in HU; 0 switches it off.
    pub noise_sigma_hu: f32,
    pub tissues: TissueTable,
    /// Not written while `Auto`, so a recipe saved before it existed keeps
    /// its JSON and fingerprint.
    #[serde(skip_serializing_if = "Supersample::is_auto")]
    pub supersample: Supersample,
}

impl Default for CtParams {
    fn default() -> Self {
        Self {
            kernel: Kernel::Standard,
            noise_sigma_hu: 4.0,
            tissues: TissueTable::default(),
            supersample: Supersample::Auto,
        }
    }
}

/// A rendered CT: HU (rescale slope 1, intercept 0), labels, and what each
/// label means.
pub struct CtOutput {
    pub hu: Volume<i16>,
    /// The structure at each voxel centre; 0 = outside the body.
    pub labels: Volume<u16>,
    pub structures: Vec<StructureInfo>,
}

#[derive(Debug, thiserror::Error)]
pub enum RenderError {
    #[error("rendering was cancelled")]
    Cancelled,
    #[error("invalid grid: {0}")]
    InvalidGrid(String),
}

pub struct CtRenderer {
    params: CtParams,
}

impl CtRenderer {
    pub fn new(params: CtParams) -> Self {
        Self { params }
    }

    pub fn params(&self) -> &CtParams {
        &self.params
    }

    /// Render `phantom` onto `grid`. Any grid works, oblique and anisotropic
    /// ones included. The result for a given phantom, grid and parameters is
    /// byte-identical on one platform and toolchain (plan-58 §8).
    pub fn render(
        &self,
        phantom: &Phantom,
        grid: &Grid,
        progress: Option<Progress>,
    ) -> Result<CtOutput, RenderError> {
        grid.validate().map_err(RenderError::InvalidGrid)?;
        let reporter = Reporter {
            callback: progress,
            cancelled: AtomicBool::new(false),
        };

        let sampler = Sampler::new(phantom, grid, &self.params, true);
        let (mut hu, labels) = sampler.voxelize(&reporter, 0.0..0.85)?;

        let sigma = self.params.kernel.sigma_mm();
        let psf_vox = grid.spacing.map(|s| (sigma / s) as f32);
        for (axis, s) in psf_vox.iter().enumerate() {
            if *s >= 0.3 {
                convolve(&mut hu, grid, axis, &gaussian_kernel(*s));
            }
        }
        reporter.report(0.9);
        reporter.check()?;

        if self.params.noise_sigma_hu > 0.0 {
            let key = mix64(phantom.seed() ^ grid.content_hash());
            add_noise(&mut hu, grid, self.params.noise_sigma_hu, psf_vox, key);
        }
        reporter.report(0.98);
        reporter.check()?;

        let hu = hu
            .into_par_iter()
            .map(|v| v.round().clamp(HU_MIN as f32, HU_MAX as f32) as i16)
            .collect();
        reporter.report(1.0);
        Ok(CtOutput {
            hu: Volume {
                grid: grid.clone(),
                data: hu,
            },
            labels: Volume {
                grid: grid.clone(),
                data: labels,
            },
            structures: phantom.structures().to_vec(),
        })
    }
}

/// The labels of `phantom` on `grid` without the CT: a voxel's label is the
/// structure at its centre, so this skips the supersampling, PSF and noise
/// of [`CtRenderer::render`] and gives the same labels as it (plan-58 §7.4:
/// the internal labels HDSS contours are traced from).
pub fn render_labels(
    phantom: &Phantom,
    grid: &Grid,
    progress: Option<Progress>,
) -> Result<Volume<u16>, RenderError> {
    grid.validate().map_err(RenderError::InvalidGrid)?;
    let reporter = Reporter {
        callback: progress,
        cancelled: AtomicBool::new(false),
    };
    let sampler = Sampler::new(phantom, grid, &CtParams::default(), false);
    let (_, labels) = sampler.voxelize(&reporter, 0.0..1.0)?;
    reporter.report(1.0);
    Ok(Volume {
        grid: grid.clone(),
        data: labels,
    })
}

struct Reporter<'a> {
    callback: Option<Progress<'a>>,
    cancelled: AtomicBool,
}

impl Reporter<'_> {
    fn report(&self, fraction: f32) {
        if let Some(cb) = self.callback
            && cb(fraction).is_break()
        {
            self.cancelled.store(true, Ordering::Relaxed);
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    fn check(&self) -> Result<(), RenderError> {
        if self.is_cancelled() {
            Err(RenderError::Cancelled)
        } else {
            Ok(())
        }
    }
}

/// Everything the voxeliser needs per sample, precomputed.
struct Sampler<'a> {
    tree: &'a StructureTree,
    grid: &'a Grid,
    origin: Vec3,
    axes: [Vec3; 3],
    /// Voxel extent along each axis in mm (slab thickness along `k`).
    extent: Vec3,
    /// Radius of the ball around a voxel centre that holds all its samples.
    voxel_radius: f32,
    /// Supersamples along each axis for a voxel a boundary passes through.
    sub: [usize; 3],
    /// Tissue of each label (index 0 = outside).
    tissue_of: Vec<Tissue>,
    /// Fixed CT value of each label, where it has one (plan-61 §4.4).
    fixed_hu: Vec<Option<f32>>,
    hu: [TissueHu; Tissue::COUNT],
    texture: [Option<NoiseSpec>; Tissue::COUNT],
    jitter_seed: u32,
    /// Stratified samples are jittered; a regular lattice is not.
    jittered: bool,
    /// Compute HU; off for a label-only pass, which leaves HU at 0.
    with_hu: bool,
}

impl<'a> Sampler<'a> {
    fn new(phantom: &'a Phantom, grid: &'a Grid, params: &CtParams, with_hu: bool) -> Self {
        let tree = phantom.tree();
        let table = &params.tissues;
        let seed = phantom.seed();
        let seed32 = mix32(seed as u32 ^ (seed >> 32) as u32);
        let mut tissue_of = vec![Tissue::Air];
        tissue_of.extend(tree.structures().iter().map(|s| s.tissue));
        let mut fixed_hu = vec![phantom.background_hu()];
        fixed_hu.extend(tree.structures().iter().map(|s| s.hu));
        let texture = Tissue::ALL.map(|t| {
            let h = table.get(t);
            (h.texture > 0.0).then(|| NoiseSpec {
                kind: h.texture_kind,
                ..NoiseSpec::fbm(
                    mix32(seed32 ^ (0x100 + t.index() as u32)),
                    h.texture_frequency,
                    3,
                )
            })
        });
        let [dx, dy, _] = grid.spacing.map(|s| s as f32);
        let slab = grid.slab_thickness_mm as f32;
        let extent = Vec3::new(dx, dy, slab);
        // 2 × 2 in-plane, and through the slab as many as keep the samples
        // about as dense as in-plane: 2 for an isotropic or nearly isotropic
        // grid (Head CT: 0.49 mm pixels, 0.625 mm slices), more for thick
        // slices. Measured at 1 mm: 3.5 s with 2³, 18 s with 3³, and with the
        // jitter, blur and noise on top the coarser steps are not visible.
        let inplane = dx.min(dy);
        let (sub, jittered) = match params.supersample {
            Supersample::Auto => {
                let sz = ((2.0 * slab / inplane).floor() as usize).clamp(2, 12);
                ([2, 2, sz], true)
            }
            Supersample::Regular(n) => ([n.max(1) as usize; 3], false),
        };
        Self {
            tree,
            grid,
            origin: grid.origin.as_vec3(),
            axes: grid.axes_f32(),
            extent,
            voxel_radius: 0.5 * extent.length(),
            sub,
            tissue_of,
            fixed_hu,
            hu: table.entries,
            texture,
            jitter_seed: mix32(seed32 ^ 0x5EED),
            jittered,
            with_hu,
        }
    }

    #[inline]
    fn center(&self, i: f32, j: f32, k: f32) -> Vec3 {
        let [dx, dy, dz] = self.grid.spacing.map(|s| s as f32);
        let [sx, sy] = self.grid.shear.map(|s| s as f32);
        self.origin
            + self.axes[0] * (i * dx + k * sx)
            + self.axes[1] * (j * dy + k * sy)
            + self.axes[2] * (k * dz)
    }

    #[inline]
    fn hu_at(&self, label: StructureId, p: Vec3) -> f32 {
        if let Some(hu) = self.fixed_hu[label as usize] {
            return hu;
        }
        let t = self.tissue_of[label as usize];
        let base = self.hu[t.index()];
        match &self.texture[t.index()] {
            Some(n) => base.mean + base.texture * n.sample(p),
            None => base.mean,
        }
    }

    /// One voxel: its label (the structure at its centre) and its HU (the
    /// mean over samples spread across the voxel when a boundary is near).
    fn voxel(&self, c: Vec3, index: usize) -> (f32, StructureId) {
        let ball = match self.tree.classify(c, self.voxel_radius) {
            Ok(l) if !self.with_hu => return (0.0, l),
            Ok(l) => return (self.hu_at(l, c), l),
            Err(ball) => ball,
        };
        let label = self.tree.label_in(&ball, c);
        if !self.with_hu {
            return (0.0, label);
        }
        let [sx, sy, sz] = self.sub;
        // Textures vary over centimetres: one value per tissue at the voxel
        // centre serves every sample.
        let mut hu_of = [f32::NAN; Tissue::COUNT];
        let mut sum = 0.0;
        let mut s = 0i32;
        for a in 0..sx {
            for b in 0..sy {
                for w in 0..sz {
                    // Stratified, with a small deterministic jitter per sample
                    // (none on a regular lattice).
                    let h = if self.jittered {
                        hash3(self.jitter_seed, index as i32, (index >> 31) as i32, s)
                    } else {
                        0
                    };
                    s += 1;
                    let jit = |shift: u32| {
                        if self.jittered {
                            ((h >> shift) & 0x3FF) as f32 / 1023.0 - 0.5
                        } else {
                            0.0
                        }
                    };
                    let u = (a as f32 + 0.5 + 0.6 * jit(0)) / sx as f32 - 0.5;
                    let v = (b as f32 + 0.5 + 0.6 * jit(10)) / sy as f32 - 0.5;
                    let t = (w as f32 + 0.5 + 0.6 * jit(20)) / sz as f32 - 0.5;
                    let p = c
                        + self.axes[0] * (u * self.extent.x)
                        + self.axes[1] * (v * self.extent.y)
                        + self.axes[2] * (t * self.extent.z);
                    let l = self.tree.label_in(&ball, p);
                    if let Some(hu) = self.fixed_hu[l as usize] {
                        sum += hu;
                        continue;
                    }
                    let t = self.tissue_of[l as usize].index();
                    if hu_of[t].is_nan() {
                        hu_of[t] = self.hu_at(l, c);
                    }
                    sum += hu_of[t];
                }
            }
        }
        (sum / (sx * sy * sz) as f32, label)
    }

    /// Voxelise the whole grid, slab by slab of `BRICK` slices.
    fn voxelize(
        &self,
        reporter: &Reporter,
        span: std::ops::Range<f32>,
    ) -> Result<(Vec<f32>, Vec<StructureId>), RenderError> {
        let g = self.grid;
        let plane = g.nx() * g.ny();
        let mut hu = vec![0.0f32; g.len()];
        let mut labels = vec![0 as StructureId; g.len()];
        let slabs = g.nz().div_ceil(BRICK);
        let done = AtomicUsize::new(0);
        hu.par_chunks_mut(plane * BRICK)
            .zip(labels.par_chunks_mut(plane * BRICK))
            .enumerate()
            .for_each(|(s, (hu, labels))| {
                if reporter.is_cancelled() {
                    return;
                }
                self.fill_slab(s * BRICK, hu.len() / plane, hu, labels);
                let d = done.fetch_add(1, Ordering::Relaxed) + 1;
                reporter.report(span.start + (span.end - span.start) * d as f32 / slabs as f32);
            });
        reporter.check()?;
        Ok((hu, labels))
    }

    fn fill_slab(&self, k0: usize, nk: usize, hu: &mut [f32], labels: &mut [StructureId]) {
        let g = self.grid;
        let (nx, ny) = (g.nx(), g.ny());
        let bricks: Vec<(usize, usize)> = (0..ny)
            .step_by(BRICK)
            .flat_map(|j0| (0..nx).step_by(BRICK).map(move |i0| (i0, j0)))
            .collect();
        let filled: Vec<(Vec<f32>, Vec<StructureId>)> = bricks
            .par_iter()
            .map(|&(i0, j0)| {
                let ni = BRICK.min(nx - i0);
                let nj = BRICK.min(ny - j0);
                self.fill_brick([i0, j0, k0], [ni, nj, nk])
            })
            .collect();
        for (&(i0, j0), (bh, bl)) in bricks.iter().zip(&filled) {
            let ni = BRICK.min(nx - i0);
            let nj = BRICK.min(ny - j0);
            for kk in 0..nk {
                for jj in 0..nj {
                    let src = (kk * nj + jj) * ni;
                    let dst = (kk * ny + j0 + jj) * nx + i0;
                    hu[dst..dst + ni].copy_from_slice(&bh[src..src + ni]);
                    labels[dst..dst + ni].copy_from_slice(&bl[src..src + ni]);
                }
            }
        }
    }

    /// One brick, in brick-local `i`-fastest order.
    fn fill_brick(&self, at: [usize; 3], n: [usize; 3]) -> (Vec<f32>, Vec<StructureId>) {
        let len = n[0] * n[1] * n[2];
        let mut hu = vec![0.0; len];
        let mut labels = vec![0; len];
        self.fill_region(at, [0; 3], n, n, &mut hu, &mut labels);
        (hu, labels)
    }

    /// Fill the box of `size` voxels at brick offset `off` (the brick starts
    /// at grid voxel `at` and has `dims`). A box one structure fills is
    /// filled in one step; otherwise it is split in octants down to single
    /// voxels, so a boundary through a brick costs per-voxel work only near
    /// the boundary.
    fn fill_region(
        &self,
        at: [usize; 3],
        off: [usize; 3],
        size: [usize; 3],
        dims: [usize; 3],
        hu: &mut [f32],
        labels: &mut [StructureId],
    ) {
        let g = self.grid;
        let [i0, j0, k0] = [at[0] + off[0], at[1] + off[1], at[2] + off[2]];
        let [ni, nj, nk] = size;
        let local = |ii: usize, jj: usize, kk: usize| {
            ((off[2] + kk) * dims[1] + off[1] + jj) * dims[0] + off[0] + ii
        };
        if ni * nj * nk == 1 {
            let p = self.center(i0 as f32, j0 as f32, k0 as f32);
            let (h, l) = self.voxel(p, g.index(i0, j0, k0));
            hu[local(0, 0, 0)] = h;
            labels[local(0, 0, 0)] = l;
            return;
        }
        let mid = |o: usize, n: usize| o as f32 + (n as f32 - 1.0) / 2.0;
        let c = self.center(mid(i0, ni), mid(j0, nj), mid(k0, nk));
        let [dx, dy, dz] = g.spacing.map(|s| s as f32);
        // A sheared box is a parallelepiped: its slices drift in-plane by
        // the shear, which widens the box that holds it.
        let [sx, sy] = g.shear.map(|s| s.abs() as f32);
        let extent = Vec3::new(
            ni as f32 * dx + (nk as f32 - 1.0) * sx,
            nj as f32 * dy + (nk as f32 - 1.0) * sy,
            (nk as f32 - 1.0) * dz + self.extent.z,
        );
        if let Some(l) = self.tree.uniform_label(c, 0.5 * extent.length()) {
            if !self.with_hu {
                for kk in 0..nk {
                    for jj in 0..nj {
                        let row = local(0, jj, kk);
                        labels[row..row + ni].fill(l);
                    }
                }
                return;
            }
            for kk in 0..nk {
                for jj in 0..nj {
                    for ii in 0..ni {
                        let p = self.center((i0 + ii) as f32, (j0 + jj) as f32, (k0 + kk) as f32);
                        hu[local(ii, jj, kk)] = self.hu_at(l, p);
                        labels[local(ii, jj, kk)] = l;
                    }
                }
            }
            return;
        }
        let halves = |n: usize| [(0, n.div_ceil(2)), (n.div_ceil(2), n / 2)];
        for (ko, kn) in halves(nk) {
            for (jo, jn) in halves(nj) {
                for (io, inn) in halves(ni) {
                    if inn * jn * kn == 0 {
                        continue;
                    }
                    self.fill_region(
                        at,
                        [off[0] + io, off[1] + jo, off[2] + ko],
                        [inn, jn, kn],
                        dims,
                        hu,
                        labels,
                    );
                }
            }
        }
    }
}

/// Normalised Gaussian weights for standard deviation `sigma` (voxels).
fn gaussian_kernel(sigma: f32) -> Vec<f32> {
    let r = (3.0 * sigma).ceil().max(1.0) as i32;
    let w: Vec<f32> = (-r..=r)
        .map(|t| (-(t * t) as f32 / (2.0 * sigma * sigma)).exp())
        .collect();
    let sum: f32 = w.iter().sum();
    w.into_iter().map(|x| x / sum).collect()
}

/// Convolve `data` along one grid axis with `w` (odd length), clamping at
/// the edges.
fn convolve(data: &mut [f32], grid: &Grid, axis: usize, w: &[f32]) {
    let (nx, ny) = (grid.nx(), grid.ny());
    let plane = nx * ny;
    let r = (w.len() / 2) as isize;
    match axis {
        0 => data.par_chunks_mut(nx).for_each(|row| {
            let src = row.to_vec();
            let last = nx as isize - 1;
            for (i, out) in row.iter_mut().enumerate() {
                *out = w
                    .iter()
                    .enumerate()
                    .map(|(t, wt)| wt * src[(i as isize + t as isize - r).clamp(0, last) as usize])
                    .sum();
            }
        }),
        1 => data.par_chunks_mut(plane).for_each(|slice| {
            let src = slice.to_vec();
            let last = ny as isize - 1;
            for j in 0..ny {
                let out = &mut slice[j * nx..(j + 1) * nx];
                out.fill(0.0);
                for (t, wt) in w.iter().enumerate() {
                    let jj = (j as isize + t as isize - r).clamp(0, last) as usize;
                    for (o, s) in out.iter_mut().zip(&src[jj * nx..(jj + 1) * nx]) {
                        *o += wt * s;
                    }
                }
            }
        }),
        _ => {
            let src = data.to_vec();
            let last = grid.nz() as isize - 1;
            data.par_chunks_mut(plane).enumerate().for_each(|(k, out)| {
                out.fill(0.0);
                for (t, wt) in w.iter().enumerate() {
                    let kk = (k as isize + t as isize - r).clamp(0, last) as usize;
                    for (o, s) in out.iter_mut().zip(&src[kk * plane..(kk + 1) * plane]) {
                        *o += wt * s;
                    }
                }
            });
        }
    }
}

/// Add in-plane correlated noise of standard deviation `sigma_hu`: white
/// noise filtered with (at least) the kernel's PSF, rescaled so the filtered
/// field has the requested deviation.
fn add_noise(hu: &mut [f32], grid: &Grid, sigma_hu: f32, psf_vox: [f32; 3], key: u64) {
    let wx = gaussian_kernel(psf_vox[0].max(0.7));
    let wy = gaussian_kernel(psf_vox[1].max(0.7));
    let energy = |w: &[f32]| w.iter().map(|x| x * x).sum::<f32>();
    let scale = sigma_hu / (energy(&wx) * energy(&wy)).sqrt();
    let mut noise: Vec<f32> = (0..hu.len())
        .into_par_iter()
        .map(|i| gaussian_from_key(key ^ mix64(i as u64)))
        .collect();
    convolve(&mut noise, grid, 0, &wx);
    convolve(&mut noise, grid, 1, &wy);
    hu.par_iter_mut()
        .zip(&noise)
        .for_each(|(h, n)| *h += scale * n);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anatomy::{Anatomy, PhantomParams};
    use glam::DVec3;

    fn coarse(phantom: &Phantom, mm: f64) -> Grid {
        Grid::iso(&phantom.bounds(), mm)
    }

    fn hash(v: &[i16]) -> u64 {
        v.iter()
            .fold(0xcbf2_9ce4_8422_2325u64, |h, x| mix64(h ^ *x as u16 as u64))
    }

    #[test]
    fn render_is_deterministic() {
        let a = Anatomy::build(&PhantomParams::from_seed(5));
        let g = coarse(&a, 4.0);
        let r = CtRenderer::new(CtParams::default());
        let x = r.render(&a, &g, None).unwrap();
        let y = r.render(&a, &g, None).unwrap();
        assert_eq!(x.hu.data, y.hu.data);
        assert_eq!(x.labels.data, y.labels.data);
        assert_ne!(hash(&x.hu.data), 0);
    }

    /// Plan-61 G0: making the phantom kind-independent changed no cranial
    /// render. The hashes were recorded before the refactor.
    #[test]
    fn cranial_renders_are_unchanged() {
        for (seed, hu, labels) in [
            (0, 0x3e38_e890_50b2_340b, 0x8c2b_4667_0d39_2618),
            (1, 0x0e09_a30b_8542_2f77, 0x89a7_16d1_917a_9ceb),
        ] {
            let a = Anatomy::build(&PhantomParams::from_seed(seed));
            let out = CtRenderer::new(CtParams::default())
                .render(&a, &coarse(&a, 4.0), None)
                .unwrap();
            let label_hash = out
                .labels
                .data
                .iter()
                .fold(0xcbf2_9ce4_8422_2325u64, |h, x| mix64(h ^ *x as u64));
            assert_eq!(hash(&out.hu.data), hu, "seed {seed}: HU");
            assert_eq!(label_hash, labels, "seed {seed}: labels");
        }
    }

    #[test]
    fn culling_matches_brute_force_labels() {
        let a = Anatomy::build(&PhantomParams::from_seed(9));
        let g = coarse(&a, 4.0);
        let out = CtRenderer::new(CtParams::default())
            .render(&a, &g, None)
            .unwrap();
        let tree = a.tree();
        let s = Sampler::new(&a, &g, &CtParams::default(), true);
        for k in 0..g.nz() {
            for j in 0..g.ny() {
                for i in 0..g.nx() {
                    let p = s.center(i as f32, j as f32, k as f32);
                    assert_eq!(
                        out.labels.get(i, j, k),
                        tree.label_at(p),
                        "voxel {i},{j},{k}"
                    );
                }
            }
        }
    }

    #[test]
    fn tissues_get_their_hu_without_noise() {
        let a = Anatomy::build(&PhantomParams::default());
        let params = CtParams {
            noise_sigma_hu: 0.0,
            ..CtParams::default()
        };
        let g = coarse(&a, 2.0);
        let out = CtRenderer::new(params).render(&a, &g, None).unwrap();
        let at = |p: DVec3| {
            let v = g.world_to_voxel(p).round();
            out.hu.get(v.x as usize, v.y as usize, v.z as usize)
        };
        // Deep inside: the table value (± texture).
        assert_eq!(out.hu.get(0, 0, g.nz() - 1), -1000); // air in a corner
        assert!((at(DVec3::new(-31.0, -64.0, -26.0)) - 10).abs() <= 1); // vitreous
        assert!((at(DVec3::new(11.0, 0.0, 20.0)) - 8).abs() <= 2); // ventricle
        let wm = at(DVec3::new(35.0, 10.0, 30.0));
        assert!((22..=34).contains(&wm), "white matter {wm}");
    }

    /// A table saved before tissues were added still loads; the new
    /// tissues take their defaults.
    #[test]
    fn short_tissue_tables_load() {
        let mut table = TissueTable::default();
        table.set(Tissue::Fat, TissueHu::flat(-90.0));
        let mut json: serde_json::Value = serde_json::to_value(&table).unwrap();
        json["entries"].as_array_mut().unwrap().truncate(18);
        let loaded: TissueTable = serde_json::from_value(json).unwrap();
        assert_eq!(loaded.get(Tissue::Fat).mean, -90.0);
        assert_eq!(
            loaded.get(Tissue::Thyroid),
            TissueTable::default().get(Tissue::Thyroid)
        );
    }

    #[test]
    fn noise_has_the_requested_deviation() {
        let a = Anatomy::build(&PhantomParams::default());
        let g = Grid::axis_aligned([64, 64, 4], [1.0; 3], DVec3::new(-32.0, -32.0, 140.0));
        let out = CtRenderer::new(CtParams::default())
            .render(&a, &g, None)
            .unwrap();
        // All air: values are -1000 + noise.
        let v: Vec<f64> = out.hu.data.iter().map(|x| *x as f64 + 1000.0).collect();
        let mean = v.iter().sum::<f64>() / v.len() as f64;
        let sd = (v.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / v.len() as f64).sqrt();
        assert!(mean.abs() < 0.5, "mean {mean}");
        assert!((sd - 4.0).abs() < 0.6, "sd {sd}");
    }

    #[test]
    fn cancel_stops_the_render() {
        let a = Anatomy::build(&PhantomParams::default());
        let g = coarse(&a, 4.0);
        let cb = |f: f32| {
            if f > 0.1 {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        };
        let r = CtRenderer::new(CtParams::default()).render(&a, &g, Some(&cb));
        assert!(matches!(r, Err(RenderError::Cancelled)));
    }

    /// Plan-58 §7.4: the label-only pass gives the labels of the full
    /// render, on isotropic, thick-slab and oblique grids.
    #[test]
    fn render_labels_equals_the_full_render() {
        let a = Anatomy::build(&PhantomParams::from_seed(11));
        let mut thick = coarse(&a, 3.0);
        thick.spacing[2] = 5.0;
        thick.dims[2] = thick.dims[2] * 3 / 5 + 1;
        thick.slab_thickness_mm = 5.0;
        let mut oblique = Grid::axis_aligned(
            [48, 48, 12],
            [3.0, 3.0, 4.0],
            DVec3::new(-70.0, -70.0, -20.0),
        );
        oblique.direction = glam::DMat3::from_rotation_x(0.3) * glam::DMat3::from_rotation_z(0.2);
        oblique.slab_thickness_mm = 6.0;
        for g in [coarse(&a, 4.0), thick, oblique] {
            let full = CtRenderer::new(CtParams::default())
                .render(&a, &g, None)
                .unwrap();
            let labels = render_labels(&a, &g, None).unwrap();
            assert_eq!(labels.grid, g);
            assert!(labels.data.iter().any(|l| *l != 0));
            assert!(labels.data == full.labels.data, "labels differ on {g:?}");
        }
    }

    #[test]
    fn oblique_grids_render() {
        let a = Anatomy::build(&PhantomParams::default());
        let mut g =
            Grid::axis_aligned([40, 40, 10], [3.0, 3.0, 5.0], DVec3::new(-60.0, -60.0, 0.0));
        g.direction = glam::DMat3::from_rotation_x(0.35);
        g.slab_thickness_mm = 6.0;
        let out = CtRenderer::new(CtParams::default())
            .render(&a, &g, None)
            .unwrap();
        assert!(out.labels.data.iter().any(|l| *l != 0));
    }

    /// A sheared (gantry-tilted) grid: brick culling still equals the label
    /// at every voxel centre, and `render_labels` the full render.
    #[test]
    fn sheared_grids_render_and_cull_correctly() {
        let a = Anatomy::build(&PhantomParams::from_seed(9));
        let b = a.bounds();
        let tilt = 25f64.to_radians();
        let feed = 6.0;
        let g = Grid {
            dims: [56, 64, 44],
            spacing: [4.0, 4.0, feed * tilt.cos()],
            origin: b.min.as_dvec3() - DVec3::new(10.0, 40.0, 10.0),
            direction: glam::DMat3::from_rotation_x(tilt),
            slab_thickness_mm: feed,
            shear: [0.0, feed * tilt.sin()],
        };
        let out = CtRenderer::new(CtParams::default())
            .render(&a, &g, None)
            .unwrap();
        assert!(out.labels.data.iter().any(|l| *l != 0));
        let tree = a.tree();
        let s = Sampler::new(&a, &g, &CtParams::default(), true);
        for k in 0..g.nz() {
            for j in 0..g.ny() {
                for i in 0..g.nx() {
                    let p = s.center(i as f32, j as f32, k as f32);
                    let want = g.voxel_to_world(DVec3::new(i as f64, j as f64, k as f64));
                    assert!((p.as_dvec3() - want).length() < 1e-3);
                    assert_eq!(
                        out.labels.get(i, j, k),
                        tree.label_at(p),
                        "voxel {i},{j},{k}"
                    );
                }
            }
        }
        assert!(render_labels(&a, &g, None).unwrap().data == out.labels.data);
    }
}
