//! The structure-based phantom (plan-90 §4): the External of a structure
//! set as the body (skin, fat, a core), every other included ROI an insert
//! that paints a material or nothing.
//!
//! ```text
//! root
//!  ├─ ROI with the highest precedence      (own-shape ROIs, top level)
//!  ├─ …
//!  ├─ ROI with the lowest precedence
//!  ├─ ROI-only ROIs                        (paint nothing)
//!  └─ external      (skin; without what the face cut removes)
//!      └─ body_fat  (deeper than the skin)
//!          └─ body_core (deeper than the fat)
//! ```
//!
//! Skin and fat are measured from the body's outer surface (plan-90 §13.1):
//! the External with its holes filled and before the face cut. The wall of
//! an air cavity and the face of the cut are bare core.
//!
//! As in the geometric kind (plan-61 §5.3), every ROI keeps its whole shape
//! (`RoiRule::Own`), and the label at a point is the highest-precedence ROI
//! there. The structure order, whose index is identity downstream, is fixed:
//! the External, its layers, then the included ROIs in source order.
//! Precedence only changes the tree's sibling order.
//!
//! The crate gets plain contours ([`ContourStackInput`]); reading the RT
//! Structure Set is the app's job.

use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::aabb::Aabb;
use crate::contour_stack::{ContourStackInput, DEFAULT_CAP_MM};
use crate::geometric::BODY_KEY;
use crate::model::Phantom;
use crate::sdf::Sdf;
use crate::tissue::Tissue;
use crate::tree::{CULLING_DEPTH_MM, Node, StructureTree};

/// Bumped whenever a change to this code changes the phantom built from an
/// existing recipe.
///
/// 1: plan-90 S2. 2: no skin or fat around the External's holes; the face
/// cut (plan-90 S5).
pub const STRUCTURES_VERSION: u32 = 2;

/// Key of the subcutaneous fat layer under the External's skin.
pub const FAT_KEY: &str = "body_fat";
/// Key of the body's core, inside the fat.
pub const CORE_KEY: &str = "body_core";

/// Air around the structures to the edge of the rendered region, mm.
const MARGIN_MM: f32 = 2.0;

/// An ROI that reaches further than this outside the External is reported.
const OUTSIDE_TOLERANCE_MM: f32 = 1.0;

/// Structure key of the ROI at `index` in the source's ROI list.
pub fn roi_key(index: usize) -> String {
    format!("roi_{index}")
}

/// What an ROI is made of in the CT.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Material {
    /// Nothing: the ROI exists only as an ROI (a CTV, a PTV).
    RoiOnly,
    /// A tissue, with its table HU and texture.
    Tissue(Tissue),
    /// A fixed CT value without texture.
    FixedHu(f32),
}

/// The layers of the body under the External.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BodyLayers {
    /// Skin thickness, mm; 0: none.
    pub skin_mm: f32,
    /// Subcutaneous fat thickness under the skin, mm; 0: none.
    pub fat_mm: f32,
    /// Everything deeper. [`Material::RoiOnly`] is taken as soft tissue.
    pub core: Material,
}

impl Default for BodyLayers {
    fn default() -> Self {
        Self {
            skin_mm: 2.0,
            fat_mm: 6.0,
            core: Material::Tissue(Tissue::SoftTissue),
        }
    }
}

impl BodyLayers {
    /// How deep below the External's surface the layers reach, mm.
    pub fn depth_mm(&self) -> f32 {
        self.skin_mm.max(0.0) + self.fat_mm.max(0.0)
    }
}

/// Whether and where the face is cut off (plan-90 §13.2).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Deface {
    pub enabled: bool,
    /// Distance from the foremost included ROI to the cut, mm.
    pub margin_mm: f32,
}

impl Default for Deface {
    fn default() -> Self {
        Self {
            enabled: true,
            margin_mm: 5.0,
        }
    }
}

/// The face cut: a plane across the patient's anterior axis (−y in DICOM
/// patient coordinates). The body in front of it is removed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DefacePlane {
    /// The ROI that decides the position: the foremost included one.
    pub roi: usize,
    /// The body keeps `y > y_mm`.
    pub y_mm: f32,
    /// How far the External reached in front of the plane, mm; 0: the plane
    /// lies in front of the body and removes nothing.
    pub removed_mm: f32,
}

