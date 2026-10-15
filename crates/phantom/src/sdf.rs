//! Signed distance fields: negative inside, positive outside, in mm.
//!
//! Shapes are expression trees of primitives and operations. Every node
//! reports two things the voxeliser relies on (plan-58 §4.1, §5.2):
//!
//! - [`Sdf::lipschitz`]: an upper bound `L` on `|∇f|`. `|f(p)| / L` is then a
//!   safe distance: no surface lies closer to `p`. Exact SDFs have `L = 1`;
//!   noise displacement raises it.
//! - [`Sdf::bbox`]: a box that contains the whole inside, and more: outside
//!   the box, `f(p)` is at least the distance from `p` to the box. Points
//!   outside it are treated as outside, so it must not be too small. The
//!   lower bound lets unions skip parts that cannot change their value
//!   ([`Part`]): the function stays the same, it is just cheaper.

use glam::{Affine3A, Vec3};

use crate::aabb::Aabb;
use crate::noise::NoiseSpec;

#[derive(Clone, Debug)]
pub enum Sdf {
    Sphere {
        center: Vec3,
        radius: f32,
    },
    /// Exact distance (Newton iteration), see [`ellipsoid_distance`].
    Ellipsoid {
        center: Vec3,
        radii: Vec3,
    },
    RoundedBox {
        center: Vec3,
        half: Vec3,
        rounding: f32,
    },
    Capsule {
        a: Vec3,
        b: Vec3,
        radius: f32,
    },
    /// Two spheres joined by their tangent cone: a capsule whose radius
    /// changes linearly from `ra` at `a` to `rb` at `b`.
    RoundCone {
        a: Vec3,
        b: Vec3,
        ra: f32,
        rb: f32,
    },
    /// Inside where `p · normal < offset`. `normal` is a unit vector.
    HalfSpace {
        normal: Vec3,
        offset: f32,
    },
    Union(Vec<Part>),
    Intersection(Vec<Sdf>),
    /// `a` minus `b`.
    Subtract(Box<Sdf>, Box<Part>),
    SmoothUnion(Box<Part>, Box<Part>, f32),
    SmoothIntersection(Box<Sdf>, Box<Sdf>, f32),
    /// `a` minus `b` with a blend of width `k`.
    SmoothSubtract(Box<Sdf>, Box<Part>, f32),
    /// Grows the shape by `distance` mm (shrinks when negative).
    Offset(Box<Sdf>, f32),
    /// Moves the surface outward by `amplitude · noise(p)`.
    Displace {
        inner: Box<Sdf>,
        noise: NoiseSpec,
        amplitude: f32,
    },
    /// A rigid placement of `inner`, defined in its own local frame.
    Transform {
        inner: Box<Sdf>,
        to_local: Affine3A,
        to_world: Affine3A,
    },
    /// Mirror-symmetric about the `x = 0` (midsagittal) plane: `inner` is
    /// evaluated at `(|x|, y, z)`. Build the left (+x) half, get both.
    MirrorX(Box<Sdf>),
}

/// An operand of a union or a subtraction with its bounding box, so the
/// operation can skip it where it cannot matter.
#[derive(Clone, Debug)]
pub struct Part {
    pub sdf: Sdf,
    pub bbox: Aabb,
}

impl Part {
    fn new(sdf: Sdf) -> Self {
        let bbox = sdf.bbox();
        Self { sdf, bbox }
    }

    fn boxed(sdf: Sdf) -> Box<Self> {
        Box::new(Self::new(sdf))
    }

    /// A lower bound on the part's value at `p`.
    #[inline]
    fn floor(&self, p: Vec3) -> f32 {
        self.bbox.outside_distance(p)
    }
}

impl Sdf {
    // ── Constructors ────────────────────────────────────────────────────────

    pub fn sphere(center: Vec3, radius: f32) -> Sdf {
        Sdf::Sphere { center, radius }
    }

