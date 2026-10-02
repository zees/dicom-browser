//! Row-major 4×4 `f32` matrix helpers for frame-of-reference transforms.
//!
//! A point `p` (patient mm, homogeneous w = 1) transforms as
//! `out[i] = Σ_j m[i][j] · p[j]`, the convention of DICOM's Frame of Reference
//! Transformation Matrix (3006,00C6) and of
//! `slice_extraction::extract_slice_image_overlay`. Shared by the REG/KOS
//! workers and the registration graph so the conventions cannot drift.

pub type Mat4 = [[f32; 4]; 4];

pub fn identity4() -> Mat4 {
    let mut m = [[0.0f32; 4]; 4];
    for (i, row) in m.iter_mut().enumerate() {
        row[i] = 1.0;
    }
    m
}

/// Row-major 4×4 multiply: `(a·b)[i][j] = Σ_k a[i][k] b[k][j]`, so `a·b`
/// applies `b` first.
pub fn mat_mul(a: &Mat4, b: &Mat4) -> Mat4 {
    let mut r = [[0.0f32; 4]; 4];
    for i in 0..4 {
        for j in 0..4 {
            let mut s = 0.0;
            for k in 0..4 {
                s += a[i][k] * b[k][j];
            }
            r[i][j] = s;
        }
    }
    r
}

/// Apply `m` to the point `p` (w = 1).
pub fn transform_point(m: &Mat4, p: [f32; 3]) -> [f32; 3] {
    let mut out = [0.0f32; 3];
    for (i, o) in out.iter_mut().enumerate() {
        *o = m[i][0] * p[0] + m[i][1] * p[1] + m[i][2] * p[2] + m[i][3];
    }
    out
}

#[allow(clippy::needless_range_loop)]
pub fn is_identity(m: &Mat4) -> bool {
    let eps = 1e-4f32;
    for i in 0..4 {
        for j in 0..4 {
            let expected = if i == j { 1.0 } else { 0.0 };
            if (m[i][j] - expected).abs() > eps {
                return false;
            }
        }
    }
    true
}

/// General 4×4 matrix inversion; `None` for a singular matrix.
pub fn invert_4x4(m: &Mat4) -> Option<Mat4> {
    let a = m;

    let s0 = a[0][0] * a[1][1] - a[1][0] * a[0][1];
    let s1 = a[0][0] * a[1][2] - a[1][0] * a[0][2];
    let s2 = a[0][0] * a[1][3] - a[1][0] * a[0][3];
    let s3 = a[0][1] * a[1][2] - a[1][1] * a[0][2];
    let s4 = a[0][1] * a[1][3] - a[1][1] * a[0][3];
    let s5 = a[0][2] * a[1][3] - a[1][2] * a[0][3];

    let c5 = a[2][2] * a[3][3] - a[3][2] * a[2][3];
    let c4 = a[2][1] * a[3][3] - a[3][1] * a[2][3];
    let c3 = a[2][1] * a[3][2] - a[3][1] * a[2][2];
    let c2 = a[2][0] * a[3][3] - a[3][0] * a[2][3];
    let c1 = a[2][0] * a[3][2] - a[3][0] * a[2][2];
    let c0 = a[2][0] * a[3][1] - a[3][0] * a[2][1];

    let det = s0 * c5 - s1 * c4 + s2 * c3 + s3 * c2 - s4 * c1 + s5 * c0;
    if det.abs() < 1e-10 {
        return None;
    }
    let d = 1.0 / det;

    let mut b = [[0.0f32; 4]; 4];
    b[0][0] = (a[1][1] * c5 - a[1][2] * c4 + a[1][3] * c3) * d;
    b[0][1] = (-a[0][1] * c5 + a[0][2] * c4 - a[0][3] * c3) * d;
    b[0][2] = (a[3][1] * s5 - a[3][2] * s4 + a[3][3] * s3) * d;
    b[0][3] = (-a[2][1] * s5 + a[2][2] * s4 - a[2][3] * s3) * d;

    b[1][0] = (-a[1][0] * c5 + a[1][2] * c2 - a[1][3] * c1) * d;
    b[1][1] = (a[0][0] * c5 - a[0][2] * c2 + a[0][3] * c1) * d;
    b[1][2] = (-a[3][0] * s5 + a[3][2] * s2 - a[3][3] * s1) * d;
    b[1][3] = (a[2][0] * s5 - a[2][2] * s2 + a[2][3] * s1) * d;

    b[2][0] = (a[1][0] * c4 - a[1][1] * c2 + a[1][3] * c0) * d;
    b[2][1] = (-a[0][0] * c4 + a[0][1] * c2 - a[0][3] * c0) * d;
    b[2][2] = (a[3][0] * s4 - a[3][1] * s2 + a[3][3] * s0) * d;
    b[2][3] = (-a[2][0] * s4 + a[2][1] * s2 - a[2][3] * s0) * d;

    b[3][0] = (-a[1][0] * c3 + a[1][1] * c1 - a[1][2] * c0) * d;
    b[3][1] = (a[0][0] * c3 - a[0][1] * c1 + a[0][2] * c0) * d;
    b[3][2] = (-a[3][0] * s3 + a[3][1] * s1 - a[3][2] * s0) * d;
    b[3][3] = (a[2][0] * s3 - a[2][1] * s1 + a[2][2] * s0) * d;

    Some(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inverse_round_trips_a_point() {
        let m: Mat4 = [
            [0.0, -1.0, 0.0, 10.0],
            [1.0, 0.0, 0.0, -4.0],
            [0.0, 0.0, 1.0, 2.5],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let inv = invert_4x4(&m).unwrap();
        let p = [3.0, 7.0, -1.0];
        let back = transform_point(&inv, transform_point(&m, p));
        for k in 0..3 {
            assert!((back[k] - p[k]).abs() < 1e-5);
        }
        assert!(is_identity(&mat_mul(&m, &inv)));
    }

    #[test]
    fn singular_has_no_inverse() {
        assert!(invert_4x4(&[[0.0; 4]; 4]).is_none());
    }
}
