//! Shapes from planar contours (plan-90 §3): a stack of slabs, one per
//! contour plane, each the even-odd region of its plane's loops extruded
//! over the plane's slab.
//!
//! Everything here works in a plane frame ([`PlaneFrame`]): `x`, `y` in the
//! contour planes, `z` along their shared normal, in mm from the frame's
//! origin. [`ContourStackInput::shapes`] places the stacks in patient space.
//!
//! The value of a [`ContourStack`] is a signed distance with Lipschitz
//! constant 1:
//!
//! - **sign:** the even-odd parity of the loops of the slab the point lies
//!   in, so on a contour plane the shape is exactly what the contours say;
//! - **outside:** the exact distance to the union of the slab prisms;
//! - **inside:** the exact distance to the outside, clamped at a cap
//!   ([`ContourStack::cap`]). Clamping keeps `|f|` a lower bound and the
//!   Lipschitz constant 1. Layers under the surface need the value only
//!   near it, and the cap bounds the work deep inside.
//!
//! Closed contours on one plane combine by **even-odd (XOR)**, whatever
//! their declared type: an overlap of two loops is a hole.

use std::collections::HashMap;
use std::sync::Arc;

use glam::{Affine3A, DVec2, DVec3, Mat3, Vec2, Vec3};

use crate::aabb::Aabb;
use crate::contour::{Loop, inside, signed_area};
use crate::rng::mix64;
use crate::sdf::Sdf;

/// Default inside cap, mm (plan-90 §3.3).
pub const DEFAULT_CAP_MM: f32 = 32.0;

/// An orthonormal frame for a set of parallel contour planes: `u`, `v` span
/// the planes, `n` is their normal, `u × v = n`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlaneFrame {
    pub origin: DVec3,
    pub u: DVec3,
    pub v: DVec3,
    pub n: DVec3,
}

impl PlaneFrame {
    /// The frame with normal `normal` (any length) at `origin`, patient mm;
    /// `None` for a zero normal. For `normal = +z`, `u = +x` and `v = +y`.
    pub fn new(normal: DVec3, origin: DVec3) -> Option<Self> {
        let n = normal.try_normalize()?;
        let a = if n.x.abs() < 0.9 { DVec3::X } else { DVec3::Y };
        let u = (a - n * n.dot(a)).normalize();
        Some(Self {
            origin,
            u,
            v: n.cross(u),
            n,
        })
    }

    /// `p` (patient mm) in the frame: in-plane `[x, y]` and the position
    /// along the normal.
    pub fn project(&self, p: DVec3) -> ([f64; 2], f64) {
        let d = p - self.origin;
        ([d.dot(self.u), d.dot(self.v)], d.dot(self.n))
    }

    /// Frame → patient coordinates.
    pub fn to_world(&self) -> Affine3A {
        Affine3A::from_mat3_translation(
            Mat3::from_cols(self.u.as_vec3(), self.v.as_vec3(), self.n.as_vec3()),
            self.origin.as_vec3(),
        )
    }
}

/// The slab of each plane: from the midpoint to its lower neighbour to the
/// midpoint to its upper one. The first and last planes reach as far beyond
/// themselves as they reach inward. A single plane gets a slab of
/// `single_mm`. `planes` must be sorted ascending without duplicates.
pub fn slab_bounds(planes: &[f64], single_mm: f64) -> Vec<(f64, f64)> {
    let n = planes.len();
    if n == 1 {
        return vec![(planes[0] - single_mm / 2.0, planes[0] + single_mm / 2.0)];
    }
    (0..n)
        .map(|k| {
            let lo = if k == 0 {
                planes[0] - (planes[1] - planes[0]) / 2.0
            } else {
                (planes[k - 1] + planes[k]) / 2.0
            };
            let hi = if k == n - 1 {
                planes[n - 1] + (planes[n - 1] - planes[n - 2]) / 2.0
            } else {
                (planes[k] + planes[k + 1]) / 2.0
            };
            (lo, hi)
        })
        .collect()
}

/// A structure set's contours, ready to build shapes from.
#[derive(Clone, Debug)]
pub struct ContourStackInput {
    pub frame: PlaneFrame,
    /// Every contour plane of the structure set (and of its images, where
    /// known), as positions along `frame.n` from `frame.origin`; sorted,
    /// without duplicates.
    pub planes: Vec<f64>,
    /// Slab thickness when there is only one plane, mm.
    pub single_plane_mm: f64,
    pub rois: Vec<RoiContours>,
}

/// One ROI's loops, by plane.
#[derive(Clone, Debug, Default)]
pub struct RoiContours {
    /// `(index into planes, loops in frame x, y)`. A plane may appear more
    /// than once; its loops combine by even-odd.
    pub loops_per_plane: Vec<(usize, Vec<Loop>)>,
}

impl ContourStackInput {
    /// Each ROI's shape in patient space, in ROI order; an ROI without a
    /// usable loop gives an empty shape (`f = ∞`).
    pub fn shapes(&self, cap_mm: f32) -> Vec<Sdf> {
        (0..self.rois.len()).map(|i| self.shape(i, cap_mm)).collect()
    }

