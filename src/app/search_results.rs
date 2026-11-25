//! *Show results* (plan-67 §5): the hits of a finished search as a
//! [`ScopeTree`] for the selection tab. The main tree's Ctrl/Shift-click
//! picks (§7) are seeded the same way.
//!
//! The tree is built from the browser model in the frame the button is
//! pressed and holds only UIDs and copied labels (plan-67 D5), so a later
//! reload or collapse of the main tree cannot change it. Search has already
//! loaded every series in its scope, so nothing is left to query.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::backend::reference_closure::{IndexedInstance, MemberReason, ResolvedClosure};
use crate::backend::{LoadState, Patient};
use crate::ui::scope_tree::{RowNote, ScopeTree};
use crate::ui::tree_view::{MarkKey, MatchReason, SearchMarks};

use super::search::search_match_targets;

/// Longest value shown in a row note; the hover has all of it.
const NOTE_VALUE_MAX_CHARS: usize = 40;

/// The search's scope below its patient, as `SearchUiState` holds it.
#[derive(Clone, Copy, Default)]
pub(super) struct SearchScope {
    pub si: Option<usize>,
    pub ri: Option<usize>,
    pub ii: Option<usize>,
}

/// Which instances of a shown series start checked.
enum Checks {
    All,
    Only(BTreeSet<usize>),
}

/// The hits of `marks` within patient `pi` as a results tree.
///
/// What is shown and checked follows the most specific hit per branch
/// ([`search_match_targets`]):
/// - an instance hit shows its whole series with only the hits checked;
/// - a series hit shows the series fully checked;
/// - a study hit (nothing deeper) shows the study's series in scope, all
///   checked; a patient hit does the same for every study in scope.
///
/// Series and studies without a hit are left out. A shown series is marked
/// complete when its instance list is loaded; a study only when all of its
/// series are shown and its series list is loaded, so a results tree is never
/// sent as a whole study it doesn't cover.
pub(super) fn results_tree(
    patients: &[Patient],
    pi: usize,
    scope: SearchScope,
    marks: &SearchMarks,
    salt: &'static str,
) -> ScopeTree {
    let Some(patient) = patients.get(pi) else {
        return ScopeTree::new(String::new(), String::new(), salt).query_only();
    };
    let mut tree = ScopeTree::new(
        patient.patient_name.clone(),
        patient.patient_id.clone(),
        salt,
    )
    .query_only();

    // What a whole study / series hit covers within the scope.
    let series_in_scope = |si: usize| -> Vec<usize> {
        match scope.ri {
            Some(ri) => vec![ri],
            None => (0..patient.studies.get(si).map_or(0, |st| st.series.len())).collect(),
        }
    };
    let all_in_scope = || match scope.ii {
        Some(ii) => Checks::Only(BTreeSet::from([ii])),
        None => Checks::All,
    };

    let mut shown: BTreeMap<(usize, usize), Checks> = BTreeMap::new();
    let mut studies: BTreeSet<usize> = BTreeSet::new();
    // Studies hit as a whole (by themselves or through the patient).
    let mut study_hits: Vec<usize> = Vec::new();

    for target in search_match_targets(patients, marks) {
        if target.patient_idx != Some(pi) {
            continue;
        }
        match (target.study_idx, target.series_idx, target.instance_idx) {
            (Some(si), Some(ri), Some(ii)) => {
                studies.insert(si);
                match shown
                    .entry((si, ri))
                    .or_insert_with(|| Checks::Only(BTreeSet::new()))
                {
                    Checks::All => {}
                    Checks::Only(set) => {
                        set.insert(ii);
                    }
                }
            }
            (Some(si), Some(ri), None) => {
                studies.insert(si);
                shown.insert((si, ri), all_in_scope());
            }
            (Some(si), None, _) => study_hits.push(si),
            (None, _, _) => match scope.si {
                Some(si) => study_hits.push(si),
                None => study_hits.extend(0..patient.studies.len()),
            },
        }
    }

    let mut whole_studies: BTreeSet<usize> = BTreeSet::new();
    for si in study_hits {
        studies.insert(si);
        for ri in series_in_scope(si) {
            shown.insert((si, ri), all_in_scope());
        }
        if scope.ri.is_none()
            && patient
                .studies
                .get(si)
                .is_some_and(|st| st.load_state == LoadState::Loaded)
        {
            whole_studies.insert(si);
        }
    }

    let notes = |key: &MarkKey| marks.reasons.get(key).map(note);
    seed_rows(
        &mut tree,
        patient,
        pi,
        &studies,
        &shown,
        &whole_studies,
        notes,
    );
    tree
}