    pub fn ellipsoid(center: Vec3, radii: Vec3) -> Sdf {
        Sdf::Ellipsoid { center, radii }
    }

    pub fn rounded_box(center: Vec3, half: Vec3, rounding: f32) -> Sdf {
        Sdf::RoundedBox {
            center,
            half,
            rounding: rounding.min(half.min_element()),
        }
    }

    pub fn capsule(a: Vec3, b: Vec3, radius: f32) -> Sdf {
        Sdf::Capsule { a, b, radius }
    }

    pub fn round_cone(a: Vec3, b: Vec3, ra: f32, rb: f32) -> Sdf {
        Sdf::RoundCone { a, b, ra, rb }
    }

    /// A tube along a polyline whose radius changes along it: one round cone
    /// per segment. `points` holds `(position, radius)` pairs.
    pub fn tube(points: &[(Vec3, f32)]) -> Sdf {
        match points {
            [(p, r)] => Sdf::sphere(*p, *r),
            _ => Sdf::union_all(
                points
                    .windows(2)
                    .map(|w| Sdf::round_cone(w[0].0, w[1].0, w[0].1, w[1].1)),
            ),
        }
    }

    /// The union of any number of shapes (empty: nothing).
    pub fn union_all(parts: impl IntoIterator<Item = Sdf>) -> Sdf {
        Sdf::Union(parts.into_iter().map(Part::new).collect())
    }

    pub fn half_space(normal: Vec3, offset: f32) -> Sdf {
        Sdf::HalfSpace {
            normal: normal.normalize(),
            offset,
        }
    }

    // ── Combinators ─────────────────────────────────────────────────────────

    pub fn union(self, other: Sdf) -> Sdf {
        match self {
            Sdf::Union(mut v) => {
                v.push(Part::new(other));
                Sdf::Union(v)
            }
            s => Sdf::union_all([s, other]),
        }
    }

    pub fn intersect(self, other: Sdf) -> Sdf {
        Sdf::Intersection(vec![self, other])
    }

    pub fn subtract(self, other: Sdf) -> Sdf {
        Sdf::Subtract(Box::new(self), Part::boxed(other))
    }

    pub fn smooth_union(self, other: Sdf, k: f32) -> Sdf {
        Sdf::SmoothUnion(Part::boxed(self), Part::boxed(other), k)
    }

    pub fn smooth_intersect(self, other: Sdf, k: f32) -> Sdf {
        Sdf::SmoothIntersection(Box::new(self), Box::new(other), k)
    }

    pub fn smooth_subtract(self, other: Sdf, k: f32) -> Sdf {
        Sdf::SmoothSubtract(Box::new(self), Part::boxed(other), k)
    }

    /// Grow by `distance` mm (negative shrinks).
    pub fn offset(self, distance: f32) -> Sdf {
        Sdf::Offset(Box::new(self), distance)
    }

    pub fn displace(self, noise: NoiseSpec, amplitude: f32) -> Sdf {
        Sdf::Displace {
            inner: Box::new(self),
            noise,
            amplitude,
        }
    }

    /// Place a shape built in a local frame: `to_world` maps local to patient
    /// coordinates and must be rigid (rotation + translation).
    pub fn transformed(self, to_world: Affine3A) -> Sdf {
        Sdf::Transform {
            inner: Box::new(self),
            to_local: to_world.inverse(),
            to_world,
        }
    }

    pub fn mirror_x(self) -> Sdf {
        Sdf::MirrorX(Box::new(self))
    }

    // ── Evaluation ──────────────────────────────────────────────────────────

