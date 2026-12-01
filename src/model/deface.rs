//! Defacing geometry (plan-57 §2): a cut plane and a dental block in patient
//! space, and the one predicate every consumer shares.
//!
//! DICOM-free on purpose: the MPR viewer authors these shapes, the
//! de-identification engine applies them to stored pixels, contours and SEG
//! frames, and both must agree voxel for voxel. The DICOM side lives in
//! `dicomhelper::deident::deface` / `deface_rt`.
//!
//! # Frame rule
//!
//! Every [`DefaceSpec`] is in **patient mm** (LPS) of the frame of reference it
//! names. The viewer works in MPR-local mm (patient − volume origin); it
//! converts exactly once when a spec leaves it ([`to_patient`]) and once when a
//! spec is loaded into it ([`to_local`]). Nothing downstream sees MPR-local
//! coordinates.

use std::collections::BTreeMap;

/// Points with `normal · (p − point) > 0` are removed. `normal` is unit length
/// and points **out of** the kept part (towards the face).
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CutPlane {
    pub point: [f64; 3],
    pub normal: [f64; 3],
}

/// Oriented box. `axes` are orthonormal; `half` the half-extents along them.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DentalBlock {
    pub center: [f64; 3],
    pub axes: [[f64; 3]; 3],
    pub half: [f64; 3],
}

/// What a removed pixel is set to (plan-57 §3.5).
#[derive(Clone, Copy, Debug, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub enum FillPolicy {
    /// CT: the stored value of −1000 HU. Others: PixelPaddingValue when
    /// present, else the smallest representable stored value.
    #[default]
    Air,
    /// A fixed modality value (HU for CT), clamped to the representable range.
    Value(f64),
}

impl FillPolicy {
    pub fn label(self) -> String {
        match self {
            FillPolicy::Air => "air".to_owned(),
            FillPolicy::Value(v) => format!("{v}"),
        }
    }
}

/// Patient-space defacing geometry (LPS mm) in one frame of reference.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DefaceSpec {
    pub frame_of_reference_uid: String,
    pub plane: Option<CutPlane>,
    pub block: Option<DentalBlock>,
    #[serde(default)]
    pub fill: FillPolicy,
}

impl DefaceSpec {
    /// Nothing to remove.
    pub fn is_empty(&self) -> bool {
        self.plane.is_none() && self.block.is_none()
    }

    /// `cut plane` / `dental block` / `cut plane and dental block`, as the
    /// provenance text and the report name the shapes.
    pub fn shapes_label(&self) -> &'static str {
        shapes_label(self.plane.is_some(), self.block.is_some())
    }
}

/// How the provenance text and the report name a set of shapes.
pub fn shapes_label(plane: bool, block: bool) -> &'static str {
    match (plane, block) {
        (true, true) => "cut plane and dental block",
        (true, false) => "cut plane",
        (false, true) => "dental block",
        (false, false) => "nothing",
    }
}

/// What the job applies, per frame of reference (plan-57 §4.4).
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DefaceJob {
    /// Keyed by the **original** FrameOfReferenceUID.
    pub coverage: BTreeMap<String, ForCoverage>,
    /// Original SeriesInstanceUIDs of images that cannot be masked (no plane
    /// geometry, colour) which the operator chose to write unmasked. Any other
    /// unmaskable image fails: the engine never writes one as if masked, and
    /// never unmasked without that explicit choice.
    #[serde(default)]
    pub unmasked_series: std::collections::BTreeSet<String>,
}

/// How one frame of reference is handled.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum ForCoverage {
    /// Positioned by the operator in this frame.
    Authored(DefaceSpec),
    /// Carried from an authored frame over a chain of rigid REGs.
    Registered {
        spec: DefaceSpec,
        from_for: String,
        via_regs: Vec<String>,
    },
    /// The operator chose to write this frame's images unmasked.
    WriteUnmasked,
    /// Strict: written unmasked because no image here shows a face — by its
    /// BodyPartExamined, or, where that is missing, because the operator
    /// looked and `confirmed` it.
    NoFace { confirmed: bool },
}

impl ForCoverage {
    /// The geometry applied in this frame, if any.
    pub fn spec(&self) -> Option<&DefaceSpec> {
        match self {
            ForCoverage::Authored(spec) | ForCoverage::Registered { spec, .. } => Some(spec),
            ForCoverage::WriteUnmasked | ForCoverage::NoFace { .. } => None,
        }
    }