/// Instances picked with Ctrl/Shift-click in the main tree (plan-67 §7) as
/// a tree for the selection tab: each picked instance's series is shown
/// whole, with only the picks checked, and nothing else. `picks` are
/// `(si, ri, ii)` positions in patient `pi`, resolved in this frame.
pub(super) fn picked_tree(
    patients: &[Patient],
    pi: usize,
    picks: &[(usize, usize, usize)],
    salt: &'static str,
) -> ScopeTree {
    let Some(patient) = patients.get(pi) else {
        return ScopeTree::new(String::new(), String::new(), salt).query_only();
    };
    let mut tree = ScopeTree::new(
        patient.patient_name.clone(),
        patient.patient_id.clone(),
        salt,
    )
    .query_only();
    let mut shown: BTreeMap<(usize, usize), Checks> = BTreeMap::new();
    let mut studies: BTreeSet<usize> = BTreeSet::new();
    for &(si, ri, ii) in picks {
        studies.insert(si);
        if let Checks::Only(set) = shown
            .entry((si, ri))
            .or_insert_with(|| Checks::Only(BTreeSet::new()))
        {
            set.insert(ii);
        }
    }
    seed_rows(
        &mut tree,
        patient,
        pi,
        &studies,
        &shown,
        &BTreeSet::new(),
        |_| None,
    );
    tree
}

/// A reference closure (plan-78 §4.3) as a selection tree, with the
/// warnings the tab shows above it.
pub(super) struct ReferenceTree {
    pub tree: ScopeTree,
    pub warnings: Vec<RowNote>,
    pub instances: usize,
    pub series: usize,
}

