//! Decomposition of a rigid 4×4 registration matrix into the six numbers a
//! user reads off a registration: translations along and rotations about the
//! patient x, y and z axes.
//!
//! The matrix is the DICOM Frame of Reference Transformation Matrix
//! (0070,030A → 3006,00C6): row-major, acting on column vectors in patient
//! LPS millimetres, `p' = R·p + t`. The rotation is split with the fixed-axis
//! x-y-z convention `R = Rz(γ)·Ry(β)·Rx(α)`: rotate about x first, then y,
//! then z, all about the patient axes through the patient-coordinate origin.

/// Translations and rotations of a rigid transform.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RigidComponents {
    /// Translation along patient x, y, z in mm (the matrix's last column).
    pub translation_mm: [f32; 3],
    /// Rotation about patient x, y, z in degrees, each in (−180°, 180°]
    /// (y in [−90°, 90°]), for `R = Rz·Ry·Rx`.
    pub rotation_deg: [f32; 3],
}

/// Split a rigid 4×4 matrix into translations and x-y-z rotation angles.
///
/// At gimbal lock (rotation about y of ±90°) the x and z rotations are not
/// separable; the z angle is then reported as 0 and the whole remaining
/// rotation is attributed to x.
pub fn decompose_rigid(m: &[[f32; 4]; 4]) -> RigidComponents {
    let translation_mm = [m[0][3], m[1][3], m[2][3]];

    // Work in f64: the angles come from differences of products of f32 terms.
    let r = |i: usize, j: usize| m[i][j] as f64;
    let sin_b = (-r(2, 0)).clamp(-1.0, 1.0);
    let beta = sin_b.asin();
    let cos_b = (r(2, 1).powi(2) + r(2, 2).powi(2)).sqrt();
    let (alpha, gamma) = if cos_b > 1e-6 {
        (r(2, 1).atan2(r(2, 2)), r(1, 0).atan2(r(0, 0)))
    } else {
        // cos β = 0: R[0][1] = sin β·sin α, R[0][2] = sin β·cos α with γ = 0.
        let s = sin_b.signum();
        ((s * r(0, 1)).atan2(s * r(0, 2)), 0.0)
    };

    RigidComponents {
        translation_mm,
        rotation_deg: [
            alpha.to_degrees() as f32,
            beta.to_degrees() as f32,
            gamma.to_degrees() as f32,
        ],
    }
}

/// A user adjustment of a registration: a rigid motion `D` of the secondary
/// image set inside the Registered Frame of Reference, applied on top of the
/// stored matrix, `M' = D·M`.
///
/// It is kept apart from `M` and in f64 so that the many small per-frame
/// increments of an interactive drag neither drift from a rigid motion nor
/// ever alter the matrix the REG object carried — resetting is dropping `D`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RigidAdjustment {
    /// Row-major 4×4 acting on column vectors in patient LPS mm.
    delta: [[f64; 4]; 4],
}

impl Default for RigidAdjustment {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl RigidAdjustment {
    pub const IDENTITY: Self = Self {
        delta: [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ],
    };

    /// `true` when the adjustment moves nothing (to display precision).
    pub fn is_identity(&self) -> bool {
        (0..3).all(|i| {
            (0..4).all(|j| {
                let want = if i == j { 1.0 } else { 0.0 };
                (self.delta[i][j] - want).abs() < 1e-9
            })
        })
    }

    /// Shift the secondary image set by `t_mm` (patient LPS mm).
    pub fn translate(&mut self, t_mm: [f64; 3]) {
        for (row, t) in self.delta.iter_mut().zip(t_mm) {
            row[3] += t;
        }
    }

