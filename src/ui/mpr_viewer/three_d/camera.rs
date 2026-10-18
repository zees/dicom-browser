// ── Camera math ──────────────────────────────────────────────────────────────

/// Initial orbit angles: the camera sits anterior-left of the patient and
/// above, so anterior points to the lower left of the screen, patient left to
/// the lower right and superior up.
pub(in crate::ui::mpr_viewer) const DEFAULT_AZIMUTH_DEG: f32 = 135.0;
pub(in crate::ui::mpr_viewer) const DEFAULT_ELEVATION_DEG: f32 = 25.0;

/// Build a column-major view-projection matrix from orbit angles.
pub(in crate::ui::mpr_viewer) fn build_view_proj(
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

// `pub(super)` (rather than private): `extract_iso_mesh` in `super::iso` needs
// these to build the voxel-index → patient-LPS basis from the IOP.
pub(super) fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
pub(super) fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
pub(super) fn normalize(v: [f32; 3]) -> [f32; 3] {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt().max(1e-8);
    [v[0] / len, v[1] / len, v[2] / len]
}
