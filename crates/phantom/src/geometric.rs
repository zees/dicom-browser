//! The geometric phantom (plan-61 §5): a box body with geometric inserts,
//! each of one fixed CT value. Ported from virtual-ct, whose shapes,
//! dimensions and local frames it keeps exactly, so a project made there
//! builds the same phantom here.
//!
//! The body is centred on patient (0, 0, 0). Shapes are listed in paint
//! order: where two overlap, the later one wins, as virtual-ct paints them.
//! Each shape's ROI is its own shape ([`RoiRule::Own`](crate::RoiRule::Own)),
//! not what is left visible of it, so overlapping inserts keep whole ROIs.

use glam::{Affine3A, DMat3, DVec3, Vec3};
use serde::{Deserialize, Serialize};

use crate::aabb::Aabb;
use crate::model::Phantom;
use crate::sdf::Sdf;
use crate::tissue::Tissue;
use crate::tree::{Node, StructureTree};

/// Bumped whenever a change to this code changes the phantom built from an
/// existing recipe.
///
/// 1: plan-61 G1.
pub const GEOMETRY_VERSION: u32 = 1;

/// Air around the body between the body and the edge of the rendered
/// region, mm.
const MARGIN_MM: f32 = 2.0;

/// The geometric phantom's recipe part.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeometricPhantom {
    /// The code version this recipe was made for.
    pub version: u32,
    pub body: BodyBox,
    /// CT value outside the body, HU.
    pub background_hu: f32,
    /// In paint order: a later shape wins where two overlap.
    pub shapes: Vec<ShapeSpec>,
    /// A fixed window (centre, width) for the preview and the export;
    /// `None`: from the materials ([`window_for_materials`]). A display
    /// setting: it changes nothing in the phantom.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<[f64; 2]>,
}

impl Default for GeometricPhantom {
    /// virtual-ct's new project: the 200 × 200 × 150 mm water body with one
    /// 20 mm sphere of 100 HU in its centre.
    fn default() -> Self {
        Self {
            version: GEOMETRY_VERSION,
            body: BodyBox::default(),
            background_hu: -1000.0,
            shapes: vec![ShapeSpec::new(
                "Sphere",
                ShapeKind::Sphere { r: 20.0 },
                [0.0; 3],
                100.0,
            )],
            window: None,
        }
    }
}

/// The body: a box centred on patient (0, 0, 0).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BodyBox {
    pub name: String,
    /// Edge lengths along patient x, y, z, mm.
    pub size_mm: [f64; 3],
    pub hu: f32,
    pub color: [u8; 3],
}

impl Default for BodyBox {
    fn default() -> Self {
        Self {
            name: "External".to_owned(),
            size_mm: [200.0, 200.0, 150.0],
            hu: 0.0,
            color: [0, 85, 255],
        }
    }
}

/// One insert.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShapeSpec {
    pub name: String,
    pub kind: ShapeKind,
    /// Patient mm, relative to the body centre.
    pub center_mm: [f64; 3],
    /// Local → world, row-major (as in `.vct.json`).
    pub rotation: [[f64; 3]; 3],
    pub hu: f32,
    pub color: [u8; 3],
    /// A hidden shape is not built at all: no structure, ROI or dose.
    pub visible: bool,
    /// Dose inside the shape for the RT Dose export, Gy; 0 = none.
    pub dose_gy: f32,
}

impl Default for ShapeSpec {
    fn default() -> Self {
        Self::new("Sphere", ShapeKind::Sphere { r: 20.0 }, [0.0; 3], 100.0)
    }
}

impl ShapeSpec {
    /// A visible, unrotated shape in its kind's colour, with a dose of 1 Gy.
    pub fn new(name: &str, kind: ShapeKind, center_mm: [f64; 3], hu: f32) -> Self {
        Self {
            name: name.to_owned(),
            color: kind.default_color(),
            kind,
            center_mm,
            rotation: IDENTITY,
            hu,
            visible: true,
            dose_gy: 1.0,
        }
    }

    /// The rotation as a proper rotation matrix (columns: the local axes in
    /// patient space): orthonormalised, and a warning when it had to change
    /// by more than 1e-6 or was a mirror.
    pub fn rotation_matrix(&self) -> (DMat3, Option<String>) {
        orthonormal(&self.rotation, &self.name)
    }

    /// The shape in patient space.
    pub fn sdf(&self) -> Sdf {
        let (rot, _) = self.rotation_matrix();
        let c = DVec3::from(self.center_mm);
        self.kind
            .local_sdf()
            .transformed(Affine3A::from_mat3_translation(rot.as_mat3(), c.as_vec3()))
    }
}