    /// ROI `roi`'s shape in patient space (see [`shapes`](Self::shapes)).
    pub fn shape(&self, roi: usize, cap_mm: f32) -> Sdf {
        self.shape_of(&self.rois[roi], cap_mm)
    }

    /// The shape of `contours`, loops on this input's planes, in patient
    /// space.
    pub fn shape_of(&self, contours: &RoiContours, cap_mm: f32) -> Sdf {
        let slabs = slab_bounds(&self.planes, self.single_plane_mm);
        Sdf::contour_stack(ContourStack::new(
            &slabs,
            &contours.loops_per_plane,
            cap_mm,
        ))
        .transformed(self.frame.to_world())
    }

    /// The box of ROI `roi`'s shape in patient space, without building it:
    /// the same box [`shape`](Self::shape)'s `bbox()` gives, bit for bit
    /// (empty for an ROI without a usable loop).
    pub fn roi_box(&self, roi: usize) -> Aabb {
        let slabs = slab_bounds(&self.planes, self.single_plane_mm);
        let mut local = Aabb::EMPTY;
        for (k, ls) in &self.rois[roi].loops_per_plane {
            let Some(&(lo, hi)) = slabs.get(*k) else {
                continue;
            };
            let pts = ls.iter().filter(|l| l.len() >= 3).flatten();
            let (min, max) = pts.fold(
                (Vec2::splat(f32::INFINITY), Vec2::splat(f32::NEG_INFINITY)),
                |(a, b), p| {
                    let p = Vec2::new(p[0] as f32, p[1] as f32);
                    (a.min(p), b.max(p))
                },
            );
            if min.x <= max.x {
                local = local.union(&Aabb::new(min.extend(lo as f32), max.extend(hi as f32)));
            }
        }
        if local.is_empty() {
            return local;
        }
        let to_world = self.frame.to_world();
        Aabb::from_points(local.corners().map(|c| to_world.transform_point3(c)))
    }

    /// ROI `roi`'s contour points in patient space.
    pub fn points(&self, roi: usize) -> impl Iterator<Item = Vec3> + '_ {
        let to_world = self.frame.to_world();
        self.rois[roi]
            .loops_per_plane
            .iter()
            .filter_map(|(k, ls)| Some((*self.planes.get(*k)? as f32, ls)))
            .flat_map(move |(z, ls)| {
                ls.iter().flatten().map(move |&[x, y]| {
                    to_world.transform_point3(Vec3::new(x as f32, y as f32, z))
                })
            })
    }
}

impl RoiContours {
    /// The contours with every hole filled: per plane, only the loops that
    /// lie in no other loop (plan-90 §13.1). An island inside a hole goes
    /// with it. A hole cut out by a *keyhole* contour, one loop that reaches
    /// the hole through a channel of no width, counts as a hole too. `None`
    /// when there is no hole: the filled contours are these.
    pub fn filled(&self) -> Option<RoiContours> {
        let mut by_plane: std::collections::BTreeMap<usize, Vec<Loop>> = Default::default();
        for (k, ls) in &self.loops_per_plane {
            let split = ls.iter().filter(|l| l.len() >= 3).flat_map(split_at_touching);
            by_plane.entry(*k).or_default().extend(split);
        }
        let mut any_hole = false;
        let loops_per_plane = by_plane
            .into_iter()
            .map(|(k, ls)| {
                let boxes: Vec<_> = ls.iter().map(loop_box).collect();
                let outer: Vec<Loop> = (0..ls.len())
                    .filter(|&a| {
                        !(0..ls.len()).any(|b| {
                            b != a
                                && box_within(&boxes[a], &boxes[b])
                                && loop_within(&ls[a], &ls[b])
                        })
                    })
                    .map(|a| ls[a].clone())
                    .collect();
                any_hole |= outer.len() < ls.len();
                (k, outer)
            })
            .collect();
        any_hole.then_some(RoiContours { loops_per_plane })
    }
}

/// Points of a loop closer than this are one point, mm.
const TOUCH_MM: f64 = 1e-3;

/// `l` cut into loops that pass no point twice, with the same even-odd
/// region: a keyhole contour becomes its outline and its hole. Parts without
/// an area (the channel) are dropped.
fn split_at_touching(l: &Loop) -> Vec<Loop> {
    let key = |p: &[f64; 2]| p.map(|v| (v / TOUCH_MM).round() as i64);
    let mut out = Vec::new();
    let mut path: Loop = Vec::new();
    let mut at: HashMap<[i64; 2], usize> = HashMap::new();
    let mut emit = |part: Loop| {
        if part.len() >= 3 && signed_area(&part).abs() > TOUCH_MM * TOUCH_MM {
            out.push(part);
        }
    };
    for p in l {
        if let Some(&i) = at.get(&key(p)) {
            let part = path.split_off(i);
            for q in &part {
                at.remove(&key(q));
            }
            emit(part);
        }
        at.insert(key(p), path.len());
        path.push(*p);
    }
    emit(path);
    out
}

fn loop_box(l: &Loop) -> [[f64; 2]; 2] {
    l.iter().fold([[f64::INFINITY; 2], [f64::NEG_INFINITY; 2]], |[lo, hi], p| {
        [
            [lo[0].min(p[0]), lo[1].min(p[1])],
            [hi[0].max(p[0]), hi[1].max(p[1])],
        ]
    })
}