    pub fn is_registered(&self) -> bool {
        matches!(self, ForCoverage::Registered { .. })
    }
}

impl DefaceJob {
    pub fn get(&self, for_uid: &str) -> Option<&ForCoverage> {
        self.coverage.get(for_uid)
    }

    /// The operator looked at this frame in a viewer and confirmed it shows no
    /// face.
    pub fn confirmed_no_face(&self, for_uid: &str) -> bool {
        matches!(
            self.get(for_uid),
            Some(ForCoverage::NoFace { confirmed: true })
        )
    }
}

// ---------------------------------------------------------------------------
// The predicate
// ---------------------------------------------------------------------------

/// True when the point `p` (patient mm) is removed: on the removed side of the
/// plane **or** inside the block. A point exactly on the plane is kept.
pub fn masks(spec: &DefaceSpec, p: [f64; 3]) -> bool {
    if let Some(plane) = &spec.plane
        && dot(plane.normal, sub(p, plane.point)) > 0.0
    {
        return true;
    }
    if let Some(block) = &spec.block {
        let d = sub(p, block.center);
        return (0..3).all(|k| dot(block.axes[k], d).abs() <= block.half[k]);
    }
    false
}

/// The geometry of one image plane: pixel `(r, c)` has its centre at
/// `origin + c·col_spacing·row_dir + r·row_spacing·col_dir` (PS3.3
/// C.7.6.2.1.1). `row_dir` is the first IOP triplet (the direction of
/// increasing **column** index), `col_dir` the second.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImagePlane {
    pub origin: [f64; 3],
    pub row_dir: [f64; 3],
    pub col_dir: [f64; 3],
    /// `(Δr, Δc)` — PixelSpacing as written: row spacing first.
    pub spacing: (f64, f64),
    pub rows: usize,
    pub cols: usize,
}

impl ImagePlane {
    /// Patient-mm centre of pixel `(r, c)`.
    pub fn pixel_center(&self, r: usize, c: usize) -> [f64; 3] {
        let (dr, dc) = self.spacing;
        let (r, c) = (r as f64, c as f64);
        std::array::from_fn(|i| {
            self.origin[i] + c * dc * self.row_dir[i] + r * dr * self.col_dir[i]
        })
    }
}

/// Per-row affine evaluation of [`masks`] (plan-57 §3.3).
///
/// Every quantity the predicate needs — the plane distance and the three box
/// coordinates — is affine in `(r, c)`, so a row costs a few multiply-adds per
/// pixel. The writer and the viewer's preview both go through this, which is
/// what keeps them in step voxel for voxel.
pub struct RowMasker {
    plane: Option<Affine>,
    block: Option<([Affine; 3], [f64; 3])>,
}

/// `value(r, c) = base + r·dr + c·dc`.
#[derive(Clone, Copy)]
struct Affine {
    base: f64,
    dr: f64,
    dc: f64,
}

impl Affine {
    fn new(geom: &ImagePlane, dir: [f64; 3], anchor: [f64; 3]) -> Self {
        let (sr, sc) = geom.spacing;
        Self {
            base: dot(dir, sub(geom.origin, anchor)),
            dr: sr * dot(dir, geom.col_dir),
            dc: sc * dot(dir, geom.row_dir),
        }
    }

    #[inline]
    fn at(&self, r: f64, c: f64) -> f64 {
        self.base + r * self.dr + c * self.dc
    }
}

impl RowMasker {
    pub fn new(spec: &DefaceSpec, geom: &ImagePlane) -> Self {
        Self {
            plane: spec.plane.map(|p| Affine::new(geom, p.normal, p.point)),
            block: spec.block.map(|b| {
                (
                    std::array::from_fn(|k| Affine::new(geom, b.axes[k], b.center)),
                    b.half,
                )
            }),
        }
    }

    /// Whether pixel `(r, c)` is removed.
    #[inline]
    pub fn masked(&self, r: usize, c: usize) -> bool {
        let (r, c) = (r as f64, c as f64);
        if let Some(plane) = &self.plane
            && plane.at(r, c) > 0.0
        {
            return true;
        }
        if let Some((axes, half)) = &self.block {
            return (0..3).all(|k| axes[k].at(r, c).abs() <= half[k]);
        }
        false
    }