/// The identity rotation, row-major.
pub const IDENTITY: [[f64; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

/// `rows` (row-major) as the nearest rotation: Gram–Schmidt on the first
/// two columns, the third their cross product.
fn orthonormal(rows: &[[f64; 3]; 3], name: &str) -> (DMat3, Option<String>) {
    let m = DMat3::from_cols_array_2d(rows).transpose();
    let x = m.x_axis.normalize_or(DVec3::X);
    let y = (m.y_axis - x * x.dot(m.y_axis)).normalize_or(x.any_orthonormal_vector());
    let r = DMat3::from_cols(x, y, x.cross(y));
    let off = (m - r)
        .to_cols_array()
        .iter()
        .fold(0.0f64, |a, v| a.max(v.abs()));
    let warning = if m.determinant() < 0.0 {
        Some(format!(
            "{name}: the rotation is a mirror; it was replaced by the nearest rotation"
        ))
    } else if off > 1e-6 {
        Some(format!(
            "{name}: the rotation was not orthonormal (off by {off:.2e}); it was corrected"
        ))
    } else {
        None
    };
    (r, warning)
}

/// A shape's kind and dimensions, in mm, in its local frame: centred on the
/// origin, along local `z` where it has an axis. Cone and pyramids have
/// their base at `z = −h/2` and their apex or top at `+h/2`; the torus lies
/// about local `z` (virtual-ct's frames).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum ShapeKind {
    Sphere {
        r: f64,
    },
    Cuboid {
        size: [f64; 3],
    },
    Cylinder {
        r: f64,
        h: f64,
    },
    Cone {
        r: f64,
        h: f64,
    },
    ConeFrustum {
        r_bottom: f64,
        r_top: f64,
        h: f64,
    },
    Pyramid {
        w: f64,
        d: f64,
        h: f64,
    },
    TruncatedPyramid {
        w_bottom: f64,
        d_bottom: f64,
        w_top: f64,
        d_top: f64,
        h: f64,
    },
    Torus {
        major: f64,
        minor: f64,
    },
    /// Not in virtual-ct.
    Ellipsoid {
        radii: [f64; 3],
    },
}

impl ShapeKind {
    /// One of each, with virtual-ct's default dimensions.
    pub const ALL: [ShapeKind; 9] = [
        ShapeKind::Sphere { r: 20.0 },
        ShapeKind::Cuboid { size: [20.0; 3] },
        ShapeKind::Cylinder { r: 15.0, h: 40.0 },
        ShapeKind::Cone { r: 20.0, h: 40.0 },
        ShapeKind::ConeFrustum {
            r_bottom: 20.0,
            r_top: 10.0,
            h: 40.0,
        },
        ShapeKind::Pyramid {
            w: 30.0,
            d: 30.0,
            h: 40.0,
        },
        ShapeKind::TruncatedPyramid {
            w_bottom: 30.0,
            d_bottom: 30.0,
            w_top: 15.0,
            d_top: 15.0,
            h: 40.0,
        },
        ShapeKind::Torus {
            major: 20.0,
            minor: 6.0,
        },
        ShapeKind::Ellipsoid {
            radii: [25.0, 15.0, 10.0],
        },
    ];

    /// The kind's name, as in `.vct.json`.
    pub fn name(&self) -> &'static str {
        match self {
            ShapeKind::Sphere { .. } => "Sphere",
            ShapeKind::Cuboid { .. } => "Cuboid",
            ShapeKind::Cylinder { .. } => "Cylinder",
            ShapeKind::Cone { .. } => "Cone",
            ShapeKind::ConeFrustum { .. } => "ConeFrustum",
            ShapeKind::Pyramid { .. } => "Pyramid",
            ShapeKind::TruncatedPyramid { .. } => "TruncatedPyramid",
            ShapeKind::Torus { .. } => "Torus",
            ShapeKind::Ellipsoid { .. } => "Ellipsoid",
        }
    }

    /// The kind with its default dimensions.
    pub fn default_of(name: &str) -> Option<ShapeKind> {
        Self::ALL.into_iter().find(|k| k.name() == name)
    }

    /// virtual-ct's colour for the kind.
    pub fn default_color(&self) -> [u8; 3] {
        match self {
            ShapeKind::Sphere { .. } => [255, 170, 0],
            ShapeKind::Cuboid { .. } => [0, 221, 85],
            ShapeKind::Cylinder { .. } => [0, 204, 255],
            ShapeKind::Cone { .. } => [255, 68, 204],
            ShapeKind::ConeFrustum { .. } => [255, 102, 0],
            ShapeKind::Pyramid { .. } => [170, 68, 255],
            ShapeKind::TruncatedPyramid { .. } => [68, 255, 187],
            ShapeKind::Torus { .. } => [221, 255, 0],
            ShapeKind::Ellipsoid { .. } => [255, 120, 120],
        }
    }

    /// A one-line summary of the dimensions (virtual-ct's `describe()`).
    pub fn describe(&self) -> String {
        match *self {
            ShapeKind::Sphere { r } => format!("r={r:.1}mm"),
            ShapeKind::Cuboid { size: [x, y, z] } => format!("{x:.1}×{y:.1}×{z:.1}mm"),
            ShapeKind::Cylinder { r, h } | ShapeKind::Cone { r, h } => {
                format!("r={r:.1}mm, h={h:.1}mm")
            }
            ShapeKind::ConeFrustum { r_bottom, r_top, h } => {
                format!("r_bot={r_bottom:.1}mm, r_top={r_top:.1}mm, h={h:.1}mm")
            }
            ShapeKind::Pyramid { w, d, h } => format!("{w:.1}×{d:.1}mm base, h={h:.1}mm"),
            ShapeKind::TruncatedPyramid {
                w_bottom,
                d_bottom,
                w_top,
                d_top,
                h,
            } => format!(
                "bot={w_bottom:.1}×{d_bottom:.1}mm, top={w_top:.1}×{d_top:.1}mm, h={h:.1}mm"
            ),
            ShapeKind::Torus { major, minor } => format!("R={major:.1}mm, r={minor:.1}mm"),
            ShapeKind::Ellipsoid { radii: [a, b, c] } => {
                format!("radii {a:.1}×{b:.1}×{c:.1}mm")
            }
        }
    }

    /// The shape in its local frame.
    pub fn local_sdf(&self) -> Sdf {
        let f = |v: f64| v.max(1e-3) as f32;
        match *self {
            ShapeKind::Sphere { r } => Sdf::sphere(Vec3::ZERO, f(r)),
            ShapeKind::Cuboid { size } => {
                Sdf::rounded_box(Vec3::ZERO, Vec3::from(size.map(f)) / 2.0, 0.0)
            }
            ShapeKind::Cylinder { r, h } => Sdf::capped_cylinder(f(r), f(h)),
            ShapeKind::Cone { r, h } => Sdf::capped_cone(f(h), f(r), 0.0),
            ShapeKind::ConeFrustum { r_bottom, r_top, h } => {
                Sdf::capped_cone(f(h), r_bottom.max(0.0) as f32, r_top.max(0.0) as f32)
            }
            ShapeKind::Pyramid { w, d, h } => Sdf::frustum(f(h), [f(w), f(d)], [0.0, 0.0]),
            ShapeKind::TruncatedPyramid {
                w_bottom,
                d_bottom,
                w_top,
                d_top,
                h,
            } => Sdf::frustum(
                f(h),
                [w_bottom.max(0.0) as f32, d_bottom.max(0.0) as f32],
                [w_top.max(0.0) as f32, d_top.max(0.0) as f32],
            ),
            ShapeKind::Torus { major, minor } => Sdf::torus(f(major), f(minor)),
            ShapeKind::Ellipsoid { radii } => Sdf::ellipsoid(Vec3::ZERO, Vec3::from(radii.map(f))),
        }
    }

    /// Radius of a ball about the centre that holds the shape.
    pub fn bounding_radius(&self) -> f64 {
        let b = self.local_sdf().bbox();
        b.min.length().max(b.max.length()) as f64
    }

    /// Whether every dimension is positive (a frustum's top may be 0).
    pub fn is_valid(&self) -> bool {
        let pos = |v: &[f64]| v.iter().all(|x| x.is_finite() && *x > 0.0);
        let non_neg = |v: &[f64]| v.iter().all(|x| x.is_finite() && *x >= 0.0);
        match *self {
            ShapeKind::Sphere { r } => pos(&[r]),
            ShapeKind::Cuboid { size } => pos(&size),
            ShapeKind::Cylinder { r, h } | ShapeKind::Cone { r, h } => pos(&[r, h]),
            ShapeKind::ConeFrustum { r_bottom, r_top, h } => {
                pos(&[h]) && non_neg(&[r_bottom, r_top]) && r_bottom.max(r_top) > 0.0
            }
            ShapeKind::Pyramid { w, d, h } => pos(&[w, d, h]),
            ShapeKind::TruncatedPyramid {
                w_bottom,
                d_bottom,
                w_top,
                d_top,
                h,
            } => {
                pos(&[h])
                    && non_neg(&[w_bottom, d_bottom, w_top, d_top])
                    && w_bottom.max(w_top) > 0.0
                    && d_bottom.max(d_top) > 0.0
            }
            ShapeKind::Torus { major, minor } => pos(&[major, minor]),
            ShapeKind::Ellipsoid { radii } => pos(&radii),
        }
    }
}