    pub fn eval(&self, p: Vec3) -> f32 {
        match self {
            Sdf::Sphere { center, radius } => (p - *center).length() - radius,
            Sdf::Ellipsoid { center, radii } => ellipsoid_distance(p - *center, *radii),
            Sdf::RoundedBox {
                center,
                half,
                rounding,
            } => {
                let q = (p - *center).abs() - *half + Vec3::splat(*rounding);
                q.max(Vec3::ZERO).length() + q.max_element().min(0.0) - rounding
            }
            Sdf::Capsule { a, b, radius } => {
                let pa = p - *a;
                let ba = *b - *a;
                let h = (pa.dot(ba) / ba.length_squared().max(f32::EPSILON)).clamp(0.0, 1.0);
                (pa - ba * h).length() - radius
            }
            Sdf::RoundCone { a, b, ra, rb } => round_cone(p, *a, *b, *ra, *rb),
            Sdf::HalfSpace { normal, offset } => p.dot(*normal) - offset,
            Sdf::Union(v) => {
                // Parts around `p` first: they set a low bar for the rest.
                let mut d = f32::INFINITY;
                for part in v.iter().filter(|part| part.bbox.contains(p)) {
                    d = d.min(part.sdf.eval(p));
                }
                for part in v.iter().filter(|part| !part.bbox.contains(p)) {
                    if part.floor(p) < d {
                        d = d.min(part.sdf.eval(p));
                    }
                }
                d
            }
            Sdf::Intersection(v) => v.iter().fold(f32::NEG_INFINITY, |d, s| d.max(s.eval(p))),
            Sdf::Subtract(a, b) => {
                let x = a.eval(p);
                // −b ≤ −floor(b) ≤ x: b cannot cut here.
                if -b.floor(p) <= x {
                    x
                } else {
                    x.max(-b.sdf.eval(p))
                }
            }
            Sdf::SmoothUnion(a, b, k) => {
                let (near, far) = if a.floor(p) <= b.floor(p) {
                    (a, b)
                } else {
                    (b, a)
                };
                let x = near.sdf.eval(p);
                // smin(x, y, k) = x once y ≥ x + k.
                if far.floor(p) >= x + k {
                    x
                } else {
                    smin(x, far.sdf.eval(p), *k)
                }
            }
            Sdf::SmoothIntersection(a, b, k) => -smin(-a.eval(p), -b.eval(p), *k),
            Sdf::SmoothSubtract(a, b, k) => {
                let x = -a.eval(p);
                if b.floor(p) >= x + k {
                    -x
                } else {
                    -smin(x, b.sdf.eval(p), *k)
                }
            }
            Sdf::Offset(inner, d) => inner.eval(p) - d,
            Sdf::Displace {
                inner,
                noise,
                amplitude,
            } => inner.eval(p) - amplitude * noise.sample(p),
            Sdf::Transform {
                inner, to_local, ..
            } => inner.eval(to_local.transform_point3(p)),
            Sdf::MirrorX(inner) => inner.eval(Vec3::new(p.x.abs(), p.y, p.z)),
        }
    }

    /// Upper bound on `|∇f|`.
    pub fn lipschitz(&self) -> f32 {
        match self {
            Sdf::Ellipsoid { .. }
            | Sdf::Sphere { .. }
            | Sdf::RoundedBox { .. }
            | Sdf::Capsule { .. }
            | Sdf::RoundCone { .. }
            | Sdf::HalfSpace { .. } => 1.0,
            Sdf::Union(v) => v.iter().map(|p| p.sdf.lipschitz()).fold(1.0, f32::max),
            Sdf::Intersection(v) => v.iter().map(Sdf::lipschitz).fold(1.0, f32::max),
            // The polynomial smooth min is a convex combination of its
            // arguments' gradients, so it never exceeds the larger bound.
            Sdf::Subtract(a, b) | Sdf::SmoothSubtract(a, b, _) => {
                a.lipschitz().max(b.sdf.lipschitz())
            }
            Sdf::SmoothUnion(a, b, _) => a.sdf.lipschitz().max(b.sdf.lipschitz()),
            Sdf::SmoothIntersection(a, b, _) => a.lipschitz().max(b.lipschitz()),
            Sdf::Offset(inner, _) | Sdf::Transform { inner, .. } | Sdf::MirrorX(inner) => {
                inner.lipschitz()
            }
            Sdf::Displace {
                inner,
                noise,
                amplitude,
            } => inner.lipschitz() + amplitude.abs() * noise.lipschitz(),
        }
    }

