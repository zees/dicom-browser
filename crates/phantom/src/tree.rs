//! The structure tree: anatomical containment as a tree of SDF nodes.
//!
//! A point belongs to the deepest node that contains it. A child is only
//! tested once its parent contains the point, so a child is clipped to its
//! parent by construction, and boundaries are consistent: a ventricle always
//! lies inside white matter, which lies inside the brain. Siblings are tested
//! in the order they were added; the first one that contains the point wins.

use std::borrow::Cow;
use std::sync::Arc;

use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::aabb::Aabb;
use crate::bound_grid::{BoundGrid, GridCache};
use crate::sdf::{ACCELERATE_COST, Sdf};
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
    /// Whether the ROI is a treatment target (a GTV) rather than anatomy.
    #[serde(default)]
    pub target: bool,
    /// Another structure whose ROI this one belongs to as if it were in its
    /// subtree: one ROI made of nodes under different parents (the oedema in
    /// cerebral and in cerebellar white matter).
    #[serde(default)]
    pub part_of: Option<StructureId>,
    /// How its ROI is made from the phantom (plan-61 §4.3).
    #[serde(default)]
    pub roi_rule: RoiRule,
    /// A fixed CT value: the sampler uses it instead of the tissue's table
    /// entry and adds no texture (plan-61 §4.4). Geometric shapes have one.
    #[serde(default)]
    pub hu: Option<f32>,
    /// The dose prescribed to it, Gy, for an RT Plan and RT Dose export
    /// (plan-61 §7.5); `None` when it gets none. Geometric shapes have one.
    #[serde(default)]
    pub dose_gy: Option<f32>,
    /// Whether it paints its label into the label volume. An ROI-only
    /// structure (plan-90 §4.1, a PTV) does not: its id never appears
    /// there, and its ROI is its own shape ([`RoiRule::Own`]).
    #[serde(default = "yes")]
    pub paints: bool,
    /// RT ROI Interpreted Type to export, when the phantom knows it (a
    /// structure-based phantom copies its source's, plan-90 §4.3); `None`:
    /// the exporter derives one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interpreted_type: Option<String>,
}

fn yes() -> bool {
    true
}

/// Which voxels an ROI holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RoiRule {
    /// The voxels whose label lies in the structure's subtree (plan-58
    /// §4.2): one label volume gives every ROI.
    #[default]
    Subtree,
    /// The voxels whose centre is inside the structure's *own* shape,
    /// whatever label wins there: a geometric insert half covered by a later
    /// one still has its whole shape as its ROI. Only for a top-level node
    /// with a shape of its own; evaluated by [`crate::Phantom::roi_masks`].
    Own,
}

/// A node's shape.
enum Shape {
    Own(Sdf),
    /// The parent's shape shrunk by this many mm: a layer under its surface,
    /// such as the fat under the skin. Costs nothing to evaluate: the
    /// parent's value at the point is already known.
    Inset(f32),
    /// Computed from the parent's value at the same point (sulci from the
    /// depth below the brain surface).
    Field(Arc<dyn Field>),
}

/// A shape that is a function of the point and its parent's value there.
pub trait Field: Send + Sync {
    /// The value at `p` given the parent's value `parent` (whose Lipschitz
    /// constant is `parent_l`), together with the Lipschitz constant the
    /// culling may use at this point.
    ///
    /// The returned value may be a cheaper bound instead of the exact value,
    /// as long as it has the exact value's sign and is a Lipschitz function
    /// with the returned constant that lies below the exact value where it
    /// is positive and above it where it is negative. Then `|v| / L` is
    /// still a safe distance to the surface.
    fn value(&self, p: Vec3, parent: f32, parent_l: f32) -> (f32, f32);

    /// How far below the parent's surface the parent's value must be exact
    /// for this field (deeper, a clamped value will do).
    fn depth_needed(&self) -> f32;

    /// Whether `p` is outside whatever the parent's value: then the
    /// parent's value need not be computed.
    fn outside(&self, _p: Vec3) -> bool {
        false
    }
}

/// How much deeper than its dependants need a node's value stays exact:
/// room for the culling's largest balls (a brick of 8 slices of 5 mm).
pub(crate) const CULLING_DEPTH_MM: f32 = 24.0;