/// Structure key of the body.
pub const BODY_KEY: &str = "external";

/// Structure key of the shape at `index` in the list.
pub fn shape_key(index: usize) -> String {
    format!("shape_{index}")
}

impl GeometricPhantom {
    /// The visible shapes with their list index.
    pub fn visible(&self) -> impl Iterator<Item = (usize, &ShapeSpec)> {
        self.shapes.iter().enumerate().filter(|(_, s)| s.visible)
    }

    /// The body box in patient space.
    pub fn body_box(&self) -> Aabb {
        Aabb::around(
            Vec3::ZERO,
            DVec3::from(self.body.size_mm)
                .as_vec3()
                .max(Vec3::splat(1e-3))
                / 2.0,
        )
    }

    /// The window the phantom is shown and exported with: the fixed one,
    /// or one spanning the materials.
    pub fn window(&self) -> (f64, f64) {
        match self.window {
            Some([c, w]) => (c, w),
            None => window_for_materials(&self.material_hu()),
        }
    }

    /// The CT values of the body and the visible shapes (background left
    /// out): what an automatic window spans (virtual-ct's
    /// `material_hu_values`).
    pub fn material_hu(&self) -> Vec<f32> {
        std::iter::once(self.body.hu)
            .chain(self.visible().map(|(_, s)| s.hu))
            .collect()
    }

