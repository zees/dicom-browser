//! virtual-ct projects (`*.vct.json`, plan-61 §5.5): import into a
//! geometric phantom recipe, and export one back so a phantom can be checked
//! in the Python tool as well.
//!
//! The file: `{ patient {name, id, sex}, spacing {xy, z}, shapes [...],
//! windowing {center, width} }`. Each shape has `type`, `name`, `center`,
//! `hu_value`, `rotation` (local → world, row-major), `visible`, `color`
//! and its kind's fields; a `PhantomBody` entry sets the body. Unknown
//! fields are ignored; an unknown shape type fails with its name.

use ::phantom::geometric::{BodyBox, GEOMETRY_VERSION, IDENTITY};
use ::phantom::{GeometricPhantom, ShapeKind, ShapeSpec};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::phantom::{GridPreset, PhantomRecipe};

/// virtual-ct's background: air.
const VCT_BACKGROUND_HU: f32 = -1000.0;

/// A project as the app takes it in.
#[derive(Clone, Debug, PartialEq)]
pub struct VctProject {
    /// A geometric recipe: body, shapes, window, internal grid.
    pub recipe: PhantomRecipe,
    /// Patient name, ID and sex for the export, where the project has them.
    pub patient: Option<VctPatient>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VctPatient {
    pub name: String,
    pub id: String,
    pub sex: String,
}

#[derive(Deserialize)]
struct VctFile {
    #[serde(default)]
    patient: Option<VctPatient>,
    #[serde(default)]
    spacing: Option<VctSpacing>,
    shapes: Vec<Map<String, Value>>,
    #[serde(default)]
    windowing: Option<VctWindow>,
}

#[derive(Serialize, Deserialize)]
struct VctSpacing {
    xy: f64,
    z: f64,
}

#[derive(Serialize, Deserialize)]
struct VctWindow {
    center: f64,
    width: f64,
}

/// Whether `text` looks like a virtual-ct project rather than a recipe: a
/// top-level `shapes` list.
pub fn is_vct_project(text: &str) -> bool {
    serde_json::from_str::<Value>(text).is_ok_and(|v| v.get("shapes").is_some_and(Value::is_array))
}

/// Parse a virtual-ct project.
pub fn import(text: &str) -> Result<VctProject, String> {
    let file: VctFile =
        serde_json::from_str(text).map_err(|e| format!("not a virtual-ct project: {e}"))?;
    let mut g = GeometricPhantom {
        version: GEOMETRY_VERSION,
        shapes: Vec::new(),
        background_hu: VCT_BACKGROUND_HU,
        window: file.windowing.map(|w| [w.center, w.width]),
        ..GeometricPhantom::default()
    };
    for (n, d) in file.shapes.iter().enumerate() {
        let at = |e: String| format!("shape {}: {e}", n + 1);
        let kind = str_field(d, "type").map_err(at)?;
        if kind == "PhantomBody" {
            g.body = BodyBox {
                name: str_field(d, "name").unwrap_or_else(|_| "External".to_owned()),
                size_mm: vec3(d, "size").map_err(at)?,
                hu: num(d, "hu_value").map_err(at)? as f32,
                color: color(d).unwrap_or(BodyBox::default().color),
            };
            continue;
        }
        g.shapes.push(shape(d, &kind).map_err(at)?);
    }
    let grid = file
        .spacing
        .map_or(GridPreset::Preview, |s| GridPreset::Custom {
            xy_mm: s.xy,
            z_mm: s.z,
        });
    Ok(VctProject {
        recipe: PhantomRecipe {
            grid,
            ..PhantomRecipe::geometric(g)
        },
        patient: file.patient,
    })
}

/// One shape entry of type `kind`.
fn shape(d: &Map<String, Value>, kind: &str) -> Result<ShapeSpec, String> {
    let n = |key: &str| num(d, key);
    let shape_kind = match kind {
        "Sphere" => ShapeKind::Sphere { r: n("radius_mm")? },
        "Cuboid" => ShapeKind::Cuboid {
            size: vec3(d, "size")?,
        },
        "Cylinder" => ShapeKind::Cylinder {
            r: n("radius_mm")?,
            h: n("height_mm")?,
        },
        "Cone" => ShapeKind::Cone {
            r: n("radius_mm")?,
            h: n("height_mm")?,
        },
        "ConeFrustum" => ShapeKind::ConeFrustum {
            r_bottom: n("radius_bottom_mm")?,
            r_top: n("radius_top_mm")?,
            h: n("height_mm")?,
        },
        "Pyramid" => ShapeKind::Pyramid {
            w: n("width_mm")?,
            d: n("depth_mm")?,
            h: n("height_mm")?,
        },
        "TruncatedPyramid" => ShapeKind::TruncatedPyramid {
            w_bottom: n("width_bottom")?,
            d_bottom: n("depth_bottom")?,
            w_top: n("width_top")?,
            d_top: n("depth_top")?,
            h: n("height_mm")?,
        },
        "Torus" => ShapeKind::Torus {
            major: n("major_radius_mm")?,
            minor: n("minor_radius_mm")?,
        },
        other => return Err(format!("unknown shape type \"{other}\"")),
    };
    let rotation = match d.get("rotation") {
        None => IDENTITY,
        Some(v) => serde_json::from_value::<[[f64; 3]; 3]>(v.clone())
            .map_err(|_| "rotation is not a 3 × 3 matrix".to_owned())?,
    };
    Ok(ShapeSpec {
        name: str_field(d, "name").unwrap_or_else(|_| kind.to_owned()),
        color: color(d).unwrap_or_else(|| shape_kind.default_color()),
        kind: shape_kind,
        center_mm: vec3(d, "center")?,
        rotation,
        hu: n("hu_value")? as f32,
        visible: d.get("visible").and_then(Value::as_bool).unwrap_or(true),
        // virtual-ct gives every insert 1 Gy.
        dose_gy: 1.0,
    })
}

fn num(d: &Map<String, Value>, key: &str) -> Result<f64, String> {
    d.get(key)
        .and_then(Value::as_f64)
        .ok_or_else(|| format!("no number \"{key}\""))
}

fn str_field(d: &Map<String, Value>, key: &str) -> Result<String, String> {
    d.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("no text \"{key}\""))
}