/// Spacing of the [`BoundGrid`]s the tree builds, mm.
const BOUND_GRID_MM: f32 = 3.0;

/// A node as the anatomy code builds it.
pub struct Node {
    key: Cow<'static, str>,
    name: Cow<'static, str>,
    tg263: bool,
    tissue: Tissue,
    color: [u8; 3],
    roi: bool,
    target: bool,
    /// Key of the node whose ROI this one belongs to.
    part_of: Option<Cow<'static, str>>,
    roi_rule: RoiRule,
    hu: Option<f32>,
    dose_gy: Option<f32>,
    paints: bool,
    interpreted_type: Option<String>,
    shape: Shape,
    children: Vec<Node>,
}

impl Node {
    /// A modelling node (not an ROI).
    pub fn new(
        key: impl Into<Cow<'static, str>>,
        name: impl Into<Cow<'static, str>>,
        tissue: Tissue,
        sdf: Sdf,
    ) -> Self {
        Self {
            key: key.into(),
            name: name.into(),
            tg263: false,
            tissue,
            color: [160, 160, 160],
            roi: false,
            target: false,
            part_of: None,
            roi_rule: RoiRule::Subtree,
            hu: None,
            dose_gy: None,
            paints: true,
            interpreted_type: None,
            shape: Shape::Own(sdf),
            children: Vec::new(),
        }
    }

    /// A modelling node that is its parent's shape shrunk by `by` mm.
    pub fn inset(
        key: impl Into<Cow<'static, str>>,
        name: impl Into<Cow<'static, str>>,
        tissue: Tissue,
        by: f32,
    ) -> Self {
        Self {
            shape: Shape::Inset(by),
            ..Self::new(key, name, tissue, Sdf::union_all([]))
        }
    }