    /// Build the structure tree: every visible shape a top-level node before
    /// the body, in reverse list order (the first sibling wins in the tree,
    /// the last shape in virtual-ct), numbered body first and then the
    /// shapes in list order (plan-61 §5.3).
    /// What [`build`](Self::build) will warn about: shapes left out for a
    /// dimension that is not positive, rotations it corrects. In list order.
    pub fn warnings(&self) -> Vec<String> {
        self.visible()
            .filter_map(|(_, s)| {
                if !s.kind.is_valid() {
                    Some(format!("{}: a dimension is not positive; left out", s.name))
                } else {
                    s.rotation_matrix().1
                }
            })
            .collect()
    }

    pub fn build(&self) -> Phantom {
        let warnings = self.warnings();
        let mut roots = Vec::new();
        let mut keys = vec![BODY_KEY.to_owned()];
        let mut bounds = self.body_box();
        let built: Vec<(usize, &ShapeSpec)> =
            self.visible().filter(|(_, s)| s.kind.is_valid()).collect();
        for &(i, s) in built.iter().rev() {
            let sdf = s.sdf();
            bounds = bounds.union(&sdf.bbox());
            roots.push(
                Node::new(shape_key(i), s.name.clone(), Tissue::SoftTissue, sdf)
                    .roi(s.color)
                    .own_roi()
                    .hu(s.hu)
                    .dose(s.dose_gy),
            );
        }
        keys.extend(built.iter().map(|(i, _)| shape_key(*i)));
        let body = &self.body;
        roots.push(
            Node::new(
                BODY_KEY,
                body.name.clone(),
                Tissue::SoftTissue,
                Sdf::rounded_box(Vec3::ZERO, self.body_box().size() / 2.0, 0.0),
            )
            .roi(body.color)
            .own_roi()
            .hu(body.hu),
        );
        let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
        let tree = StructureTree::build(roots).renumbered(&keys);
        Phantom::new(tree, bounds.grow(MARGIN_MM), 0)
            .with_background_hu(self.background_hu)
            .with_warnings(warnings)
    }
}

/// A window (centre, width) that spans `material_hu`, the CT values of the
/// body and the inserts (virtual-ct's `window_for_materials`): centred on
/// their range, widened by 20 % plus 100 HU so the lowest and highest land
/// on distinct greys. Background air is left out on purpose.
pub fn window_for_materials(material_hu: &[f32]) -> (f64, f64) {
    let lo = material_hu.iter().copied().fold(f32::INFINITY, f32::min) as f64;
    let hi = material_hu
        .iter()
        .copied()
        .fold(f32::NEG_INFINITY, f32::max) as f64;
    if !lo.is_finite() {
        return (0.0, 400.0);
    }
    ((lo + hi) / 2.0, (hi - lo).max(1.0) * 1.2 + 100.0)
}

/// Ready-made sets of inserts (plan-61 §5.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Template {
    /// The body alone.
    EmptyBody,
    /// Every kind once, in a ring, each with its own HU.
    OneOfEach,
    /// A sphere half inside a cuboid, a torus round a cylinder: checks that
    /// overlapping inserts keep whole ROIs.
    Overlaps,
    /// A 1 mm cylinder and a 2 mm sphere: partial volume and contour limits.
    ThinAndSmall,
}