    /// Call `f(r, c)` for every removed pixel, in storage order.
    pub fn for_each_masked(&self, geom: &ImagePlane, mut f: impl FnMut(usize, usize)) {
        if self.plane.is_none() && self.block.is_none() {
            return;
        }
        for r in 0..geom.rows {
            for c in 0..geom.cols {
                if self.masked(r, c) {
                    f(r, c);
                }
            }
        }
    }
}

/// The removed voxels of a volume laid out `[nz, ny, nx]` (plan-57 §5.3), as
/// a flat `nz·ny·nx` mask. `origin` is the patient position of voxel
/// `(0, 0, 0)`, `iop` the volume's ImageOrientationPatient (first triplet =
/// direction of increasing column index), `(dy, dx)` the in-plane spacing;
/// slice `z` lies at `origin + slice_offsets_mm[z]·(iop₀ × iop₁)` — its own
/// position, which need not be evenly stepped (plan-76), so `nz` is
/// `slice_offsets_mm.len()`. Each slice goes through [`RowMasker`] like an
/// instance does.
pub fn preview_mask(
    spec: &DefaceSpec,
    origin: [f64; 3],
    iop: [f64; 6],
    (dy, dx): (f64, f64),
    slice_offsets_mm: &[f64],
    (ny, nx): (usize, usize),
) -> Vec<bool> {
    let nz = slice_offsets_mm.len();
    let row_dir = [iop[0], iop[1], iop[2]];
    let col_dir = [iop[3], iop[4], iop[5]];
    let normal = cross(row_dir, col_dir);
    let mut out = vec![false; nz * ny * nx];
    for (z, &w) in slice_offsets_mm.iter().enumerate() {
        let geom = ImagePlane {
            origin: std::array::from_fn(|i| origin[i] + w * normal[i]),
            row_dir,
            col_dir,
            spacing: (dy, dx),
            rows: ny,
            cols: nx,
        };
        let base = z * ny * nx;
        RowMasker::new(spec, &geom).for_each_masked(&geom, |r, c| {
            out[base + r * nx + c] = true;
        });
    }
    out
}

// ---------------------------------------------------------------------------
// Frames
// ---------------------------------------------------------------------------

/// The viewer's display frame: millimetres along the volume's own axes
/// (`voxel index × spacing`), with voxel `(0, 0, 0)` at the origin. It is the
/// patient frame rotated by the volume's IOP and shifted by its origin, so it
/// equals "patient − origin" only for an identity orientation. The viewer
/// authors shapes here; [`VolumeFrame::spec_to_patient`] and
/// [`VolumeFrame::spec_from_patient`] are the one place they cross into
/// patient mm and back.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VolumeFrame {
    /// Patient position of voxel `(0, 0, 0)`.
    pub origin: [f64; 3],
    /// Patient direction of each display axis: increasing column index,
    /// increasing row index, increasing slice index.
    pub axes: [[f64; 3]; 3],
}

impl VolumeFrame {
    /// From a volume's origin and IOP; the slice axis is `iop₀ × iop₁`, as
    /// `geometry::voxel_to_patient` has it.
    pub fn from_iop(origin: [f64; 3], iop: [f64; 6]) -> Self {
        let col = normalize([iop[0], iop[1], iop[2]]);
        let row = normalize([iop[3], iop[4], iop[5]]);
        Self {
            origin,
            axes: [col, row, normalize(cross(col, row))],
        }
    }

    pub fn point_to_patient(&self, v: [f64; 3]) -> [f64; 3] {
        let d = self.dir_to_patient(v);
        std::array::from_fn(|i| self.origin[i] + d[i])
    }

    pub fn point_from_patient(&self, p: [f64; 3]) -> [f64; 3] {
        self.dir_from_patient(sub(p, self.origin))
    }

    pub fn dir_to_patient(&self, v: [f64; 3]) -> [f64; 3] {
        std::array::from_fn(|i| {
            v[0] * self.axes[0][i] + v[1] * self.axes[1][i] + v[2] * self.axes[2][i]
        })
    }

    pub fn dir_from_patient(&self, d: [f64; 3]) -> [f64; 3] {
        [
            dot(d, self.axes[0]),
            dot(d, self.axes[1]),
            dot(d, self.axes[2]),
        ]
    }

