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

use std::sync::Arc;

use crate::aabb::Aabb;
use crate::bound_grid::{BoundGrid, GridCache};
use crate::contour_stack::ContourStack;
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
    /// A cylinder along local `z`, centred on the origin: radius `radius`,
    /// `z` from `−half_height` to `half_height`. Exact.
    CappedCylinder {
        radius: f32,
        half_height: f32,
    },
    /// A cone frustum along local `z`, centred on the origin: radius
    /// `r_bottom` at `z = −half_height`, `r_top` at `+half_height` (0: a
    /// cone). Exact (after Inigo Quilez).
    CappedCone {
        half_height: f32,
        r_bottom: f32,
        r_top: f32,
    },
    /// A torus about local `z`: a tube of radius `minor` swept along the
    /// circle of radius `major` in the `xy` plane. Exact.
    Torus {
        major: f32,
        minor: f32,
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
    /// A shell `2 · half` thick centred on the surface: `|f| − half`.
    Shell(Box<Sdf>, f32),
    /// Moves the surface outward by `amplitude · noise(p)`.
    Displace {
        inner: Box<Sdf>,
        noise: NoiseSpec,
        amplitude: f32,
    },
    /// A sheet `halfwidth` thick along the zero set of a noise field,
    /// everywhere: `|n(p)| / L_n − halfwidth`. Cut it to a region.
    NoiseSheet {
        noise: NoiseSpec,
        halfwidth: f32,
    },
    /// `inner` moved along `x` by `amplitude · noise(0, y, z)`: a
    /// midline sheet that meanders.
    WarpX {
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
    /// Planar contours as a stack of slabs, in their plane frame
    /// (plan-90 §3.3). Shared: the data can be large.
    ContourStack(Arc<ContourStack>),
}

/// An operand of a union or a subtraction with its bounding box, so the
/// operation can skip it where it cannot matter.
#[derive(Clone, Debug)]
pub struct Part {
    pub sdf: Sdf,
    pub bbox: Aabb,
    /// Tight lower bounds inside the box, for an expensive part
    /// ([`Sdf::accelerate`]).
    pub grid: Option<Arc<BoundGrid>>,
}

impl Part {
    fn new(sdf: Sdf) -> Self {
        let bbox = sdf.bbox();
        Self {
            sdf,
            bbox,
            grid: None,
        }
    }

    fn accelerate(&mut self, h: f32, cache: &mut GridCache) {
        self.sdf.accelerate(h, cache);
        if self.sdf.cost() >= ACCELERATE_COST {
            self.grid = cache.get(&self.sdf, self.bbox, h);
        }
    }

    fn boxed(sdf: Sdf) -> Box<Self> {
        Box::new(Self::new(sdf))
    }

    /// The operand of a smooth union to evaluate first (`smin` is
    /// symmetric, so the order changes no value): the one with the nearer
    /// box (cheap), and where `p` lies in both boxes, the one with the lower
    /// grid bound. A point deep in a long chain's last operand then settles
    /// there, without the rest of the chain.
    #[inline]
    fn nearer<'a>(a: &'a Part, b: &'a Part, p: Vec3) -> (&'a Part, &'a Part) {
        let (da, db) = (a.bbox.outside_distance(p), b.bbox.outside_distance(p));
        let a_first = if da == f32::NEG_INFINITY && db == f32::NEG_INFINITY {
            a.floor(p) <= b.floor(p)
        } else {
            da <= db
        };
        if a_first { (a, b) } else { (b, a) }
    }

    /// A lower bound on the part's value at `p`.
    #[inline]
    fn floor(&self, p: Vec3) -> f32 {
        let outside = self.bbox.outside_distance(p);
        match &self.grid {
            Some(g) if outside == f32::NEG_INFINITY => g.lower(p),
            _ => outside,
        }
    }
}

/// Parts at least this expensive ([`Sdf::cost`]) get a [`BoundGrid`].
pub const ACCELERATE_COST: u32 = 8;

