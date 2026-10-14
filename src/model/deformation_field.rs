//! Deformation vector fields of a Deformable Spatial Registration (plan-51,
//! IHE-RO DRRO).
//!
//! For a point `x` in the *Registered* frame (patient mm) DRRO §7.4.1.2 maps
//!
//! ```text
//! x_source = M_pre · x + Δ(x)
//! ```
//!
//! where Δ is interpolated **at `x`** on a grid that lives in the Registered
//! frame. This is a pull-back: warping Source pixels onto the Registered grid
//! needs only this forward evaluation. `M_pre` maps Registered → Source — the
//! opposite direction of a rigid REG matrix — and is used as-is, never
//! inverted.
//!
//! Pure and UI-independent: the DICOM parsing lives in
//! `app::deformable_reg`.

use std::sync::Arc;

use super::matrix4::{Mat4, mat_mul, transform_point};

/// Geometry of a `DeformableRegistrationGridSequence` item.
///
/// Grid point `(i, j, k)` sits at
/// `origin + i·res[0]·row + j·res[1]·col + k·res[2]·normal`: `row` is the
/// direction of increasing `i` (IOP's first triplet), `col` that of
/// increasing `j` (IOP's second), `normal = row × col`.
#[derive(Debug, Clone, PartialEq)]
pub struct DeformationGrid {
    pub origin: [f32; 3],
    pub row: [f32; 3],
    pub col: [f32; 3],
    pub normal: [f32; 3],
    /// `(nx, ny, nz)` — `GridDimensions`.
    pub dims: [usize; 3],
    /// `(rx, ry, rz)` mm — `GridResolution`.
    pub res: [f32; 3],
}

impl DeformationGrid {
    /// Build from IPP, IOP, dimensions and resolution. `None` when the IOP
    /// vectors are degenerate or a resolution is not positive.
    pub fn new(ipp: [f32; 3], iop: [f32; 6], dims: [usize; 3], res: [f32; 3]) -> Option<Self> {
        let row = normalize([iop[0], iop[1], iop[2]])?;
        let col = normalize([iop[3], iop[4], iop[5]])?;
        let normal = normalize(cross(row, col))?;
        if res.iter().any(|r| !(r.is_finite() && *r > 0.0)) || dims.contains(&0) {
            return None;
        }
        Some(Self {
            origin: ipp,
            row,
            col,
            normal,
            dims,
            res,
        })
    }

    pub fn n_points(&self) -> usize {
        self.dims[0] * self.dims[1] * self.dims[2]
    }

    /// Patient-mm position of grid point `(i, j, k)`.
    pub fn point(&self, i: usize, j: usize, k: usize) -> [f32; 3] {
        let (a, b, c) = (
            i as f32 * self.res[0],
            j as f32 * self.res[1],
            k as f32 * self.res[2],
        );
        std::array::from_fn(|n| {
            self.origin[n] + a * self.row[n] + b * self.col[n] + c * self.normal[n]
        })
    }

    /// Fractional grid index `(i, j, k)` of a patient-mm point. The axes are
    /// orthonormal, so projecting onto each is exact.
    pub fn to_index(&self, p: [f32; 3]) -> [f32; 3] {
        let d = [
            p[0] - self.origin[0],
            p[1] - self.origin[1],
            p[2] - self.origin[2],
        ];
        [
            dot(d, self.row) / self.res[0],
            dot(d, self.col) / self.res[1],
            dot(d, self.normal) / self.res[2],
        ]
    }

    /// The opposite corner, grid point `(nx-1, ny-1, nz-1)`.
    pub fn far_corner(&self) -> [f32; 3] {
        self.point(self.dims[0] - 1, self.dims[1] - 1, self.dims[2] - 1)
    }

    /// The eight corner grid points — the box Δ is defined in. Corner `c` is
    /// at the far end of axis `k` when bit `k` of `c` is set.
    pub fn corners(&self) -> [[f32; 3]; 8] {
        std::array::from_fn(|c| {
            let at = |k: usize| {
                if c & (1 << k) != 0 {
                    self.dims[k] - 1
                } else {
                    0
                }
            };
            self.point(at(0), at(1), at(2))
        })
    }
}

/// A displacement vector per grid point, `x` fastest, then `y`, then `z` —
/// the layout of `VectorGridData` (0064,0009). Vectors may be NaN.
#[derive(Debug, Clone)]
pub struct DeformationField {
    pub grid: DeformationGrid,
    pub vectors: Vec<[f32; 3]>,
}

/// Summary of a field for the Overlay pane.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct FieldStats {
    pub max_mm: f32,
    pub mean_mm: f32,
    /// Grid points with any non-finite component.
    pub nan_count: usize,
}

