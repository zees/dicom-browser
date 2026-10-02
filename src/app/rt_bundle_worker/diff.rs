//! What the live query says versus what the cache already knows (plan-37).

use std::collections::{HashMap, HashSet};

use crate::rt_bundle_cache::CachedRtScope;

/// In-memory index of every RT instance the live query listed.
/// Key: SOP Instance UID → (study_uid, series_uid, sop_class_uid, modality)
pub(super) type RtInstanceLookup = HashMap<String, (String, String, String, String)>;

/// How this run's working set is partitioned.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct ScopeDiff {
    /// Cached SOP UIDs to use as-is: confirmed by the live query, or held over
    /// because the query that would have confirmed them failed.
    pub usable: HashSet<String>,
    /// Live SOP UIDs the cache has never scanned — these must be retrieved.
    /// Sorted, so a cold scan is deterministic.
    pub fetch: Vec<String>,
    /// Cached SOP UIDs the live query did not list. Excluded from this run's
    /// bundles, but **not** deleted: absence from one query is not proof an
    /// object is gone, so they age out through `RtBundleCache::prune` instead.
    /// Sorted.
    pub unseen: Vec<String>,
}

/// Partition the scope into "reuse", "retrieve" and "not confirmed this time".
///
/// `queried_series` holds the series UIDs whose instance query actually
/// succeeded. A series missing from it was never really checked — a transient
/// C-FIND failure — so its cached instances are held over rather than treated
/// as gone; otherwise one flaky query would make bundles flicker away and back.
///
/// A cached *failure* counts as knowledge: the retrieval that failed was as
/// expensive as one that succeeded, so it is not retried until the user
/// rescans.
pub(super) fn diff_scope(
    live: &RtInstanceLookup,
    cached: &CachedRtScope,
    queried_series: &HashSet<String>,
) -> ScopeDiff {
    let mut diff = ScopeDiff::default();

    for sop_uid in live.keys() {
        if cached.knows(sop_uid) {
            diff.usable.insert(sop_uid.clone());
        } else {
            diff.fetch.push(sop_uid.clone());
        }
    }

    for sop_uid in cached.all_uids() {
        if live.contains_key(&sop_uid) {
            continue;
        }
        match cached.series_of(&sop_uid) {
            // The series this row belongs to was queried successfully and did
            // not list it: genuinely absent, as far as this session can tell.
            Some(series) if queried_series.contains(series) => diff.unseen.push(sop_uid),
            // Never checked — hold it over.
            _ => {
                diff.usable.insert(sop_uid);
            }
        }
    }

    diff.fetch.sort();
    diff.unseen.sort();
    diff
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{RtPlanInfo, RtStructInfo};
    use crate::rt_bundle_cache::FailedScan;

    fn live_entry(lookup: &mut RtInstanceLookup, sop: &str, series: &str, modality: &str) {
        lookup.insert(
            sop.to_owned(),
            (
                "ST1".to_owned(),
                series.to_owned(),
                "1.2.840.10008.5.1.4.1.1.481.5".to_owned(),
                modality.to_owned(),
            ),
        );
    }

    fn cached_plan(scope: &mut CachedRtScope, sop: &str, series: &str) {
        scope.plans.insert(
            sop.to_owned(),
            RtPlanInfo {
                sop_uid: sop.to_owned(),
                study_uid: "ST1".to_owned(),
                series_uid: series.to_owned(),
                sop_class_uid: String::new(),
                plan_label: String::new(),
                plan_name: String::new(),
                num_beams: 0,
                referenced_rtstruct_uid: None,
                plan_date: String::new(),
                plan_time: String::new(),
                referenced_images: Default::default(),
            },
        );
    }

    fn cached_struct(scope: &mut CachedRtScope, sop: &str, series: &str) {
        scope.structs.insert(
            sop.to_owned(),
            RtStructInfo {
                sop_uid: sop.to_owned(),
                study_uid: "ST1".to_owned(),
                series_uid: series.to_owned(),
                sop_class_uid: String::new(),
                ss_label: String::new(),
                num_rois: 0,
                ss_date: String::new(),
                ss_time: String::new(),
                referenced_images: Default::default(),
            },
        );
    }

    fn queried(series: &[&str]) -> HashSet<String> {
        series.iter().map(|s| (*s).to_owned()).collect()
    }

    /// The steady state: everything live is cached, so nothing is retrieved.
    #[test]
    fn fully_cached_scope_fetches_nothing() {
        let mut live = RtInstanceLookup::new();
        live_entry(&mut live, "P1", "SE1", "RTPLAN");
        let mut cached = CachedRtScope::default();
        cached_plan(&mut cached, "P1", "SE1");

        let diff = diff_scope(&live, &cached, &queried(&["SE1"]));
        assert!(diff.fetch.is_empty());
        assert!(diff.unseen.is_empty());
        assert_eq!(diff.usable, HashSet::from(["P1".to_owned()]));
    }

    /// A new instance is fetched; the known one beside it is not.
    #[test]
    fn only_new_instances_are_fetched() {
        let mut live = RtInstanceLookup::new();
        live_entry(&mut live, "P1", "SE1", "RTPLAN");
        live_entry(&mut live, "P2", "SE1", "RTPLAN");
        let mut cached = CachedRtScope::default();
        cached_plan(&mut cached, "P1", "SE1");

        let diff = diff_scope(&live, &cached, &queried(&["SE1"]));
        assert_eq!(diff.fetch, vec!["P2".to_owned()]);
        assert!(diff.usable.contains("P1"));
    }

    /// A retrieval that failed last time is knowledge, not a gap: it is not
    /// retried, because failing costs as much as succeeding.
    #[test]
    fn cached_failure_is_not_retried() {
        let mut live = RtInstanceLookup::new();
        live_entry(&mut live, "D1", "SE3", "RTDOSE");
        let mut cached = CachedRtScope::default();
        cached.failed.insert(
            "D1".to_owned(),
            FailedScan {
                series_uid: "SE3".to_owned(),
                message: "association rejected".to_owned(),
            },
        );

        let diff = diff_scope(&live, &cached, &queried(&["SE3"]));
        assert!(diff.fetch.is_empty());
        assert!(diff.usable.contains("D1"));
    }

    /// An instance the archive no longer lists drops out of this run — and out
    /// of this run only. `unseen` never drives a delete.
    #[test]
    fn deleted_instance_is_unseen() {
        let live = RtInstanceLookup::new();
        let mut cached = CachedRtScope::default();
        cached_plan(&mut cached, "P1", "SE1");

        let diff = diff_scope(&live, &cached, &queried(&["SE1"]));
        assert_eq!(diff.unseen, vec!["P1".to_owned()]);
        assert!(diff.usable.is_empty());
    }

    /// The guard that matters: when the instance query for a series fails, its
    /// cached rows are held over rather than reported gone. Without this, one
    /// transient C-FIND failure empties the panel.
    #[test]
    fn failed_series_query_holds_its_rows_over() {
        let live = RtInstanceLookup::new();
        let mut cached = CachedRtScope::default();
        cached_plan(&mut cached, "P1", "SE1");
        cached_struct(&mut cached, "SS1", "SE2");

        // SE1's query succeeded and listed nothing; SE2's never completed.
        let diff = diff_scope(&live, &cached, &queried(&["SE1"]));
        assert_eq!(diff.unseen, vec!["P1".to_owned()]);
        assert_eq!(diff.usable, HashSet::from(["SS1".to_owned()]));
    }

    /// Fetch and unseen lists are sorted, so two runs over the same archive
    /// produce the same work in the same order.
    #[test]
    fn output_lists_are_sorted() {
        let mut live = RtInstanceLookup::new();
        for uid in ["P3", "P1", "P2"] {
            live_entry(&mut live, uid, "SE1", "RTPLAN");
        }
        let mut cached = CachedRtScope::default();
        for uid in ["Z9", "A1"] {
            cached_plan(&mut cached, uid, "SE1");
        }

        let diff = diff_scope(&live, &cached, &queried(&["SE1"]));
        assert_eq!(diff.fetch, vec!["P1", "P2", "P3"]);
        assert_eq!(diff.unseen, vec!["A1", "Z9"]);
    }
}
