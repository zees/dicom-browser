//! The structure tree: anatomical containment as a tree of SDF nodes.
//!
//! A point belongs to the deepest node that contains it. A child is only
//! tested once its parent contains the point, so a child is clipped to its
//! parent by construction, and boundaries are consistent: a ventricle always
//! lies inside white matter, which lies inside the brain. Siblings are tested
//! in the order they were added; the first one that contains the point wins.

use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::aabb::Aabb;
use crate::sdf::Sdf;
use crate::tissue::Tissue;

/// Anatomical instance id. `0` is [`OUTSIDE`]: air around the body.
pub type StructureId = u16;

/// Label of everything outside every structure.
pub const OUTSIDE: StructureId = 0;

/// Extra margin around each node's bounding box, for SDFs that are bounds
/// rather than exact distances.
const BBOX_MARGIN_MM: f32 = 1.0;

/// What a structure is, for overlays and later RT Structure Set export.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StructureInfo {
    /// Its label value. `structures[i].id == i + 1`.
    pub id: StructureId,
    /// Stable machine key, e.g. `"eye_l"`.
    pub key: String,
    /// Display name: the TG-263 name where one exists.
    pub name: String,
    /// Whether `name` is a TG-263 standard name.
    pub tg263: bool,
    pub tissue: Tissue,
    pub color: [u8; 3],
    pub parent: Option<StructureId>,
    /// Whether this is an ROI (a meaningful structure in a structure set)
    /// rather than a modelling layer such as diploë or orbital fat.
    pub roi: bool,
}

/// A node as the anatomy code builds it.
pub struct Node {
    key: &'static str,
    name: &'static str,
    tg263: bool,
    tissue: Tissue,
    color: [u8; 3],
    roi: bool,
    sdf: Sdf,
    children: Vec<Node>,
}

impl Node {
    /// A modelling node (not an ROI).
    pub fn new(key: &'static str, name: &'static str, tissue: Tissue, sdf: Sdf) -> Self {
        Self {
            key,
            name,
            tg263: false,
            tissue,
            color: [160, 160, 160],
            roi: false,
            sdf,
            children: Vec::new(),
        }
    }

    /// Mark as an ROI shown under `name`.
    pub fn roi(mut self, color: [u8; 3]) -> Self {
        self.roi = true;
        self.color = color;
        self
    }

    /// Mark as an ROI whose `name` is the TG-263 standard name.
    pub fn tg263(mut self, color: [u8; 3]) -> Self {
        self.tg263 = true;
        self.roi(color)
    }

    pub fn child(mut self, c: Node) -> Self {
        self.children.push(c);
        self
    }

    pub fn children(mut self, cs: impl IntoIterator<Item = Node>) -> Self {
        self.children.extend(cs);
        self
    }
}

struct Built {
    id: StructureId,
    sdf: Sdf,
    bbox: Aabb,
    inv_lipschitz: f32,
    children: Vec<Built>,
}

/// The evaluated tree.
pub struct StructureTree {
    roots: Vec<Built>,
    infos: Vec<StructureInfo>,
}

impl StructureTree {
    /// Assign ids in depth-first order and precompute bounds.
    pub fn build(roots: Vec<Node>) -> Self {
        let mut infos = Vec::new();
        let roots = roots
            .into_iter()
            .map(|n| Self::build_node(n, None, &mut infos))
            .collect();
        Self { roots, infos }
    }

    fn build_node(n: Node, parent: Option<StructureId>, infos: &mut Vec<StructureInfo>) -> Built {
        let id = StructureId::try_from(infos.len() + 1).expect("more than 65535 structures");
        infos.push(StructureInfo {
            id,
            key: n.key.to_owned(),
            name: n.name.to_owned(),
            tg263: n.tg263,
            tissue: n.tissue,
            color: n.color,
            parent,
            roi: n.roi,
        });
        let bbox = n.sdf.bbox().grow(BBOX_MARGIN_MM);
        let inv_lipschitz = 1.0 / n.sdf.lipschitz().max(1.0);
        let children = n
            .children
            .into_iter()
            .map(|c| Self::build_node(c, Some(id), infos))
            .collect();
        Built {
            id,
            sdf: n.sdf,
            bbox,
            inv_lipschitz,
            children,
        }
    }

    /// Every structure; `structures()[i].id == i + 1`.
    pub fn structures(&self) -> &[StructureInfo] {
        &self.infos
    }

    pub fn info(&self, id: StructureId) -> Option<&StructureInfo> {
        (id as usize).checked_sub(1).and_then(|i| self.infos.get(i))
    }

    /// Box around every top-level structure.
    pub fn bounds(&self) -> Aabb {
        self.roots.iter().fold(Aabb::EMPTY, |b, n| b.union(&n.bbox))
    }