fn box_within(a: &[[f64; 2]; 2], b: &[[f64; 2]; 2]) -> bool {
    (0..2).all(|i| a[0][i] >= b[0][i] - TOUCH_MM && a[1][i] <= b[1][i] + TOUCH_MM)
}

/// Whether loop `a` lies inside loop `b`; it may touch it, but not all along.
fn loop_within(a: &Loop, b: &Loop) -> bool {
    let on_edge = |p: &[f64; 2]| {
        let p = DVec2::from(*p);
        (0..b.len()).any(|i| {
            let (s, e) = (DVec2::from(b[i]), DVec2::from(b[(i + 1) % b.len()]));
            let d = e - s;
            let t = ((p - s).dot(d) / d.length_squared().max(f64::MIN_POSITIVE)).clamp(0.0, 1.0);
            (p - s - d * t).length() <= 2.0 * TOUCH_MM
        })
    };
    let mut strictly = false;
    for p in a {
        // Points inside are the common case; the edge test only for the
        // others, until one is known to be strictly inside.
        let is_inside = inside(std::slice::from_ref(b), p[0], p[1]);
        if is_inside && strictly {
            continue;
        }
        let edge = on_edge(p);
        if !is_inside && !edge {
            return false;
        }
        strictly |= is_inside && !edge;
    }
    strictly
}

/// One ROI as a stack of slab prisms, in its plane frame.
pub struct ContourStack {
    /// Slab bounds along `z`, every plane of the structure set: contiguous,
    /// `hi[k] == lo[k + 1]`.
    lo: Vec<f32>,
    hi: Vec<f32>,
    /// Per slab, its region in `regions`, if the ROI has one there.
    region: Vec<Option<u32>>,
    regions: Vec<Region>,
    cap: f32,
    bbox: Aabb,
    /// A hash of everything above, for [`std::fmt::Debug`] (grid cache keys).
    key: u64,
}

/// A summary: the key stands for the data, which would make shape keys
/// ([`crate::bound_grid::GridCache`]) huge.
impl std::fmt::Debug for ContourStack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "ContourStack(#{:016x}, {} of {} slabs)",
            self.key,
            self.regions.len(),
            self.lo.len()
        )
    }
}