/// Every member of `closure` seeded and checked, studies in date order. A
/// series holding every instance the index has of it is marked listed, so
/// it is sent as a whole series; anything else is sent instance by
/// instance. Each instance's note says why it is there.
pub(super) fn reference_tree(
    closure: &ResolvedClosure,
    fallback_patient: (&str, &str),
    salt: &'static str,
) -> ReferenceTree {
    let (patient_name, patient_id) = closure
        .members
        .first()
        .map(|(i, _)| (i.patient_name.as_str(), i.patient_id.as_str()))
        .unwrap_or(fallback_patient);
    let mut tree =
        ScopeTree::new(patient_name.to_owned(), patient_id.to_owned(), salt).query_only();

    let by_sop: HashMap<&str, &IndexedInstance> = closure
        .members
        .iter()
        .map(|(i, _)| (i.sop_instance_uid.as_str(), i))
        .collect();
    let short = |sop: &str| -> String {
        match by_sop.get(sop) {
            Some(i) => instance_label(i),
            None => sop.to_owned(),
        }
    };

    // Studies in date order (stable, so ties keep closure order).
    let mut studies: Vec<&IndexedInstance> = Vec::new();
    for (inst, _) in &closure.members {
        if !studies
            .iter()
            .any(|s| s.study_instance_uid == inst.study_instance_uid)
        {
            studies.push(inst);
        }
    }
    studies.sort_by(|a, b| a.study_date.cmp(&b.study_date));
    for st in &studies {
        tree.seed_study(
            st.study_instance_uid.clone(),
            st.study_date.clone(),
            st.study_description.clone(),
            false,
            true,
        );
    }

    let mut per_series: BTreeMap<(&str, &str), usize> = BTreeMap::new();
    for (inst, _) in &closure.members {
        *per_series
            .entry((&inst.study_instance_uid, &inst.series_instance_uid))
            .or_default() += 1;
    }
    let is_complete = |study: &str, series: &str| {
        let have = per_series.get(&(study, series)).copied().unwrap_or(0);
        closure
            .series_sizes
            .get(series)
            .is_some_and(|&n| n > 0 && have >= n)
    };

    for (inst, reason) in &closure.members {
        let (study, series) = (&inst.study_instance_uid, &inst.series_instance_uid);
        let complete = is_complete(study, series);
        tree.seed_series(
            study,
            series.clone(),
            inst.modality.clone(),
            inst.series_description.clone(),
            false,
            // Open a partial series so it is plain which instances it holds.
            !complete,
        );
        if complete {
            tree.mark_series_listed(study, series);
        }
        tree.seed_instance(
            study,
            series,
            inst.sop_instance_uid.clone(),
            inst.sop_class_uid.clone(),
            inst.instance_number.clone(),
        );
        let note = match reason {
            MemberReason::Seed => RowNote {
                text: "selected".to_owned(),
                hover: "You picked this instance.".to_owned(),
            },
            MemberReason::Referenced { by, via } => RowNote {
                text: format!("referenced by {} via {via}", short(by)),
                hover: format!("Referenced by {by}\nthrough {via}"),
            },
            MemberReason::SeriesCompletion { of } => RowNote {
                text: "completes series".to_owned(),
                hover: format!(
                    "Same series as the referenced image {}\n(Complete image series is on)",
                    short(of)
                ),
            },
        };
        tree.set_instance_note(study, series, &inst.sop_instance_uid, note);
    }

    let mut warnings = Vec::new();
    if !closure.missing.is_empty() {
        let n = closure.missing.len();
        let lines: Vec<String> = closure
            .missing
            .iter()
            .map(|e| format!("{} — {} from {}", e.to, e.via, short(&e.from)))
            .collect();
        warnings.push(RowNote {
            text: format!(
                "{n} reference{} not available locally",
                if n == 1 { "" } else { "s" }
            ),
            hover: lines.join("\n"),
        });
    }
    if !closure.other_patient.is_empty() {
        let n = closure.other_patient.len();
        let lines: Vec<String> = closure
            .other_patient
            .iter()
            .map(|i| {
                format!(
                    "{} {} (patient {})",
                    instance_label(i),
                    i.sop_instance_uid,
                    i.patient_id
                )
            })
            .collect();
        warnings.push(RowNote {
            text: format!(
                "{n} instance{} of another patient left out",
                if n == 1 { "" } else { "s" }
            ),
            hover: lines.join("\n"),
        });
    }
    if !warnings.is_empty() {
        tree.set_patient_note(RowNote {
            text: warnings
                .iter()
                .map(|w| w.text.as_str())
                .collect::<Vec<_>>()
                .join(" · "),
            hover: warnings
                .iter()
                .map(|w| w.hover.as_str())
                .collect::<Vec<_>>()
                .join("\n\n"),
        });
    }

    ReferenceTree {
        tree,
        warnings,
        instances: closure.members.len(),
        series: per_series.len(),
    }
}

/// "RTPLAN #1", or the modality alone when the instance has no number.
pub(super) fn instance_label(i: &IndexedInstance) -> String {
    let modality = if i.modality.is_empty() {
        "instance"
    } else {
        i.modality.as_str()
    };
    if i.instance_number.trim().is_empty() {
        modality.to_owned()
    } else {
        format!("{modality} #{}", i.instance_number.trim())
    }
}

