//! Registration links between a patient's series, for the Series Overview's
//! registration view (see `src/doc/plan-44-registration-graph.md`).
//!
//! A Spatial Registration object (REG) relates a *moving* image set to a
//! *fixed* one. Parsed REGs are resolved to series-level links here, and the
//! links are laid out as a forest: one tree per connected group of series,
//! rooted at the group's newest series. Chains, stars and circles all reduce to
//! that — a circle keeps one link out of the tree and reports it as a `cross`
//! link on the node that closes it.
//!
//! **Series are addressed by UID**, like everything else in the overview:
//! nothing here holds an index into `SeriesOverviewState::rows`, which the
//! merge and refresh paths reorder.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

/// Which kind of registration object a link comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RegKind {
    /// Spatial Registration Storage (…66.1) — a matrix per frame of reference.
    Rigid,
    /// Deformable Spatial Registration Storage (…66.3).
    Deformable,
}

impl RegKind {
    pub fn label(self) -> &'static str {
        match self {
            RegKind::Rigid => "Rigid",
            RegKind::Deformable => "Deformable",
        }
    }
}

/// One side of a registration: the frame of reference it describes and the
/// series its referenced images belong to.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegSide {
    pub for_uid: String,
    /// Series of the images this side references, in first-reference order.
    /// Empty when the REG names only a frame of reference for this side.
    pub series_uids: Vec<String>,
}

impl RegSide {
    /// This side names a frame of reference but no images, so it links to
    /// every series in that frame.
    pub fn frame_only(&self) -> bool {
        self.series_uids.is_empty() && !self.for_uid.is_empty()
    }
}

/// A REG instance reduced to what the graph needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedRegistration {
    pub study_uid: String,
    pub series_uid: String,
    pub sop_uid: String,
    pub sop_class_uid: String,
    pub kind: RegKind,
    /// Content Label, falling back to the series description.
    pub label: String,
    /// Raw DICOM DA/TM: content date/time, falling back to the series'.
    pub date: String,
    pub time: String,
    pub fixed: RegSide,
    pub moving: RegSide,
}

/// A resolved edge: `moving` is registered onto `fixed` by `reg`.
#[derive(Debug, Clone, PartialEq)]
pub struct RegLink {
    pub moving: String,
    pub fixed: String,
    pub reg: Arc<ParsedRegistration>,
    /// At least one end was matched by frame of reference rather than by the
    /// images the REG references.
    pub via_frame: bool,
}

/// The series one side stands for, and whether they were found by frame of
/// reference. Frame matches are sorted so the result is deterministic.
fn side_series(side: &RegSide, series_frames: &HashMap<String, String>) -> (Vec<String>, bool) {
    if !side.frame_only() {
        return (side.series_uids.clone(), false);
    }
    let mut uids: Vec<String> = series_frames
        .iter()
        .filter(|(_, frame)| **frame == side.for_uid)
        .map(|(uid, _)| uid.clone())
        .collect();
    uids.sort();
    (uids, true)
}

/// Resolve parsed registrations to series-level links.
///
/// `series_frames` maps series UID → frame of reference UID and is only
/// consulted for frame-only sides. A link from a series to itself is dropped:
/// it says nothing about how two image sets relate.
pub fn resolve_links(
    regs: &[Arc<ParsedRegistration>],
    series_frames: &HashMap<String, String>,
) -> Vec<RegLink> {
    let mut out = Vec::new();
    for reg in regs {
        let (moving, moving_via_frame) = side_series(&reg.moving, series_frames);
        let (fixed, fixed_via_frame) = side_series(&reg.fixed, series_frames);
        for m in &moving {
            for f in &fixed {
                if m == f {
                    continue;
                }
                out.push(RegLink {
                    moving: m.clone(),
                    fixed: f.clone(),
                    reg: Arc::clone(reg),
                    via_frame: moving_via_frame || fixed_via_frame,
                });
            }
        }
    }
    out
}

/// One series placed in a registration tree.
#[derive(Debug, Clone, PartialEq)]
pub struct RegTreeNode {
    pub series_uid: String,
    pub depth: usize,
    /// Position of the parent in `RegTree::nodes`; `None` for the root.
    pub parent: Option<usize>,
    /// Every link between this node and its parent (several REGs may relate
    /// the same pair). Empty for the root.
    pub to_parent: Vec<RegLink>,
    /// Links to series placed earlier in the same tree that are not this
    /// node's parent — the links that close a circle. Listed only on the later
    /// of the two ends, so each is drawn once.
    pub cross: Vec<(String, Vec<RegLink>)>,
}