    /// Rotate the secondary image set by `angle_rad` about the line through
    /// `center_mm` along `axis` (right-hand rule; `axis` need not be unit
    /// length). A degenerate axis leaves the adjustment unchanged.
    pub fn rotate_about(&mut self, axis: [f64; 3], center_mm: [f64; 3], angle_rad: f64) {
        let len = (axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2]).sqrt();
        if len < 1e-12 || angle_rad == 0.0 {
            return;
        }
        let [x, y, z] = axis.map(|a| a / len);
        let (s, c) = angle_rad.sin_cos();
        let k = 1.0 - c;
        // Rodrigues' rotation matrix.
        let r = [
            [c + x * x * k, x * y * k - z * s, x * z * k + y * s],
            [y * x * k + z * s, c + y * y * k, y * z * k - x * s],
            [z * x * k - y * s, z * y * k + x * s, c + z * z * k],
        ];
        // T(center) · R · T(−center): the translation is center − R·center.
        let mut step = Self::IDENTITY.delta;
        for i in 0..3 {
            step[i][..3].copy_from_slice(&r[i]);
            step[i][3] = center_mm[i] - (0..3).map(|j| r[i][j] * center_mm[j]).sum::<f64>();
        }
        self.delta = mul4(&step, &self.delta);
    }

    /// The adjustment as a row-major 4×4, for persistence.
    pub fn to_matrix(&self) -> [[f64; 4]; 4] {
        self.delta
    }

    /// Rebuild an adjustment from a persisted 4×4. `None` when the matrix is
    /// not a rigid motion — a hand-edited workspace must not be able to shear
    /// or scale the secondary image set.
    pub fn from_matrix(delta: [[f64; 4]; 4]) -> Option<Self> {
        if !delta.iter().flatten().all(|v| v.is_finite()) {
            return None;
        }
        if delta[3] != [0.0, 0.0, 0.0, 1.0] {
            return None;
        }
        // RᵀR = I to within accumulated drag round-off.
        for i in 0..3 {
            for j in 0..3 {
                let dot: f64 = (0..3).map(|k| delta[k][i] * delta[k][j]).sum();
                let want = if i == j { 1.0 } else { 0.0 };
                if (dot - want).abs() > 1e-6 {
                    return None;
                }
            }
        }
        // Orthonormality alone would also admit a reflection (det = −1).
        let det = (0..3)
            .map(|i| {
                let (j, k) = ((i + 1) % 3, (i + 2) % 3);
                delta[0][i] * (delta[1][j] * delta[2][k] - delta[1][k] * delta[2][j])
            })
            .sum::<f64>();
        if (det - 1.0).abs() > 1e-6 {
            return None;
        }
        Some(Self { delta })
    }

    /// The adjusted secondary → registered matrix and its inverse, from the
    /// stored forward matrix `fwd` and its inverse `inv`:
    /// `(D·fwd, inv·D⁻¹)`.
    pub fn apply(
        &self,
        fwd: &[[f32; 4]; 4],
        inv: &[[f32; 4]; 4],
    ) -> ([[f32; 4]; 4], [[f32; 4]; 4]) {
        let to64 = |m: &[[f32; 4]; 4]| m.map(|row| row.map(f64::from));
        let to32 = |m: [[f64; 4]; 4]| m.map(|row| row.map(|v| v as f32));
        (
            to32(mul4(&self.delta, &to64(fwd))),
            to32(mul4(&to64(inv), &rigid_inverse(&self.delta))),
        )
    }
}