impl Template {
    pub const ALL: [Template; 4] = [
        Template::EmptyBody,
        Template::OneOfEach,
        Template::Overlaps,
        Template::ThinAndSmall,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Template::EmptyBody => "Empty body",
            Template::OneOfEach => "One of each",
            Template::Overlaps => "Overlaps",
            Template::ThinAndSmall => "Thin and small",
        }
    }

    /// The template's inserts in the default body.
    pub fn phantom(self) -> GeometricPhantom {
        let shapes = match self {
            Template::EmptyBody => Vec::new(),
            Template::OneOfEach => {
                // The torus in the middle, the rest on a ring 70 mm out.
                let ring: Vec<ShapeKind> = ShapeKind::ALL
                    .into_iter()
                    .filter(|k| !matches!(k, ShapeKind::Torus { .. }))
                    .collect();
                let hu = [-500.0, -100.0, 50.0, 200.0, 400.0, 700.0, 1000.0, 1500.0];
                let mut v: Vec<ShapeSpec> = ring
                    .iter()
                    .zip(hu)
                    .enumerate()
                    .map(|(i, (k, hu))| {
                        let a = std::f64::consts::TAU * i as f64 / ring.len() as f64;
                        ShapeSpec::new(k.name(), *k, [70.0 * a.cos(), 70.0 * a.sin(), 0.0], hu)
                    })
                    .collect();
                v.push(ShapeSpec::new(
                    "Torus",
                    ShapeKind::Torus {
                        major: 20.0,
                        minor: 6.0,
                    },
                    [0.0; 3],
                    300.0,
                ));
                v
            }
            Template::Overlaps => vec![
                ShapeSpec::new(
                    "Sphere",
                    ShapeKind::Sphere { r: 20.0 },
                    [-40.0, 0.0, 0.0],
                    100.0,
                ),
                ShapeSpec::new(
                    "Cuboid",
                    ShapeKind::Cuboid { size: [40.0; 3] },
                    [-20.0, 0.0, 0.0],
                    400.0,
                ),
                ShapeSpec::new(
                    "Cylinder",
                    ShapeKind::Cylinder { r: 16.0, h: 60.0 },
                    [45.0, 0.0, 0.0],
                    200.0,
                ),
                ShapeSpec::new(
                    "Torus",
                    ShapeKind::Torus {
                        major: 20.0,
                        minor: 6.0,
                    },
                    [45.0, 0.0, 0.0],
                    800.0,
                ),
            ],
            Template::ThinAndSmall => vec![
                ShapeSpec::new(
                    "Cylinder 1 mm",
                    ShapeKind::Cylinder { r: 0.5, h: 60.0 },
                    [-20.0, 0.0, 0.0],
                    1000.0,
                ),
                ShapeSpec::new(
                    "Sphere 2 mm",
                    ShapeKind::Sphere { r: 1.0 },
                    [20.0, 0.0, 0.0],
                    1000.0,
                ),
            ],
        };
        GeometricPhantom {
            shapes,
            ..GeometricPhantom::default()
        }
    }
}