/// One connected group of registered series, in depth-first pre-order: a
/// node's descendants follow it directly, which is the order an indented tree
/// is drawn in.
#[derive(Debug, Clone, PartialEq)]
pub struct RegTree {
    pub nodes: Vec<RegTreeNode>,
}

/// Lay the links out as a forest.
///
/// `order` lists series UIDs newest first. Each connected group is rooted at
/// its earliest entry there, trees come in root order, and a node's children in
/// `order` too. The tree is breadth-first from the root, so every series hangs
/// as close to the root as its links allow — a star stays one level deep even
/// when its links arrive in chain order. Links naming a series not in `order`
/// are ignored.
pub fn build_forest(links: &[RegLink], order: &[&str]) -> Vec<RegTree> {
    let pos: HashMap<&str, usize> = order.iter().enumerate().map(|(i, u)| (*u, i)).collect();

    // Undirected pairs, keyed (lower position, higher position).
    let mut pairs: HashMap<(usize, usize), Vec<RegLink>> = HashMap::new();
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); order.len()];
    for link in links {
        let (Some(&a), Some(&b)) = (pos.get(link.moving.as_str()), pos.get(link.fixed.as_str()))
        else {
            continue;
        };
        if a == b {
            continue;
        }
        let key = (a.min(b), a.max(b));
        let entry = pairs.entry(key).or_default();
        if entry.is_empty() {
            adj[a].push(b);
            adj[b].push(a);
        }
        entry.push(link.clone());
    }
    for neighbours in &mut adj {
        neighbours.sort_unstable();
    }

    let mut visited = vec![false; order.len()];
    let mut forest = Vec::new();
    for root in 0..order.len() {
        if visited[root] || adj[root].is_empty() {
            continue;
        }

        // Breadth-first spanning tree; neighbours are sorted, so children come
        // out newest first.
        let mut parent_of: HashMap<usize, usize> = HashMap::new();
        let mut children: HashMap<usize, Vec<usize>> = HashMap::new();
        let mut members = vec![root];
        let mut queue = VecDeque::from([root]);
        visited[root] = true;
        while let Some(u) = queue.pop_front() {
            for &v in &adj[u] {
                if !visited[v] {
                    visited[v] = true;
                    parent_of.insert(v, u);
                    children.entry(u).or_default().push(v);
                    members.push(v);
                    queue.push_back(v);
                }
            }
        }

        // Depth-first pre-order for drawing.
        let mut nodes: Vec<RegTreeNode> = Vec::with_capacity(members.len());
        let mut node_at: HashMap<usize, usize> = HashMap::new();
        let mut stack: Vec<(usize, usize, Option<usize>)> = vec![(root, 0, None)];
        while let Some((u, depth, parent)) = stack.pop() {
            let to_parent = parent_of
                .get(&u)
                .map(|&p| pairs[&(u.min(p), u.max(p))].clone())
                .unwrap_or_default();
            node_at.insert(u, nodes.len());
            let here = nodes.len();
            nodes.push(RegTreeNode {
                series_uid: order[u].to_owned(),
                depth,
                parent,
                to_parent,
                cross: Vec::new(),
            });
            if let Some(kids) = children.get(&u) {
                for &k in kids.iter().rev() {
                    stack.push((k, depth + 1, Some(here)));
                }
            }
        }

        // Every pair inside the group that the spanning tree did not use.
        let member_set: HashSet<usize> = members.iter().copied().collect();
        let mut cross: Vec<(usize, usize)> = pairs
            .keys()
            .filter(|(a, b)| member_set.contains(a) && member_set.contains(b))
            .filter(|(a, b)| parent_of.get(a) != Some(b) && parent_of.get(b) != Some(a))
            .map(|&(a, b)| {
                let (na, nb) = (node_at[&a], node_at[&b]);
                (na.min(nb), na.max(nb))
            })
            .collect();
        cross.sort_unstable();
        for (earlier, later) in cross {
            let (pa, pb) = (
                pos[nodes[earlier].series_uid.as_str()],
                pos[nodes[later].series_uid.as_str()],
            );
            let links = pairs[&(pa.min(pb), pa.max(pb))].clone();
            let other = nodes[earlier].series_uid.clone();
            nodes[later].cross.push((other, links));
        }

        forest.push(RegTree { nodes });
    }
    forest
}

/// One registration scan's worth of results, as the worker reports them.
#[derive(Debug, Clone, Default)]
pub struct RegistrationBatch {
    pub parsed: Vec<ParsedRegistration>,
    /// `(REG SOP UID, reason)` for REG instances read but not linkable.
    pub unusable: Vec<(String, String)>,
    /// `(series UID, frame of reference UID)`; the frame is empty for a series
    /// that carries none.
    pub frames: Vec<(String, String)>,
    /// Retrieval failures. Not cached, so the next open retries them.
    pub failures: Vec<String>,
}