impl Deface {
    /// Where the cut lies: the margin in front of the foremost of `rois`
    /// (index and box of every included ROI but the External), so each of
    /// them stays whole. `None` when switched off, or without an ROI to
    /// place it by.
    pub fn plane(
        &self,
        external: &Aabb,
        rois: impl IntoIterator<Item = (usize, Aabb)>,
    ) -> Option<DefacePlane> {
        if !self.enabled {
            return None;
        }
        let (roi, front) = rois
            .into_iter()
            .filter(|(_, b)| !b.is_empty())
            .map(|(i, b)| (i, b.min.y))
            .min_by(|a, b| a.1.total_cmp(&b.1))?;
        let y_mm = front - self.margin_mm.max(0.0);
        Some(DefacePlane {
            roi,
            y_mm,
            removed_mm: (y_mm - external.min.y).max(0.0),
        })
    }
}

/// One ROI of the source, as the phantom uses it.
#[derive(Clone, Debug, PartialEq)]
pub struct RoiSpec {
    pub name: String,
    pub color: [u8; 3],
    /// Left out entirely when `false`: no structure, no ROI.
    pub include: bool,
    /// Ignored for the External, which is made of [`BodyLayers`].
    pub material: Material,
    /// Higher wins where painting ROIs overlap; ties go to the earlier ROI.
    pub precedence: i32,
    /// Dose for an RT Plan / RT Dose export, Gy; 0: none.
    pub dose_gy: f32,
    /// A treatment target (GTV, CTV, PTV).
    pub target: bool,
    /// RT ROI Interpreted Type to export (the source's); `None`: derived.
    pub interpreted_type: Option<String>,
}

/// Everything [`build`] needs.
#[derive(Clone, Debug)]
pub struct StructuresSpec {
    /// The contours, one [`RoiContours`](crate::contour_stack::RoiContours)
    /// per entry of `rois`.
    pub contours: ContourStackInput,
    /// Index of the External in `rois`.
    pub external: usize,
    pub body: BodyLayers,
    pub deface: Deface,
    pub rois: Vec<RoiSpec>,
    /// CT value outside the External, HU.
    pub background_hu: f32,
}

#[derive(Debug, PartialEq, thiserror::Error)]
pub enum BuildError {
    #[error("{rois} ROIs but contours for {contours}")]
    Mismatch { rois: usize, contours: usize },
    #[error("no External (index {0} is not an ROI)")]
    NoExternal(usize),
    #[error("the External has no closed contours")]
    ExternalEmpty,
}

/// Build the phantom of `spec`. ROIs without a usable contour are left out
/// with a warning. ROIs that reach outside the External get a warning and
/// are kept: they paint on air there, as a geometric insert does.
pub fn build(spec: &StructuresSpec) -> Result<Phantom, BuildError> {
    build_reporting(spec, &mut |_, _| {})
}