impl DeformationField {
    /// `vectors.len()` must equal the grid's point count.
    pub fn new(grid: DeformationGrid, vectors: Vec<[f32; 3]>) -> Result<Self, String> {
        if vectors.len() != grid.n_points() {
            return Err(format!(
                "Vector Grid Data holds {} vectors, the grid {}×{}×{} needs {}",
                vectors.len(),
                grid.dims[0],
                grid.dims[1],
                grid.dims[2],
                grid.n_points()
            ));
        }
        Ok(Self { grid, vectors })
    }

    fn at(&self, i: usize, j: usize, k: usize) -> [f32; 3] {
        let [nx, ny, _] = self.grid.dims;
        self.vectors[(k * ny + j) * nx + i]
    }

    /// Trilinear Δ at a Registered patient-mm point. `None` outside the grid
    /// or when a contributing corner is not finite: out-of-grid is "no data",
    /// never extrapolated and never Δ = 0.
    pub fn displacement(&self, p: [f32; 3]) -> Option<[f32; 3]> {
        let f = self.grid.to_index(p);
        let mut lo = [0usize; 3];
        let mut t = [0f32; 3];
        for a in 0..3 {
            let n = self.grid.dims[a];
            // A small tolerance keeps points exactly on the last plane (float
            // noise) inside; a one-point axis only admits its own plane.
            const EPS: f32 = 1e-4;
            let x = f[a];
            if !(x >= -EPS && x <= (n - 1) as f32 + EPS) {
                return None;
            }
            let x = x.clamp(0.0, (n - 1) as f32);
            let base = (x.floor() as usize).min(n.saturating_sub(2));
            lo[a] = base;
            t[a] = if n == 1 { 0.0 } else { x - base as f32 };
        }
        let hi = |a: usize| (lo[a] + 1).min(self.grid.dims[a] - 1);
        let mut out = [0f32; 3];
        for dk in 0..2 {
            let (k, wk) = if dk == 0 {
                (lo[2], 1.0 - t[2])
            } else {
                (hi(2), t[2])
            };
            for dj in 0..2 {
                let (j, wj) = if dj == 0 {
                    (lo[1], 1.0 - t[1])
                } else {
                    (hi(1), t[1])
                };
                for di in 0..2 {
                    let (i, wi) = if di == 0 {
                        (lo[0], 1.0 - t[0])
                    } else {
                        (hi(0), t[0])
                    };
                    let w = wi * wj * wk;
                    let v = self.at(i, j, k);
                    // A NaN corner poisons the sample even at weight 0: the
                    // producer said "no vector here", and blending across it
                    // would invent one at the cell border.
                    if !(v[0].is_finite() && v[1].is_finite() && v[2].is_finite()) {
                        return None;
                    }
                    if w != 0.0 {
                        for n in 0..3 {
                            out[n] += w * v[n];
                        }
                    }
                }
            }
        }
        Some(out)
    }

    pub fn stats(&self) -> FieldStats {
        let mut max = 0f32;
        let mut sum = 0f64;
        let mut finite = 0usize;
        let mut nan_count = 0usize;
        for v in &self.vectors {
            if v.iter().all(|c| c.is_finite()) {
                let m = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
                max = max.max(m);
                sum += m as f64;
                finite += 1;
            } else {
                nan_count += 1;
            }
        }
        FieldStats {
            max_mm: max,
            mean_mm: if finite > 0 {
                (sum / finite as f64) as f32
            } else {
                0.0
            },
            nan_count,
        }
    }
}

/// Registered → Source mapping of one Deformable Registration.
#[derive(Debug, Clone)]
pub struct DeformableMapping {
    /// Pre-deformation matrix, Registered → Source (identity when absent).
    pub pre: Mat4,
    /// Post-deformation matrix. DRRO requires the identity; a non-identity one
    /// (non-conformant data) is applied after the deformation.
    pub post: Option<Mat4>,
    pub field: Arc<DeformationField>,
}

impl DeformableMapping {
    /// `x_source = M_post · (M_pre · x + Δ(x))` for a Registered patient-mm
    /// point. `None` where Δ is undefined.
    pub fn map(&self, x: [f32; 3]) -> Option<[f32; 3]> {
        let d = self.field.displacement(x)?;
        let pre = transform_point(&self.pre, x);
        let s = [pre[0] + d[0], pre[1] + d[1], pre[2] + d[2]];
        Some(match &self.post {
            Some(m) => transform_point(m, s),
            None => s,
        })
    }

    /// The mapping with the deformation switched off, `M_post · M_pre`
    /// (Registered → Source): the rigid part alone, defined everywhere, not
    /// only inside the grid.
    pub fn undeformed_matrix(&self) -> Mat4 {
        match &self.post {
            Some(m) => mat_mul(m, &self.pre),
            None => self.pre,
        }
    }
}