    /// Display-frame shapes as a patient-mm spec of `for_uid`.
    pub fn spec_to_patient(
        &self,
        plane: Option<CutPlane>,
        block: Option<DentalBlock>,
        for_uid: &str,
        fill: FillPolicy,
    ) -> DefaceSpec {
        DefaceSpec {
            frame_of_reference_uid: for_uid.to_owned(),
            plane: plane.map(|p| CutPlane {
                point: self.point_to_patient(p.point),
                normal: normalize(self.dir_to_patient(p.normal)),
            }),
            block: block.map(|b| DentalBlock {
                center: self.point_to_patient(b.center),
                axes: b.axes.map(|a| self.dir_to_patient(a)),
                half: b.half,
            }),
            fill,
        }
    }

    /// A patient-mm spec as display-frame shapes.
    pub fn spec_from_patient(&self, spec: &DefaceSpec) -> (Option<CutPlane>, Option<DentalBlock>) {
        (
            spec.plane.map(|p| CutPlane {
                point: self.point_from_patient(p.point),
                normal: normalize(self.dir_from_patient(p.normal)),
            }),
            spec.block.map(|b| DentalBlock {
                center: self.point_from_patient(b.center),
                axes: b.axes.map(|a| self.dir_from_patient(a)),
                half: b.half,
            }),
        )
    }
}

/// Clip a convex polygon to `f(p) ≤ 0` for each affine `f`. Exact for convex
/// input — both the windows and the half-planes here are convex; it is never
/// applied to a contour, which may not be.
pub fn clip_convex(mut poly: Vec<[f64; 2]>, half_planes: &[(f64, f64, f64)]) -> Vec<[f64; 2]> {
    for &(a, b, c) in half_planes {
        if poly.is_empty() {
            break;
        }
        let f = |p: [f64; 2]| a * p[0] + b * p[1] + c;
        let mut out = Vec::with_capacity(poly.len() + 1);
        for i in 0..poly.len() {
            let (p, q) = (poly[i], poly[(i + 1) % poly.len()]);
            let (fp, fq) = (f(p), f(q));
            if fp <= 0.0 {
                out.push(p);
            }
            if (fp <= 0.0) != (fq <= 0.0) {
                let t = fp / (fp - fq);
                out.push([p[0] + t * (q[0] - p[0]), p[1] + t * (q[1] - p[1])]);
            }
        }
        poly = out;
    }
    poly
}

/// The removed half of a plane `o + x·u + y·v` (2-D half-planes in `(x, y)`),
/// as `a·x + b·y + c ≤ 0` constraints whose intersection is what [`masks`]
/// removes there through the cut plane. `None` when the cut plane is absent.
pub fn cut_half_plane(
    spec_plane: Option<&CutPlane>,
    o: [f64; 3],
    u: [f64; 3],
    v: [f64; 3],
) -> Option<(f64, f64, f64)> {
    let p = spec_plane?;
    // n·(o + x u + y v − q) > 0  ⇔  −(…) < 0
    Some((
        -dot(p.normal, u),
        -dot(p.normal, v),
        -dot(p.normal, sub(o, p.point)),
    ))
}

/// The block's six faces in the same 2-D form: inside the block is where all
/// six are `≤ 0`.
pub fn block_half_planes(
    block: &DentalBlock,
    o: [f64; 3],
    u: [f64; 3],
    v: [f64; 3],
) -> [(f64, f64, f64); 6] {
    let mut out = [(0.0, 0.0, 0.0); 6];
    for k in 0..3 {
        let a = dot(block.axes[k], u);
        let b = dot(block.axes[k], v);
        let c = dot(block.axes[k], sub(o, block.center));
        out[2 * k] = (a, b, c - block.half[k]);
        out[2 * k + 1] = (-a, -b, -c - block.half[k]);
    }
    out
}

/// A row-major 4×4 transform, patient mm of frame A → frame B (the DICOM
/// FrameOfReferenceTransformationMatrix convention).
pub type Mat4d = [[f64; 4]; 4];