/// Seed `studies` of `patient` and their `shown` series into `tree`, with
/// the checks given per series. Only `whole_studies` are marked complete; a
/// shown series is complete when its instance list is loaded.
fn seed_rows(
    tree: &mut ScopeTree,
    patient: &Patient,
    pi: usize,
    studies: &BTreeSet<usize>,
    shown: &BTreeMap<(usize, usize), Checks>,
    whole_studies: &BTreeSet<usize>,
    notes: impl Fn(&MarkKey) -> Option<RowNote>,
) {
    if let Some(n) = notes(&(pi, None, None, None)) {
        tree.set_patient_note(n);
    }
    for &si in studies {
        let Some(study) = patient.studies.get(si) else {
            continue;
        };
        let study_uid = &study.study_instance_uid;
        tree.seed_study(
            study_uid.clone(),
            study.study_date.clone(),
            study.study_description.clone(),
            false,
            true,
        );
        if whole_studies.contains(&si) {
            tree.mark_study_whole(study_uid);
        }
        if let Some(n) = notes(&(pi, Some(si), None, None)) {
            tree.set_study_note(study_uid, n);
        }

        for (&(_, ri), checks) in shown.range((si, 0)..=(si, usize::MAX)) {
            let Some(series) = study.series.get(ri) else {
                continue;
            };
            let series_uid = &series.series_instance_uid;
            tree.seed_series(
                study_uid,
                series_uid.clone(),
                series.modality.clone(),
                series.series_description.clone(),
                false,
                // Open a partial series so the checked ones among the rest show.
                matches!(checks, Checks::Only(_)),
            );
            if series.load_state == LoadState::Loaded {
                tree.mark_series_listed(study_uid, series_uid);
            }
            if let Some(n) = notes(&(pi, Some(si), Some(ri), None)) {
                tree.set_series_note(study_uid, series_uid, n);
            }
            for inst in &series.instances {
                tree.seed_instance(
                    study_uid,
                    series_uid,
                    inst.sop_instance_uid.clone(),
                    inst.sop_class_uid.clone(),
                    inst.instance_number.clone(),
                );
            }
            if let Checks::Only(hits) = checks {
                tree.set_series_checked(series_uid, false);
                for &ii in hits {
                    if let Some(inst) = series.instances.get(ii) {
                        tree.set_instance_checked(
                            study_uid,
                            series_uid,
                            &inst.sop_instance_uid,
                            true,
                        );
                    }
                }
            }
            for (ii, inst) in series.instances.iter().enumerate() {
                if let Some(n) = notes(&(pi, Some(si), Some(ri), Some(ii))) {
                    tree.set_instance_note(study_uid, series_uid, &inst.sop_instance_uid, n);
                }
            }
        }
    }
}