/// What the Overlay pane shows about a deformable registration.
#[derive(Debug, Clone)]
pub struct DeformableInfo {
    pub label: String,
    pub description: String,
    /// Registration Type Code Sequence of the Source item, as
    /// "meaning (value)"; empty when absent.
    pub registration_type: String,
    pub pre: Mat4,
    /// A non-identity post-deformation matrix was present (and applied).
    pub post_applied: bool,
    pub grid: DeformationGrid,
    pub stats: FieldStats,
    /// Conformance findings against DRRO; displayed, never fatal.
    pub warnings: Vec<String>,
}

/// How the secondary (Source) image set of a registration tab is mapped into
/// the primary (Registered) frame.
#[derive(Debug, Clone)]
pub enum RegMapping {
    /// `fwd`: secondary → primary (the REG matrix); `inv`: primary →
    /// secondary, used for the per-pixel lookup.
    Rigid {
        fwd: Mat4,
        inv: Mat4,
    },
    Deformable(Arc<DeformableMapping>, Arc<DeformableInfo>),
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn normalize(v: [f32; 3]) -> Option<[f32; 3]> {
    let n = dot(v, v).sqrt();
    (n.is_finite() && n > 1e-6).then(|| [v[0] / n, v[1] / n, v[2] / n])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::matrix4::identity4;

    const AXIAL: [f32; 6] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];

    fn grid(origin: [f32; 3], iop: [f32; 6], dims: [usize; 3], res: [f32; 3]) -> DeformationGrid {
        DeformationGrid::new(origin, iop, dims, res).unwrap()
    }

    fn field_with(g: DeformationGrid, f: impl Fn([f32; 3]) -> [f32; 3]) -> DeformationField {
        let mut v = Vec::with_capacity(g.n_points());
        for k in 0..g.dims[2] {
            for j in 0..g.dims[1] {
                for i in 0..g.dims[0] {
                    v.push(f(g.point(i, j, k)));
                }
            }
        }
        DeformationField::new(g, v).unwrap()
    }

    fn mapping(pre: Mat4, field: DeformationField) -> DeformableMapping {
        DeformableMapping {
            pre,
            post: None,
            field: Arc::new(field),
        }
    }

    fn close(a: [f32; 3], b: [f32; 3]) -> bool {
        (0..3).all(|n| (a[n] - b[n]).abs() < 1e-3)
    }

    #[test]
    fn identity_field_maps_every_point_to_itself() {
        let g = grid([-10.0, -20.0, 5.0], AXIAL, [5, 4, 3], [2.0, 2.5, 3.0]);
        let m = mapping(identity4(), field_with(g.clone(), |_| [0.0; 3]));
        for p in [[-10.0, -20.0, 5.0], [-3.3, -14.1, 9.7], g.far_corner()] {
            assert!(close(m.map(p).unwrap(), p), "{p:?}");
        }
    }

    #[test]
    fn constant_field_shifts() {
        let g = grid([0.0; 3], AXIAL, [3, 3, 3], [5.0; 3]);
        let m = mapping(identity4(), field_with(g, |_| [10.0, 0.0, 0.0]));
        assert!(close(m.map([2.0, 3.0, 4.0]).unwrap(), [12.0, 3.0, 4.0]));
    }