impl Sdf {
    /// A rough evaluation cost: ellipsoids (Newton) and noise count most.
    pub fn cost(&self) -> u32 {
        match self {
            Sdf::Ellipsoid { .. } | Sdf::NoiseSheet { .. } => 5,
            Sdf::Sphere { .. }
            | Sdf::RoundedBox { .. }
            | Sdf::Capsule { .. }
            | Sdf::RoundCone { .. }
            | Sdf::CappedCylinder { .. }
            | Sdf::CappedCone { .. }
            | Sdf::Torus { .. }
            | Sdf::HalfSpace { .. } => 1,
            Sdf::Union(v) => v.iter().map(|p| p.sdf.cost()).sum::<u32>() + 1,
            Sdf::Intersection(v) => v.iter().map(Sdf::cost).sum::<u32>() + 1,
            Sdf::Subtract(a, b) | Sdf::SmoothSubtract(a, b, _) => a.cost() + b.sdf.cost() + 1,
            Sdf::SmoothUnion(a, b, _) => a.sdf.cost() + b.sdf.cost() + 1,
            Sdf::SmoothIntersection(a, b, _) => a.cost() + b.cost() + 1,
            Sdf::Offset(inner, _)
            | Sdf::Shell(inner, _)
            | Sdf::Transform { inner, .. }
            | Sdf::MirrorX(inner) => inner.cost() + 1,
            Sdf::Displace { inner, .. } | Sdf::WarpX { inner, .. } => inner.cost() + 5,
            // Bucketed edge lookups over several slabs: worth a bound grid.
            Sdf::ContourStack(_) => ACCELERATE_COST,
        }
    }