    /// A node computed from its parent's value (see [`Field`]).
    pub fn field(
        key: impl Into<Cow<'static, str>>,
        name: impl Into<Cow<'static, str>>,
        tissue: Tissue,
        f: Arc<dyn Field>,
    ) -> Self {
        Self {
            shape: Shape::Field(f),
            ..Self::new(key, name, tissue, Sdf::union_all([]))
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

    /// Mark as a treatment target: an ROI whose `name` is a TG-263 target
    /// name (`GTV1`).
    pub fn target(mut self, color: [u8; 3]) -> Self {
        self.target = true;
        self.tg263(color)
    }

    /// Count this node's voxels into the ROI of the node keyed `key`
    /// (built earlier), as if it lay in that node's subtree.
    pub fn part_of(mut self, key: impl Into<Cow<'static, str>>) -> Self {
        self.part_of = Some(key.into());
        self
    }

    /// Make its ROI its own shape's occupancy ([`RoiRule::Own`]).
    pub fn own_roi(mut self) -> Self {
        self.roi_rule = RoiRule::Own;
        self
    }

    /// Give it a fixed CT value, without texture.
    pub fn hu(mut self, hu: f32) -> Self {
        self.hu = Some(hu);
        self
    }

    /// Prescribe `gy` to it; 0 or less: none.
    pub fn dose(mut self, gy: f32) -> Self {
        self.dose_gy = (gy > 0.0).then_some(gy);
        self
    }

    /// Mark as a treatment target (GTV, CTV, PTV) without claiming a TG-263
    /// name, as [`target`](Self::target) does.
    pub fn treatment_target(mut self, yes: bool) -> Self {
        self.target = yes;
        self
    }

    /// The RT ROI Interpreted Type to export; empty: none (derived).
    pub fn interpreted_type(mut self, t: impl Into<String>) -> Self {
        let t: String = t.into();
        self.interpreted_type = (!t.trim().is_empty()).then(|| t.trim().to_owned());
        self
    }

    /// Whether it paints its label (default). `false`: an ROI only, which
    /// no label volume ever holds. Only for a top-level own-shape ROI
    /// ([`own_roi`](Self::own_roi)) without children.
    pub fn paints(mut self, yes: bool) -> Self {
        self.paints = yes;
        self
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
    shape: Shape,
    bbox: Aabb,
    inv_lipschitz: f32,
    /// The parent's Lipschitz constant, for a [`Field`].
    parent_l: f32,
    /// How deep below this node's surface its value must be exact for the
    /// nodes under it.
    needed: f32,
    /// Its own SDF is evaluated as `max(f, −clamp)`
    /// ([`Sdf::eval_clamped`]): exact where anything depends on it.
    clamp: f32,
    /// For an expensive own SDF: a lower bound that proves points outside
    /// without evaluating it.
    grid: Option<std::sync::Arc<BoundGrid>>,
    children: Vec<Built>,
}

impl Built {
    /// Whether `p` is certainly outside this node: outside its box, or its
    /// own SDF's lower bound is positive there.
    #[inline]
    fn surely_outside(&self, p: Vec3) -> bool {
        !self.bbox.contains(p)
            || self.grid.as_ref().is_some_and(|g| g.lower(p) > 0.0)
            || matches!(&self.shape, Shape::Field(f) if f.outside(p))
    }

    /// The node's value at `p`, given its parent's value there.
    #[inline]
    fn value(&self, p: Vec3, parent: f32) -> f32 {
        match &self.shape {
            Shape::Own(sdf) => sdf.eval_clamped(p, self.clamp),
            Shape::Inset(by) => parent + by,
            Shape::Field(f) => f.value(p, parent, self.parent_l).0,
        }
    }

    /// The value and `1 / L` for a safe distance.
    #[inline]
    fn value_for_culling(&self, p: Vec3, parent: f32) -> (f32, f32) {
        match &self.shape {
            Shape::Field(f) => {
                let (v, l) = f.value(p, parent, self.parent_l);
                (v, 1.0 / l.max(1.0))
            }
            _ => (self.value(p, parent), self.inv_lipschitz),
        }
    }
}

/// The evaluated tree.
pub struct StructureTree {
    /// The top-level nodes that paint, in sibling order.
    roots: Vec<Built>,
    /// Top-level ROI-only nodes ([`Node::paints`]): never in a label
    /// descent, only in [`own_shape`](Self::own_shape).
    roi_only: Vec<Built>,
    infos: Vec<StructureInfo>,
}

impl StructureTree {
    /// Assign ids in depth-first order and precompute bounds.
    pub fn build(roots: Vec<Node>) -> Self {
        Self::build_with(roots, true, &mut |_, _| {})
    }

    /// [`build`](Self::build), calling `progress(done, total)` after each
    /// top-level node: building their bound grids is the slow part.
    pub fn build_reporting(roots: Vec<Node>, progress: &mut dyn FnMut(usize, usize)) -> Self {
        Self::build_with(roots, true, progress)
    }

    /// Without the [`BoundGrid`]s: the same labels, only slower. For
    /// checking exactly that.
    #[cfg(test)]
    pub(crate) fn build_unaccelerated(roots: Vec<Node>) -> Self {
        Self::build_with(roots, false, &mut |_, _| {})
    }

    fn build_with(
        roots: Vec<Node>,
        accelerate: bool,
        progress: &mut dyn FnMut(usize, usize),
    ) -> Self {
        let mut infos = Vec::new();
        let mut part_of = Vec::new();
        let mut cache = accelerate.then(GridCache::default);
        let total = roots.len();
        // Ids depth-first over all of them, then the ROI-only ones set aside.
        let (roots, roi_only): (Vec<_>, Vec<_>) = roots
            .into_iter()
            .enumerate()
            .map(|(i, n)| {
                let paints = n.paints;
                let b = Self::build_node(n, None, &mut infos, &mut part_of, cache.as_mut());
                progress(i + 1, total);
                (paints, b)
            })
            .partition(|(paints, _)| *paints);
        let roots = roots.into_iter().map(|(_, b)| b).collect();
        let roi_only = roi_only.into_iter().map(|(_, b)| b).collect();
        for (id, key) in part_of {
            let other = infos
                .iter()
                .find(|i| i.key == *key)
                .unwrap_or_else(|| panic!("part of {key}, which is not in the tree"))
                .id;
            infos[id as usize - 1].part_of = Some(other);
        }
        Self {
            roots,
            roi_only,
            infos,
        }
    }

    fn build_node(
        n: Node,
        parent: Option<&Built>,
        infos: &mut Vec<StructureInfo>,
        part_of: &mut Vec<(StructureId, Cow<'static, str>)>,
        mut cache: Option<&mut GridCache>,
    ) -> Built {
        let id = StructureId::try_from(infos.len() + 1).expect("more than 65535 structures");
        assert!(
            n.roi_rule == RoiRule::Subtree
                || (parent.is_none() && matches!(n.shape, Shape::Own(_))),
            "{}: an own-shape ROI needs a top-level node with a shape of its own",
            n.key
        );
        assert!(
            n.paints || (n.roi && n.roi_rule == RoiRule::Own && n.children.is_empty()),
            "{}: only a top-level own-shape ROI without children may paint nothing",
            n.key
        );
        if let Some(key) = &n.part_of {
            part_of.push((id, key.clone()));
        }
        infos.push(StructureInfo {
            id,
            key: n.key.clone().into_owned(),
            name: n.name.into_owned(),
            tg263: n.tg263,
            tissue: n.tissue,
            color: n.color,
            parent: parent.map(|b| b.id),
            roi: n.roi,
            target: n.target,
            part_of: None,
            roi_rule: n.roi_rule,
            hu: n.hu,
            dose_gy: n.dose_gy,
            paints: n.paints,
            interpreted_type: n.interpreted_type,
        });
        let (bbox, inv_lipschitz) = match (&n.shape, parent) {
            (Shape::Own(sdf), _) => (
                sdf.bbox().grow(BBOX_MARGIN_MM),
                1.0 / sdf.lipschitz().max(1.0),
            ),
            (Shape::Inset(by), Some(parent)) => (parent.bbox.grow(-by), parent.inv_lipschitz),
            // Only evaluated inside the parent; the culling takes its
            // Lipschitz constant from the field itself.
            (Shape::Field(_), Some(parent)) => (parent.bbox, 1.0),
            (_, None) => panic!("{}: a node shaped by its parent needs a parent", n.key),
        };
        if let (Some(parent), Shape::Inset(_) | Shape::Field(_)) = (parent, &n.shape) {
            assert!(
                !matches!(parent.shape, Shape::Field(_)),
                "{}: a field's Lipschitz constant varies; nothing may be shaped from it",
                n.key
            );
        }
        let parent_l = parent.map_or(1.0, |b| 1.0 / b.inv_lipschitz);
        let mut shape = n.shape;
        let mut grid = None;
        if let (Shape::Own(sdf), Some(cache)) = (&mut shape, cache.as_deref_mut()) {
            sdf.accelerate(BOUND_GRID_MM, cache);
            if sdf.cost() >= ACCELERATE_COST {
                grid = cache.get(sdf, bbox, BOUND_GRID_MM);
            }
        }
        let mut built = Built {
            id,
            shape,
            grid,
            bbox,
            inv_lipschitz,
            parent_l,
            needed: 0.0,
            clamp: f32::INFINITY,
            children: Vec::new(),
        };
        built.children = n
            .children
            .into_iter()
            .map(|c| Self::build_node(c, Some(&built), infos, part_of, cache.as_deref_mut()))
            .collect();
        // An inset child needs this value its own depth deeper than what
        // its children need; a field says what it needs.
        built.needed = built
            .children
            .iter()
            .map(|c| match &c.shape {
                Shape::Own(_) => 0.0,
                Shape::Inset(by) => by + c.needed,
                Shape::Field(f) => f.depth_needed(),
            })
            .fold(0.0, f32::max);
        built.clamp = built.needed + CULLING_DEPTH_MM;
        built
    }

    /// Number the structures in `keys` order instead of depth-first: the
    /// tree tests siblings in one order, the structure list (whose index is
    /// identity downstream) keeps another. `keys` must name every structure
    /// once. Parents and `part_of` follow their structures.
    pub fn renumbered(mut self, keys: &[&str]) -> Self {
        assert_eq!(keys.len(), self.infos.len(), "renumbered: every key once");
        let mut new_id = vec![OUTSIDE; self.infos.len() + 1];
        for (i, key) in keys.iter().enumerate() {
            let old = self
                .infos
                .iter()
                .find(|s| s.key == *key)
                .unwrap_or_else(|| panic!("renumbered: no structure {key}"))
                .id;
            assert_eq!(new_id[old as usize], OUTSIDE, "renumbered: {key} twice");
            new_id[old as usize] = (i + 1) as StructureId;
        }
        let map = |id: StructureId| new_id[id as usize];
        fn walk(n: &mut Built, map: &dyn Fn(StructureId) -> StructureId) {
            n.id = map(n.id);
            n.children.iter_mut().for_each(|c| walk(c, map));
        }
        self.roots
            .iter_mut()
            .chain(&mut self.roi_only)
            .for_each(|n| walk(n, &map));
        for info in &mut self.infos {
            info.id = map(info.id);
            info.parent = info.parent.map(map);
            info.part_of = info.part_of.map(map);
        }
        self.infos.sort_by_key(|s| s.id);
        self
    }

    /// The own shape of top-level structure `id` ([`RoiRule::Own`]): whether
    /// `p` is inside it, by the sign [`label_at`](Self::label_at) uses, and
    /// the box outside which it is not. `None` for any other structure.
    pub fn own_shape(&self, id: StructureId) -> Option<(impl Fn(Vec3) -> bool + '_, Aabb)> {
        let n = self
            .roots
            .iter()
            .chain(&self.roi_only)
            .find(|n| n.id == id)?;
        match &n.shape {
            Shape::Own(sdf) => Some((move |p: Vec3| sdf.eval_clamped(p, n.clamp) < 0.0, n.bbox)),
            _ => None,
        }
    }

    /// Every structure; `structures()[i].id == i + 1`.
    pub fn structures(&self) -> &[StructureInfo] {
        &self.infos
    }

    pub fn info(&self, id: StructureId) -> Option<&StructureInfo> {
        (id as usize).checked_sub(1).and_then(|i| self.infos.get(i))
    }

    /// Box around every top-level structure, ROI-only ones included.
    pub fn bounds(&self) -> Aabb {
        self.roots
            .iter()
            .chain(&self.roi_only)
            .fold(Aabb::EMPTY, |b, n| b.union(&n.bbox))
    }

    /// The structure at `p`.
    pub fn label_at(&self, p: Vec3) -> StructureId {
        let mut nodes = &self.roots;
        let mut label = OUTSIDE;
        let mut parent = f32::INFINITY;
        'descend: loop {
            for n in nodes {
                if n.surely_outside(p) {
                    continue;
                }
                let v = n.value(p, parent);
                if v < 0.0 {
                    label = n.id;
                    parent = v;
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
        self.classify(c, r).ok()
    }

    /// Like [`uniform_label`](Self::uniform_label), but when a boundary may
    /// pass through the ball, returns what the test learned on the way: the
    /// nodes that contain the whole ball and the siblings that miss it.
    /// [`label_in`](Self::label_in) then labels points in the ball without
    /// testing those again.
    pub fn classify(&self, c: Vec3, r: f32) -> Result<StructureId, Ball<'_>> {
        let region = Aabb::around(c, Vec3::splat(r));
        let mut ball = Ball {
            path: [None; MAX_DEPTH],
            len: 0,
            start: 0,
        };
        let mut nodes = &self.roots;
        let mut label = OUTSIDE;
        let mut parent = f32::INFINITY;
        'descend: loop {
            for (index, n) in nodes.iter().enumerate() {
                if !n.bbox.intersects(&region) {
                    continue; // no point of the ball is in this node
                }
                if let Some(g) = &n.grid
                    && g.lower(c) * n.inv_lipschitz > r
                {
                    continue; // provably wholly outside, without evaluating
                }
                let (v, inv_l) = n.value_for_culling(c, parent);
                let d = v * inv_l;
                if d > r {
                    continue; // wholly outside
                }
                if d < -r && n.bbox.contains_box(&region) && ball.len < MAX_DEPTH {
                    label = n.id; // wholly inside: it wins over later siblings
                    parent = v;
                    nodes = &n.children;
                    ball.path[ball.len] = Some(n);
                    ball.len += 1;
                    continue 'descend;
                }
                ball.start = index;
                return Err(ball);
            }
            return Ok(label);
        }
    }

    /// The structure at `p`, a point of the ball [`classify`](Self::classify)
    /// returned: the same as [`label_at`](Self::label_at), for less work.
    pub fn label_in(&self, ball: &Ball, p: Vec3) -> StructureId {
        let (mut nodes, mut label) = match ball.innermost() {
            Some(n) => (&n.children[ball.start..], n.id),
            None => (&self.roots[ball.start..], OUTSIDE),
        };
        // The innermost container's value at `p`, needed only by an inset
        // child.
        let mut parent: Option<f32> = None;
        'descend: loop {
            for n in nodes {
                if n.surely_outside(p) {
                    continue;
                }
                // Clamped like `label_at`: the sign and every value an inset
                // or field below needs are the same.
                let v = match &n.shape {
                    Shape::Own(_) => n.value(p, f32::NAN),
                    _ => n.value(p, parent.unwrap_or_else(|| ball.value_at(p))),
                };
                if v < 0.0 {
                    label = n.id;
                    parent = Some(v);
                    nodes = &n.children;
                    continue 'descend;
                }
            }
            return label;
        }
    }
}

/// Deepest containment [`Ball`] records; deeper trees just get less help.
const MAX_DEPTH: usize = 12;

/// A ball that a boundary may cross, as [`StructureTree::classify`] left it.
#[derive(Clone, Copy)]
pub struct Ball<'a> {
    /// The nodes that contain the whole ball, outermost first.
    path: [Option<&'a Built>; MAX_DEPTH],
    len: usize,
    /// Children of the innermost one before this miss the ball.
    start: usize,
}

impl Ball<'_> {
    fn innermost(&self) -> Option<&Built> {
        self.len.checked_sub(1).and_then(|i| self.path[i])
    }

    /// The innermost container's value at `p`, computed in the same order
    /// as [`StructureTree::label_at`] does, so the results agree bit for bit.
    fn value_at(&self, p: Vec3) -> f32 {
        let path = &self.path[..self.len];
        let Some(own) = path
            .iter()
            .rposition(|n| n.is_some_and(|n| matches!(n.shape, Shape::Own(_))))
        else {
            return f32::INFINITY;
        };
        let mut v = path[own].map_or(f32::INFINITY, |n| n.value(p, f32::NAN));
        for n in path[own + 1..].iter().flatten() {
            v = n.value(p, v);
        }
        v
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
    fn labels_in_a_ball_match_the_full_descent() {
        let t = layered_tree();
        let mut rng = SplitMix64::new(9);
        let mut checked = 0;
        for _ in 0..4000 {
            let c = Vec3::new(
                rng.range_f32(-60.0, 60.0),
                rng.range_f32(-60.0, 60.0),
                rng.range_f32(-60.0, 60.0),
            );
            let r = rng.range_f32(0.3, 6.0);
            let Err(ball) = t.classify(c, r) else {
                continue;
            };
            for _ in 0..10 {
                let d = Vec3::new(
                    rng.range_f32(-1.0, 1.0),
                    rng.range_f32(-1.0, 1.0),
                    rng.range_f32(-1.0, 1.0),
                );
                let p = c + d.normalize_or_zero() * r * rng.range_f32(0.0, 1.0);
                assert_eq!(
                    t.label_in(&ball, p),
                    t.label_at(p),
                    "ball at {c} r {r}, {p}"
                );
                checked += 1;
            }
        }
        assert!(checked > 5000, "too few boundary balls: {checked}");
    }

    /// The test tree inside two inset layers, to exercise both shapes.
    fn layered_tree() -> StructureTree {
        let skin = Node::new(
            "skin",
            "Skin",
            Tissue::Skin,
            Sdf::sphere(Vec3::ZERO, 58.0)
                .smooth_union(Sdf::sphere(Vec3::new(0.0, 0.0, 40.0), 30.0), 8.0),
        )
        .child(
            Node::inset("fat", "Fat", Tissue::Fat, 3.0).child(
                Node::inset("muscle", "Muscle", Tissue::Muscle, 2.0)
                    .child(Node::new(
                        "ball",
                        "Ball",
                        Tissue::Csf,
                        Sdf::sphere(Vec3::X * 20.0, 12.0),
                    ))
                    .child(
                        Node::new(
                            "bone",
                            "Bone",
                            Tissue::CorticalBone,
                            Sdf::sphere(Vec3::ZERO, 35.0),
                        )
                        .child(Node::inset(
                            "marrow",
                            "Marrow",
                            Tissue::CancellousBone,
                            3.0,
                        )),
                    ),
            ),
        );
        StructureTree::build(vec![skin])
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