/// `Name = value`, the value shortened; the hover has the tag and all of it.
fn note(reason: &MatchReason) -> RowNote {
    let mut chars = reason.value.chars();
    let short: String = chars.by_ref().take(NOTE_VALUE_MAX_CHARS).collect();
    let short = if chars.next().is_some() {
        format!("{short}…")
    } else {
        short
    };
    RowNote {
        text: format!("{} = {short}", reason.name),
        hover: format!("{} {}\n{}", reason.tag, reason.name, reason.value),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::trans_move::{SeriesInstances, StudySeries, TransMoveSpec};
    use crate::backend::{Instance, Series, Study};

    fn instance(uid: &str) -> Instance {
        Instance {
            sop_instance_uid: uid.into(),
            sop_class_uid: "1.2.840.10008.5.1.4.1.1.2".into(),
            instance_number: uid.rsplit('.').next().unwrap().into(),
            attributes: Vec::new(),
        }
    }

    fn series(uid: &str, n: usize) -> Series {
        Series {
            series_instance_uid: uid.into(),
            series_number: String::new(),
            modality: "CT".into(),
            series_description: String::new(),
            series_date: String::new(),
            series_time: String::new(),
            instances: (1..=n).map(|k| instance(&format!("{uid}.{k}"))).collect(),
            attributes: Vec::new(),
            number_of_series_related_instances: Some(n),
            load_state: LoadState::Loaded,
        }
    }

    /// One patient, one loaded study with series A (4 instances), B (2) and
    /// C (3).
    fn patients() -> Vec<Patient> {
        vec![Patient {
            patient_id: "P1".into(),
            patient_name: "Doe^J".into(),
            birth_date: String::new(),
            sex: String::new(),
            studies: vec![Study {
                study_instance_uid: "ST".into(),
                study_date: String::new(),
                study_description: String::new(),
                accession_number: String::new(),
                series: vec![series("A", 4), series("B", 2), series("C", 3)],
                attributes: Vec::new(),
                load_state: LoadState::Loaded,
            }],
            attributes: Vec::new(),
        }]
    }

    fn reason() -> MatchReason {
        MatchReason {
            tag: "(300A,0002)".into(),
            name: "RT Plan Label".into(),
            value: "Boost".into(),
        }
    }

    /// Marks as `finalize_search` leaves them: every ancestor of a hit is
    /// marked, and the nodes that matched themselves have a reason.
    fn marks(series_hits: &[usize], instance_hits: &[(usize, usize)]) -> SearchMarks {
        let mut m = SearchMarks {
            active: true,
            needle: "boost".into(),
            ..Default::default()
        };
        m.patients.insert(0);
        m.studies.insert((0, 0));
        for &ri in series_hits {
            m.series.insert((0, 0, ri));
            m.reasons.insert((0, Some(0), Some(ri), None), reason());
        }
        for &(ri, ii) in instance_hits {
            m.series.insert((0, 0, ri));
            m.instances.insert((0, 0, ri, ii));
            m.reasons.insert((0, Some(0), Some(ri), Some(ii)), reason());
        }
        m
    }

    fn spec(tree: &ScopeTree) -> TransMoveSpec {
        tree.to_trans_move_spec(String::new())
    }

    #[test]
    fn instance_hits_show_the_whole_series_with_only_the_hits_checked() {
        let tree = results_tree(
            &patients(),
            0,
            SearchScope::default(),
            &marks(&[], &[(0, 1), (0, 3)]),
            "test",
        );
        // All four instances of A are in the tree, two of them checked.
        assert_eq!(tree.retrieval_counts().0, 4);
        assert_eq!(tree.selection_counts().0, 2);
        let spec = spec(&tree);
        let StudySeries::Only(series) = &spec.studies[0].series else {
            panic!("a results tree with one series is not the whole study");
        };
        assert_eq!(series.len(), 1);
        let SeriesInstances::Only(list) = &series[0].instances else {
            panic!("A is partial");
        };
        let uids: Vec<&str> = list.iter().map(|i| i.sop_uid.as_str()).collect();
        assert_eq!(uids, ["A.2", "A.4"]);
    }

    #[test]
    fn a_series_hit_is_fully_checked_and_untouched_series_are_absent() {
        let tree = results_tree(
            &patients(),
            0,
            SearchScope::default(),
            &marks(&[1], &[(2, 0)]),
            "test",
        );
        // B (2, all checked) and C (3, one checked); A is not in the tree.
        assert_eq!(tree.retrieval_counts().0, 5);
        let spec = spec(&tree);
        let StudySeries::Only(series) = &spec.studies[0].series else {
            panic!("A is missing, so this is not the whole study");
        };
        let uids: Vec<&str> = series.iter().map(|s| s.series_uid.as_str()).collect();
        assert_eq!(uids, ["B", "C"]);
        assert!(matches!(series[0].instances, SeriesInstances::All { .. }));
        assert!(matches!(&series[1].instances, SeriesInstances::Only(l) if l.len() == 1));
    }

    /// A series hit that also has instance hits: the instances are the most
    /// specific hits, so only they are checked.
    #[test]
    fn instance_hits_win_over_their_series_hit() {
        let tree = results_tree(
            &patients(),
            0,
            SearchScope::default(),
            &marks(&[0], &[(0, 0)]),
            "test",
        );
        assert_eq!(tree.selection_counts().0, 1);
    }

    #[test]
    fn a_study_hit_is_the_whole_study() {
        let mut m = marks(&[], &[]);
        m.reasons.insert((0, Some(0), None, None), reason());
        let tree = results_tree(&patients(), 0, SearchScope::default(), &m, "test");
        assert_eq!(tree.selection_counts().0, 9);
        assert!(matches!(
            spec(&tree).studies[0].series,
            StudySeries::All { .. }
        ));
    }

    /// A study hit in a search scoped to one series covers only that series,
    /// and is never sent as the whole study.
    #[test]
    fn a_study_hit_stays_inside_a_series_scope() {
        let mut m = marks(&[], &[]);
        m.reasons.insert((0, Some(0), None, None), reason());
        let scope = SearchScope {
            si: Some(0),
            ri: Some(2),
            ii: None,
        };
        let tree = results_tree(&patients(), 0, scope, &m, "test");
        let spec = spec(&tree);
        let StudySeries::Only(series) = &spec.studies[0].series else {
            panic!("one series of the study is not the whole study");
        };
        assert_eq!(series.len(), 1);
        assert_eq!(series[0].series_uid, "C");
        assert!(matches!(series[0].instances, SeriesInstances::All { .. }));
    }

    /// A series whose instance list never loaded is shown but not complete,
    /// so it is not sent as the whole series.
    #[test]
    fn an_unloaded_series_is_not_whole() {
        let mut patients = patients();
        patients[0].studies[0].series[1].load_state = LoadState::NotLoaded;
        let tree = results_tree(
            &patients,
            0,
            SearchScope::default(),
            &marks(&[1], &[]),
            "test",
        );
        let spec = spec(&tree);
        let StudySeries::Only(series) = &spec.studies[0].series else {
            panic!("expected a series list");
        };
        assert!(matches!(series[0].instances, SeriesInstances::Only(_)));
    }

    /// The tree holds UIDs, not positions: changing the model afterwards
    /// leaves it as it was.
    #[test]
    fn the_snapshot_outlives_the_model() {
        let mut patients = patients();
        let tree = results_tree(
            &patients,
            0,
            SearchScope::default(),
            &marks(&[1], &[]),
            "test",
        );
        patients[0].studies.clear();
        let spec = spec(&tree);
        assert_eq!(spec.studies[0].study_uid, "ST");
        let StudySeries::Only(series) = &spec.studies[0].series else {
            panic!("expected a series list");
        };
        assert_eq!(series[0].series_uid, "B");
    }

    /// Picks show their series whole with only the picks checked; series
    /// without a pick are absent, and the study is never sent whole.
    #[test]
    fn picked_tree_checks_exactly_the_picks() {
        let tree = picked_tree(&patients(), 0, &[(0, 0, 0), (0, 0, 2), (0, 2, 1)], "test");
        assert_eq!(tree.retrieval_counts().0, 7);
        assert_eq!(tree.selection_counts().0, 3);
        let spec = spec(&tree);
        let StudySeries::Only(series) = &spec.studies[0].series else {
            panic!("picks are never the whole study");
        };
        let uids: Vec<&str> = series.iter().map(|s| s.series_uid.as_str()).collect();
        assert_eq!(uids, ["A", "C"]);
        let SeriesInstances::Only(list) = &series[0].instances else {
            panic!("A is partial");
        };
        let sops: Vec<&str> = list.iter().map(|i| i.sop_uid.as_str()).collect();
        assert_eq!(sops, ["A.1", "A.3"]);
    }

    /// Every instance of a series picked is still that series, sent whole.
    #[test]
    fn picking_a_whole_series_sends_it_whole() {
        let tree = picked_tree(&patients(), 0, &[(0, 1, 0), (0, 1, 1)], "test");
        let StudySeries::Only(series) = &spec(&tree).studies[0].series else {
            panic!("expected a series list");
        };
        assert!(matches!(series[0].instances, SeriesInstances::All { .. }));
    }

    fn indexed(sop: &str, series: &str, modality: &str, n: &str) -> IndexedInstance {
        IndexedInstance {
            patient_id: "P1".into(),
            patient_name: "Doe^J".into(),
            study_instance_uid: "ST".into(),
            series_instance_uid: series.into(),
            modality: modality.into(),
            sop_instance_uid: sop.into(),
            instance_number: n.into(),
            ..Default::default()
        }
    }

    /// dose (1 of a 2-dose series) → plan → struct → the whole 2-slice CT,
    /// and one plan reference that is not local.
    fn rt_closure() -> ResolvedClosure {
        use crate::backend::reference_closure::ClosureEdge;
        let referenced = |by: &str| MemberReason::Referenced {
            by: by.into(),
            via: "ReferencedRTPlanSequence".into(),
        };
        ResolvedClosure {
            members: vec![
                (indexed("dose", "D", "RTDOSE", "1"), MemberReason::Seed),
                (indexed("plan", "P", "RTPLAN", "1"), referenced("dose")),
                (indexed("struct", "S", "RTSTRUCT", "1"), referenced("plan")),
                (indexed("ct1", "CT", "CT", "1"), referenced("struct")),
                (
                    indexed("ct2", "CT", "CT", "2"),
                    MemberReason::SeriesCompletion { of: "ct1".into() },
                ),
            ],
            missing: vec![ClosureEdge {
                from: "dose".into(),
                to: "ghost".into(),
                via: "ReferencedRTPlanSequence".into(),
                available: false,
            }],
            other_patient: Vec::new(),
            series_sizes: [("D", 2), ("P", 1), ("S", 1), ("CT", 2)]
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v))
                .collect(),
        }
    }

    #[test]
    fn reference_tree_checks_every_member_and_sends_complete_series_whole() {
        let rt = reference_tree(&rt_closure(), ("", ""), "test");
        assert_eq!(rt.instances, 5);
        assert_eq!(rt.series, 4);
        assert_eq!(rt.tree.selection_counts().0, 5);
        assert_eq!(rt.tree.patient_id(), "P1");

        let spec = spec(&rt.tree);
        let StudySeries::Only(series) = &spec.studies[0].series else {
            panic!("a closure is never the whole study");
        };
        let find = |uid: &str| series.iter().find(|s| s.series_uid == uid).unwrap();
        assert!(matches!(find("CT").instances, SeriesInstances::All { .. }));
        assert!(matches!(find("P").instances, SeriesInstances::All { .. }));
        let SeriesInstances::Only(doses) = &find("D").instances else {
            panic!("one dose of two is a partial series");
        };
        let sops: Vec<&str> = doses.iter().map(|i| i.sop_uid.as_str()).collect();
        assert_eq!(sops, ["dose"]);
    }

    #[test]
    fn reference_tree_reports_missing_references() {
        let rt = reference_tree(&rt_closure(), ("", ""), "test");
        assert_eq!(rt.warnings.len(), 1);
        assert_eq!(rt.warnings[0].text, "1 reference not available locally");
        assert!(rt.warnings[0].hover.contains("ghost"));
        assert!(rt.warnings[0].hover.contains("RTDOSE #1"));
    }

    #[test]
    fn notes_shorten_long_values() {
        let n = note(&MatchReason {
            tag: "(0008,103E)".into(),
            name: "Series Description".into(),
            value: "x".repeat(50),
        });
        assert_eq!(n.text, format!("Series Description = {}…", "x".repeat(40)));
        assert!(n.hover.ends_with(&"x".repeat(50)));
    }
}