fn vec3(d: &Map<String, Value>, key: &str) -> Result<[f64; 3], String> {
    d.get(key)
        .and_then(|v| serde_json::from_value::<[f64; 3]>(v.clone()).ok())
        .ok_or_else(|| format!("no three numbers \"{key}\""))
}

fn color(d: &Map<String, Value>) -> Option<[u8; 3]> {
    let c: [f64; 3] = serde_json::from_value(d.get("color")?.clone()).ok()?;
    Some(c.map(|v| v.clamp(0.0, 255.0).round() as u8))
}

/// A recipe as a virtual-ct project, and what it could not carry over
/// (ellipsoids, a background other than air, doses other than 1 Gy).
/// `None` for a recipe that is not geometric.
pub fn export(recipe: &PhantomRecipe, patient: &VctPatient) -> Option<(String, Vec<String>)> {
    let g = recipe.geometric_part()?;
    let mut warnings = Vec::new();
    let mut shapes = vec![json!({
        "type": "PhantomBody",
        "name": g.body.name,
        "center": [0.0, 0.0, 0.0],
        "hu_value": g.body.hu,
        "rotation": IDENTITY,
        "visible": true,
        "color": g.body.color,
        "size": g.body.size_mm,
    })];
    for s in &g.shapes {
        let mut d = json!({
            "type": s.kind.name(),
            "name": s.name,
            "center": s.center_mm,
            "hu_value": s.hu,
            "rotation": s.rotation,
            "visible": s.visible,
            "color": s.color,
        });
        let fields = match s.kind {
            ShapeKind::Sphere { r } => json!({ "radius_mm": r }),
            ShapeKind::Cuboid { size } => json!({ "size": size }),
            ShapeKind::Cylinder { r, h } | ShapeKind::Cone { r, h } => {
                json!({ "radius_mm": r, "height_mm": h })
            }
            ShapeKind::ConeFrustum { r_bottom, r_top, h } => json!({
                "radius_bottom_mm": r_bottom, "radius_top_mm": r_top, "height_mm": h,
            }),
            ShapeKind::Pyramid { w, d, h } => {
                json!({ "width_mm": w, "depth_mm": d, "height_mm": h })
            }
            ShapeKind::TruncatedPyramid {
                w_bottom,
                d_bottom,
                w_top,
                d_top,
                h,
            } => json!({
                "width_bottom": w_bottom, "depth_bottom": d_bottom,
                "width_top": w_top, "depth_top": d_top, "height_mm": h,
            }),
            ShapeKind::Torus { major, minor } => {
                json!({ "major_radius_mm": major, "minor_radius_mm": minor })
            }
            ShapeKind::Ellipsoid { .. } => {
                warnings.push(format!("{}: virtual-ct has no ellipsoid; left out", s.name));
                continue;
            }
        };
        if let (Some(d), Value::Object(f)) = (d.as_object_mut(), fields) {
            d.extend(f);
        }
        if s.visible && s.dose_gy != 1.0 {
            warnings.push(format!(
                "{}: virtual-ct doses every insert with 1 Gy, not {} Gy",
                s.name, s.dose_gy
            ));
        }
        shapes.push(d);
    }
    if g.background_hu != VCT_BACKGROUND_HU {
        warnings.push(format!(
            "virtual-ct's background is {VCT_BACKGROUND_HU} HU, not {} HU",
            g.background_hu
        ));
    }
    let (center, width) = recipe.window();
    let project = json!({
        "patient": patient,
        "spacing": VctSpacing {
            xy: recipe.grid.pixel_mm(),
            z: recipe.grid.slice_mm(),
        },
        "shapes": shapes,
        "windowing": VctWindow { center, width },
    });
    Some((
        serde_json::to_string_pretty(&project).unwrap_or_default(),
        warnings,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::phantom::Template;

    /// A project as virtual-ct saves it (`project_mgmt.save_project`).
    const SAVED_BY_VIRTUAL_CT: &str = r#"{
  "patient": {
    "name": "Phantom^Test",
    "id": "VCT001",
    "sex": "O"
  },
  "spacing": {
    "xy": 0.5,
    "z": 1.0
  },
  "shapes": [
    {
      "type": "PhantomBody",
      "name": "Phantom Body",
      "center": [0.0, 0.0, 0.0],
      "hu_value": 0.0,
      "rotation": [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
      "visible": true,
      "color": [0, 85, 255],
      "size": [200.0, 180.0, 150.0]
    },
    {
      "type": "Sphere",
      "name": "Sphere 1",
      "center": [10.0, -20.0, 5.0],
      "hu_value": 100.0,
      "rotation": [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
      "visible": true,
      "color": [255, 170, 0],
      "radius_mm": 20.0
    },
    {
      "type": "Torus",
      "name": "Ring",
      "center": [0.0, 40.0, 0.0],
      "hu_value": 500.0,
      "rotation": [[1.0, 0.0, 0.0], [0.0, 0.8660254037844387, -0.5], [0.0, 0.5, 0.8660254037844387]],
      "visible": false,
      "color": [221, 255, 0],
      "major_radius_mm": 15.0,
      "minor_radius_mm": 4.0,
      "some_future_field": 7
    }
  ],
  "windowing": {
    "center": 50.0,
    "width": 400.0
  }
}"#;

    #[test]
    fn a_project_saved_by_virtual_ct_imports() {
        assert!(is_vct_project(SAVED_BY_VIRTUAL_CT));
        assert!(!is_vct_project(&PhantomRecipe::from_seed(1).to_json()));
        let p = import(SAVED_BY_VIRTUAL_CT).unwrap();
        let g = p.recipe.geometric_part().unwrap();
        assert_eq!(g.body.name, "Phantom Body");
        assert_eq!(g.body.size_mm, [200.0, 180.0, 150.0]);
        assert_eq!(g.shapes.len(), 2);
        assert_eq!(g.shapes[0].kind, ShapeKind::Sphere { r: 20.0 });
        assert_eq!(g.shapes[0].center_mm, [10.0, -20.0, 5.0]);
        assert_eq!(g.shapes[1].name, "Ring");
        assert!(!g.shapes[1].visible);
        assert_eq!(g.shapes[1].rotation[1][2], -0.5);
        assert_eq!(g.window, Some([50.0, 400.0]));
        assert_eq!(p.recipe.window(), (50.0, 400.0));
        assert_eq!(
            p.recipe.grid,
            GridPreset::Custom {
                xy_mm: 0.5,
                z_mm: 1.0
            }
        );
        assert_eq!(
            p.patient,
            Some(VctPatient {
                name: "Phantom^Test".into(),
                id: "VCT001".into(),
                sex: "O".into(),
            })
        );
        assert!(p.recipe.build().warnings().is_empty());
    }

    #[test]
    fn unknown_types_and_missing_fields_are_named() {
        let bad = SAVED_BY_VIRTUAL_CT.replace("\"Torus\"", "\"Klein bottle\"");
        let e = import(&bad).unwrap_err();
        assert!(e.contains("Klein bottle") && e.contains("shape 3"), "{e}");
        let bad = SAVED_BY_VIRTUAL_CT.replace("\"radius_mm\"", "\"r\"");
        let e = import(&bad).unwrap_err();
        assert!(e.contains("radius_mm"), "{e}");
    }

    /// Import → export → import gives the same recipe and patient.
    #[test]
    fn import_export_import_is_identity() {
        let p = import(SAVED_BY_VIRTUAL_CT).unwrap();
        let (text, warnings) = export(&p.recipe, p.patient.as_ref().unwrap()).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        let q = import(&text).unwrap();
        assert_eq!(q, p);

        // Every virtual-ct kind survives; an ellipsoid is left out.
        let mut recipe = PhantomRecipe::geometric(Template::OneOfEach.phantom());
        recipe.geometric_mut().unwrap().shapes[0].rotation =
            ::phantom::geometric::rotated(&IDENTITY, 1, 30.0);
        let (text, warnings) = export(&recipe, &VctPatient::default()).unwrap();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("ellipsoid"));
        let back = import(&text).unwrap().recipe;
        let want: Vec<_> = recipe
            .geometric_part()
            .unwrap()
            .shapes
            .iter()
            .filter(|s| !matches!(s.kind, ShapeKind::Ellipsoid { .. }))
            .cloned()
            .collect();
        // serde_json's float parser is not exact to the last bit (e.g.
        // 4.3e-15 off a ring position): equal within 1e-9.
        let near = |a: &ShapeSpec, b: &ShapeSpec| {
            let close = |x: f64, y: f64| (x - y).abs() < 1e-9;
            ShapeSpec {
                center_mm: b.center_mm,
                ..a.clone()
            } == *b
                && (0..3).all(|i| close(a.center_mm[i], b.center_mm[i]))
        };
        let got = &back.geometric_part().unwrap().shapes;
        assert_eq!(got.len(), want.len());
        assert!(got.iter().zip(&want).all(|(a, b)| near(a, b)));
        assert_eq!(
            back.grid,
            GridPreset::Custom {
                xy_mm: 1.0,
                z_mm: 1.0
            }
        );
        assert!(export(&PhantomRecipe::from_seed(1), &VctPatient::default()).is_none());
    }
}