/// `rows` (a local → world rotation, row-major) turned further by `deg`
/// about the patient axis `axis` (0 = x, 1 = y, 2 = z): virtual-ct's
/// incremental rotation buttons.
pub fn rotated(rows: &[[f64; 3]; 3], axis: usize, deg: f64) -> [[f64; 3]; 3] {
    let r = deg.to_radians();
    let turn = match axis {
        0 => DMat3::from_rotation_x(r),
        1 => DMat3::from_rotation_y(r),
        _ => DMat3::from_rotation_z(r),
    };
    let m = turn * DMat3::from_cols_array_2d(rows).transpose();
    m.transpose().to_cols_array_2d()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ct::{CtParams, CtRenderer, Kernel, Supersample};
    use crate::grid::Grid;
    use crate::rng::SplitMix64;
    use crate::tree::OUTSIDE;

    /// virtual-ct's `inside_local` of each kind, transcribed (closed sets).
    fn vct_inside(kind: &ShapeKind, x: f64, y: f64, z: f64) -> bool {
        let clip01 = |t: f64| t.clamp(0.0, 1.0);
        match *kind {
            // (x**2 + y**2 + z**2) <= r**2
            ShapeKind::Sphere { r } => x * x + y * y + z * z <= r * r,
            // |x| <= hx & |y| <= hy & |z| <= hz
            ShapeKind::Cuboid { size } => {
                x.abs() <= size[0] / 2.0 && y.abs() <= size[1] / 2.0 && z.abs() <= size[2] / 2.0
            }
            // x**2 + y**2 <= r**2 & |z| <= h/2
            ShapeKind::Cylinder { r, h } => x * x + y * y <= r * r && z.abs() <= h / 2.0,
            // t = clip((z + h/2)/h, 0, 1); r_at_z = r(1 − t)
            ShapeKind::Cone { r, h } => {
                let t = clip01((z + h / 2.0) / h);
                let rz = r * (1.0 - t);
                x * x + y * y <= rz * rz && z.abs() <= h / 2.0
            }
            // r_at_z = r_bot + t (r_top − r_bot)
            ShapeKind::ConeFrustum { r_bottom, r_top, h } => {
                let t = clip01((z + h / 2.0) / h);
                let rz = r_bottom + t * (r_top - r_bottom);
                x * x + y * y <= rz * rz && z.abs() <= h / 2.0
            }
            // hx = w/2 (1 − t), hy = d/2 (1 − t)
            ShapeKind::Pyramid { w, d, h } => {
                let t = clip01((z + h / 2.0) / h);
                x.abs() <= w / 2.0 * (1.0 - t)
                    && y.abs() <= d / 2.0 * (1.0 - t)
                    && z.abs() <= h / 2.0
            }
            // hx = (w_bot + t (w_top − w_bot)) / 2, likewise hy
            ShapeKind::TruncatedPyramid {
                w_bottom,
                d_bottom,
                w_top,
                d_top,
                h,
            } => {
                let t = clip01((z + h / 2.0) / h);
                x.abs() <= (w_bottom + t * (w_top - w_bottom)) / 2.0
                    && y.abs() <= (d_bottom + t * (d_top - d_bottom)) / 2.0
                    && z.abs() <= h / 2.0
            }
            // (hypot(x, y) − R)**2 + z**2 <= r**2
            ShapeKind::Torus { major, minor } => {
                let ring = x.hypot(y) - major;
                ring * ring + z * z <= minor * minor
            }
            ShapeKind::Ellipsoid { radii } => {
                (x / radii[0]).powi(2) + (y / radii[1]).powi(2) + (z / radii[2]).powi(2) <= 1.0
            }
        }
    }

    fn random_rotation(r: &mut SplitMix64) -> [[f64; 3]; 3] {
        let mut m = IDENTITY;
        for axis in 0..3 {
            m = rotated(&m, axis, r.range_f32(-180.0, 180.0) as f64);
        }
        m
    }

    /// Every kind, rotated and moved, labels each point as virtual-ct's
    /// definition does (points within 1 µm of the surface aside).
    #[test]
    fn shapes_match_virtual_ct() {
        let mut r = SplitMix64::new(61);
        for kind in ShapeKind::ALL {
            for trial in 0..3 {
                let mut s = ShapeSpec::new("S", kind, [5.0, -7.0, 3.0], 100.0);
                if trial > 0 {
                    s.rotation = random_rotation(&mut r);
                }
                let g = GeometricPhantom {
                    shapes: vec![s.clone()],
                    ..GeometricPhantom::default()
                };
                let p = g.build();
                let sdf = s.sdf();
                let rot = s.rotation_matrix().0;
                let ext = kind.bounding_radius() as f32 + 3.0;
                let mut inside = 0;
                for _ in 0..20_000 {
                    let q = Vec3::new(
                        5.0 + r.range_f32(-ext, ext),
                        -7.0 + r.range_f32(-ext, ext),
                        3.0 + r.range_f32(-ext, ext),
                    );
                    if sdf.eval(q).abs() < 1e-3 {
                        continue;
                    }
                    let local = rot.transpose() * (q.as_dvec3() - DVec3::new(5.0, -7.0, 3.0));
                    let want = vct_inside(&kind, local.x, local.y, local.z);
                    let label = p.tree().label_at(q);
                    assert_eq!(label == 2, want, "{kind:?} trial {trial} at {q}: {local}");
                    inside += usize::from(want);
                }
                assert!(inside > 500, "{kind:?}: {inside} points inside");
            }
        }
    }

    /// The body comes first, then the shapes in list order; where shapes
    /// overlap the later one wins; each ROI is its whole shape; hidden
    /// shapes are not built.
    #[test]
    fn overlaps_resolve_by_list_order_and_rois_stay_whole() {
        let mut hidden = ShapeSpec::new(
            "Hidden",
            ShapeKind::Sphere { r: 5.0 },
            [60.0, 0.0, 0.0],
            9.0,
        );
        hidden.visible = false;
        let g = GeometricPhantom {
            shapes: vec![
                ShapeSpec::new("Sphere", ShapeKind::Sphere { r: 20.0 }, [0.0; 3], 100.0),
                hidden,
                ShapeSpec::new(
                    "Cuboid",
                    ShapeKind::Cuboid { size: [40.0; 3] },
                    [20.0, 0.0, 0.0],
                    300.0,
                ),
            ],
            ..GeometricPhantom::default()
        };
        let p = g.build();
        let names: Vec<_> = p.structures().iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["External", "Sphere", "Cuboid"]);
        let keys: Vec<_> = p.structures().iter().map(|s| s.key.as_str()).collect();
        assert_eq!(keys, ["external", "shape_0", "shape_2"]);
        let t = p.tree();
        assert_eq!(
            t.label_at(Vec3::new(10.0, 0.0, 0.0)),
            3,
            "the later shape wins"
        );
        assert_eq!(t.label_at(Vec3::new(-10.0, 0.0, 0.0)), 2);
        assert_eq!(t.label_at(Vec3::new(-80.0, 0.0, 0.0)), 1);
        assert_eq!(t.label_at(Vec3::new(60.0, 0.0, 0.0)), 1, "hidden: body");
        assert_eq!(t.label_at(Vec3::new(0.0, 0.0, 90.0)), OUTSIDE);

        let grid = Grid::iso(&p.bounds(), 2.0);
        let labels = crate::ct::render_labels(&p, &grid, None).unwrap();
        let masks = p.roi_masks(&labels);
        assert_eq!(masks.iter().map(|m| m.id).collect::<Vec<_>>(), [1, 2, 3]);
        let sphere = &masks[1];
        // Its whole ball, though the cuboid covers half of it.
        let ball = (4.0 / 3.0 * std::f64::consts::PI * 20f64.powi(3)) / 8.0;
        let n = sphere.voxel_count() as f64;
        assert!((n - ball).abs() / ball < 0.03, "{n} voxels vs {ball}");
        let labelled = labels.data.iter().filter(|l| **l == 2).count() as f64;
        assert!(
            labelled < 0.7 * n,
            "the label shows only the uncovered part"
        );
        // The body's ROI is the whole box, shapes included.
        let body = &masks[0];
        let box_voxels = labels.data.iter().filter(|l| **l != OUTSIDE).count();
        assert_eq!(body.voxel_count(), box_voxels);
        // The cuboid wins: its own mask is its label.
        let cuboid = labels.data.iter().filter(|l| **l == 3).count();
        assert_eq!(masks[2].voxel_count(), cuboid);
    }

    fn flat_ct() -> CtParams {
        CtParams {
            kernel: Kernel::None,
            noise_sigma_hu: 0.0,
            supersample: Supersample::Regular(4),
            ..CtParams::default()
        }
    }

    /// Fixed values: body, insert and background exactly, no texture.
    #[test]
    fn materials_render_at_their_values() {
        let g = GeometricPhantom {
            background_hu: -900.0,
            ..GeometricPhantom::default()
        };
        let p = g.build();
        let grid = Grid::iso(&p.bounds(), 4.0);
        let out = CtRenderer::new(flat_ct()).render(&p, &grid, None).unwrap();
        let at = |q: DVec3| {
            let v = grid.world_to_voxel(q).round();
            out.hu.get(v.x as usize, v.y as usize, v.z as usize)
        };
        assert_eq!(at(DVec3::ZERO), 100);
        assert_eq!(at(DVec3::new(60.0, 50.0, 30.0)), 0);
        assert_eq!(out.hu.get(0, 0, 0), -900);
        assert_eq!(g.material_hu(), [0.0, 100.0]);
    }

    /// Plan-61 §9: a 20 mm sphere at 1 mm with `Regular(4)` holds its
    /// volume in the partial-volume values within 0.5 %; a cuboid whose
    /// faces lie on voxel faces gives no partial voxel.
    #[test]
    fn partial_volume_matches_the_analytic_volume() {
        let g = GeometricPhantom {
            body: BodyBox {
                size_mm: [60.0; 3],
                ..BodyBox::default()
            },
            shapes: vec![ShapeSpec::new(
                "Sphere",
                ShapeKind::Sphere { r: 20.0 },
                [0.3, -0.2, 0.1],
                1000.0,
            )],
            ..GeometricPhantom::default()
        };
        let p = g.build();
        let grid = Grid::axis_aligned([50; 3], [1.0; 3], DVec3::splat(-24.5));
        let out = CtRenderer::new(flat_ct()).render(&p, &grid, None).unwrap();
        let excess: f64 = out.hu.data.iter().map(|h| *h as f64 / 1000.0).sum();
        let want = 4.0 / 3.0 * std::f64::consts::PI * 8000.0;
        assert!((excess - want).abs() / want < 0.005, "{excess} vs {want}");

        // Voxel faces at half-integers: a 20 mm cube from −10 to 10 has
        // every face on one.
        let g = GeometricPhantom {
            shapes: vec![ShapeSpec::new(
                "Cube",
                ShapeKind::Cuboid { size: [20.0; 3] },
                [0.0; 3],
                1000.0,
            )],
            ..g
        };
        let grid = Grid::axis_aligned([40; 3], [1.0; 3], DVec3::splat(-19.5));
        let out = CtRenderer::new(flat_ct())
            .render(&g.build(), &grid, None)
            .unwrap();
        assert!(out.hu.data.iter().all(|h| *h == 0 || *h == 1000));
        assert_eq!(out.hu.data.iter().filter(|h| **h == 1000).count(), 8000);
    }

    /// virtual-ct's `test_torus`: the volume within 1 % and the hole.
    #[test]
    fn a_torus_has_its_volume_and_its_hole() {
        let g = GeometricPhantom {
            body: BodyBox {
                size_mm: [80.0, 80.0, 40.0],
                ..BodyBox::default()
            },
            shapes: vec![ShapeSpec::new(
                "T",
                ShapeKind::Torus {
                    major: 20.0,
                    minor: 6.0,
                },
                [0.0; 3],
                1000.0,
            )],
            ..GeometricPhantom::default()
        };
        let p = g.build();
        let grid = Grid::axis_aligned([80, 80, 40], [1.0; 3], DVec3::new(-39.5, -39.5, -19.5));
        let out = CtRenderer::new(flat_ct()).render(&p, &grid, None).unwrap();
        let covered: f64 = out
            .hu
            .data
            .iter()
            .map(|h| (*h as f64 / 1000.0).clamp(0.0, 1.0))
            .sum();
        let want = 2.0 * std::f64::consts::PI.powi(2) * 20.0 * 36.0;
        assert!((covered - want).abs() / want < 0.01, "{covered} vs {want}");
        let t = p.tree();
        assert_eq!(t.label_at(Vec3::ZERO), 1, "the hole is body");
        assert_eq!(t.label_at(Vec3::new(20.0, 0.0, 0.0)), 2);
        assert_eq!(t.label_at(Vec3::new(20.0, 0.0, 6.5)), 1);
    }

    /// virtual-ct's `test_ct_windowing`: centred on the materials, 20 %
    /// plus 100 HU wider than their range.
    #[test]
    fn the_window_spans_the_materials() {
        assert_eq!(window_for_materials(&[0.0, 100.0]), (50.0, 220.0));
        assert_eq!(window_for_materials(&[-500.0, 1500.0]), (500.0, 2500.0));
        assert_eq!(window_for_materials(&[40.0]), (40.0, 101.2));
        assert_eq!(window_for_materials(&[]), (0.0, 400.0));
    }

    /// Every template builds without warnings, every shape inside the
    /// body, every shape its own structure; the overlaps really overlap.
    #[test]
    fn templates_build() {
        for t in Template::ALL {
            let g = t.phantom();
            let p = g.build();
            assert!(p.warnings().is_empty(), "{t:?}: {:?}", p.warnings());
            assert_eq!(p.structures().len(), 1 + g.shapes.len(), "{t:?}");
            for s in &g.shapes {
                assert!(
                    g.body_box().contains_box(&s.sdf().bbox()),
                    "{t:?}: {}",
                    s.name
                );
            }
        }
        let g = Template::Overlaps.phantom();
        let p = g.build();
        let t = p.tree();
        // Inside the sphere where the cuboid covers it, and inside the
        // cylinder where the torus tube passes.
        assert_eq!(t.label_at(Vec3::new(-30.0, 0.0, 0.0)), 3);
        assert_eq!(t.label_at(Vec3::new(45.0 + 15.0, 0.0, 0.0)), 5);
    }

    #[test]
    fn rotations_are_kept_proper() {
        let mut s = ShapeSpec::default();
        assert!(s.rotation_matrix().1.is_none());
        s.rotation = rotated(&IDENTITY, 0, 30.0);
        let (m, w) = s.rotation_matrix();
        assert!(w.is_none());
        assert!(m.abs_diff_eq(DMat3::from_rotation_x(30f64.to_radians()), 1e-12));
        s.rotation[0][0] = 1.01;
        assert!(s.rotation_matrix().1.is_some());
        s.rotation = [[-1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let (m, w) = s.rotation_matrix();
        assert!(w.unwrap().contains("mirror"));
        assert!((m.determinant() - 1.0).abs() < 1e-12);
    }

    #[test]
    fn recipes_round_trip_through_serde() {
        let mut g = GeometricPhantom::default();
        g.shapes.extend(
            ShapeKind::ALL
                .iter()
                .map(|k| ShapeSpec::new(k.name(), *k, [1.0, 2.0, 3.0], 50.0)),
        );
        let json = serde_json::to_string(&g).unwrap();
        assert_eq!(serde_json::from_str::<GeometricPhantom>(&json).unwrap(), g);
        let partial: GeometricPhantom = serde_json::from_str(r#"{"background_hu": -500}"#).unwrap();
        assert_eq!(partial.body, BodyBox::default());
        for k in ShapeKind::ALL {
            assert_eq!(ShapeKind::default_of(k.name()), Some(k));
        }
    }

    /// Plan-61 §7.5: every shape carries its dose; 0 is none, the body has
    /// none.
    #[test]
    fn shapes_carry_their_dose() {
        let mut g = Template::Overlaps.phantom();
        g.shapes[1].dose_gy = 2.5;
        g.shapes[2].dose_gy = 0.0;
        let p = g.build();
        let doses: Vec<_> = p.structures().iter().map(|s| s.dose_gy).collect();
        assert_eq!(doses, [None, Some(1.0), Some(2.5), None, Some(1.0)]);
    }
}