/// [`build`], calling `progress(done, total)` as it goes: once per ROI
/// checked against the External, then once per shape built.
pub fn build_reporting(
    spec: &StructuresSpec,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<Phantom, BuildError> {
    let (bounds, cut) = extent(spec)?;
    let included: Vec<usize> = (0..spec.rois.len())
        .filter(|&i| i != spec.external && spec.rois[i].include)
        .collect();
    // Checks, then shapes: the included ROIs and the body.
    let total = 2 * included.len() + 1;
    let mut checked = 0;
    // The External's value is needed exactly as deep as its layers go, and
    // the culling's depth below that (`StructureTree`'s clamp).
    let cap = DEFAULT_CAP_MM.max(spec.body.depth_mm() + CULLING_DEPTH_MM);
    let external = spec.contours.shape(spec.external, cap);
    let mut warnings = Vec::new();
    let mut keys = vec![BODY_KEY.to_owned()];
    // The layers' surface, where it is not the body's own: holes filled, the
    // face still on.
    let filled = (spec.body.depth_mm() > 0.0)
        .then(|| spec.contours.rois[spec.external].filled())
        .flatten()
        .map(|c| spec.contours.shape_of(&c, cap));
    let (shape, surface) = match cut {
        Some(y) => (
            external.clone().intersect(Sdf::half_space(Vec3::NEG_Y, -y)),
            Some(filled.unwrap_or_else(|| external.clone())),
        ),
        None => (external.clone(), filled),
    };
    let (body, layer_keys) = body_node(&spec.rois[spec.external], &spec.body, shape, surface);
    keys.extend(layer_keys);

    let mut inserts: Vec<(i32, usize, Node)> = Vec::new();
    let mut roi_only: Vec<Node> = Vec::new();
    for &i in &included {
        let roi = &spec.rois[i];
        checked += 1;
        progress(checked, total);
        if spec.contours.roi_box(i).is_empty() {
            warnings.push(format!("{}: no closed contours; left out", roi.name));
            continue;
        }
        let sdf = spec.contours.shape(i, DEFAULT_CAP_MM);
        let out = outside_by(&external, spec, i);
        if out > OUTSIDE_TOLERANCE_MM {
            warnings.push(format!(
                "{} reaches {out:.1} mm outside the External",
                roi.name
            ));
        }
        let node = with_material(
            Node::new(roi_key(i), roi.name.clone(), tissue_of(roi.material), sdf),
            roi.material,
        )
        .roi(roi.color)
        .own_roi()
        .treatment_target(roi.target)
        .interpreted_type(roi.interpreted_type.clone().unwrap_or_default())
        .dose(roi.dose_gy);
        keys.push(roi_key(i));
        if roi.material == Material::RoiOnly {
            roi_only.push(node.paints(false));
        } else {
            inserts.push((roi.precedence, i, node));
        }
    }
    // Highest precedence first (the first sibling wins), ties by source order.
    inserts.sort_by_key(|(p, i, _)| (std::cmp::Reverse(*p), *i));
    let mut roots: Vec<Node> = inserts.into_iter().map(|(_, _, n)| n).collect();
    roots.extend(roi_only);
    roots.push(body);

    let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
    // ROIs left out shrink the second half; it still ends at `total`.
    let skipped = total - checked - roots.len();
    let tree = StructureTree::build_reporting(roots, &mut |done, _| {
        progress(checked + skipped + done, total)
    })
    .renumbered(&keys);
    Ok(Phantom::new(tree, bounds, 0)
        .with_background_hu(spec.background_hu)
        .with_warnings(warnings))
}

/// The extent of the phantom [`build`] makes of `spec`, the same box, for
/// far less work: no shape is built.
pub fn bounds(spec: &StructuresSpec) -> Result<Aabb, BuildError> {
    Ok(extent(spec)?.0)
}

/// [`bounds`], and the `y` in front of which the face cut removes the body,
/// if it removes anything.
fn extent(spec: &StructuresSpec) -> Result<(Aabb, Option<f32>), BuildError> {
    let n = spec.rois.len();
    if spec.contours.rois.len() != n {
        return Err(BuildError::Mismatch {
            rois: n,
            contours: spec.contours.rois.len(),
        });
    }
    if spec.external >= n {
        return Err(BuildError::NoExternal(spec.external));
    }
    let external = spec.contours.roi_box(spec.external);
    if external.is_empty() {
        return Err(BuildError::ExternalEmpty);
    }
    let boxes: Vec<(usize, Aabb)> = (0..n)
        .filter(|&i| i != spec.external && spec.rois[i].include)
        .map(|i| (i, spec.contours.roi_box(i)))
        .collect();
    let mut bounds = boxes.iter().fold(external, |b, (_, r)| b.union(r));
    let cut = spec
        .deface
        .plane(&external, boxes)
        .filter(|p| p.removed_mm > 0.0)
        .map(|p| p.y_mm);
    if let Some(y) = cut {
        // Every ROI lies behind the cut: nothing is left in front of it.
        bounds.min.y = y;
    }
    Ok((bounds.grow(MARGIN_MM), cut))
}

/// The External with its layers, and the layers' keys in order. The layers
/// are measured from `surface`; `None`: from `shape` itself, which is
/// cheaper.
fn body_node(
    roi: &RoiSpec,
    layers: &BodyLayers,
    shape: Sdf,
    mut surface: Option<Sdf>,
) -> (Node, Vec<String>) {
    let core = match layers.core {
        Material::RoiOnly => Material::Tissue(Tissue::SoftTissue),
        m => m,
    };
    // (key, name, material, thickness), outermost first.
    let mut chain: Vec<(&str, &str, Material, f32)> = Vec::new();
    if layers.skin_mm > 0.0 {
        chain.push((BODY_KEY, "", Material::Tissue(Tissue::Skin), layers.skin_mm));
    }
    if layers.fat_mm > 0.0 {
        chain.push((FAT_KEY, "Subcutaneous fat", Material::Tissue(Tissue::Fat), layers.fat_mm));
    }
    chain.push((CORE_KEY, "Body core", core, 0.0));
    // The outermost layer is the External node itself, under its name.
    let mut inner: Option<Node> = None;
    for w in (1..chain.len()).rev() {
        let (key, name, m, _) = chain[w];
        let by = chain[w - 1].3;
        // The outermost layer below the surface starts from it; the ones
        // below that are insets of their parent either way.
        let node = match (w == 1).then(|| surface.take()).flatten() {
            Some(s) => Node::new(key, name, tissue_of(m), s.offset(-by)),
            None => Node::inset(key, name, tissue_of(m), by),
        };
        let mut node = with_material(node, m);
        if let Some(c) = inner.take() {
            node = node.child(c);
        }
        inner = Some(node);
    }
    let m = chain[0].2;
    let mut external = with_material(
        Node::new(BODY_KEY, roi.name.clone(), tissue_of(m), shape),
        m,
    )
    .roi(roi.color)
    .own_roi()
    .interpreted_type(roi.interpreted_type.clone().unwrap_or_default())
    .dose(roi.dose_gy);
    if let Some(c) = inner {
        external = external.child(c);
    }
    let keys = chain[1..].iter().map(|c| c.0.to_owned()).collect();
    (external, keys)
}

/// How far ROI `i`'s contour points reach outside `external`, mm (0 when
/// they all lie inside).
fn outside_by(external: &Sdf, spec: &StructuresSpec, i: usize) -> f32 {
    use rayon::prelude::*;
    let points: Vec<Vec3> = spec.contours.points(i).collect();
    points
        .par_iter()
        .map(|&p| external.eval(p))
        .reduce(|| 0.0, f32::max)
}

fn tissue_of(m: Material) -> Tissue {
    match m {
        Material::Tissue(t) => t,
        Material::RoiOnly | Material::FixedHu(_) => Tissue::SoftTissue,
    }
}

fn with_material(node: Node, m: Material) -> Node {
    match m {
        Material::FixedHu(hu) => node.hu(hu),
        _ => node,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contour::Loop;
    use crate::contour_stack::{PlaneFrame, RoiContours};
    use crate::ct::render_labels;
    use crate::grid::Grid;
    use crate::tree::{OUTSIDE, StructureId};
    use glam::{DVec3, Vec3};

    const OFF: Deface = Deface {
        enabled: false,
        margin_mm: 5.0,
    };

    fn square(c: [f64; 2], half: f64) -> Loop {
        vec![
            [c[0] - half, c[1] - half],
            [c[0] + half, c[1] - half],
            [c[0] + half, c[1] + half],
            [c[0] - half, c[1] + half],
        ]
    }

    fn circle(c: [f64; 2], r: f64) -> Loop {
        (0..96)
            .map(|i| {
                let t = i as f64 / 96.0 * std::f64::consts::TAU;
                [c[0] + r * t.cos(), c[1] + r * t.sin()]
            })
            .collect()
    }

    /// Planes every 2 mm from −50 to 50.
    fn planes() -> Vec<f64> {
        (0..=50).map(|i| -50.0 + 2.0 * i as f64).collect()
    }

    /// One loop per plane where `f(z)` gives one.
    fn roi(f: impl Fn(f64) -> Option<Loop>) -> RoiContours {
        RoiContours {
            loops_per_plane: planes()
                .into_iter()
                .enumerate()
                .filter_map(|(k, z)| f(z).map(|l| (k, vec![l])))
                .collect(),
        }
    }

    fn spec_roi(name: &str, material: Material, precedence: i32) -> RoiSpec {
        RoiSpec {
            name: name.to_owned(),
            color: [200, 50, 50],
            include: true,
            material,
            precedence,
            dose_gy: 0.0,
            target: false,
            interpreted_type: None,
        }
    }

    /// ROIs: 0 GTV (a ball of 8 mm), 1 PTV (ROI only, a ball of 20 mm),
    /// 2 A and 3 B (overlapping boxes at x 22–38 and 30–46), 4 the External
    /// (a 120 mm cube), 5 Out (sticking out of the External at x = 60),
    /// 6 left out.
    fn spec() -> StructuresSpec {
        let ball = |r: f64| move |z: f64| (z.abs() < r).then(|| circle([0.0, 0.0], (r * r - z * z).sqrt()));
        let rois = vec![
            roi(ball(8.0)),
            roi(ball(20.0)),
            roi(|z| (z.abs() <= 10.0).then(|| square([30.0, 0.0], 8.0))),
            roi(|z| (z.abs() <= 10.0).then(|| square([38.0, 0.0], 8.0))),
            roi(|_| Some(square([0.0, 0.0], 60.0))),
            roi(|z| (z.abs() <= 4.0).then(|| square([62.0, 0.0], 5.0))),
            roi(|z| (z.abs() <= 4.0).then(|| square([0.0, -40.0], 5.0))),
        ];
        let mut excluded = spec_roi("Excluded", Material::FixedHu(500.0), 0);
        excluded.include = false;
        StructuresSpec {
            contours: ContourStackInput {
                frame: PlaneFrame::new(DVec3::Z, DVec3::ZERO).unwrap(),
                planes: planes(),
                single_plane_mm: 2.0,
                rois,
            },
            external: 4,
            body: BodyLayers::default(),
            deface: OFF,
            rois: vec![
                RoiSpec {
                    target: true,
                    ..spec_roi("GTV", Material::Tissue(Tissue::Tumor), 10)
                },
                RoiSpec {
                    target: true,
                    dose_gy: 2.0,
                    ..spec_roi("PTV", Material::RoiOnly, 9)
                },
                spec_roi("A", Material::FixedHu(100.0), 1),
                spec_roi("B", Material::Tissue(Tissue::Muscle), 2),
                spec_roi("External", Material::RoiOnly, 0),
                spec_roi("Out", Material::FixedHu(-800.0), 0),
                excluded,
            ],
            background_hu: -1000.0,
        }
    }

    fn id(p: &Phantom, key: &str) -> StructureId {
        p.structures().iter().find(|s| s.key == key).unwrap().id
    }

    #[test]
    fn structure_order_is_external_layers_then_source_order() {
        let p = build(&spec()).unwrap();
        let keys: Vec<_> = p.structures().iter().map(|s| s.key.as_str()).collect();
        assert_eq!(
            keys,
            ["external", "body_fat", "body_core", "roi_0", "roi_1", "roi_2", "roi_3", "roi_5"]
        );
        assert_eq!(p.structures()[0].name, "External");
        assert!(p.structures()[0].roi && !p.structures()[1].roi);
        assert!(!p.structures()[4].paints, "the PTV paints nothing");
        assert!(p.structures()[3].target && p.structures()[4].target);
    }

    #[test]
    fn labels_follow_layers_and_precedence() {
        let p = build(&spec()).unwrap();
        let at = |x: f32, y: f32, z: f32| p.tree().label_at(Vec3::new(x, y, z));
        assert_eq!(at(0.0, 0.0, 0.0), id(&p, "roi_0"), "GTV");
        assert_eq!(at(14.0, 0.0, 0.0), id(&p, CORE_KEY), "PTV paints nothing");
        assert_eq!(at(59.0, 40.0, 0.0), id(&p, BODY_KEY), "skin");
        assert_eq!(at(55.0, 40.0, 0.0), id(&p, FAT_KEY), "fat");
        assert_eq!(at(45.0, 40.0, 0.0), id(&p, CORE_KEY), "core");
        assert_eq!(at(61.0, 40.0, 0.0), OUTSIDE);
        assert_eq!(at(34.0, 0.0, 0.0), id(&p, "roi_3"), "B outranks A");
        assert_eq!(at(26.0, 0.0, 0.0), id(&p, "roi_2"));
        assert_eq!(at(63.0, 0.0, 0.0), id(&p, "roi_5"), "painted on air");
        assert_eq!(at(0.0, -40.0, 0.0), id(&p, CORE_KEY), "excluded");

        let mut swapped = spec();
        swapped.rois[2].precedence = 3;
        let p = build(&swapped).unwrap();
        assert_eq!(p.tree().label_at(Vec3::new(34.0, 0.0, 0.0)), id(&p, "roi_2"));
    }

    #[test]
    fn an_roi_outside_the_external_is_reported() {
        let p = build(&spec()).unwrap();
        assert_eq!(p.warnings().len(), 1, "{:?}", p.warnings());
        assert!(p.warnings()[0].starts_with("Out reaches 7.0 mm"), "{:?}", p.warnings());
    }

    #[test]
    fn build_progress_rises_to_its_total() {
        let mut s = spec();
        // One ROI left out: the count still ends at its total.
        s.rois[1].include = false;
        let mut seen = Vec::new();
        build_reporting(&s, &mut |done, total| seen.push((done, total))).unwrap();
        let total = seen[0].1;
        assert!(seen.iter().all(|&(_, t)| t == total));
        assert!(seen.windows(2).all(|w| w[0].0 < w[1].0), "{seen:?}");
        assert_eq!(seen.last(), Some(&(total, total)));
    }

    #[test]
    fn layers_can_be_left_out() {
        let mut s = spec();
        s.body.skin_mm = 0.0;
        let p = build(&s).unwrap();
        let keys: Vec<_> = p.structures().iter().take(2).map(|s| s.key.as_str()).collect();
        assert_eq!(keys, ["external", "body_core"]);
        assert_eq!(p.structures()[0].tissue, Tissue::Fat);
        assert_eq!(p.tree().label_at(Vec3::new(59.0, 40.0, 0.0)), 1, "fat at the surface");
        assert_eq!(p.tree().label_at(Vec3::new(50.0, 40.0, 0.0)), 2);

        s.body.fat_mm = 0.0;
        s.body.core = Material::FixedHu(20.0);
        let p = build(&s).unwrap();
        assert_eq!(p.structures()[1].key, "roi_0");
        assert_eq!(p.structures()[0].hu, Some(20.0));
    }

    #[test]
    fn rois_are_whole_and_the_ptv_never_a_label() {
        let mut counts = Vec::new();
        for b_first in [true, false] {
            let mut s = spec();
            if !b_first {
                s.rois[2].precedence = 3;
            }
            let p = build(&s).unwrap();
            let grid = Grid::iso(&p.bounds(), 2.0);
            let labels = render_labels(&p, &grid, None).unwrap();
            let ptv = id(&p, "roi_1");
            assert!(!labels.data.contains(&ptv));
            let masks = p.roi_masks(&labels);
            let count = |key: &str| {
                let id = id(&p, key);
                masks.iter().find(|m| m.id == id).map_or(0, |m| m.voxel_count())
            };
            // A 20 mm ball in 2 mm voxels.
            let ball = 4.0 / 3.0 * std::f64::consts::PI * 20f64.powi(3) / 8.0;
            assert!(
                (count("roi_1") as f64 / ball - 1.0).abs() < 0.1,
                "{} vs {ball}",
                count("roi_1")
            );
            // A and B: 16 × 16 × 22 mm boxes, whatever covers them. Their
            // faces may fall on voxel centres (then 7 × 7 × 10 of 2 mm).
            for key in ["roi_2", "roi_3"] {
                let ratio = count(key) as f64 / (8.0 * 8.0 * 11.0);
                assert!((0.6..1.4).contains(&ratio), "{key}: {}", count(key));
            }
            counts.push((count("roi_2"), count("roi_3")));
        }
        assert_eq!(counts[0], counts[1], "precedence changes no ROI");
    }

    /// [`spec`] with an air cavity of 24 mm around (−30, 0) on every plane
    /// within 20 mm, with an island of 12 mm in it.
    fn with_cavity() -> StructuresSpec {
        let mut s = spec();
        let zs = planes();
        for (k, ls) in &mut s.contours.rois[4].loops_per_plane {
            if zs[*k].abs() <= 20.0 {
                ls.push(square([-30.0, 0.0], 12.0));
                ls.push(square([-30.0, 0.0], 6.0));
            }
        }
        s
    }

    #[test]
    fn cavities_are_lined_with_core_not_fat() {
        for deface in [OFF, Deface::default()] {
            let mut s = with_cavity();
            s.deface = deface;
            let p = build(&s).unwrap();
            let at = |x: f32, y: f32, z: f32| p.tree().label_at(Vec3::new(x, y, z));
            assert_eq!(at(-30.0, 9.0, 0.0), OUTSIDE, "the cavity is air");
            let core = id(&p, CORE_KEY);
            for d in [0.5, 3.0, 7.0] {
                assert_eq!(at(-30.0, 12.0 + d, 0.0), core, "{d} mm into its side wall");
                assert_eq!(at(-30.0, 9.0, 21.0 + d), core, "{d} mm into its roof");
            }
            assert_eq!(at(-30.0, 5.5, 0.0), core, "the island has no skin or fat");
            // The outer surface keeps its layers.
            assert_eq!(at(-59.0, 0.0, 0.0), id(&p, BODY_KEY));
            assert_eq!(at(-55.0, 0.0, 0.0), id(&p, FAT_KEY));
            assert_eq!(at(-51.0, 0.0, 0.0), core);
        }
    }

    #[test]
    fn the_face_cut_spares_every_included_roi() {
        // The foremost included ROI is the PTV, a 20 mm ball: its box ends
        // at its largest circle, on the plane z = 0.
        let mut s = spec();
        s.deface = Deface::default();
        let whole = build(&spec()).unwrap();
        let p = build(&s).unwrap();
        let grid = Grid::iso(&whole.bounds(), 2.0);
        let labels = render_labels(&p, &grid, None).unwrap();
        for j in 0..grid.ny() {
            let y = grid.center_f32(0.0, j as f32, 0.0).y;
            let body = (0..grid.nz())
                .flat_map(|k| (0..grid.nx()).map(move |i| (i, k)))
                .any(|(i, k)| labels.get(i, j, k) != OUTSIDE);
            assert_eq!(body, y > -25.0 && y < 60.0, "y = {y}");
        }
        // The face of the cut is bare core.
        assert_eq!(
            p.tree().label_at(Vec3::new(0.0, -24.5, 30.0)),
            id(&p, CORE_KEY)
        );
        assert_eq!(p.bounds().min.y, -25.0 - MARGIN_MM);

        // Every ROI but the External is what it was; the External is cut.
        let masks = p.roi_masks(&labels);
        let before = whole.roi_masks(&render_labels(&whole, &grid, None).unwrap());
        assert_eq!(masks.len(), before.len());
        for (a, b) in masks.iter().zip(&before) {
            if a.id == id(&p, BODY_KEY) {
                assert!(a.voxel_count() < b.voxel_count());
            } else {
                assert_eq!(a, b);
            }
        }
    }

    #[test]
    fn only_included_rois_place_the_face_cut() {
        let cut = |s: &StructuresSpec| extent(s).unwrap().1;
        let mut s = spec();
        s.deface = Deface::default();
        assert_eq!(cut(&s), Some(-25.0), "the ROI left out at y = −45 does not count");
        s.rois[6].include = true;
        assert_eq!(cut(&s), Some(-50.0));
        s.deface.margin_mm = 20.0;
        assert_eq!(cut(&s), None, "in front of the body");
        assert_eq!(extent(&s).unwrap().0, extent(&StructuresSpec { deface: OFF, ..s }).unwrap().0);
        let mut s = spec();
        s.deface = Deface::default();
        for (i, r) in s.rois.iter_mut().enumerate() {
            r.include = i == s.external;
        }
        assert_eq!(cut(&s), None, "no ROI to place it by");
    }

    #[test]
    fn culled_labels_equal_the_full_descent() {
        for (mut s, deface) in [(spec(), false), (with_cavity(), false), (with_cavity(), true)] {
            s.deface.enabled = deface;
            culled_equals_full(&build(&s).unwrap());
        }
    }

    fn culled_equals_full(p: &Phantom) {
        let grid = Grid::iso(&p.bounds(), 1.5);
        let labels = render_labels(p, &grid, None).unwrap();
        for k in 0..grid.nz() {
            for j in 0..grid.ny() {
                for i in 0..grid.nx() {
                    let c = grid.center_f32(i as f32, j as f32, k as f32);
                    assert_eq!(labels.get(i, j, k), p.tree().label_at(c), "{c}");
                }
            }
        }
    }

    /// Plan-90 §8's cost check, by hand:
    /// `cargo test -p phantom --release --lib -- --ignored structures_cost --nocapture`.
    /// A head-sized External of 150 planes × 400 points and 20 ROIs of
    /// 64 points, against the cranial seed-0 phantom, both at 2 mm.
    #[test]
    #[ignore]
    fn structures_cost() {
        use crate::{Anatomy, CtParams, CtRenderer, PhantomParams};
        use std::time::Instant;
        let planes: Vec<f64> = (0..150).map(|i| -150.0 + 1.5 * i as f64).collect();
        let ellipse = |c: [f64; 2], a: f64, b: f64, n: usize, phase: f64| -> Loop {
            (0..n)
                .map(|i| {
                    let t = i as f64 / n as f64 * std::f64::consts::TAU;
                    let w = 1.0 + 0.04 * (7.0 * t + phase).sin();
                    [c[0] + a * w * t.cos(), c[1] + b * w * t.sin()]
                })
                .collect()
        };
        let mut rois = vec![RoiContours {
            loops_per_plane: planes
                .iter()
                .enumerate()
                .map(|(k, z)| {
                    let s = (1.0 - (z / 160.0).powi(2)).sqrt();
                    (k, vec![ellipse([0.0, 0.0], 75.0 * s, 95.0 * s, 400, z * 0.05)])
                })
                .collect(),
        }];
        for r in 0..20 {
            let c = [-40.0 + 4.0 * r as f64, -30.0 + 3.0 * r as f64];
            let z0 = -60.0 + 6.0 * r as f64;
            rois.push(RoiContours {
                loops_per_plane: planes
                    .iter()
                    .enumerate()
                    .filter(|(_, z)| (**z - z0).abs() < 12.0)
                    .map(|(k, z)| {
                        let s = (1.0 - ((z - z0) / 12.0).powi(2)).sqrt().max(0.2);
                        (k, vec![ellipse(c, 12.0 * s, 8.0 * s, 64, r as f64)])
                    })
                    .collect(),
            });
        }
        let mut specs = vec![spec_roi("External", Material::RoiOnly, 0)];
        specs.extend((0..20).map(|r| {
            let m = match r % 3 {
                0 => Material::RoiOnly,
                1 => Material::Tissue(Tissue::Muscle),
                _ => Material::FixedHu(60.0),
            };
            spec_roi(&format!("ROI{r}"), m, r)
        }));
        let spec = StructuresSpec {
            contours: ContourStackInput {
                frame: PlaneFrame::new(DVec3::Z, DVec3::ZERO).unwrap(),
                planes,
                single_plane_mm: 1.5,
                rois,
            },
            external: 0,
            body: BodyLayers::default(),
            deface: OFF,
            rois: specs,
            background_hu: -1000.0,
        };
        let render = |p: &Phantom| {
            let grid = Grid::iso(&p.bounds(), 2.0);
            let t = Instant::now();
            CtRenderer::new(CtParams::default())
                .render(p, &grid, None)
                .unwrap();
            (t.elapsed(), grid.len())
        };
        // As is; with a cavity on every plane; and with the face cut too.
        let mut cavity = spec.clone();
        for (k, ls) in &mut cavity.contours.rois[0].loops_per_plane {
            ls.push(ellipse([0.0, -20.0], 6.0, 5.0, 60, *k as f64));
        }
        let cut = StructuresSpec {
            deface: Deface::default(),
            ..cavity.clone()
        };
        for (what, s) in [("plain", &spec), ("cavity", &cavity), ("cut", &cut)] {
            let t = Instant::now();
            let p = build(s).unwrap();
            let built = t.elapsed();
            let (rs, ns) = render(&p);
            println!("{what}: build {built:?}, 2 mm render {rs:?} ({ns} voxels)");
        }
        let cranial = Anatomy::build(&PhantomParams::from_seed(0));
        let (rc, nc) = render(&cranial);
        println!("cranial:    2 mm render {rc:?} ({nc} voxels)");
    }

    #[test]
    fn bounds_are_the_built_phantoms() {
        let mut s = spec();
        s.deface = Deface::default();
        assert_eq!(bounds(&s).unwrap(), build(&s).unwrap().bounds());
        s.deface = OFF;
        assert_eq!(bounds(&s).unwrap(), build(&s).unwrap().bounds());
        for i in 0..s.contours.rois.len() {
            assert_eq!(s.contours.roi_box(i), s.contours.shape(i, 20.0).bbox(), "ROI {i}");
        }
    }

    #[test]
    fn interpreted_types_are_carried() {
        let mut s = spec();
        s.rois[1].interpreted_type = Some("PTV".to_owned());
        s.rois[4].interpreted_type = Some("EXTERNAL".to_owned());
        let p = build(&s).unwrap();
        let t = |key: &str| p.structures()[id(&p, key) as usize - 1].interpreted_type.clone();
        assert_eq!(t("roi_1").as_deref(), Some("PTV"));
        assert_eq!(t(BODY_KEY).as_deref(), Some("EXTERNAL"));
        assert_eq!(t("roi_0"), None);
    }

    #[test]
    fn bad_specs_are_errors() {
        let mut s = spec();
        s.external = 9;
        assert_eq!(build(&s).err(), Some(BuildError::NoExternal(9)));
        let mut s = spec();
        s.contours.rois[4] = RoiContours::default();
        assert_eq!(build(&s).err(), Some(BuildError::ExternalEmpty));
        let mut s = spec();
        s.rois.pop();
        assert!(matches!(build(&s), Err(BuildError::Mismatch { .. })));
    }
}