impl ContourStack {
    /// The stack of `loops` (by index into `slabs`) over `slabs`, inside
    /// clamped at `cap_mm`. Loops with fewer than three points are ignored.
    pub fn new(slabs: &[(f64, f64)], loops: &[(usize, Vec<Loop>)], cap_mm: f32) -> Self {
        let mut per_slab: Vec<Vec<&Loop>> = vec![Vec::new(); slabs.len()];
        for (k, ls) in loops {
            if let Some(slot) = per_slab.get_mut(*k) {
                slot.extend(ls.iter().filter(|l| l.len() >= 3));
            }
        }
        let mut region = vec![None; slabs.len()];
        let mut regions = Vec::new();
        let mut bbox = Aabb::EMPTY;
        let mut key = mix64(slabs.len() as u64 ^ (cap_mm.to_bits() as u64) << 32);
        for (k, ls) in per_slab.iter().enumerate() {
            let (lo, hi) = (slabs[k].0 as f32, slabs[k].1 as f32);
            key = mix64(key ^ lo.to_bits() as u64 ^ (hi.to_bits() as u64) << 32);
            let Some(r) = Region::new(ls) else {
                continue;
            };
            for e in &r.edges {
                key = mix64(key ^ e[0].x.to_bits() as u64 ^ (e[0].y.to_bits() as u64) << 32);
                key = mix64(key ^ e[1].x.to_bits() as u64 ^ (e[1].y.to_bits() as u64) << 32);
            }
            key = mix64(key ^ k as u64);
            bbox = bbox.union(&Aabb::new(r.min.extend(lo), r.max.extend(hi)));
            region[k] = Some(regions.len() as u32);
            regions.push(r);
        }
        Self {
            lo: slabs.iter().map(|s| s.0 as f32).collect(),
            hi: slabs.iter().map(|s| s.1 as f32).collect(),
            region,
            regions,
            cap: cap_mm,
            bbox,
            key,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.regions.is_empty()
    }

    /// The inside cap, mm.
    pub fn cap(&self) -> f32 {
        self.cap
    }

    pub fn bbox(&self) -> Aabb {
        self.bbox
    }

    pub fn eval(&self, p: Vec3) -> f32 {
        self.eval_capped(p, self.cap)
    }

    /// `max(f(p), −c)`, the same bit for bit (see [`Sdf::eval_clamped`]).
    pub fn eval_clamped(&self, p: Vec3, c: f32) -> f32 {
        if c <= 0.0 || c >= self.cap {
            self.eval(p).max(-c)
        } else {
            self.eval_capped(p, c)
        }
    }

    /// `f` with the inside clamped at `cap ≤ self.cap`.
    fn eval_capped(&self, p: Vec3, cap: f32) -> f32 {
        if self.regions.is_empty() {
            return f32::INFINITY;
        }
        let q = p.truncate();
        let z = p.z;
        let n = self.lo.len();
        // The slab containing z, half-open [lo, hi): k == n above the stack.
        let k = self.hi.partition_point(|&h| h <= z);
        let in_range = k < n && z >= self.lo[k];
        if in_range
            && let Some(r) = self.region[k]
            && self.regions[r as usize].inside(q)
        {
            return -self.inside_distance(q, z, k, r, cap);
        }
        self.outside_distance(q, z, k)
    }

    /// Distance from a point in slab `k`'s prism to the outside, at most
    /// `cap`. Every candidate is an exact distance; a lookup bounded by the
    /// best so far yields none when it cannot do better, so the result is
    /// `min(D, cap)` exactly, whatever `cap` is.
    ///
    /// Every pruning test is widened ([`beyond`], [`widen`]): it may let a
    /// candidate through that cannot win, never drop one that might, so
    /// float rounding cannot make the result depend on `cap`.
    fn inside_distance(&self, q: Vec2, z: f32, k: usize, r: u32, cap: f32) -> f32 {
        let mut best = cap;
        if let Some(d) = self.regions[r as usize].distance(q, widen(best)) {
            best = best.min(d);
        }
        let n = self.lo.len();
        // Upwards: slab j's layer outside its region, then above the stack.
        // Downwards the same, with j == 0 for below the stack.
        let up = (k + 1..=n).map(|j| {
            let dz = if j == n { self.hi[n - 1] - z } else { self.lo[j] - z };
            (dz, (j < n).then(|| self.region[j]).flatten())
        });
        let down = (0..=k).rev().map(|j| {
            let dz = if j == 0 { z - self.lo[0] } else { z - self.hi[j - 1] };
            (dz, (j > 0).then(|| self.region[j - 1]).flatten())
        });
        best = self.inside_walk(q, up, best);
        self.inside_walk(q, down, best)
    }

    /// One direction of [`Self::inside_distance`]: layers in order of their
    /// distance `dz`, each with its region if the ROI has one there.
    fn inside_walk(
        &self,
        q: Vec2,
        layers: impl Iterator<Item = (f32, Option<u32>)>,
        mut best: f32,
    ) -> f32 {
        for (dz, region) in layers {
            if beyond(dz, best) {
                break;
            }
            let Some(rj) = region else {
                // A layer without the ROI, or beyond the stack: all outside.
                return best.min(dz);
            };
            let rj = &self.regions[rj as usize];
            if !rj.inside(q) {
                return best.min(dz);
            }
            let limit = widen((best * best - dz * dz).max(0.0).sqrt());
            if let Some(d) = rj.distance(q, limit) {
                best = best.min((dz * dz + d * d).sqrt());
            }
        }
        best
    }

    /// Exact distance from a point outside every prism to their union;
    /// `k` as in [`Self::eval_capped`].
    fn outside_distance(&self, q: Vec2, z: f32, k: usize) -> f32 {
        let mut best = f32::INFINITY;
        let n = self.lo.len();
        let visit = |j: usize, dz: f32, best: &mut f32| {
            let Some(r) = self.region[j] else {
                return;
            };
            let r = &self.regions[r as usize];
            let b = r.box_distance(q);
            if beyond((dz * dz + b * b).sqrt(), *best) {
                return;
            }
            let cand = if r.inside(q) {
                dz
            } else {
                let limit = widen((*best * *best - dz * dz).max(0.0).sqrt());
                match r.distance(q, limit) {
                    Some(d) if dz > 0.0 => (dz * dz + d * d).sqrt(),
                    Some(d) => d,
                    None => return,
                }
            };
            *best = best.min(cand);
        };
        for j in k..n {
            let dz = (self.lo[j] - z).max(0.0);
            if beyond(dz, best) {
                break;
            }
            visit(j, dz, &mut best);
        }
        for j in (0..k.min(n)).rev() {
            let dz = (z - self.hi[j]).max(0.0);
            if beyond(dz, best) {
                break;
            }
            visit(j, dz, &mut best);
        }
        best
    }
}

/// One plane's even-odd region: its edges, bucketed for nearest-edge and
/// parity lookups.
struct Region {
    edges: Vec<[Vec2; 2]>,
    /// Grid over the edges' bounding box: `nx × ny` cells of `h` mm.
    min: Vec2,
    max: Vec2,
    size: Vec2,
    h: f32,
    inv_h: f32,
    nx: usize,
    ny: usize,
    /// Edges near each cell (CSR, row-major cells).
    cell_start: Vec<u32>,
    cell_edges: Vec<u32>,
    /// Edges whose `y` range meets each row of cells (CSR).
    row_start: Vec<u32>,
    row_edges: Vec<u32>,
}

/// At most this many cells per region.
const MAX_CELLS: usize = 1 << 20;

impl Region {
    fn new(loops: &[&Loop]) -> Option<Self> {
        let edges: Vec<[Vec2; 2]> = loops
            .iter()
            .flat_map(|l| {
                let n = l.len();
                (0..n).map(move |i| {
                    let (a, b) = (l[i], l[(i + 1) % n]);
                    [
                        Vec2::new(a[0] as f32, a[1] as f32),
                        Vec2::new(b[0] as f32, b[1] as f32),
                    ]
                })
            })
            .collect();
        if edges.is_empty() {
            return None;
        }
        let (min, max) = edges.iter().fold(
            (Vec2::splat(f32::INFINITY), Vec2::splat(f32::NEG_INFINITY)),
            |(lo, hi), e| (lo.min(e[0]).min(e[1]), hi.max(e[0]).max(e[1])),
        );
        let size = max - min;
        let area = (size.x * size.y).max(1.0);
        let mut h = (area / edges.len() as f32).sqrt().clamp(0.5, 16.0);
        let cells = |h: f32| {
            let c = (size / h).ceil().max(Vec2::ONE);
            (c.x as usize, c.y as usize)
        };
        while {
            let (a, b) = cells(h);
            a * b > MAX_CELLS
        } {
            h *= 1.5;
        }
        let (nx, ny) = cells(h);
        let inv_h = 1.0 / h;
        // A cell lists every edge that meets it, and a few more.
        let half_diag = h * std::f32::consts::FRAC_1_SQRT_2 + 1e-3;

        let mut pairs: Vec<(u32, u32)> = Vec::new();
        let mut rows: Vec<(u32, u32)> = Vec::new();
        let ix = |x: f32| (((x - min.x) * inv_h) as usize).min(nx - 1);
        let iy = |y: f32| (((y - min.y) * inv_h) as usize).min(ny - 1);
        for (e, [a, b]) in edges.iter().enumerate() {
            let (x0, x1) = (ix(a.x.min(b.x)), ix(a.x.max(b.x)));
            let (y0, y1) = (iy(a.y.min(b.y)), iy(a.y.max(b.y)));
            for cy in y0..=y1 {
                rows.push((cy as u32, e as u32));
                for cx in x0..=x1 {
                    let c = min + (Vec2::new(cx as f32, cy as f32) + 0.5) * h;
                    if segment_distance_sq(c, *a, *b) <= half_diag * half_diag {
                        pairs.push(((cy * nx + cx) as u32, e as u32));
                    }
                }
            }
        }
        let (cell_start, cell_edges) = csr(pairs, nx * ny);
        let (row_start, row_edges) = csr(rows, ny);
        Some(Self {
            edges,
            min,
            max,
            size,
            h,
            inv_h,
            nx,
            ny,
            cell_start,
            cell_edges,
            row_start,
            row_edges,
        })
    }

