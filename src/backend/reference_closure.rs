//! Outgoing-reference closure (plan-78 §3.1).
//!
//! From one or more seed instances, collect everything they reference,
//! transitively: RT Dose → RT Plan → RT Structure Set → images, a KOS → every
//! instance it lists, and so on. With [`ClosureOptions::complete_image_series`]
//! an image that is reached pulls in its whole series, since a structure set or
//! registration names only the slices it was computed on, and a CT missing its
//! other slices is useless to whoever receives it.
//!
//! [`outgoing_closure`] is pure over two lookups, so it is tested without the
//! index. The filesystem backend feeds it from SQLite
//! (`ReferenceQueryable::outgoing_closure`), and *Delete tree* uses it with
//! series completion off.

use std::collections::{HashSet, VecDeque};

use crate::backend::BackendError;

/// One outgoing reference as the walk sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClosureEdge {
    pub from: String,
    pub to: String,
    /// Human-readable name of the sequence carrying the reference.
    pub via: String,
    /// The target is in the local index.
    pub available: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClosureOptions {
    /// An image reached by the walk brings its whole series along (§2).
    pub complete_image_series: bool,
}

/// Why an instance is in the closure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MemberReason {
    /// One of the instances the user picked.
    Seed,
    /// `by` references it through sequence `via`.
    Referenced { by: String, via: String },
    /// It shares a series with image `of`, which the walk reached.
    SeriesCompletion { of: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClosureMember {
    pub sop_uid: String,
    pub reason: MemberReason,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReferenceClosure {
    /// Every member, seeds first, then in walk (BFS) order.
    pub members: Vec<ClosureMember>,
    /// References whose target is not in the local index, one per target.
    pub missing: Vec<ClosureEdge>,
}

/// Breadth-first walk of the outgoing references from `seeds`.
///
/// - `edges_from(sop)` lists `sop`'s outgoing references. Return none for an
///   instance that is not local: the walk never traverses through it.
/// - `series_of_image(sop)` returns every member of `sop`'s series when `sop`
///   is an image (see [`crate::backend::is_image_storage`]), `None` otherwise.
///   Only consulted with series completion on.
///
/// Each instance is visited once, so cycles terminate and a diamond (dose and
/// plan both → structure set) lists its shared node once, with the reason of
/// the first edge that reached it. Unavailable targets are collected in
/// `missing`, not followed.
pub fn outgoing_closure(
    seeds: &[String],
    opts: &ClosureOptions,
    mut edges_from: impl FnMut(&str) -> Result<Vec<ClosureEdge>, BackendError>,
    mut series_of_image: impl FnMut(&str) -> Result<Option<Vec<String>>, BackendError>,
) -> Result<ReferenceClosure, BackendError> {
    let mut out = ReferenceClosure::default();
    let mut visited: HashSet<String> = HashSet::new();
    let mut missing_seen: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<ClosureMember> = VecDeque::new();

    for seed in seeds {
        if visited.insert(seed.clone()) {
            queue.push_back(ClosureMember {
                sop_uid: seed.clone(),
                reason: MemberReason::Seed,
            });
        }
    }

    while let Some(member) = queue.pop_front() {
        let sop = member.sop_uid.clone();
        out.members.push(member);

        for edge in edges_from(&sop)? {
            if !edge.available {
                // A target can be in the index under no root at all, or be
                // reached later through another path that *is* local; only a
                // target never visited counts as missing.
                if !visited.contains(&edge.to) && missing_seen.insert(edge.to.clone()) {
                    out.missing.push(edge);
                }
                continue;
            }
            if visited.insert(edge.to.clone()) {
                queue.push_back(ClosureMember {
                    sop_uid: edge.to,
                    reason: MemberReason::Referenced {
                        by: sop.clone(),
                        via: edge.via,
                    },
                });
            }
        }

        if opts.complete_image_series
            && let Some(siblings) = series_of_image(&sop)?
        {
            for sibling in siblings {
                if visited.insert(sibling.clone()) {
                    queue.push_back(ClosureMember {
                        sop_uid: sibling,
                        reason: MemberReason::SeriesCompletion { of: sop.clone() },
                    });
                }
            }
        }
    }

    // A target first reported missing may have been reached later by another,
    // local path (a stale duplicate row): it is a member, not missing.
    out.missing.retain(|e| !visited.contains(&e.to));
    Ok(out)
}

// ---------------------------------------------------------------------------
// Hydrated closure (what the index hands the UI)
// ---------------------------------------------------------------------------

/// Index summary of one instance: enough to place it in a selection tree.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IndexedInstance {
    pub patient_id: String,
    pub patient_name: String,
    pub study_instance_uid: String,
    pub study_date: String,
    pub study_description: String,
    pub series_instance_uid: String,
    pub modality: String,
    pub series_description: String,
    pub sop_instance_uid: String,
    pub sop_class_uid: String,
    pub instance_number: String,
}

/// A closure with every member looked up in the index.
#[derive(Clone, Debug, Default)]
pub struct ResolvedClosure {
    /// Members of the seed's patient, in closure order.
    pub members: Vec<(IndexedInstance, MemberReason)>,
    /// References whose target is not available locally.
    pub missing: Vec<ClosureEdge>,
    /// Members left out because they belong to another patient (§3.3).
    pub other_patient: Vec<IndexedInstance>,
    /// Number of index members per series of `members`, to tell a complete
    /// series from a partial one.
    pub series_sizes: std::collections::HashMap<String, usize>,
}

/// Hydrate `closure` with `lookup` and keep only the first seed's patient.
/// A member the lookup cannot find (it vanished from the index mid-walk) is
/// dropped.
pub fn resolve_closure(
    closure: ReferenceClosure,
    mut lookup: impl FnMut(&str) -> Result<Option<IndexedInstance>, BackendError>,
    mut series_size: impl FnMut(&IndexedInstance) -> Result<usize, BackendError>,
) -> Result<ResolvedClosure, BackendError> {
    let mut out = ResolvedClosure {
        missing: closure.missing,
        ..Default::default()
    };
    let mut patient: Option<String> = None;
    for member in closure.members {
        let Some(inst) = lookup(&member.sop_uid)? else {
            log::debug!(
                "[REFS] closure member {} is not in the index, dropped",
                member.sop_uid
            );
            continue;
        };
        let patient_id = patient.get_or_insert_with(|| inst.patient_id.clone());
        if inst.patient_id != *patient_id {
            out.other_patient.push(inst);
            continue;
        }
        if !out.series_sizes.contains_key(&inst.series_instance_uid) {
            let n = series_size(&inst)?;
            out.series_sizes.insert(inst.series_instance_uid.clone(), n);
        }
        out.members.push((inst, member.reason));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// An in-memory index: edges by source, series by member, and which SOPs
    /// are images.
    #[derive(Default)]
    struct Graph {
        edges: HashMap<&'static str, Vec<(&'static str, bool)>>,
        series: Vec<Vec<&'static str>>,
        images: HashSet<&'static str>,
    }

    impl Graph {
        fn edge(mut self, from: &'static str, to: &'static str) -> Self {
            self.edges.entry(from).or_default().push((to, true));
            self
        }
        fn missing(mut self, from: &'static str, to: &'static str) -> Self {
            self.edges.entry(from).or_default().push((to, false));
            self
        }
        fn image_series(mut self, members: &[&'static str]) -> Self {
            self.images.extend(members.iter().copied());
            self.series.push(members.to_vec());
            self
        }
        fn non_image_series(mut self, members: &[&'static str]) -> Self {
            self.series.push(members.to_vec());
            self
        }

        fn run(&self, seeds: &[&str], complete: bool) -> ReferenceClosure {
            let seeds: Vec<String> = seeds.iter().map(|s| s.to_string()).collect();
            outgoing_closure(
                &seeds,
                &ClosureOptions {
                    complete_image_series: complete,
                },
                |sop| {
                    Ok(self
                        .edges
                        .get(sop)
                        .into_iter()
                        .flatten()
                        .map(|&(to, available)| ClosureEdge {
                            from: sop.to_owned(),
                            to: to.to_owned(),
                            via: "seq".to_owned(),
                            available,
                        })
                        .collect())
                },
                |sop| {
                    if !self.images.contains(sop) {
                        return Ok(None);
                    }
                    Ok(self
                        .series
                        .iter()
                        .find(|s| s.contains(&sop))
                        .map(|s| s.iter().map(|m| m.to_string()).collect()))
                },
            )
            .unwrap()
        }
    }

    fn sorted(c: &ReferenceClosure) -> Vec<&str> {
        let mut v: Vec<&str> = c.members.iter().map(|m| m.sop_uid.as_str()).collect();
        v.sort();
        v
    }

    /// dose → plan → struct → 3 of 5 CT slices.
    fn rt_chain() -> Graph {
        Graph::default()
            .edge("dose", "plan")
            .edge("plan", "struct")
            .edge("struct", "ct1")
            .edge("struct", "ct2")
            .edge("struct", "ct3")
            .image_series(&["ct1", "ct2", "ct3", "ct4", "ct5"])
    }

    #[test]
    fn rt_chain_with_series_completion_takes_the_whole_ct() {
        let c = rt_chain().run(&["dose"], true);
        assert_eq!(
            sorted(&c),
            ["ct1", "ct2", "ct3", "ct4", "ct5", "dose", "plan", "struct"]
        );
        let ct4 = c.members.iter().find(|m| m.sop_uid == "ct4").unwrap();
        assert!(matches!(ct4.reason, MemberReason::SeriesCompletion { .. }));
        assert_eq!(c.members[0].reason, MemberReason::Seed);
        assert!(c.missing.is_empty());
    }

    #[test]
    fn rt_chain_without_series_completion_takes_only_the_contoured_slices() {
        let c = rt_chain().run(&["dose"], false);
        assert_eq!(sorted(&c), ["ct1", "ct2", "ct3", "dose", "plan", "struct"]);
    }

    #[test]
    fn a_cycle_terminates() {
        let g = Graph::default().edge("a", "b").edge("b", "a");
        assert_eq!(sorted(&g.run(&["a"], true)), ["a", "b"]);
    }

    #[test]
    fn a_diamond_visits_its_shared_node_once() {
        let g = Graph::default()
            .edge("dose", "plan")
            .edge("dose", "struct")
            .edge("plan", "struct");
        let c = g.run(&["dose"], true);
        assert_eq!(c.members.len(), 3);
        let s = c.members.iter().find(|m| m.sop_uid == "struct").unwrap();
        assert_eq!(
            s.reason,
            MemberReason::Referenced {
                by: "dose".into(),
                via: "seq".into()
            }
        );
    }

    #[test]
    fn a_missing_target_is_reported_and_the_walk_goes_on() {
        let g = Graph::default()
            .missing("dose", "plan")
            .edge("dose", "struct")
            .edge("struct", "ct1")
            .image_series(&["ct1", "ct2"]);
        let c = g.run(&["dose"], true);
        assert_eq!(sorted(&c), ["ct1", "ct2", "dose", "struct"]);
        assert_eq!(c.missing.len(), 1);
        assert_eq!(c.missing[0].to, "plan");
        assert_eq!(c.missing[0].from, "dose");
    }

    #[test]
    fn a_target_missing_twice_is_reported_once() {
        let g = Graph::default()
            .missing("a", "ghost")
            .edge("a", "b")
            .missing("b", "ghost");
        assert_eq!(g.run(&["a"], false).missing.len(), 1);
    }

    #[test]
    fn two_seeds_share_a_dependency() {
        let g = Graph::default()
            .edge("doseA", "plan")
            .edge("doseB", "plan")
            .edge("plan", "struct");
        let c = g.run(&["doseA", "doseB"], true);
        assert_eq!(sorted(&c), ["doseA", "doseB", "plan", "struct"]);
        assert_eq!(c.members[0].reason, MemberReason::Seed);
        assert_eq!(c.members[1].reason, MemberReason::Seed);
    }

    /// SEG, dose and RT objects stay instance-granular: their series-mates
    /// are not dragged in.
    #[test]
    fn a_referenced_seg_or_dose_is_not_series_completed() {
        let g = Graph::default()
            .edge("kos", "seg1")
            .edge("kos", "dose1")
            .non_image_series(&["seg1", "seg2"])
            .non_image_series(&["dose1", "dose2", "dose3"]);
        assert_eq!(sorted(&g.run(&["kos"], true)), ["dose1", "kos", "seg1"]);
    }

    #[test]
    fn completed_series_members_are_walked_too() {
        // ct5 was not contoured, but is part of the series and references a
        // localizer of its own.
        let g = rt_chain().edge("ct5", "scout").image_series(&["scout"]);
        assert!(sorted(&g.run(&["dose"], true)).contains(&"scout"));
    }

    fn inst(sop: &str, patient: &str, series: &str) -> IndexedInstance {
        IndexedInstance {
            patient_id: patient.into(),
            series_instance_uid: series.into(),
            sop_instance_uid: sop.into(),
            ..Default::default()
        }
    }

    #[test]
    fn resolve_drops_other_patients_and_unknown_members() {
        let g = Graph::default()
            .edge("dose", "plan")
            .edge("dose", "stranger")
            .edge("dose", "gone");
        let c = g.run(&["dose"], false);
        let r = resolve_closure(
            c,
            |sop| {
                Ok(match sop {
                    "dose" => Some(inst("dose", "P1", "S1")),
                    "plan" => Some(inst("plan", "P1", "S2")),
                    "stranger" => Some(inst("stranger", "P2", "S3")),
                    _ => None,
                })
            },
            |_| Ok(1),
        )
        .unwrap();
        let sops: Vec<&str> = r
            .members
            .iter()
            .map(|(i, _)| i.sop_instance_uid.as_str())
            .collect();
        assert_eq!(sops, ["dose", "plan"]);
        assert_eq!(r.other_patient.len(), 1);
        assert_eq!(r.other_patient[0].sop_instance_uid, "stranger");
        assert_eq!(r.series_sizes.len(), 2);
    }
}