/// Rotation part orthonormal within 1e-4, determinant +1, last row `0 0 0 1`.
/// Anything else — scale, shear, reflection, projection — cannot carry a
/// plane as a plane, so it is not a usable path (plan-57 §2.2).
pub fn is_rigid(m: &Mat4d) -> bool {
    const TOL: f64 = 1e-4;
    if m.iter().flatten().any(|v| !v.is_finite()) {
        return false;
    }
    if m[3][0].abs() > TOL || m[3][1].abs() > TOL || m[3][2].abs() > TOL {
        return false;
    }
    if (m[3][3] - 1.0).abs() > TOL {
        return false;
    }
    let col = |j: usize| [m[0][j], m[1][j], m[2][j]];
    for i in 0..3 {
        for j in 0..3 {
            let expect = if i == j { 1.0 } else { 0.0 };
            if (dot(col(i), col(j)) - expect).abs() > TOL {
                return false;
            }
        }
    }
    let det = dot(col(0), cross(col(1), col(2)));
    (det - 1.0).abs() <= TOL
}

/// Carry `spec` from its frame into `to_for` by `m` (frame A → frame B).
/// Points move as points, directions by the rotation part; half-extents are
/// unchanged. Refuses a non-rigid `m`.
pub fn carry(spec: &DefaceSpec, m: &Mat4d, to_for: &str) -> Result<DefaceSpec, String> {
    if !is_rigid(m) {
        return Err("the registration is not rigid".to_owned());
    }
    let point = |p: [f64; 3]| -> [f64; 3] {
        std::array::from_fn(|i| m[i][0] * p[0] + m[i][1] * p[1] + m[i][2] * p[2] + m[i][3])
    };
    let dir = |v: [f64; 3]| -> [f64; 3] {
        std::array::from_fn(|i| m[i][0] * v[0] + m[i][1] * v[1] + m[i][2] * v[2])
    };
    Ok(DefaceSpec {
        frame_of_reference_uid: to_for.to_owned(),
        plane: spec.plane.map(|p| CutPlane {
            point: point(p.point),
            normal: normalize(dir(p.normal)),
        }),
        block: spec.block.map(|b| DentalBlock {
            center: point(b.center),
            axes: [dir(b.axes[0]), dir(b.axes[1]), dir(b.axes[2])],
            half: b.half,
        }),
        fill: spec.fill,
    })
}

/// A FoR UID shortened to its last two components, for the report (plan-57
/// §7): enough to tell rows apart without making the report a linkage table.
pub fn short_for_uid(uid: &str) -> String {
    let parts: Vec<&str> = uid.split('.').collect();
    if parts.len() <= 2 {
        return uid.to_owned();
    }
    format!("…{}", parts[parts.len() - 2..].join("."))
}

// ---------------------------------------------------------------------------
// Vector helpers
// ---------------------------------------------------------------------------