    /// A box containing the inside (`f ≤ 0`), outside which `f` is at least
    /// the distance to the box.
    pub fn bbox(&self) -> Aabb {
        match self {
            Sdf::Sphere { center, radius } => Aabb::around(*center, Vec3::splat(*radius)),
            Sdf::Ellipsoid { center, radii } => Aabb::around(*center, *radii),
            Sdf::RoundedBox { center, half, .. } => Aabb::around(*center, *half),
            Sdf::Capsule { a, b, radius } => Aabb::from_points([*a, *b]).grow(*radius),
            Sdf::RoundCone { a, b, ra, rb } => {
                Aabb::around(*a, Vec3::splat(*ra)).union(&Aabb::around(*b, Vec3::splat(*rb)))
            }
            Sdf::HalfSpace { .. } => Aabb::INFINITE,
            Sdf::Union(v) => v.iter().fold(Aabb::EMPTY, |b, s| b.union(&s.bbox)),
            // Not the intersection of the boxes: outside it, the value is
            // only bounded by each operand's own box. The smallest one is
            // the tightest such bound.
            Sdf::Intersection(v) => smallest(v.iter().map(Sdf::bbox)),
            Sdf::Subtract(a, _) | Sdf::SmoothSubtract(a, _, _) => a.bbox(),
            // smin ≥ min − k/4: the blend adds material within about k of
            // either part.
            Sdf::SmoothUnion(a, b, k) => a.bbox.union(&b.bbox).grow(k.max(0.0)),
            Sdf::SmoothIntersection(a, b, _) => smallest([a.bbox(), b.bbox()]),
            Sdf::Offset(inner, d) => inner.bbox().grow(*d),
            Sdf::Displace {
                inner, amplitude, ..
            } => inner.bbox().grow(amplitude.abs()),
            Sdf::Transform {
                inner, to_world, ..
            } => {
                let b = inner.bbox();
                if b.is_empty() || b == Aabb::INFINITE {
                    return b;
                }
                Aabb::from_points(b.corners().map(|c| to_world.transform_point3(c)))
            }
            Sdf::MirrorX(inner) => {
                let b = inner.bbox();
                let m = Aabb::new(
                    Vec3::new(-b.max.x, b.min.y, b.min.z),
                    Vec3::new(-b.min.x, b.max.y, b.max.z),
                );
                b.union(&m)
            }
        }
    }
}

fn smallest(boxes: impl IntoIterator<Item = Aabb>) -> Aabb {
    boxes
        .into_iter()
        .reduce(|a, b| if b.volume() < a.volume() { b } else { a })
        .unwrap_or(Aabb::INFINITE)
}

/// Polynomial smooth minimum with blend width `k` mm.
#[inline]
fn smin(a: f32, b: f32, k: f32) -> f32 {
    if k <= 0.0 {
        return a.min(b);
    }
    let h = (k - (a - b).abs()).max(0.0) / k;
    a.min(b) - h * h * k * 0.25
}