fn mul4(a: &[[f64; 4]; 4], b: &[[f64; 4]; 4]) -> [[f64; 4]; 4] {
    let mut out = [[0.0; 4]; 4];
    for i in 0..4 {
        for j in 0..4 {
            out[i][j] = (0..4).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    out
}

/// Inverse of a rigid transform `[R | t]`: `[Rᵀ | −Rᵀ·t]`.
fn rigid_inverse(m: &[[f64; 4]; 4]) -> [[f64; 4]; 4] {
    let mut out = RigidAdjustment::IDENTITY.delta;
    for i in 0..3 {
        for j in 0..3 {
            out[i][j] = m[j][i];
        }
        out[i][3] = -(0..3).map(|k| m[k][i] * m[k][3]).sum::<f64>();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rot_x(a: f64) -> [[f64; 3]; 3] {
        let (s, c) = a.sin_cos();
        [[1.0, 0.0, 0.0], [0.0, c, -s], [0.0, s, c]]
    }
    fn rot_y(a: f64) -> [[f64; 3]; 3] {
        let (s, c) = a.sin_cos();
        [[c, 0.0, s], [0.0, 1.0, 0.0], [-s, 0.0, c]]
    }
    fn rot_z(a: f64) -> [[f64; 3]; 3] {
        let (s, c) = a.sin_cos();
        [[c, -s, 0.0], [s, c, 0.0], [0.0, 0.0, 1.0]]
    }
    fn mul(a: [[f64; 3]; 3], b: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
        let mut out = [[0.0; 3]; 3];
        for i in 0..3 {
            for j in 0..3 {
                out[i][j] = (0..3).map(|k| a[i][k] * b[k][j]).sum();
            }
        }
        out
    }
    fn compose(deg: [f64; 3], t: [f32; 3]) -> [[f32; 4]; 4] {
        let [a, b, g] = deg.map(f64::to_radians);
        let r = mul(rot_z(g), mul(rot_y(b), rot_x(a)));
        let mut m = [[0.0f32; 4]; 4];
        for i in 0..3 {
            for j in 0..3 {
                m[i][j] = r[i][j] as f32;
            }
            m[i][3] = t[i];
        }
        m[3][3] = 1.0;
        m
    }
    fn assert_close(got: [f32; 3], want: [f32; 3]) {
        for k in 0..3 {
            assert!(
                (got[k] - want[k]).abs() < 1e-3,
                "component {k}: got {got:?}, want {want:?}"
            );
        }
    }

    #[test]
    fn identity_is_all_zero() {
        let c = decompose_rigid(&compose([0.0; 3], [0.0; 3]));
        assert_close(c.translation_mm, [0.0; 3]);
        assert_close(c.rotation_deg, [0.0; 3]);
    }

    #[test]
    fn recovers_translation_and_angles() {
        let c = decompose_rigid(&compose([3.5, -12.0, 170.0], [1.25, -40.0, 7.5]));
        assert_close(c.translation_mm, [1.25, -40.0, 7.5]);
        assert_close(c.rotation_deg, [3.5, -12.0, 170.0]);
    }

    #[test]
    fn single_axis_rotations_stay_on_their_axis() {
        assert_close(
            decompose_rigid(&compose([25.0, 0.0, 0.0], [0.0; 3])).rotation_deg,
            [25.0, 0.0, 0.0],
        );
        assert_close(
            decompose_rigid(&compose([0.0, -25.0, 0.0], [0.0; 3])).rotation_deg,
            [0.0, -25.0, 0.0],
        );
        assert_close(
            decompose_rigid(&compose([0.0, 0.0, 25.0], [0.0; 3])).rotation_deg,
            [0.0, 0.0, 25.0],
        );
    }

    #[test]
    fn gimbal_lock_folds_z_into_x() {
        for beta in [90.0, -90.0] {
            let m = compose([30.0, beta, 0.0], [0.0; 3]);
            let c = decompose_rigid(&m);
            assert_close(c.rotation_deg, [30.0, beta as f32, 0.0]);
            // Whatever the split, the angles must rebuild the same matrix.
            let back = compose(c.rotation_deg.map(f64::from), [0.0; 3]);
            for i in 0..3 {
                for j in 0..3 {
                    assert!((back[i][j] - m[i][j]).abs() < 1e-5);
                }
            }
        }
    }

    fn apply_point(m: &[[f32; 4]; 4], p: [f32; 3]) -> [f32; 3] {
        let mut out = [0.0f32; 3];
        for i in 0..3 {
            out[i] = m[i][0] * p[0] + m[i][1] * p[1] + m[i][2] * p[2] + m[i][3];
        }
        out
    }

    #[test]
    fn adjustment_rotates_about_its_center() {
        let mut adj = RigidAdjustment::IDENTITY;
        // 90° about +z through (10, 20, 0): the centre stays put, and a point
        // 5 mm along +x from it swings to 5 mm along +y.
        adj.rotate_about([0.0, 0.0, 2.0], [10.0, 20.0, 0.0], 90f64.to_radians());
        let id = compose([0.0; 3], [0.0; 3]);
        let (fwd, inv) = adj.apply(&id, &id);
        assert_close(apply_point(&fwd, [10.0, 20.0, 7.0]), [10.0, 20.0, 7.0]);
        assert_close(apply_point(&fwd, [15.0, 20.0, 7.0]), [10.0, 25.0, 7.0]);
        assert_close(apply_point(&inv, [10.0, 25.0, 7.0]), [15.0, 20.0, 7.0]);
        assert!(!adj.is_identity());
    }

    #[test]
    fn adjustment_composes_after_the_stored_matrix() {
        let m = compose([5.0, -3.0, 20.0], [4.0, -7.0, 12.0]);
        let m_inv = {
            // The test matrix is rigid, so its inverse is [Rᵀ | −Rᵀ·t].
            let d = rigid_inverse(&m.map(|r| r.map(f64::from)));
            d.map(|r| r.map(|v| v as f32))
        };
        let mut adj = RigidAdjustment::IDENTITY;
        adj.translate([1.0, 2.0, 3.0]);
        adj.rotate_about([1.0, 0.0, 0.0], [0.0, 50.0, 0.0], 0.3);
        adj.translate([-4.0, 0.5, 0.0]);
        let (fwd, inv) = adj.apply(&m, &m_inv);
        for p in [[0.0, 0.0, 0.0], [30.0, -40.0, 12.5], [-100.0, 5.0, 60.0]] {
            let there = apply_point(&fwd, p);
            assert_close(apply_point(&inv, there), p);
        }
        // Undoing each step in reverse brings the stored matrix back.
        adj.translate([4.0, -0.5, 0.0]);
        adj.rotate_about([1.0, 0.0, 0.0], [0.0, 50.0, 0.0], -0.3);
        adj.translate([-1.0, -2.0, -3.0]);
        assert!(adj.is_identity());
    }

    /// A workspace round-trip keeps the adjustment exactly; a matrix that is
    /// not a rigid motion is rejected rather than allowed to shear or scale
    /// the secondary image set.
    #[test]
    fn matrix_roundtrip_and_rigidity_check() {
        let mut adj = RigidAdjustment::IDENTITY;
        adj.translate([1.0, 2.0, 3.0]);
        adj.rotate_about([0.0, 0.0, 1.0], [10.0, 20.0, 0.0], 0.7);
        let back = RigidAdjustment::from_matrix(adj.to_matrix()).expect("rigid");
        assert_eq!(back, adj);

        let mut scaled = adj.to_matrix();
        scaled[0][0] *= 2.0;
        assert!(RigidAdjustment::from_matrix(scaled).is_none());

        // A reflection is orthonormal but not a rigid motion.
        let mut mirrored = RigidAdjustment::IDENTITY.to_matrix();
        mirrored[0][0] = -1.0;
        assert!(RigidAdjustment::from_matrix(mirrored).is_none());

        // A perspective bottom row, and NaN, are both rejected.
        let mut skewed = RigidAdjustment::IDENTITY.to_matrix();
        skewed[3][0] = 0.1;
        assert!(RigidAdjustment::from_matrix(skewed).is_none());
        let mut nan = RigidAdjustment::IDENTITY.to_matrix();
        nan[0][3] = f64::NAN;
        assert!(RigidAdjustment::from_matrix(nan).is_none());
    }
}