#[inline]
pub fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
pub fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
pub fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
pub fn normalize(v: [f64; 3]) -> [f64; 3] {
    let n = dot(v, v).sqrt();
    if n <= 1e-12 {
        [0.0, 0.0, 0.0]
    } else {
        [v[0] / n, v[1] / n, v[2] / n]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AXIAL: ImagePlane = ImagePlane {
        origin: [-10.0, -10.0, 0.0],
        row_dir: [1.0, 0.0, 0.0],
        col_dir: [0.0, 1.0, 0.0],
        spacing: (1.0, 1.0),
        rows: 21,
        cols: 21,
    };

    fn plane_spec(normal: [f64; 3], point: [f64; 3]) -> DefaceSpec {
        DefaceSpec {
            frame_of_reference_uid: "1.2.3".into(),
            plane: Some(CutPlane { point, normal }),
            block: None,
            fill: FillPolicy::Air,
        }
    }

    /// Test 1: centres on the normal side are masked, the others untouched; a
    /// pixel exactly on the plane is kept.
    #[test]
    fn plane_side() {
        // Anterior is −y in LPS; the plane at y = −5, normal −y.
        let spec = plane_spec([0.0, -1.0, 0.0], [0.0, -5.0, 0.0]);
        let m = RowMasker::new(&spec, &AXIAL);
        for r in 0..AXIAL.rows {
            for c in 0..AXIAL.cols {
                let p = AXIAL.pixel_center(r, c);
                assert_eq!(m.masked(r, c), p[1] < -5.0, "pixel ({r},{c}) at {p:?}");
                assert_eq!(m.masked(r, c), masks(&spec, p));
            }
        }
        // Row 5 is y = −5 exactly: on the plane, kept.
        assert!(!m.masked(5, 3));
        assert!(m.masked(4, 3));
    }

    /// Test 2: an oriented (rotated) box masks exactly the centres inside it.
    #[test]
    fn box_inside() {
        let a = std::f64::consts::FRAC_PI_6;
        let spec = DefaceSpec {
            frame_of_reference_uid: "1.2.3".into(),
            plane: None,
            block: Some(DentalBlock {
                center: [1.0, 2.0, 0.0],
                axes: [
                    [a.cos(), a.sin(), 0.0],
                    [-a.sin(), a.cos(), 0.0],
                    [0.0, 0.0, 1.0],
                ],
                half: [6.0, 3.0, 2.0],
            }),
            fill: FillPolicy::Air,
        };
        let m = RowMasker::new(&spec, &AXIAL);
        let mut inside = 0;
        for r in 0..AXIAL.rows {
            for c in 0..AXIAL.cols {
                let p = AXIAL.pixel_center(r, c);
                let d = sub(p, [1.0, 2.0, 0.0]);
                let u = d[0] * a.cos() + d[1] * a.sin();
                let v = -d[0] * a.sin() + d[1] * a.cos();
                let expect = u.abs() <= 6.0 && v.abs() <= 3.0;
                assert_eq!(m.masked(r, c), expect, "({r},{c})");
                inside += expect as usize;
            }
        }
        assert!(inside > 20 && inside < 21 * 21 / 2, "{inside}");
        // A slice above the box's z extent masks nothing.
        let high = ImagePlane {
            origin: [-10.0, -10.0, 5.0],
            ..AXIAL
        };
        let mut any = false;
        RowMasker::new(&spec, &high).for_each_masked(&high, |_, _| any = true);
        assert!(!any);
    }

    /// Test 3: sagittal and coronal images in the same FoR decide the same
    /// patient point the same way an axial one does.
    #[test]
    fn tilted_localizer() {
        let spec = DefaceSpec {
            frame_of_reference_uid: "1.2.3".into(),
            plane: Some(CutPlane {
                // Off the sample grid: a centre exactly on the plane is a
                // rounding coin-toss, which is not what this test is about.
                point: [0.0, -4.37, 0.0],
                normal: normalize([0.0, -1.0, 0.3]),
            }),
            block: Some(DentalBlock {
                center: [0.0, 2.0, -2.0],
                axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
                half: [3.0, 2.0, 1.5],
            }),
            fill: FillPolicy::Air,
        };
        let sagittal = ImagePlane {
            origin: [0.0, -10.0, 10.0],
            row_dir: [0.0, 1.0, 0.0],
            col_dir: [0.0, 0.0, -1.0],
            spacing: (1.0, 1.0),
            rows: 21,
            cols: 21,
        };
        let coronal = ImagePlane {
            origin: [-10.0, 2.0, 10.0],
            row_dir: [1.0, 0.0, 0.0],
            col_dir: [0.0, 0.0, -1.0],
            spacing: (1.0, 1.0),
            rows: 21,
            cols: 21,
        };
        for z in [-2.0, 0.0, 3.0] {
            let axial = ImagePlane {
                origin: [-10.0, -10.0, z],
                ..AXIAL
            };
            let am = RowMasker::new(&spec, &axial);
            for geom in [sagittal, coronal] {
                let gm = RowMasker::new(&spec, &geom);
                for r in 0..geom.rows {
                    for c in 0..geom.cols {
                        let p = geom.pixel_center(r, c);
                        if (p[2] - z).abs() > 1e-9 {
                            continue;
                        }
                        // The same patient point on the axial slice.
                        let ar = (p[1] + 10.0).round() as usize;
                        let ac = (p[0] + 10.0).round() as usize;
                        assert_eq!(gm.masked(r, c), am.masked(ar, ac), "{p:?}");
                    }
                }
            }
        }
    }

    /// Test 16: display → patient → display is identity; patient differs from
    /// display when the origin is not zero, and a rotated IOP rotates it.
    #[test]
    fn frame_conversion_roundtrip() {
        let the_plane = CutPlane {
            point: [10.0, 20.0, 30.0],
            normal: [0.0, -1.0, 0.0],
        };
        let the_block = DentalBlock {
            center: [1.0, 2.0, 3.0],
            axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            half: [3.0, 2.0, 1.0],
        };
        let (plane, block) = (Some(the_plane), Some(the_block));
        let origin = [-250.0, -180.0, -600.5];
        let close = |a: [f64; 3], b: [f64; 3]| (0..3).all(|i| (a[i] - b[i]).abs() < 1e-9);

        // Identity orientation: the display frame is patient − origin.
        let axial = VolumeFrame::from_iop(origin, [1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
        let spec = axial.spec_to_patient(plane, block, "x", FillPolicy::Air);
        assert_eq!(spec.plane.unwrap().point, [-240.0, -160.0, -570.5]);
        let (lp, lb) = axial.spec_from_patient(&spec);
        assert_eq!(lp, plane);
        assert_eq!(lb, block);

        // Feet first: columns run −x, rows +y. Round trip still holds, and the
        // patient normal is the display normal turned with the axes.
        let ffs = VolumeFrame::from_iop(origin, [-1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
        let spec = ffs.spec_to_patient(plane, block, "x", FillPolicy::Air);
        assert!(close(spec.plane.unwrap().normal, [0.0, -1.0, 0.0]));
        assert!(close(spec.plane.unwrap().point, [-260.0, -160.0, -630.5]));
        let (lp, lb) = ffs.spec_from_patient(&spec);
        assert!(close(lp.unwrap().point, the_plane.point));
        assert!(close(lb.unwrap().center, the_block.center));
        // The same patient point is masked by both descriptions.
        let p_display = [10.0, 25.0, 30.0];
        let p_patient = ffs.point_to_patient(p_display);
        let local = DefaceSpec {
            frame_of_reference_uid: "x".into(),
            plane,
            block,
            fill: FillPolicy::Air,
        };
        assert_eq!(masks(&local, p_display), masks(&spec, p_patient));
    }

    fn rot_z(a: f64, t: [f64; 3]) -> Mat4d {
        [
            [a.cos(), -a.sin(), 0.0, t[0]],
            [a.sin(), a.cos(), 0.0, t[1]],
            [0.0, 0.0, 1.0, t[2]],
            [0.0, 0.0, 0.0, 1.0],
        ]
    }

    fn apply(m: &Mat4d, p: [f64; 3]) -> [f64; 3] {
        std::array::from_fn(|i| m[i][0] * p[0] + m[i][1] * p[1] + m[i][2] * p[2] + m[i][3])
    }

    /// Test 17: a spec carried by a rigid matrix masks the same physical
    /// points in frame B as the original does in frame A.
    #[test]
    fn rigid_carry() {
        let spec = DefaceSpec {
            frame_of_reference_uid: "A".into(),
            plane: Some(CutPlane {
                point: [0.13, -40.41, 0.07],
                normal: normalize([0.1, -1.0, 0.2]),
            }),
            block: Some(DentalBlock {
                center: [0.21, -20.33, -30.17],
                axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
                half: [35.0, 20.0, 17.5],
            }),
            fill: FillPolicy::Air,
        };
        let m = rot_z(0.4, [12.0, -7.0, 33.0]);
        let carried = carry(&spec, &m, "B").unwrap();
        assert_eq!(carried.frame_of_reference_uid, "B");
        // A phantom point set: a grid around the head.
        let mut checked = 0;
        for x in (-60..=60).step_by(7) {
            for y in (-90..=60).step_by(7) {
                for z in (-60..=40).step_by(9) {
                    let pa = [x as f64, y as f64, z as f64];
                    let pb = apply(&m, pa);
                    assert_eq!(masks(&spec, pa), masks(&carried, pb), "{pa:?}");
                    checked += 1;
                }
            }
        }
        assert!(checked > 1000);
    }

    /// Test 18: a matrix with scale or shear is refused as a carry path.
    #[test]
    fn non_rigid_rejected() {
        let spec = plane_spec([0.0, -1.0, 0.0], [0.0, 0.0, 0.0]);
        let mut scaled = rot_z(0.2, [0.0; 3]);
        scaled[0][0] *= 1.05;
        assert!(carry(&spec, &scaled, "B").is_err());
        let mut sheared = rot_z(0.0, [0.0; 3]);
        sheared[0][1] = 0.1;
        assert!(carry(&spec, &sheared, "B").is_err());
        let mut mirrored = rot_z(0.0, [0.0; 3]);
        mirrored[2][2] = -1.0;
        assert!(!is_rigid(&mirrored), "a reflection is not a rotation");
        assert!(is_rigid(&rot_z(1.0, [5.0, 6.0, 7.0])));
    }

    #[test]
    fn short_uid() {
        assert_eq!(short_for_uid("1.2.840.113619.2.55.3.7"), "…3.7");
        assert_eq!(short_for_uid("7"), "7");
    }
}