/// Exact signed distance from `q` (relative to the centre) to the ellipsoid
/// with semi-axes `radii`.
///
/// The closest surface point is `x_i = e_i² y_i / (t + e_i²)` where `t` is the
/// root of `G(t) = Σ (e_i y_i / (t + e_i²))² − 1` on `t > −min e_i²` (Eberly,
/// "Distance from a point to an ellipse, an ellipsoid, or a hyperellipsoid").
/// `G` is convex and decreasing there, so Newton's method started left of the
/// root climbs to it monotonically. The common closed-form approximation is
/// not used: inside an elongated ellipsoid its gradient reaches 30 and more,
/// which breaks the Lipschitz bound the voxeliser's culling relies on.
fn ellipsoid_distance(q: Vec3, radii: Vec3) -> f32 {
    let y = q.abs().as_dvec3().to_array();
    let e = radii.as_dvec3().to_array();
    let level: f64 = (0..3).map(|i| (y[i] / e[i]).powi(2)).sum::<f64>() - 1.0;
    if level == 0.0 {
        return 0.0;
    }
    let e2 = e.map(|v| v * v);
    let emin2 = e2.iter().copied().fold(f64::INFINITY, f64::min);
    let ey = [e[0] * y[0], e[1] * y[1], e[2] * y[2]];
    let g = |t: f64| (0..3).map(|i| (ey[i] / (t + e2[i])).powi(2)).sum::<f64>() - 1.0;

    // Medial case: inside, on a plane through the shortest axis, closer to
    // that axis's end than to the rest of the surface. No root exists; the
    // nearest point lies off the plane.
    let shortest = (0..3).find(|&i| e2[i] == emin2).unwrap_or(0);
    if level < 0.0 && y[shortest] == 0.0 {
        let rest: f64 = (0..3)
            .filter(|&i| e2[i] > emin2)
            .map(|i| (ey[i] / (e2[i] - emin2)).powi(2))
            .sum::<f64>();
        let degenerate = (0..3).any(|i| e2[i] == emin2 && y[i] != 0.0);
        if !degenerate && rest < 1.0 {
            let mut x = [0.0; 3];
            let mut used = 0.0;
            for i in 0..3 {
                if e2[i] > emin2 {
                    x[i] = e2[i] * y[i] / (e2[i] - emin2);
                    used += (x[i] / e[i]).powi(2);
                }
            }
            x[shortest] = e[shortest] * (1.0 - used).max(0.0).sqrt();
            let d = ((0..3).map(|i| (x[i] - y[i]).powi(2)).sum::<f64>()).sqrt();
            return -d as f32;
        }
    }

    // Each term alone is at most 1 at the root, so t* ≥ e_i y_i − e_i² for
    // every i: the largest of these starts Newton left of the root.
    let mut t = (0..3).map(|i| ey[i] - e2[i]).fold(-emin2, f64::max);
    if t <= -emin2 {
        t = -emin2 * (1.0 - 1e-12);
    }
    for _ in 0..40 {
        let gt = g(t);
        if gt <= 0.0 {
            break;
        }
        let dg: f64 = -2.0
            * (0..3)
                .map(|i| ey[i].powi(2) / (t + e2[i]).powi(3))
                .sum::<f64>();
        let step = gt / dg;
        t -= step;
        if step.abs() <= 1e-10 * (1.0 + t.abs()) {
            break;
        }
    }
    let d = ((0..3)
        .map(|i| (e2[i] * y[i] / (t + e2[i]) - y[i]).powi(2))
        .sum::<f64>())
    .sqrt();
    if level < 0.0 { -d as f32 } else { d as f32 }
}