    #[test]
    fn pre_matrix_is_applied_as_is_not_inverted() {
        // 90° about z plus a translation; Registered → Source.
        let pre: Mat4 = [
            [0.0, -1.0, 0.0, 7.0],
            [1.0, 0.0, 0.0, -3.0],
            [0.0, 0.0, 1.0, 2.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let g = grid([-50.0; 3], AXIAL, [3, 3, 3], [50.0; 3]);
        let m = mapping(pre, field_with(g, |_| [0.0; 3]));
        let p = [10.0, 20.0, 30.0];
        assert!(close(m.map(p).unwrap(), transform_point(&pre, p)));
        assert!(close(m.map(p).unwrap(), [-13.0, 7.0, 32.0]));
    }

    #[test]
    fn displacement_is_looked_up_at_the_registered_point_not_after_m_pre() {
        // Δ varies with x; M_pre shifts by +40 x. Δ must be read at x, not x+40.
        let mut pre = identity4();
        pre[0][3] = 40.0;
        let g = grid([0.0; 3], AXIAL, [11, 2, 2], [10.0; 3]);
        let m = mapping(pre, field_with(g, |p| [0.0, p[0] / 10.0, 0.0]));
        let s = m.map([20.0, 0.0, 0.0]).unwrap();
        assert!(close(s, [60.0, 2.0, 0.0]), "{s:?}");
    }

    #[test]
    fn flipped_iop_reads_the_vector_at_the_right_physical_point() {
        // Grid runs towards −x and −y from (100, 100, 0).
        let g = grid(
            [100.0, 100.0, 0.0],
            [-1.0, 0.0, 0.0, 0.0, -1.0, 0.0],
            [11, 11, 2],
            [10.0, 10.0, 10.0],
        );
        assert!(close(g.point(1, 2, 0), [90.0, 80.0, 0.0]));
        // normal = row × col = (−x) × (−y) = +z.
        assert!(close(g.point(0, 0, 1), [100.0, 100.0, 10.0]));
        let f = field_with(g, |p| [p[0], p[1], 0.0]);
        let d = f.displacement([35.0, 72.0, 5.0]).unwrap();
        assert!(close(d, [35.0, 72.0, 0.0]), "{d:?}");
    }

    #[test]
    fn trilinear_midpoint() {
        let g = grid([0.0; 3], AXIAL, [2, 1, 1], [10.0; 3]);
        let f = DeformationField::new(g, vec![[0.0, 0.0, 0.0], [4.0, -2.0, 8.0]]).unwrap();
        assert!(close(
            f.displacement([5.0, 0.0, 0.0]).unwrap(),
            [2.0, -1.0, 4.0]
        ));
        assert!(close(
            f.displacement([7.5, 0.0, 0.0]).unwrap(),
            [3.0, -1.5, 6.0]
        ));
    }

    #[test]
    fn nan_corner_and_outside_are_no_data() {
        let g = grid([0.0; 3], AXIAL, [3, 2, 2], [10.0; 3]);
        let mut f = field_with(g, |_| [1.0; 3]);
        f.vectors[0] = [f32::NAN, 0.0, 0.0];
        assert!(
            f.displacement([5.0, 5.0, 5.0]).is_none(),
            "cell touching NaN"
        );
        assert!(
            f.displacement([15.0, 5.0, 5.0]).is_some(),
            "neighbouring cell"
        );
        assert!(f.displacement([-0.5, 5.0, 5.0]).is_none());
        assert!(f.displacement([20.5, 5.0, 5.0]).is_none());
        assert!(
            f.displacement([20.0, 10.0, 10.0]).is_some(),
            "far corner is inside"
        );
        let s = f.stats();
        assert_eq!(s.nan_count, 1);
        assert!((s.max_mm - 3f32.sqrt()).abs() < 1e-5);
    }

    #[test]
    fn non_identity_post_matrix_is_applied_last() {
        let mut post = identity4();
        post[2][3] = -5.0;
        let g = grid([0.0; 3], AXIAL, [2, 2, 2], [10.0; 3]);
        let m = DeformableMapping {
            pre: identity4(),
            post: Some(post),
            field: Arc::new(field_with(g, |_| [1.0, 0.0, 0.0])),
        };
        assert!(close(m.map([1.0, 2.0, 3.0]).unwrap(), [2.0, 2.0, -2.0]));
    }

    #[test]
    fn undeformed_matrix_drops_only_the_field() {
        let mut pre = identity4();
        pre[0][3] = 40.0;
        let mut post = identity4();
        post[2][3] = -5.0;
        let g = grid([0.0; 3], AXIAL, [2, 2, 2], [10.0; 3]);
        let m = DeformableMapping {
            pre,
            post: Some(post),
            field: Arc::new(field_with(g, |_| [1.0, 0.0, 0.0])),
        };
        let u = m.undeformed_matrix();
        assert!(close(
            transform_point(&u, [1.0, 2.0, 3.0]),
            [41.0, 2.0, -2.0]
        ));
        // Defined outside the grid too.
        assert!(close(
            transform_point(&u, [-100.0, 0.0, 0.0]),
            [-60.0, 0.0, -5.0]
        ));
    }

    #[test]
    fn corners_follow_the_bit_convention_and_the_iop() {
        let g = grid(
            [100.0, 0.0, 0.0],
            [-1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
            [3, 2, 2],
            [5.0, 4.0, 2.0],
        );
        let c = g.corners();
        assert!(close(c[0], [100.0, 0.0, 0.0]));
        assert!(
            close(c[1], [90.0, 0.0, 0.0]),
            "bit 0 = far end of i, towards −x"
        );
        assert!(close(c[2], [100.0, 4.0, 0.0]));
        assert!(close(c[4], [100.0, 0.0, -2.0]), "normal = (−x) × y = −z");
        assert!(close(c[7], g.far_corner()));
    }

    #[test]
    fn wrong_vector_count_is_rejected() {
        let g = grid([0.0; 3], AXIAL, [2, 2, 2], [1.0; 3]);
        assert!(DeformationField::new(g, vec![[0.0; 3]; 7]).is_err());
    }
}