/// The registration half of one overview run.
#[derive(Debug, Clone, Default)]
pub struct RegistrationState {
    pub registrations: Vec<Arc<ParsedRegistration>>,
    pub unusable: Vec<(String, String)>,
    pub failures: Vec<String>,
    /// Series UID → frame of reference UID, for the series asked about.
    pub series_frames: HashMap<String, String>,
    /// REG series already handed to a scan, with the instance count seen at
    /// the time, so a REG series that gains an instance is scanned again.
    pub scanned_reg_series: HashMap<String, Option<usize>>,
    /// Image series whose frame of reference has been asked for.
    pub frames_requested: HashSet<String>,
    /// A scan is running. At most one runs per overview.
    pub scanning: bool,
    /// Resolved from `registrations` and `series_frames` whenever either
    /// changes.
    pub links: Vec<RegLink>,
}

impl RegistrationState {
    /// Some registration names a bare frame of reference, so the image series'
    /// frames are needed to link it.
    pub fn needs_frames(&self) -> bool {
        self.registrations
            .iter()
            .any(|r| r.fixed.frame_only() || r.moving.frame_only())
    }

    /// Merge a scan's results, by REG SOP UID, and re-resolve the links.
    pub fn apply(&mut self, batch: RegistrationBatch) {
        for p in batch.parsed {
            match self
                .registrations
                .iter()
                .position(|r| r.sop_uid == p.sop_uid)
            {
                Some(i) => self.registrations[i] = Arc::new(p),
                None => self.registrations.push(Arc::new(p)),
            }
        }
        for (sop, why) in batch.unusable {
            if !self.unusable.iter().any(|(s, _)| *s == sop) {
                self.unusable.push((sop, why));
            }
        }
        self.series_frames.extend(batch.frames);
        self.failures.extend(batch.failures);
        self.links = resolve_links(&self.registrations, &self.series_frames);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn side(series: &[&str]) -> RegSide {
        RegSide {
            for_uid: String::new(),
            series_uids: series.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    fn reg(sop: &str, moving: RegSide, fixed: RegSide) -> Arc<ParsedRegistration> {
        Arc::new(ParsedRegistration {
            study_uid: "ST".to_owned(),
            series_uid: format!("REGSERIES-{sop}"),
            sop_uid: sop.to_owned(),
            sop_class_uid: "1.2.840.10008.5.1.4.1.1.66.1".to_owned(),
            kind: RegKind::Rigid,
            label: String::new(),
            date: String::new(),
            time: String::new(),
            fixed,
            moving,
        })
    }

    /// Links from `(sop, moving, fixed)` triples, each its own REG.
    fn links(pairs: &[(&str, &str, &str)]) -> Vec<RegLink> {
        let regs: Vec<_> = pairs
            .iter()
            .map(|(sop, m, f)| reg(sop, side(&[m]), side(&[f])))
            .collect();
        resolve_links(&regs, &HashMap::new())
    }

    fn shape(tree: &RegTree) -> Vec<(String, usize)> {
        tree.nodes
            .iter()
            .map(|n| (n.series_uid.clone(), n.depth))
            .collect()
    }

    fn owned(v: &[(&str, usize)]) -> Vec<(String, usize)> {
        v.iter().map(|(s, d)| ((*s).to_owned(), *d)).collect()
    }

    #[test]
    fn a_single_registration_is_rooted_at_the_newer_series() {
        // The newer series is the root even though it is the moving one.
        let forest = build_forest(&links(&[("r1", "new", "old")]), &["new", "old"]);
        assert_eq!(forest.len(), 1);
        assert_eq!(shape(&forest[0]), owned(&[("new", 0), ("old", 1)]));
        let child = &forest[0].nodes[1];
        assert_eq!(child.parent, Some(0));
        assert_eq!(child.to_parent.len(), 1);
        assert_eq!(child.to_parent[0].moving, "new");
    }

    #[test]
    fn a_chain_stays_a_chain() {
        let forest = build_forest(
            &links(&[("r1", "a", "b"), ("r2", "b", "c")]),
            &["a", "b", "c"],
        );
        assert_eq!(shape(&forest[0]), owned(&[("a", 0), ("b", 1), ("c", 2)]));
        assert!(forest[0].nodes.iter().all(|n| n.cross.is_empty()));
    }

    #[test]
    fn a_star_hangs_every_leaf_off_the_hub_newest_first() {
        let forest = build_forest(
            &links(&[("r1", "c", "hub"), ("r2", "a", "hub"), ("r3", "b", "hub")]),
            &["hub", "a", "b", "c"],
        );
        assert_eq!(
            shape(&forest[0]),
            owned(&[("hub", 0), ("a", 1), ("b", 1), ("c", 1)])
        );
    }

    #[test]
    fn a_star_whose_hub_is_old_is_still_rooted_at_the_newest_series() {
        let forest = build_forest(
            &links(&[("r1", "a", "hub"), ("r2", "b", "hub")]),
            &["a", "b", "hub"],
        );
        assert_eq!(shape(&forest[0]), owned(&[("a", 0), ("hub", 1), ("b", 2)]));
    }

    #[test]
    fn a_circle_keeps_one_link_out_of_the_tree_and_reports_it_once() {
        let forest = build_forest(
            &links(&[("r1", "a", "b"), ("r2", "b", "c"), ("r3", "c", "a")]),
            &["a", "b", "c"],
        );
        assert_eq!(forest.len(), 1);
        // Breadth-first from `a`: both b and c are its direct neighbours.
        assert_eq!(shape(&forest[0]), owned(&[("a", 0), ("b", 1), ("c", 1)]));
        let cross: Vec<_> = forest[0]
            .nodes
            .iter()
            .flat_map(|n| {
                n.cross
                    .iter()
                    .map(move |(o, l)| (n.series_uid.as_str(), o.as_str(), l.len()))
            })
            .collect();
        assert_eq!(cross, vec![("c", "b", 1)], "the b–c link, on its later end");
    }

    #[test]
    fn separate_groups_become_separate_trees_in_root_order() {
        let forest = build_forest(
            &links(&[("r1", "d", "c"), ("r2", "a", "b")]),
            &["a", "b", "c", "d", "lonely"],
        );
        assert_eq!(forest.len(), 2);
        assert_eq!(forest[0].nodes[0].series_uid, "a");
        assert_eq!(forest[1].nodes[0].series_uid, "c");
        assert!(
            forest
                .iter()
                .all(|t| t.nodes.iter().all(|n| n.series_uid != "lonely")),
            "an unregistered series is in no tree"
        );
    }

    #[test]
    fn several_registrations_of_one_pair_share_one_edge() {
        let forest = build_forest(&links(&[("r1", "a", "b"), ("r2", "b", "a")]), &["a", "b"]);
        assert_eq!(forest[0].nodes.len(), 2);
        assert_eq!(forest[0].nodes[1].to_parent.len(), 2);
        assert!(forest[0].nodes[1].cross.is_empty());
    }

    #[test]
    fn links_to_series_outside_the_overview_are_ignored() {
        let forest = build_forest(&links(&[("r1", "a", "elsewhere")]), &["a"]);
        assert!(forest.is_empty());
    }

    #[test]
    fn a_frame_only_side_links_every_series_in_that_frame() {
        let frame_side = RegSide {
            for_uid: "FOR-CT".to_owned(),
            series_uids: Vec::new(),
        };
        let regs = vec![reg("r1", side(&["mr"]), frame_side)];
        let frames: HashMap<String, String> = [
            ("ct1", "FOR-CT"),
            ("ct2", "FOR-CT"),
            ("mr", "FOR-MR"),
            ("pet", ""),
        ]
        .iter()
        .map(|(s, f)| ((*s).to_owned(), (*f).to_owned()))
        .collect();
        let resolved = resolve_links(&regs, &frames);
        let pairs: Vec<_> = resolved
            .iter()
            .map(|l| (l.moving.as_str(), l.fixed.as_str(), l.via_frame))
            .collect();
        assert_eq!(pairs, vec![("mr", "ct1", true), ("mr", "ct2", true)]);
    }

    #[test]
    fn a_link_from_a_series_to_itself_is_dropped() {
        assert!(links(&[("r1", "a", "a")]).is_empty());
    }

    #[test]
    fn apply_replaces_by_sop_and_relinks() {
        let mut state = RegistrationState::default();
        let first = (*reg("r1", side(&["a"]), side(&["b"]))).clone();
        state.apply(RegistrationBatch {
            parsed: vec![first.clone()],
            ..Default::default()
        });
        assert_eq!(state.links.len(), 1);

        let mut again = first;
        again.moving = side(&["c"]);
        state.apply(RegistrationBatch {
            parsed: vec![again],
            unusable: vec![("r9".to_owned(), "three items".to_owned())],
            ..Default::default()
        });
        assert_eq!(
            state.registrations.len(),
            1,
            "same SOP replaces, never duplicates"
        );
        assert_eq!(state.links[0].moving, "c");
        assert_eq!(state.unusable.len(), 1);
        assert!(!state.needs_frames());
    }
}