/// Exact distance to a round cone (after Inigo Quilez).
fn round_cone(p: Vec3, a: Vec3, b: Vec3, r1: f32, r2: f32) -> f32 {
    let ba = b - a;
    let l2 = ba.length_squared();
    if l2 <= f32::EPSILON {
        return (p - a).length() - r1.max(r2);
    }
    let rr = r1 - r2;
    let a2 = l2 - rr * rr;
    let il2 = 1.0 / l2;
    let pa = p - a;
    let y = pa.dot(ba);
    let z = y - l2;
    let x2 = (pa * l2 - ba * y).length_squared();
    let y2 = y * y * l2;
    let z2 = z * z * l2;
    let k = rr.signum() * rr * rr * x2;
    if z.signum() * a2 * z2 > k {
        return (x2 + z2).sqrt() * il2 - r2;
    }
    if y.signum() * a2 * y2 < k {
        return (x2 + y2).sqrt() * il2 - r1;
    }
    ((x2 * a2 * il2).sqrt() + y * rr) * il2 - r1
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::SplitMix64;
    use glam::Quat;

    fn points(n: usize, seed: u64, extent: f32) -> Vec<Vec3> {
        let mut r = SplitMix64::new(seed);
        (0..n)
            .map(|_| {
                Vec3::new(
                    r.range_f32(-extent, extent),
                    r.range_f32(-extent, extent),
                    r.range_f32(-extent, extent),
                )
            })
            .collect()
    }

    fn max_gradient(s: &Sdf, extent: f32) -> f32 {
        let h = 1e-2;
        points(30_000, 99, extent)
            .into_iter()
            .map(|p| {
                let g = Vec3::new(
                    s.eval(p + Vec3::X * h) - s.eval(p - Vec3::X * h),
                    s.eval(p + Vec3::Y * h) - s.eval(p - Vec3::Y * h),
                    s.eval(p + Vec3::Z * h) - s.eval(p - Vec3::Z * h),
                );
                g.length() / (2.0 * h)
            })
            .fold(0.0, f32::max)
    }

    fn shapes() -> Vec<Sdf> {
        let c = Vec3::new(1.0, -2.0, 3.0);
        vec![
            Sdf::sphere(c, 10.0),
            Sdf::ellipsoid(c, Vec3::new(30.0, 10.0, 15.0)),
            Sdf::ellipsoid(c, Vec3::new(10.0, 10.0, 30.0)),
            Sdf::rounded_box(c, Vec3::new(10.0, 20.0, 5.0), 2.0),
            Sdf::capsule(Vec3::ZERO, Vec3::new(20.0, 5.0, 0.0), 6.0),
            Sdf::round_cone(Vec3::ZERO, Vec3::new(0.0, 25.0, 5.0), 9.0, 3.0),
            Sdf::sphere(c, 12.0).smooth_union(Sdf::sphere(-c * 4.0, 9.0), 8.0),
            Sdf::sphere(c, 20.0).smooth_subtract(Sdf::sphere(c + Vec3::X * 10.0, 9.0), 4.0),
            Sdf::sphere(Vec3::ZERO, 20.0).displace(NoiseSpec::fbm(3, 0.1, 3), 2.0),
            Sdf::rounded_box(Vec3::ZERO, Vec3::new(5.0, 10.0, 20.0), 1.0).transformed(
                Affine3A::from_rotation_translation(
                    Quat::from_rotation_y(0.6),
                    Vec3::new(4.0, 0.0, 0.0),
                ),
            ),
            Sdf::sphere(Vec3::new(15.0, 0.0, 0.0), 8.0).mirror_x(),
            // Crossing bars: the intersection of their boxes is far smaller
            // than the region where the value is small.
            Sdf::rounded_box(Vec3::ZERO, Vec3::new(40.0, 3.0, 3.0), 1.0)
                .intersect(Sdf::rounded_box(Vec3::ZERO, Vec3::new(3.0, 40.0, 3.0), 1.0)),
            Sdf::sphere(c, 15.0)
                .smooth_intersect(Sdf::half_space(Vec3::new(0.3, 1.0, 0.0), 2.0), 4.0),
            Sdf::union_all(
                (0..6).map(|i| Sdf::sphere(Vec3::new(-30.0 + 12.0 * i as f32, 0.0, 0.0), 5.0)),
            )
            .smooth_union(
                Sdf::capsule(Vec3::ZERO, Vec3::new(0.0, 30.0, 0.0), 4.0),
                6.0,
            )
            .subtract(Sdf::sphere(Vec3::new(6.0, 0.0, 0.0), 6.0))
            .smooth_subtract(Sdf::sphere(Vec3::new(-18.0, 0.0, 0.0), 4.0), 2.0),
        ]
    }

    #[test]
    fn lipschitz_bounds_hold() {
        for s in shapes() {
            let g = max_gradient(&s, 45.0);
            assert!(g <= s.lipschitz() * 1.001, "{s:?}: {g} > {}", s.lipschitz());
        }
    }

    #[test]
    fn bbox_contains_the_inside_and_bounds_the_value() {
        for s in shapes() {
            let b = s.bbox();
            for p in points(30_000, 5, 45.0) {
                let v = s.eval(p);
                if v < 0.0 {
                    assert!(b.contains(p), "{s:?}: inside point {p} outside {b:?}");
                }
                let floor = b.outside_distance(p);
                assert!(
                    v >= floor - 1e-3,
                    "{s:?}: {v} below the box bound {floor} at {p}"
                );
            }
        }
    }

    /// The plain definition of every operation, without skipping parts.
    fn reference(s: &Sdf, p: Vec3) -> f32 {
        match s {
            Sdf::Union(v) => v
                .iter()
                .fold(f32::INFINITY, |d, part| d.min(reference(&part.sdf, p))),
            Sdf::Intersection(v) => v
                .iter()
                .fold(f32::NEG_INFINITY, |d, s| d.max(reference(s, p))),
            Sdf::Subtract(a, b) => reference(a, p).max(-reference(&b.sdf, p)),
            Sdf::SmoothUnion(a, b, k) => smin(reference(&a.sdf, p), reference(&b.sdf, p), *k),
            Sdf::SmoothIntersection(a, b, k) => -smin(-reference(a, p), -reference(b, p), *k),
            Sdf::SmoothSubtract(a, b, k) => -smin(-reference(a, p), reference(&b.sdf, p), *k),
            Sdf::Offset(inner, d) => reference(inner, p) - d,
            Sdf::Displace {
                inner,
                noise,
                amplitude,
            } => reference(inner, p) - amplitude * noise.sample(p),
            Sdf::Transform {
                inner, to_local, ..
            } => reference(inner, to_local.transform_point3(p)),
            Sdf::MirrorX(inner) => reference(inner, Vec3::new(p.x.abs(), p.y, p.z)),
            leaf => leaf.eval(p),
        }
    }

    #[test]
    fn skipping_parts_does_not_change_the_value() {
        for s in shapes() {
            for p in points(20_000, 17, 50.0) {
                assert_eq!(s.eval(p), reference(&s, p), "{s:?} at {p}");
            }
        }
    }

    #[test]
    fn primitives_are_exact_where_they_should_be() {
        let s = Sdf::sphere(Vec3::ZERO, 10.0);
        assert!((s.eval(Vec3::new(13.0, 0.0, 0.0)) - 3.0).abs() < 1e-5);
        assert!((s.eval(Vec3::ZERO) + 10.0).abs() < 1e-5);

        let b = Sdf::rounded_box(Vec3::ZERO, Vec3::new(10.0, 5.0, 2.0), 0.0);
        assert!((b.eval(Vec3::new(12.0, 0.0, 0.0)) - 2.0).abs() < 1e-5);
        assert!((b.eval(Vec3::new(0.0, 0.0, 1.0)) + 1.0).abs() < 1e-5);

        let c = Sdf::capsule(Vec3::ZERO, Vec3::new(0.0, 10.0, 0.0), 2.0);
        assert!((c.eval(Vec3::new(5.0, 5.0, 0.0)) - 3.0).abs() < 1e-5);
        assert!((c.eval(Vec3::new(0.0, 15.0, 0.0)) - 3.0).abs() < 1e-5);

        // A round cone with equal radii is a capsule.
        let rc = Sdf::round_cone(Vec3::ZERO, Vec3::new(0.0, 10.0, 0.0), 2.0, 2.0);
        for p in points(1000, 3, 20.0) {
            assert!((rc.eval(p) - c.eval(p)).abs() < 1e-3, "{p}");
        }
        // Its ends are spheres of the end radii.
        let rc = Sdf::round_cone(Vec3::ZERO, Vec3::new(0.0, 20.0, 0.0), 6.0, 2.0);
        assert!((rc.eval(Vec3::new(0.0, -10.0, 0.0)) - 4.0).abs() < 1e-3);
        assert!((rc.eval(Vec3::new(0.0, 30.0, 0.0)) - 8.0).abs() < 1e-3);
    }

    #[test]
    fn ellipsoid_distance_is_exact() {
        let e = Sdf::ellipsoid(Vec3::ZERO, Vec3::new(30.0, 20.0, 10.0));
        for (p, d) in [
            (Vec3::new(32.0, 0.0, 0.0), 2.0),
            (Vec3::new(0.0, 18.0, 0.0), -2.0),
            (Vec3::new(0.0, 0.0, 11.0), 1.0),
            (Vec3::ZERO, -10.0),
            // Medial case: on the long axis, the short axis is nearest.
            (Vec3::new(5.0, 0.0, 0.0), -9.842),
        ] {
            assert!((e.eval(p) - d).abs() < 0.02, "{p}: {} vs {d}", e.eval(p));
        }
        // A sphere-shaped ellipsoid matches the sphere everywhere.
        let round = Sdf::ellipsoid(Vec3::ZERO, Vec3::splat(12.0));
        let sphere = Sdf::sphere(Vec3::ZERO, 12.0);
        for p in points(5000, 21, 30.0) {
            assert!((round.eval(p) - sphere.eval(p)).abs() < 1e-3, "{p}");
        }
        // The closest point really is on the surface at the returned distance:
        // brute force over a dense surface sampling.
        let r = Vec3::new(30.0, 20.0, 10.0);
        let surface: Vec<Vec3> = (0..400)
            .flat_map(|a| (0..200).map(move |b| (a, b)))
            .map(|(a, b)| {
                let th = a as f32 / 400.0 * std::f32::consts::TAU;
                let ph = b as f32 / 199.0 * std::f32::consts::PI;
                Vec3::new(ph.sin() * th.cos(), ph.sin() * th.sin(), ph.cos()) * r
            })
            .collect();
        for p in points(200, 8, 35.0) {
            let brute = surface
                .iter()
                .map(|s| (*s - p).length())
                .fold(f32::MAX, f32::min);
            let d = e.eval(p).abs();
            assert!(d <= brute + 1e-3, "{p}: {d} > {brute}");
            assert!(brute - d < 0.35, "{p}: {d} vs {brute}");
        }
    }

    #[test]
    fn combinators_behave() {
        let a = Sdf::sphere(Vec3::ZERO, 10.0);
        let b = Sdf::sphere(Vec3::new(8.0, 0.0, 0.0), 5.0);
        let p = Vec3::new(9.0, 0.0, 0.0); // inside b, inside a
        assert!(a.clone().subtract(b.clone()).eval(p) > 0.0);
        assert!(a.clone().intersect(b.clone()).eval(p) < 0.0);
        assert!(a.clone().union(b.clone()).eval(Vec3::new(12.0, 0.0, 0.0)) < 0.0);
        // Offsets move the surface by the given distance.
        assert!((a.clone().offset(3.0).eval(Vec3::new(13.0, 0.0, 0.0))).abs() < 1e-5);
        // A smooth union fills the crease between its parts.
        let crease = Vec3::new(5.0, 6.0, 0.0);
        let hard = a.clone().union(b.clone()).eval(crease);
        let soft = a.smooth_union(b, 6.0).eval(crease);
        assert!(soft < hard);
    }

    #[test]
    fn mirror_makes_a_symmetric_pair() {
        let s = Sdf::sphere(Vec3::new(20.0, 0.0, 0.0), 5.0).mirror_x();
        assert!(s.eval(Vec3::new(20.0, 0.0, 0.0)) < 0.0);
        assert!(s.eval(Vec3::new(-20.0, 0.0, 0.0)) < 0.0);
        assert!(s.eval(Vec3::ZERO) > 0.0);
    }
}
