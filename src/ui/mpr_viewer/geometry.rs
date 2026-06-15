// ---------------------------------------------------------------------------
// Pure geometric / mathematical primitives — no egui, no volume types.
// ---------------------------------------------------------------------------

// ── Vector arithmetic ────────────────────────────────────────────────────────

#[inline]
pub(super) fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0]*b[0] + a[1]*b[1] + a[2]*b[2]
}

#[inline]
#[allow(dead_code)]
pub(super) fn add3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
#[allow(dead_code)]
pub(super) fn scale3(v: [f32; 3], s: f32) -> [f32; 3] {
    [v[0] * s, v[1] * s, v[2] * s]
}

#[inline]
pub(super) fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1]*b[2]-a[2]*b[1], a[2]*b[0]-a[0]*b[2], a[0]*b[1]-a[1]*b[0]]
}

#[inline]
pub(super) fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let n2 = dot3(v, v);
    if n2 <= 1e-12 { return [0.0, 0.0, 0.0]; }
    let inv = n2.sqrt().recip();
    [v[0]*inv, v[1]*inv, v[2]*inv]
}

// ── Coordinate transforms ────────────────────────────────────────────────────

/// Convert fractional voxel indices (vx, vy, vz) to DICOM patient LPS mm.
///
/// `iop`     — ImageOrientationPatient [col_x,col_y,col_z, row_x,row_y,row_z]
/// `origin`  — ImagePositionPatient of the first slice
/// `spacing` — (dz, dy, dx) voxel spacing in mm
#[inline]
pub(super) fn voxel_to_patient(
    iop:     [f32; 6],
    origin:  [f32; 3],
    spacing: (f32, f32, f32),
    vx: f32, vy: f32, vz: f32,
) -> [f32; 3] {
    let col_dir = [iop[0], iop[1], iop[2]];
    let row_dir = [iop[3], iop[4], iop[5]];
    let normal  = cross3(col_dir, row_dir);
    let (dz, dy, dx) = spacing;
    [
        origin[0] + vx * dx * col_dir[0] + vy * dy * row_dir[0] + vz * dz * normal[0],
        origin[1] + vx * dx * col_dir[1] + vy * dy * row_dir[1] + vz * dz * normal[1],
        origin[2] + vx * dx * col_dir[2] + vy * dy * row_dir[2] + vz * dz * normal[2],
    ]
}

/// Convert DICOM patient LPS mm to fractional voxel indices (vx, vy, vz).
///
/// Returns `None` if any spacing component is zero.  Does **not** clamp or
/// bounds-check — callers are responsible for that.
#[inline]
pub(super) fn patient_to_voxel_unclamped(
    iop:     [f32; 6],
    origin:  [f32; 3],
    spacing: (f32, f32, f32),
    patient: [f32; 3],
) -> Option<(f32, f32, f32)> {
    let (dz, dy, dx) = spacing;
    if dx <= 0.0 || dy <= 0.0 || dz <= 0.0 { return None; }
    let col_dir = [iop[0], iop[1], iop[2]];
    let row_dir = [iop[3], iop[4], iop[5]];
    let normal  = cross3(col_dir, row_dir);
    let off = [patient[0] - origin[0], patient[1] - origin[1], patient[2] - origin[2]];
    Some((
        dot3(off, col_dir) / dx,
        dot3(off, row_dir) / dy,
        dot3(off, normal)  / dz,
    ))
}

// ── IOP helpers ──────────────────────────────────────────────────────────────

#[allow(dead_code)]
pub(super) fn is_identity_axial_iop(iop: [f32; 6]) -> bool {
    const EPS: f32 = 1e-4;
    (iop[0] - 1.0).abs() <= EPS
        && iop[1].abs() <= EPS
        && iop[2].abs() <= EPS
        && iop[3].abs() <= EPS
        && (iop[4] - 1.0).abs() <= EPS
        && iop[5].abs() <= EPS
}