    /// Even-odd: inside an odd number of loops. Points on the region's
    /// box boundary or beyond are outside, as no edge crosses there.
    fn inside(&self, q: Vec2) -> bool {
        let y0 = self.min.y;
        if !(q.y >= y0 && q.y <= y0 + self.size.y) {
            return false;
        }
        let row = (((q.y - y0) * self.inv_h) as usize).min(self.ny - 1);
        let (s, e) = (
            self.row_start[row] as usize,
            self.row_start[row + 1] as usize,
        );
        let mut odd = false;
        for &i in &self.row_edges[s..e] {
            let [a, b] = self.edges[i as usize];
            if (a.y > q.y) != (b.y > q.y) {
                let t = (q.y - a.y) / (b.y - a.y);
                if q.x < a.x + t * (b.x - a.x) {
                    odd = !odd;
                }
            }
        }
        odd
    }

    /// Distance from `q` to the box of the edges (0 inside it).
    fn box_distance(&self, q: Vec2) -> f32 {
        (self.min - q)
            .max(q - (self.min + self.size))
            .max(Vec2::ZERO)
            .length()
    }

    /// Distance from `q` to the nearest edge when it is below `limit`,
    /// else `None`. The value does not depend on `limit`.
    fn distance(&self, q: Vec2, limit: f32) -> Option<f32> {
        if self.box_distance(q) >= limit {
            return None;
        }
        let g = ((q - self.min) * self.inv_h).max(Vec2::ZERO);
        let cx = (g.x as usize).min(self.nx - 1);
        let cy = (g.y as usize).min(self.ny - 1);
        let rmax = cx.max(self.nx - 1 - cx).max(cy).max(self.ny - 1 - cy);
        let mut best = if limit.is_finite() {
            limit * limit
        } else {
            f32::INFINITY
        };
        let mut found = false;
        let mut check_cell = |x: usize, y: usize, best: &mut f32| {
            let c = y * self.nx + x;
            let (s, e) = (
                self.cell_start[c] as usize,
                self.cell_start[c + 1] as usize,
            );
            for &i in &self.cell_edges[s..e] {
                let [a, b] = self.edges[i as usize];
                let d = segment_distance_sq(q, a, b);
                if d < *best {
                    *best = d;
                    found = true;
                }
            }
        };
        for r in 0..=rmax {
            // Cells r rings out are at least (r − 1)·h away (less a hair
            // for the float cell index).
            if r > 1 {
                let lb = (r - 1) as f32 * self.h - 1e-3;
                if lb * lb > best {
                    break;
                }
            }
            let (x0, x1) = (cx as isize - r as isize, cx + r);
            let (y0, y1) = (cy as isize - r as isize, cy + r);
            for y in y0.max(0) as usize..=y1.min(self.ny - 1) {
                let edge_row = y as isize == y0 || y == y1;
                if edge_row {
                    for x in x0.max(0) as usize..=x1.min(self.nx - 1) {
                        check_cell(x, y, &mut best);
                    }
                } else {
                    if x0 >= 0 {
                        check_cell(x0 as usize, y, &mut best);
                    }
                    if x1 < self.nx && r > 0 {
                        check_cell(x1, y, &mut best);
                    }
                }
            }
        }
        found.then(|| best.sqrt())
    }
}

/// Whether a lower bound `x` proves a candidate cannot beat `best`, with
/// room for float rounding (∞ is beaten by everything).
#[inline]
fn beyond(x: f32, best: f32) -> bool {
    x > widen(best)
}

/// `x` plus room for float rounding.
#[inline]
fn widen(x: f32) -> f32 {
    x * (1.0 + 1e-5) + 1e-4
}

/// Squared distance from `p` to the segment `ab`.
#[inline]
fn segment_distance_sq(p: Vec2, a: Vec2, b: Vec2) -> f32 {
    let ab = b - a;
    let ap = p - a;
    let len2 = ab.length_squared();
    let t = if len2 > 0.0 {
        (ap.dot(ab) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (ap - ab * t).length_squared()
}

/// `(bucket, item)` pairs as compressed rows over `n` buckets.
fn csr(mut pairs: Vec<(u32, u32)>, n: usize) -> (Vec<u32>, Vec<u32>) {
    pairs.sort_unstable();
    let mut start = vec![0u32; n + 1];
    for &(b, _) in &pairs {
        start[b as usize + 1] += 1;
    }
    for i in 0..n {
        start[i + 1] += start[i];
    }
    (start, pairs.into_iter().map(|(_, e)| e).collect())
}

impl Sdf {
    /// A [`ContourStack`] as a shape, in its plane frame.
    pub fn contour_stack(stack: ContourStack) -> Sdf {
        Sdf::ContourStack(Arc::new(stack))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::SplitMix64;

    fn square(c: [f64; 2], half: f64) -> Loop {
        vec![
            [c[0] - half, c[1] - half],
            [c[0] + half, c[1] - half],
            [c[0] + half, c[1] + half],
            [c[0] - half, c[1] + half],
        ]
    }

    /// A wobbly closed curve: `n` points at radius `r · (1 + a·sin(k·θ))`.
    fn blob(c: [f64; 2], r: f64, a: f64, k: f64, phase: f64, n: usize) -> Loop {
        (0..n)
            .map(|i| {
                let t = i as f64 / n as f64 * std::f64::consts::TAU;
                let rr = r * (1.0 + a * (k * t + phase).sin());
                [c[0] + rr * t.cos(), c[1] + rr * t.sin()]
            })
            .collect()
    }

    /// Planes with uneven spacing; the ROI changes shape, has a hole on some
    /// planes and skips one plane.
    fn sample_input() -> (Vec<f64>, Vec<(usize, Vec<Loop>)>) {
        let planes = vec![-20.0, -17.0, -15.0, -10.0, -8.0, -5.0, 0.0, 2.0, 4.0, 9.0, 12.0, 20.0];
        let mut loops = Vec::new();
        for (k, &z) in planes.iter().enumerate() {
            if k == 7 || k == planes.len() - 1 {
                continue; // a gap, and a plane above the ROI
            }
            let r = 25.0 - 0.03 * z * z;
            let mut ls = vec![blob([2.0, -1.0], r, 0.2, 5.0, z * 0.1, 64)];
            if (2..6).contains(&k) {
                ls.push(blob([4.0, 0.0], r * 0.3, 0.1, 3.0, 0.0, 24)); // a hole
            }
            if k == 4 {
                ls.push(square([30.0, 30.0], 4.0)); // an island
            }
            loops.push((k, ls));
        }
        (planes, loops)
    }

    fn sample_stack(cap: f32) -> ContourStack {
        let (planes, loops) = sample_input();
        ContourStack::new(&slab_bounds(&planes, 1.0), &loops, cap)
    }

    /// The definition, without any pruning or buckets.
    fn brute(slabs: &[(f64, f64)], loops: &[(usize, Vec<Loop>)], cap: f32, p: Vec3) -> f32 {
        let n = slabs.len();
        let region = |k: usize| -> Vec<Loop> {
            loops
                .iter()
                .filter(|(j, _)| *j == k)
                .flat_map(|(_, l)| l.clone())
                .collect()
        };
        let d2 = |ls: &[Loop]| -> f32 {
            let mut best = f32::INFINITY;
            for l in ls {
                for i in 0..l.len() {
                    let (a, b) = (l[i], l[(i + 1) % l.len()]);
                    let a = Vec2::new(a[0] as f32, a[1] as f32);
                    let b = Vec2::new(b[0] as f32, b[1] as f32);
                    best = best.min(segment_distance_sq(p.truncate(), a, b));
                }
            }
            best.sqrt()
        };
        let ins = |ls: &[Loop]| inside(ls, p.x as f64, p.y as f64);
        let (lo, hi) = (|k: usize| slabs[k].0 as f32, |k: usize| slabs[k].1 as f32);
        let own = (0..n).find(|&k| p.z >= lo(k) && p.z < hi(k));
        if let Some(k) = own
            && ins(&region(k))
        {
            let mut best = cap.min(z_beyond(p.z, lo(0), hi(n - 1)));
            for j in 0..n {
                let dz = if j == k {
                    0.0
                } else if j > k {
                    lo(j) - p.z
                } else {
                    p.z - hi(j)
                };
                let r = region(j);
                let d = if !r.is_empty() && ins(&r) {
                    (dz * dz + d2(&r).powi(2)).sqrt()
                } else {
                    dz
                };
                best = best.min(d);
            }
            return -best;
        }
        let mut best = f32::INFINITY;
        for j in 0..n {
            let r = region(j);
            if r.is_empty() {
                continue;
            }
            let dz = (lo(j) - p.z).max(p.z - hi(j)).max(0.0);
            let d = if ins(&r) { dz } else { (dz * dz + d2(&r).powi(2)).sqrt() };
            best = best.min(d);
        }
        best
    }

    fn z_beyond(z: f32, lo: f32, hi: f32) -> f32 {
        (z - lo).min(hi - z)
    }

    fn points(n: usize, seed: u64, lo: Vec3, hi: Vec3) -> Vec<Vec3> {
        let mut r = SplitMix64::new(seed);
        (0..n)
            .map(|_| {
                Vec3::new(
                    r.range_f32(lo.x, hi.x),
                    r.range_f32(lo.y, hi.y),
                    r.range_f32(lo.z, hi.z),
                )
            })
            .collect()
    }

    #[test]
    fn slab_bounds_meet_at_midpoints() {
        assert_eq!(
            slab_bounds(&[0.0, 2.0, 7.0], 1.0),
            vec![(-1.0, 1.0), (1.0, 4.5), (4.5, 9.5)]
        );
        assert_eq!(slab_bounds(&[3.0], 2.0), vec![(2.0, 4.0)]);
    }

    #[test]
    fn matches_the_brute_force_definition() {
        let (planes, loops) = sample_input();
        let slabs = slab_bounds(&planes, 1.0);
        for cap in [DEFAULT_CAP_MM, 4.0] {
            let s = ContourStack::new(&slabs, &loops, cap);
            let pts = points(20_000, 3, Vec3::splat(-45.0), Vec3::splat(45.0));
            for p in pts {
                let (got, want) = (s.eval(p), brute(&slabs, &loops, cap, p));
                assert!(
                    (got - want).abs() <= 1e-4 * (1.0 + want.abs()),
                    "cap {cap} at {p}: {got} vs {want}"
                );
            }
        }
    }

    #[test]
    fn a_square_stack_is_a_box() {
        let planes: Vec<f64> = (0..10).map(|i| -9.0 + 2.0 * i as f64).collect();
        let loops: Vec<_> = (0..10).map(|k| (k, vec![square([0.0, 0.0], 10.0)])).collect();
        let s = ContourStack::new(&slab_bounds(&planes, 1.0), &loops, 6.0);
        let b = Sdf::rounded_box(Vec3::ZERO, Vec3::splat(10.0), 0.0);
        for p in points(20_000, 4, Vec3::splat(-30.0), Vec3::splat(30.0)) {
            let want = b.eval(p).max(-6.0);
            assert!((s.eval(p) - want).abs() < 1e-4, "{p}: {} vs {want}", s.eval(p));
        }
    }

    #[test]
    fn sign_is_even_odd_on_each_plane() {
        let (planes, loops) = sample_input();
        let s = ContourStack::new(&slab_bounds(&planes, 1.0), &loops, DEFAULT_CAP_MM);
        let mut r = SplitMix64::new(8);
        for (k, ls) in &loops {
            for _ in 0..3000 {
                let (x, y) = (r.range(-40.0, 40.0), r.range(-40.0, 40.0));
                let p = Vec3::new(x as f32, y as f32, planes[*k] as f32);
                // Leave out points closer to an edge than f32 can resolve.
                if s.eval(p).abs() < 1e-3 {
                    continue;
                }
                assert_eq!(s.eval(p) < 0.0, inside(ls, x, y), "plane {k} at {x}, {y}");
            }
        }
    }

    #[test]
    fn overlapping_contours_combine_by_xor() {
        let loops = vec![(0, vec![square([0.0, 0.0], 10.0), square([10.0, 0.0], 10.0)])];
        let s = ContourStack::new(&[(-1.0, 1.0)], &loops, DEFAULT_CAP_MM);
        assert!(s.eval(Vec3::new(5.0, 0.0, 0.0)) > 0.0, "the overlap is a hole");
        assert!(s.eval(Vec3::new(-5.0, 0.0, 0.0)) < 0.0);
        assert!(s.eval(Vec3::new(15.0, 0.0, 0.0)) < 0.0);
    }

    #[test]
    fn a_plane_without_contours_stays_a_gap() {
        let loops = vec![
            (0, vec![square([0.0, 0.0], 10.0)]),
            (2, vec![square([0.0, 0.0], 10.0)]),
        ];
        let s = ContourStack::new(&slab_bounds(&[0.0, 3.0, 6.0], 1.0), &loops, DEFAULT_CAP_MM);
        // Plane 1's slab is [1.5, 4.5): its centre is 1.5 mm from either ROI slab.
        assert!((s.eval(Vec3::new(0.0, 0.0, 3.0)) - 1.5).abs() < 1e-5);
        // Inside plane 0's slab, 1 mm below the gap.
        assert!((s.eval(Vec3::new(0.0, 0.0, 0.5)) + 1.0).abs() < 1e-5);
    }

    #[test]
    fn clamped_values_are_bitwise_the_clamped_value() {
        let s = sample_stack(DEFAULT_CAP_MM);
        for p in points(20_000, 9, Vec3::splat(-45.0), Vec3::splat(45.0)) {
            for c in [-4.0, -0.5, 0.5, 3.0, 10.0, 31.0, 40.0] {
                assert_eq!(s.eval_clamped(p, c), s.eval(p).max(-c), "{p}, c {c}");
            }
        }
    }

    #[test]
    fn lipschitz_one_on_pairs_of_points() {
        let s = sample_stack(DEFAULT_CAP_MM);
        let mut r = SplitMix64::new(10);
        for a in points(30_000, 11, Vec3::splat(-45.0), Vec3::splat(45.0)) {
            let b = a + Vec3::new(
                r.range_f32(-3.0, 3.0),
                r.range_f32(-3.0, 3.0),
                r.range_f32(-3.0, 3.0),
            );
            let (fa, fb) = (s.eval(a), s.eval(b));
            assert!(
                (fa - fb).abs() <= (a - b).length() * 1.0001 + 1e-4,
                "{a} {b}: {fa} {fb}"
            );
        }
    }

    #[test]
    fn filled_contours_keep_only_the_outer_loops() {
        let on = |loops: Vec<Loop>| RoiContours {
            loops_per_plane: loops.into_iter().map(|l| (0, vec![l])).collect(),
        };
        let outer = square([0.0, 0.0], 20.0);
        let second = square([60.0, 0.0], 5.0);
        let hole = square([0.0, 0.0], 10.0);
        let island = square([0.0, 0.0], 4.0);
        let filled = on(vec![island, hole.clone(), outer.clone(), second.clone()]).filled();
        assert_eq!(
            filled.unwrap().loops_per_plane,
            vec![(0, vec![outer.clone(), second.clone()])]
        );
        // Side by side, overlapping or doubled loops are no holes.
        assert!(on(vec![outer.clone(), second]).filled().is_none());
        assert!(on(vec![outer.clone(), square([15.0, 0.0], 20.0)]).filled().is_none());
        assert!(on(vec![outer.clone(), outer.clone()]).filled().is_none());
        // A hole that touches the outline is still one.
        assert!(on(vec![outer.clone(), square([10.0, 0.0], 10.0)]).filled().is_some());

        // The same hole as a keyhole: in through a channel from a corner.
        let mut keyhole = vec![outer[0]];
        keyhole.extend([hole[0], hole[3], hole[2], hole[1], hole[0]]);
        keyhole.extend(&outer[..]);
        assert!(!inside(std::slice::from_ref(&keyhole), 0.0, 0.0));
        let filled = on(vec![keyhole]).filled().expect("a hole");
        let ls = &filled.loops_per_plane[0].1;
        assert_eq!(ls.len(), 1);
        assert!(inside(ls, 0.0, 0.0) && inside(ls, 15.0, 0.0));
        assert_eq!(signed_area(&ls[0]).abs(), 1600.0);
    }

    #[test]
    fn plane_frame_round_trips_and_is_right_handed() {
        let f = PlaneFrame::new(DVec3::new(0.2, -0.3, 1.0), DVec3::new(5.0, 6.0, -7.0)).unwrap();
        assert!((f.u.cross(f.v) - f.n).length() < 1e-12);
        let w = f.to_world();
        for p in [DVec3::ZERO, DVec3::new(10.0, -3.0, 4.0)] {
            let ([x, y], z) = f.project(p);
            let back = w.transform_point3(Vec3::new(x as f32, y as f32, z as f32));
            assert!((back.as_dvec3() - p).length() < 1e-4, "{p} → {back}");
        }
        let axial = PlaneFrame::new(DVec3::Z, DVec3::ZERO).unwrap();
        assert_eq!((axial.u, axial.v), (DVec3::X, DVec3::Y));
    }

    #[test]
    fn shapes_are_placed_in_patient_space() {
        let frame = PlaneFrame::new(DVec3::new(0.0, 1.0, 1.0), DVec3::new(3.0, 0.0, 0.0)).unwrap();
        let input = ContourStackInput {
            frame,
            planes: (0..5).map(|i| -4.0 + 2.0 * i as f64).collect(),
            single_plane_mm: 1.0,
            rois: vec![RoiContours {
                loops_per_plane: (0..5).map(|k| (k, vec![square([0.0, 0.0], 8.0)])).collect(),
            }],
        };
        let shape = &input.shapes(DEFAULT_CAP_MM)[0];
        // The frame origin is the centre of a 16 × 16 × 10 mm box.
        assert!((shape.eval(DVec3::new(3.0, 0.0, 0.0).as_vec3()) + 5.0).abs() < 1e-4);
        let corner = frame.origin + frame.u * 8.0 + frame.v * 8.0 + frame.n * 5.0;
        assert!(shape.eval(corner.as_vec3()).abs() < 1e-3);
        assert!(shape.eval((corner + frame.n).as_vec3()) > 0.9);
    }
}