    /// Give every expensive operand of a union or subtraction, at any
    /// depth, a [`BoundGrid`] with spacing `h` mm. The function does not
    /// change; operands that cannot matter at a point are skipped more
    /// often.
    pub fn accelerate(&mut self, h: f32, cache: &mut GridCache) {
        match self {
            Sdf::Union(v) => v.iter_mut().for_each(|p| p.accelerate(h, cache)),
            Sdf::Intersection(v) => v.iter_mut().for_each(|s| s.accelerate(h, cache)),
            Sdf::Subtract(a, b) | Sdf::SmoothSubtract(a, b, _) => {
                a.accelerate(h, cache);
                b.accelerate(h, cache);
            }
            Sdf::SmoothUnion(a, b, _) => {
                a.accelerate(h, cache);
                b.accelerate(h, cache);
            }
            Sdf::SmoothIntersection(a, b, _) => {
                a.accelerate(h, cache);
                b.accelerate(h, cache);
            }
            Sdf::Offset(inner, _)
            | Sdf::Shell(inner, _)
            | Sdf::Transform { inner, .. }
            | Sdf::MirrorX(inner)
            | Sdf::Displace { inner, .. }
            | Sdf::WarpX { inner, .. } => inner.accelerate(h, cache),
            _ => {}
        }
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

    /// A cylinder of radius `r` and height `h` along local `z`, centred on
    /// the origin.
    pub fn capped_cylinder(r: f32, h: f32) -> Sdf {
        Sdf::CappedCylinder {
            radius: r,
            half_height: h / 2.0,
        }
    }

    /// A cone frustum of height `h` along local `z`, centred on the origin:
    /// radius `r_bottom` at its base (`z = −h/2`), `r_top` at its top (0 for
    /// a cone with its apex at `z = h/2`).
    pub fn capped_cone(h: f32, r_bottom: f32, r_top: f32) -> Sdf {
        Sdf::CappedCone {
            half_height: h / 2.0,
            r_bottom,
            r_top,
        }
    }

    /// A torus about local `z` (major radius `major`, tube radius `minor`).
    pub fn torus(major: f32, minor: f32) -> Sdf {
        Sdf::Torus { major, minor }
    }

    /// A rectangular frustum of height `h` along local `z`, centred on the
    /// origin: `bottom` (width along `x`, depth along `y`) at `z = −h/2`,
    /// `top` at `z = h/2` (`[0, 0]` for a pyramid). The intersection of its
    /// six face planes and its bounding box: exact inside, a lower bound
    /// outside, Lipschitz 1.
    pub fn frustum(h: f32, bottom: [f32; 2], top: [f32; 2]) -> Sdf {
        let half = h / 2.0;
        let mut parts = vec![Sdf::rounded_box(
            Vec3::ZERO,
            Vec3::new(
                bottom[0].max(top[0]) / 2.0,
                bottom[1].max(top[1]) / 2.0,
                half,
            ),
            0.0,
        )];
        // |x| ≤ a + b·z on each slanted pair: the half-width is the mean at
        // z = 0 and changes by (top − bottom) / 2 over the height.
        for (axis, (wb, wt)) in [
            (Vec3::X, (bottom[0], top[0])),
            (Vec3::Y, (bottom[1], top[1])),
        ] {
            let a = (wb + wt) / 4.0;
            let b = (wt - wb) / (2.0 * h);
            let len = (1.0 + b * b).sqrt();
            for sign in [1.0, -1.0] {
                parts.push(Sdf::HalfSpace {
                    normal: (axis * sign - Vec3::Z * b) / len,
                    offset: a / len,
                });
            }
        }
        Sdf::Intersection(parts)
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

    /// A shell `2 · half` mm thick around the surface (one evaluation,
    /// where `offset(h).subtract(offset(−h))` takes two).
    pub fn shell(self, half: f32) -> Sdf {
        Sdf::Shell(Box::new(self), half)
    }

    pub fn displace(self, noise: NoiseSpec, amplitude: f32) -> Sdf {
        Sdf::Displace {
            inner: Box::new(self),
            noise,
            amplitude,
        }
    }

    /// Shift along `x` by `amplitude · noise(0, y, z)`.
    pub fn warp_x(self, noise: NoiseSpec, amplitude: f32) -> Sdf {
        Sdf::WarpX {
            inner: Box::new(self),
            noise,
            amplitude,
        }
    }

    /// Sheets along the zero set of `noise` (cell walls, septa).
    pub fn noise_sheet(noise: NoiseSpec, halfwidth: f32) -> Sdf {
        Sdf::NoiseSheet { noise, halfwidth }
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
            Sdf::CappedCylinder {
                radius,
                half_height,
            } => {
                let d = glam::Vec2::new(p.truncate().length() - radius, p.z.abs() - half_height);
                d.max_element().min(0.0) + d.max(glam::Vec2::ZERO).length()
            }
            Sdf::CappedCone {
                half_height,
                r_bottom,
                r_top,
            } => capped_cone(p, *half_height, *r_bottom, *r_top),
            Sdf::Torus { major, minor } => {
                glam::Vec2::new(p.truncate().length() - major, p.z).length() - minor
            }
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
                let (near, far) = Part::nearer(a, b, p);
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
            Sdf::Shell(inner, half) => inner.eval(p).abs() - half,
            Sdf::Displace {
                inner,
                noise,
                amplitude,
            } => inner.eval(p) - amplitude * noise.sample(p),
            Sdf::NoiseSheet { noise, halfwidth } => {
                noise.sample(p).abs() / noise.lipschitz() - halfwidth
            }
            Sdf::WarpX {
                inner,
                noise,
                amplitude,
            } => inner.eval(p - Vec3::X * (amplitude * noise.sample(Vec3::new(0.0, p.y, p.z)))),
            Sdf::Transform {
                inner, to_local, ..
            } => inner.eval(to_local.transform_point3(p)),
            Sdf::MirrorX(inner) => inner.eval(Vec3::new(p.x.abs(), p.y, p.z)),
            Sdf::ContourStack(s) => s.eval(p),
        }
    }

    /// `max(f(p), −c)`, the same bit for bit, but cheaper: evaluation
    /// stops as soon as `p` is proven more than `c` deep inside. A node
    /// whose value only matters near its surface (for layers under it, for
    /// culling) never needs more.
    pub fn eval_clamped(&self, p: Vec3, c: f32) -> f32 {
        match self {
            Sdf::Ellipsoid { center, radii } => {
                // (k − 1) · min r is 1-Lipschitz and zero on the surface, so
                // its size never exceeds the distance: deep inside, no
                // Newton. (Only inside: an offset may pass a negative c.)
                let k = ((p - *center) / *radii).length();
                if c > 0.0 && (1.0 - k) * radii.min_element() >= c {
                    return -c;
                }
                ellipsoid_distance(p - *center, *radii).max(-c)
            }
            Sdf::Union(v) => {
                let mut d = f32::INFINITY;
                for part in v.iter().filter(|part| part.bbox.contains(p)) {
                    d = d.min(part.sdf.eval_clamped(p, c));
                    if d <= -c {
                        return -c;
                    }
                }
                for part in v.iter().filter(|part| !part.bbox.contains(p)) {
                    if part.floor(p) < d {
                        d = d.min(part.sdf.eval_clamped(p, c));
                    }
                }
                d.max(-c)
            }
            Sdf::Intersection(v) => v.iter().fold(-c, |d, s| d.max(s.eval_clamped(p, c))),
            Sdf::Subtract(a, b) => {
                let x = a.eval_clamped(p, c);
                if -b.floor(p) <= x {
                    x
                } else {
                    x.max(-b.sdf.eval(p))
                }
            }
            Sdf::SmoothUnion(a, b, k) => {
                // smin(x, y) ≤ min(x, y): either part at or below −c settles it.
                let (near, far) = Part::nearer(a, b, p);
                let x = near.sdf.eval_clamped(p, c);
                if x <= -c {
                    return -c;
                }
                if far.floor(p) >= x + k {
                    return x;
                }
                let y = far.sdf.eval_clamped(p, c);
                if y <= -c {
                    return -c;
                }
                smin(x, y, *k).max(-c)
            }
            Sdf::SmoothIntersection(a, b, k) => {
                // −smin(−x, −y) ≤ max(x, y) + k/4.
                let x = a.eval_clamped(p, c + k / 4.0);
                let y = b.eval_clamped(p, c + k / 4.0);
                if x <= -(c + k / 4.0) && y <= -(c + k / 4.0) {
                    return -c;
                }
                // At least one is exact; recompute the other exactly if it
                // was clamped (it then only matters through the blend).
                let x = if x <= -(c + k / 4.0) { a.eval(p) } else { x };
                let y = if y <= -(c + k / 4.0) { b.eval(p) } else { y };
                (-smin(-x, -y, *k)).max(-c)
            }
            Sdf::SmoothSubtract(a, b, k) => {
                // −smin(−x, y) ≤ max(x, −y) + k/4: both terms at or below
                // −(c + k/4) settle it.
                let cc = c + k / 4.0;
                let x = a.eval_clamped(p, cc);
                if x <= -cc && b.floor(p) >= cc {
                    return -c;
                }
                let x = -if x <= -cc { a.eval(p) } else { x };
                if b.floor(p) >= x + k {
                    (-x).max(-c)
                } else {
                    (-smin(x, b.sdf.eval(p), *k)).max(-c)
                }
            }
            Sdf::Offset(inner, d) => inner.eval_clamped(p, c - d) - d,
            Sdf::Displace {
                inner,
                noise,
                amplitude,
            } => {
                let a = amplitude.abs();
                let x = inner.eval_clamped(p, c + a);
                if x <= -(c + a) {
                    return -c;
                }
                (x - amplitude * noise.sample(p)).max(-c)
            }
            Sdf::Transform {
                inner, to_local, ..
            } => inner.eval_clamped(to_local.transform_point3(p), c),
            Sdf::MirrorX(inner) => inner.eval_clamped(Vec3::new(p.x.abs(), p.y, p.z), c),
            Sdf::ContourStack(s) => s.eval_clamped(p, c),
            _ => self.eval(p).max(-c),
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
            | Sdf::CappedCylinder { .. }
            | Sdf::CappedCone { .. }
            | Sdf::Torus { .. }
            | Sdf::HalfSpace { .. }
            | Sdf::NoiseSheet { .. }
            | Sdf::ContourStack(_) => 1.0,
            Sdf::Union(v) => v.iter().map(|p| p.sdf.lipschitz()).fold(1.0, f32::max),
            Sdf::Intersection(v) => v.iter().map(Sdf::lipschitz).fold(1.0, f32::max),
            // The polynomial smooth min is a convex combination of its
            // arguments' gradients, so it never exceeds the larger bound.
            Sdf::Subtract(a, b) | Sdf::SmoothSubtract(a, b, _) => {
                a.lipschitz().max(b.sdf.lipschitz())
            }
            Sdf::SmoothUnion(a, b, _) => a.sdf.lipschitz().max(b.sdf.lipschitz()),
            Sdf::SmoothIntersection(a, b, _) => a.lipschitz().max(b.lipschitz()),
            Sdf::Offset(inner, _)
            | Sdf::Shell(inner, _)
            | Sdf::Transform { inner, .. }
            | Sdf::MirrorX(inner) => inner.lipschitz(),
            Sdf::Displace {
                inner,
                noise,
                amplitude,
            } => inner.lipschitz() + amplitude.abs() * noise.lipschitz(),
            // The shifted point's Jacobian is I − a·x̂ ⊗ ∇n: norm ≤ 1 + a·L_n.
            Sdf::WarpX {
                inner,
                noise,
                amplitude,
            } => inner.lipschitz() * (1.0 + amplitude.abs() * noise.lipschitz()),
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
            Sdf::CappedCylinder {
                radius,
                half_height,
            } => Aabb::around(Vec3::ZERO, Vec3::new(*radius, *radius, *half_height)),
            Sdf::CappedCone {
                half_height,
                r_bottom,
                r_top,
            } => {
                let r = r_bottom.max(*r_top);
                Aabb::around(Vec3::ZERO, Vec3::new(r, r, *half_height))
            }
            Sdf::Torus { major, minor } => {
                Aabb::around(Vec3::ZERO, Vec3::new(major + minor, major + minor, *minor))
            }
            Sdf::HalfSpace { .. } | Sdf::NoiseSheet { .. } => Aabb::INFINITE,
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
            Sdf::Shell(inner, half) => inner.bbox().grow(half.abs()),
            Sdf::Displace {
                inner, amplitude, ..
            } => inner.bbox().grow(amplitude.abs()),
            Sdf::WarpX {
                inner, amplitude, ..
            } => {
                let b = inner.bbox();
                if b.is_empty() {
                    return b;
                }
                let a = Vec3::X * amplitude.abs();
                Aabb::new(b.min - a, b.max + a)
            }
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
            Sdf::ContourStack(s) => s.bbox(),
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
        // G and G' share the quotients a_i = e_i y_i / (t + e_i²).
        let (mut gt, mut dg) = (-1.0, 0.0);
        for i in 0..3 {
            let inv = 1.0 / (t + e2[i]);
            let a2 = (ey[i] * inv).powi(2);
            gt += a2;
            dg -= 2.0 * a2 * inv;
        }
        if gt <= 0.0 {
            break;
        }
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

/// Exact distance to a capped cone along `z` (after Inigo Quilez): radius
/// `r1` at `z = −h`, `r2` at `z = h`.
fn capped_cone(p: Vec3, h: f32, r1: f32, r2: f32) -> f32 {
    use glam::Vec2;
    let q = Vec2::new(p.truncate().length(), p.z);
    let k1 = Vec2::new(r2, h);
    let k2 = Vec2::new(r2 - r1, 2.0 * h);
    let ca = Vec2::new(
        q.x - q.x.min(if q.y < 0.0 { r1 } else { r2 }),
        q.y.abs() - h,
    );
    let cb = q - k1 + k2 * ((k1 - q).dot(k2) / k2.length_squared()).clamp(0.0, 1.0);
    let s = if cb.x < 0.0 && ca.y < 0.0 { -1.0 } else { 1.0 };
    s * ca.length_squared().min(cb.length_squared()).sqrt()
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
            Sdf::rounded_box(Vec3::ZERO, Vec3::new(1.5, 30.0, 30.0), 0.5)
                .warp_x(NoiseSpec::fbm(5, 1.0 / 20.0, 2), 4.0),
            Sdf::ellipsoid(c, Vec3::new(30.0, 20.0, 12.0)).shell(1.5),
            Sdf::ellipsoid(c, Vec3::new(25.0, 15.0, 10.0)).offset(6.0),
            Sdf::capped_cylinder(12.0, 30.0),
            Sdf::capped_cone(30.0, 15.0, 0.0),
            Sdf::capped_cone(24.0, 6.0, 14.0).transformed(Affine3A::from_rotation_translation(
                Quat::from_rotation_x(0.7),
                Vec3::new(3.0, -4.0, 2.0),
            )),
            Sdf::torus(20.0, 6.0),
            Sdf::frustum(30.0, [30.0, 20.0], [0.0, 0.0]),
            Sdf::frustum(25.0, [30.0, 20.0], [12.0, 26.0]),
            Sdf::ellipsoid(c, Vec3::new(25.0, 15.0, 10.0))
                .offset(-3.0)
                .smooth_union(Sdf::ellipsoid(-c, Vec3::new(10.0, 20.0, 8.0)), 6.0)
                .displace(NoiseSpec::fbm(2, 0.1, 2), 1.5),
            contour_stack(),
            contour_stack().offset(-2.0),
        ]
    }

    /// A tilted stack of an octagon with a square hole on some planes, a
    /// plane skipped, and a small clamp so the cap shows.
    fn contour_stack() -> Sdf {
        use crate::contour_stack::{ContourStackInput, PlaneFrame, RoiContours};
        let octagon: Vec<[f64; 2]> = (0..8)
            .map(|i| {
                let t = (i as f64 + 0.5) * std::f64::consts::TAU / 8.0;
                [20.0 * t.cos(), 14.0 * t.sin()]
            })
            .collect();
        let hole = vec![[-4.0, -4.0], [4.0, -4.0], [4.0, 4.0], [-4.0, 4.0]];
        let planes: Vec<f64> = vec![-16.0, -12.0, -9.0, -5.0, 0.0, 3.0, 6.0, 10.0, 15.0];
        let loops_per_plane = (0..planes.len())
            .filter(|&k| k != 5)
            .map(|k| {
                let mut ls = vec![octagon.clone()];
                if (2..7).contains(&k) {
                    ls.push(hole.clone());
                }
                (k, ls)
            })
            .collect();
        ContourStackInput {
            frame: PlaneFrame::new(
                glam::DVec3::new(0.3, -0.2, 1.0),
                glam::DVec3::new(2.0, 1.0, -1.0),
            )
            .unwrap(),
            planes,
            single_plane_mm: 1.0,
            rois: vec![RoiContours { loops_per_plane }],
        }
        .shapes(12.0)
        .remove(0)
    }

    #[test]
    fn lipschitz_bounds_hold() {
        // Frusta and contour stacks: see `frusta_are_lipschitz_one` and
        // `contour_stacks_are_lipschitz_one`.
        let frustum = |s: &Sdf| matches!(s, Sdf::Intersection(v) if v.iter().any(|p| matches!(p, Sdf::HalfSpace { .. })));
        fn stack(s: &Sdf) -> bool {
            match s {
                Sdf::ContourStack(_) => true,
                Sdf::Transform { inner, .. } | Sdf::Offset(inner, _) => stack(inner),
                _ => false,
            }
        }
        for s in shapes().into_iter().filter(|s| !frustum(s) && !stack(s)) {
            let g = max_gradient(&s, 45.0);
            assert!(g <= s.lipschitz() * 1.001, "{s:?}: {g} > {}", s.lipschitz());
        }
    }

    /// Lipschitz by its definition, on pairs of points: a pyramid's apex
    /// creases fool the gradient estimate of `lipschitz_bounds_hold`.
    #[test]
    fn frusta_are_lipschitz_one() {
        let mut r = SplitMix64::new(12);
        for s in [
            Sdf::frustum(30.0, [30.0, 20.0], [0.0, 0.0]),
            Sdf::frustum(25.0, [30.0, 20.0], [12.0, 26.0]),
            Sdf::frustum(10.0, [4.0, 30.0], [30.0, 4.0]),
        ] {
            for a in points(20_000, 13, 40.0) {
                let b = a + Vec3::new(
                    r.range_f32(-3.0, 3.0),
                    r.range_f32(-3.0, 3.0),
                    r.range_f32(-3.0, 3.0),
                );
                let (fa, fb) = (s.eval(a), s.eval(b));
                assert!(
                    (fa - fb).abs() <= (a - b).length() * 1.0001 + 1e-4,
                    "{a} {b}"
                );
            }
        }
    }

    /// The same for contour stacks, whose many creases (slab faces, the
    /// minimum over slabs and edges) fool the gradient estimate too: at
    /// the estimate's own step and at 3 mm.
    #[test]
    fn contour_stacks_are_lipschitz_one() {
        let mut r = SplitMix64::new(14);
        for s in [contour_stack(), contour_stack().offset(-2.0)] {
            for step in [0.02, 3.0] {
                for a in points(40_000, 15, 45.0) {
                    let b = a + Vec3::new(
                        r.range_f32(-step, step),
                        r.range_f32(-step, step),
                        r.range_f32(-step, step),
                    );
                    let (fa, fb) = (s.eval(a), s.eval(b));
                    assert!(
                        (fa - fb).abs() <= (a - b).length() * 1.0001 + 2e-5,
                        "{a} {b}: {fa} {fb}"
                    );
                }
            }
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
            Sdf::Shell(inner, half) => reference(inner, p).abs() - half,
            Sdf::Displace {
                inner,
                noise,
                amplitude,
            } => reference(inner, p) - amplitude * noise.sample(p),
            Sdf::Transform {
                inner, to_local, ..
            } => reference(inner, to_local.transform_point3(p)),
            Sdf::MirrorX(inner) => reference(inner, Vec3::new(p.x.abs(), p.y, p.z)),
            Sdf::WarpX {
                inner,
                noise,
                amplitude,
            } => reference(
                inner,
                p - Vec3::X * (amplitude * noise.sample(Vec3::new(0.0, p.y, p.z))),
            ),
            leaf => leaf.eval(p),
        }
    }

    #[test]
    fn accelerated_shapes_have_the_same_values() {
        for s in shapes() {
            let mut fast = s.clone();
            fast.accelerate(2.0, &mut GridCache::default());
            for p in points(20_000, 31, 50.0) {
                assert_eq!(fast.eval(p), s.eval(p), "{s:?} at {p}");
                assert_eq!(
                    fast.eval_clamped(p, 3.0),
                    s.eval_clamped(p, 3.0),
                    "{s:?} at {p}"
                );
            }
        }
    }

    #[test]
    fn bound_grids_bound_from_below() {
        for s in shapes() {
            let Some(g) = BoundGrid::build(&s, s.bbox(), 3.0) else {
                continue;
            };
            for p in points(20_000, 37, 50.0) {
                assert!(g.lower(p) <= s.eval(p), "{s:?} at {p}");
            }
        }
    }

    #[test]
    fn clamped_evaluation_is_the_clamped_value() {
        for s in shapes() {
            for p in points(20_000, 23, 50.0) {
                for c in [-4.0, -0.5, 0.5, 3.0, 10.0, 40.0] {
                    assert_eq!(
                        s.eval_clamped(p, c),
                        s.eval(p).max(-c),
                        "{s:?} at {p}, c {c}"
                    );
                }
            }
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
