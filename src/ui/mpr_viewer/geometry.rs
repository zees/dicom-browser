// ---------------------------------------------------------------------------
// Pure geometric / mathematical primitives — no egui, no volume types.
// ---------------------------------------------------------------------------

// ── Vector arithmetic ────────────────────────────────────────────────────────

#[inline]
pub(super) fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
pub(super) fn add3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
pub(super) fn scale3(v: [f32; 3], s: f32) -> [f32; 3] {
    [v[0] * s, v[1] * s, v[2] * s]
}

#[inline]
pub(super) fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
pub(super) fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let n2 = dot3(v, v);
    if n2 <= 1e-12 {
        return [0.0, 0.0, 0.0];
    }
    let inv = n2.sqrt().recip();
    [v[0] * inv, v[1] * inv, v[2] * inv]
}

// Voxel <-> patient conversions live on `model::VolumeGeometry` /
// `ImageVolume` (plan-76): the slice axis may be non-uniform.