    /// The structure at `p`.
    pub fn label_at(&self, p: Vec3) -> StructureId {
        let mut nodes = &self.roots;
        let mut label = OUTSIDE;
        'descend: loop {
            for n in nodes {
                if n.bbox.contains(p) && n.sdf.eval(p) < 0.0 {
                    label = n.id;
                    nodes = &n.children;
                    continue 'descend;
                }
            }
            return label;
        }
    }

    /// The structure that fills the whole ball of radius `r` around `c`, or
    /// `None` when a boundary may pass through it.
    ///
    /// Conservative: `Some` is always right, `None` may be returned for a ball
    /// that happens to be uniform. Uses the safe distance `|f| / L` of each
    /// node that [`label_at`](Self::label_at) would visit.
    pub fn uniform_label(&self, c: Vec3, r: f32) -> Option<StructureId> {
        let region = Aabb::around(c, Vec3::splat(r));
        let mut nodes = &self.roots;
        let mut label = OUTSIDE;
        'descend: loop {
            for n in nodes {
                if !n.bbox.intersects(&region) {
                    continue; // no point of the ball is in this node
                }
                let d = n.sdf.eval(c) * n.inv_lipschitz;
                if d > r {
                    continue; // wholly outside
                }
                if d < -r && n.bbox.contains_box(&region) {
                    label = n.id; // wholly inside: it wins over later siblings
                    nodes = &n.children;
                    continue 'descend;
                }
                return None;
            }
            return Some(label);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::SplitMix64;

    fn tree() -> StructureTree {
        let outer = Node::new(
            "outer",
            "Outer",
            Tissue::Muscle,
            Sdf::sphere(Vec3::ZERO, 50.0),
        )
        .children([
            Node::new(
                "a",
                "A",
                Tissue::Fat,
                Sdf::sphere(Vec3::new(20.0, 0.0, 0.0), 15.0),
            )
            .child(Node::new(
                "a_core",
                "A core",
                Tissue::Csf,
                Sdf::sphere(Vec3::new(20.0, 0.0, 0.0), 5.0),
            )),
            // Overlaps A; A was added first and wins.
            Node::new(
                "b",
                "B",
                Tissue::Fat,
                Sdf::sphere(Vec3::new(30.0, 0.0, 0.0), 15.0),
            ),
            // Pokes out of the parent; clipped to it.
            Node::new(
                "c",
                "C",
                Tissue::Fat,
                Sdf::sphere(Vec3::new(-50.0, 0.0, 0.0), 10.0),
            ),
        ]);
        StructureTree::build(vec![outer])
    }

    #[test]
    fn ids_are_depth_first() {
        let t = tree();
        let keys: Vec<_> = t.structures().iter().map(|s| s.key.as_str()).collect();
        assert_eq!(keys, ["outer", "a", "a_core", "b", "c"]);
        assert_eq!(t.info(3).unwrap().parent, Some(2));
        assert!(t.info(0).is_none());
    }

    #[test]
    fn deepest_and_first_sibling_wins() {
        let t = tree();
        assert_eq!(t.label_at(Vec3::new(20.0, 0.0, 0.0)), 3); // a_core
        assert_eq!(t.label_at(Vec3::new(30.0, 0.0, 0.0)), 2); // a beats b
        assert_eq!(t.label_at(Vec3::new(40.0, 0.0, 0.0)), 4); // b only
        assert_eq!(t.label_at(Vec3::new(-45.0, 0.0, 0.0)), 5); // c inside outer
        assert_eq!(t.label_at(Vec3::new(-55.0, 0.0, 0.0)), OUTSIDE); // c clipped
        assert_eq!(t.label_at(Vec3::new(0.0, 40.0, 0.0)), 1);
    }

    #[test]
    fn uniform_label_is_never_wrong() {
        let t = tree();
        let mut rng = SplitMix64::new(1);
        let mut uniform = 0;
        for _ in 0..3000 {
            let c = Vec3::new(
                rng.range_f32(-60.0, 60.0),
                rng.range_f32(-60.0, 60.0),
                rng.range_f32(-60.0, 60.0),
            );
            let r = rng.range_f32(0.5, 8.0);
            if let Some(l) = t.uniform_label(c, r) {
                uniform += 1;
                for _ in 0..20 {
                    let d = Vec3::new(
                        rng.range_f32(-1.0, 1.0),
                        rng.range_f32(-1.0, 1.0),
                        rng.range_f32(-1.0, 1.0),
                    );
                    let p = c + d.normalize_or_zero() * r * rng.range_f32(0.0, 1.0);
                    assert_eq!(t.label_at(p), l, "ball at {c} r {r}");
                }
            }
        }
        assert!(uniform > 1500, "culling too conservative: {uniform}");
    }
}
