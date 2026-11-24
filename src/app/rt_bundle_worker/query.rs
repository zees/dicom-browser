//! Resolving new RT instances from an instance-level query instead of a
//! retrieve (plan-57).
//!
//! Phase A's plain instance query says *which* RT objects are new. For an
//! archive that returns sequence attributes at IMAGE level, one more query per
//! changed series — the same query with [`query_keys`] added — answers *how they
//! link up* as well, and the retrieves of Phases 1 and 2 are not needed for
//! them. The same builders run on the answer as on a retrieved header
//! (`extract`), so the cached infos are the same values either way.
//!
//! Two guards stand between an answer and the cache, because a wrong answer is
//! silent and persists — a structure set's image list drives the viewer's
//! image load:
//!
//! - **per instance**, [`query_answer_complete`]: every key asked for came back
//!   (empty is fine), and every returned sequence item carries its nested keys;
//! - **per archive and kind**, once: the first answer is compared against a
//!   real header read of the same object ([`QueryVerdict`]). A sequence cut to
//!   its first item looks complete; only the comparison sees it.
//!
//! Everything else — an archive that cannot ask, refuses, answers only partly
//! or failed verification — goes down the retrieve path, decided per instance.

use std::collections::{BTreeMap, HashSet};

use dicom_object::InMemDicomObject;
use log::{debug, info, warn};

use crate::backend::{DicomBackend, InstanceRef, is_rtdose, is_rtplan, is_rtstruct};
use crate::model::{RtDoseInfo, RtPlanInfo, RtStructInfo};
use crate::rt_bundle_cache::{QueryVerdict, RtBundleCache, RtKind};

use super::WorkingSet;
use super::diff::RtInstanceLookup;
use super::extract::{
    self, TAG_STOP_RTDOSE, TAG_STOP_RTDOSE_HEADER, TAG_STOP_RTPLAN, TAG_STOP_RTSTRUCT,
    TAG_STOP_RTSTRUCT_HEADER, query_answer_complete, query_keys,
};

/// What the query step did, for the run summary.
#[derive(Debug, Default)]
pub(super) struct QueryOutcome {
    /// New SOP UIDs resolved without a retrieve. Their infos are in the
    /// working set and the cache; Phases 1 and 2 skip them.
    pub resolved: HashSet<String>,
    /// Answers that came back but lacked a key or a nested leaf.
    pub incomplete: usize,
    /// The backend cannot ask at all (filesystem, FHIR, or the connection's
    /// `rt_metadata_query = "off"`).
    pub unavailable: bool,
    /// The verdict per kind as the run left it, in [`RtKind::ALL`] order.
    pub verdicts: [Option<QueryVerdict>; 3],
}

impl QueryOutcome {
    /// `plan=verified struct=unchecked dose=unsupported`, for the log.
    pub(super) fn verdict_summary(&self) -> String {
        RtKind::ALL
            .iter()
            .zip(self.verdicts)
            .map(|(kind, v)| {
                let v = match v {
                    Some(QueryVerdict::Verified) => "verified",
                    Some(QueryVerdict::Unsupported) => "unsupported",
                    None => "unchecked",
                };
                format!("{}={v}", kind.name())
            })
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// One built info of any kind, so the three kinds share one code path.
#[derive(Debug, Clone, PartialEq)]
enum Info {
    Plan(RtPlanInfo),
    Struct(RtStructInfo),
    Dose(RtDoseInfo),
}

impl Info {
    fn build(kind: RtKind, item: &InstanceRef, obj: &InMemDicomObject) -> Self {
        match kind {
            RtKind::Plan => Info::Plan(extract::plan_info(item, obj)),
            RtKind::Struct => Info::Struct(extract::rtstruct_info(item, obj)),
            RtKind::Dose => Info::Dose(extract::dose_info(item, obj)),
            RtKind::Kos => unreachable!("Key Object Selections are never resolved by query"),
        }
    }

    /// How much of the answer sits in sequences — the verification sample is
    /// the instance with the most, since truncation shows where items are
    /// many (the structure set with the most contour images).
    fn weight(&self) -> usize {
        match self {
            Info::Plan(p) => p.num_tx_beams.unwrap_or(0),
            Info::Struct(s) => s.referenced_images.len() + s.num_rois,
            Info::Dose(d) => {
                usize::from(d.referenced_plan_uid.is_some())
                    + usize::from(d.referenced_rtstruct_uid.is_some())
                    + usize::from(d.referenced_beam_number.is_some())
            }
        }
    }

    /// The fields on which two infos of the same object disagree.
    fn differing_fields(&self, other: &Info) -> Vec<&'static str> {
        macro_rules! diff {
            ($a:expr, $b:expr; $($f:ident),*) => {{
                let mut v = Vec::new();
                $(if $a.$f != $b.$f { v.push(stringify!($f)); })*
                v
            }};
        }
        match (self, other) {
            (Info::Plan(a), Info::Plan(b)) => diff!(a, b; plan_label, plan_name, plan_date,
                plan_time, num_tx_beams, referenced_rtstruct_uid),
            (Info::Struct(a), Info::Struct(b)) => diff!(a, b; ss_label, ss_date, ss_time,
                num_rois, referenced_images),
            (Info::Dose(a), Info::Dose(b)) => diff!(a, b; dose_comment, dose_type,
                dose_summation_type, referenced_plan_uid, referenced_rtstruct_uid,
                referenced_beam_number, frame_of_reference_uid, extent_mm),
            _ => vec!["kind"],
        }
    }
}

fn kind_of(modality: &str) -> Option<RtKind> {
    if is_rtplan(modality) {
        Some(RtKind::Plan)
    } else if is_rtstruct(modality) {
        Some(RtKind::Struct)
    } else if is_rtdose(modality) {
        Some(RtKind::Dose)
    } else {
        None
    }
}

fn kind_index(kind: RtKind) -> usize {
    match kind {
        RtKind::Plan => 0,
        RtKind::Struct => 1,
        RtKind::Dose => 2,
        RtKind::Kos => unreachable!("Key Object Selections are never resolved by query"),
    }
}

/// The stop tag the verification read uses: the one the retrieve path would
/// use, so the two infos are built from the same attributes.
fn header_stop_tag(kind: RtKind, header_only: bool) -> dicom_core::Tag {
    match (kind, header_only) {
        (RtKind::Plan, _) => TAG_STOP_RTPLAN,
        (RtKind::Struct, true) => TAG_STOP_RTSTRUCT_HEADER,
        (RtKind::Struct, false) => TAG_STOP_RTSTRUCT,
        (RtKind::Dose, true) => TAG_STOP_RTDOSE_HEADER,
        (RtKind::Dose, false) => TAG_STOP_RTDOSE,
        (RtKind::Kos, _) => unreachable!("Key Object Selections are never resolved by query"),
    }
}

/// Resolve what can be resolved of `fetch` by query, filing the infos into
/// `work` and the cache. See the module docs.
pub(super) fn resolve_by_query(
    backend: &dyn DicomBackend,
    cache: &RtBundleCache,
    archive_key: &str,
    live: &RtInstanceLookup,
    fetch: &[String],
    header_only: bool,
    work: &mut WorkingSet,
) -> QueryOutcome {
    let mut out = QueryOutcome {
        verdicts: RtKind::ALL.map(|k| cache.query_verdict(archive_key, k)),
        ..QueryOutcome::default()
    };
    if fetch.is_empty() {
        return out;
    }

    // Only series holding something new are asked again: a fully cached
    // series costs nothing, which matters on an archive that reads large
    // elements from the file on every query. Stable order, plans first.
    let mut series: BTreeMap<(usize, &str, &str), (RtKind, &str)> = BTreeMap::new();
    for sop in fetch {
        let Some((study, series_uid, _, modality)) = live.get(sop) else {
            continue;
        };
        let Some(kind) = kind_of(modality) else {
            continue;
        };
        if out.verdicts[kind_index(kind)] == Some(QueryVerdict::Unsupported) {
            continue;
        }
        series.insert(
            (kind_index(kind), study, series_uid),
            (kind, modality.as_str()),
        );
    }

    let wanted: HashSet<&str> = fetch.iter().map(String::as_str).collect();
    let mut answers: [BTreeMap<String, InMemDicomObject>; 3] = Default::default();
    let mut answered = [0usize; 3];
    let mut refused = [0usize; 3];
    for ((k, study, series_uid), (kind, modality)) in &series {
        match backend.query_instances_with_keys(study, series_uid, modality, &query_keys(*kind)) {
            Ok(None) => {
                debug!("[rt_bundle_worker] backend cannot answer RT metadata by query");
                out.unavailable = true;
                return out;
            }
            // About this series only — a scope rule, a key it cannot answer
            // for this SOP class — so the next series is still asked.
            Err(e) => {
                warn!(
                    "[rt_bundle_worker] enriched {} query refused for series {series_uid}: {e}",
                    kind.name()
                );
                refused[*k] += 1;
            }
            Ok(Some(list)) => {
                answered[*k] += 1;
                for (inst, obj) in list {
                    if wanted.contains(inst.sop_instance_uid.as_str()) {
                        answers[*k].insert(inst.sop_instance_uid, obj);
                    }
                }
            }
        }
    }

    for kind in RtKind::ALL {
        let k = kind_index(kind);
        // Refused everywhere this run: not asked again until a re-check. One
        // refusal among answers says nothing about the archive as a whole.
        if answered[k] == 0 && refused[k] > 0 {
            info!(
                "[rt_bundle_worker] every enriched {} query was refused; marking unsupported",
                kind.name()
            );
            cache.set_query_verdict(archive_key, kind, QueryVerdict::Unsupported);
            out.verdicts[k] = Some(QueryVerdict::Unsupported);
            continue;
        }

        let mut complete: Vec<Info> = Vec::new();
        for (sop, obj) in &answers[k] {
            if !query_answer_complete(kind, obj) {
                out.incomplete += 1;
                continue;
            }
            let Some((study, series_uid, class, _)) = live.get(sop) else {
                continue;
            };
            let item = InstanceRef::new(study, series_uid, sop, class);
            complete.push(Info::build(kind, &item, obj));
        }
        if complete.is_empty() {
            continue;
        }

        let accepted = match out.verdicts[k] {
            Some(QueryVerdict::Verified) => complete,
            Some(QueryVerdict::Unsupported) => Vec::new(),
            None => {
                let (verdict, accepted) = verify(backend, live, kind, header_only, &complete);
                if let Some(v) = verdict {
                    cache.set_query_verdict(archive_key, kind, v);
                    out.verdicts[k] = Some(v);
                }
                accepted
            }
        };
        file(work, cache, archive_key, &accepted);
        out.resolved
            .extend(accepted.iter().map(|i| sop_of(i).to_owned()));
    }
    out
}

/// Compare one answer against a header read of the same object. Returns the
/// verdict (`None` when the read failed: nothing is concluded) and the infos
/// that may be filed — all of them on a match, otherwise only the sample's
/// header info, which is a real read.
fn verify(
    backend: &dyn DicomBackend,
    live: &RtInstanceLookup,
    kind: RtKind,
    header_only: bool,
    complete: &[Info],
) -> (Option<QueryVerdict>, Vec<Info>) {
    // The most sequence items; ties go to the first in SOP UID order.
    let sample = complete
        .iter()
        .enumerate()
        .max_by_key(|(i, info)| (info.weight(), std::cmp::Reverse(*i)))
        .map(|(_, info)| info)
        .expect("complete is not empty");
    let sop = sop_of(sample);
    let Some((study, series_uid, class, _)) = live.get(sop) else {
        return (None, Vec::new());
    };
    let item = InstanceRef::new(study, series_uid, sop, class);
    let mut read = None;
    let batch = backend.get_instance_objects(
        std::slice::from_ref(&item),
        Some(header_stop_tag(kind, header_only)),
        &mut |o| read = Some(o.object),
    );
    let header = match (read, batch) {
        (Some(Ok(obj)), _) => Info::build(kind, &item, &obj),
        (Some(Err(e)), _) | (None, Err(e)) => {
            warn!(
                "[rt_bundle_worker] verification read of {} {sop} failed: {e}; \
                 retrieving this kind instead",
                kind.name()
            );
            return (None, Vec::new());
        }
        (None, Ok(())) => return (None, Vec::new()),
    };

    let differing = sample.differing_fields(&header);
    if differing.is_empty() {
        info!(
            "[rt_bundle_worker] {} query answers verified against a header read of {sop}",
            kind.name()
        );
        (Some(QueryVerdict::Verified), complete.to_vec())
    } else {
        warn!(
            "[rt_bundle_worker] {} query answer for {sop} differs from its header in {}; \
             marking unsupported, retrieving this kind instead",
            kind.name(),
            differing.join(", ")
        );
        (Some(QueryVerdict::Unsupported), vec![header])
    }
}

fn sop_of(info: &Info) -> &str {
    match info {
        Info::Plan(p) => &p.sop_uid,
        Info::Struct(s) => &s.sop_uid,
        Info::Dose(d) => &d.sop_uid,
    }
}

/// Into the working set and the cache, one transaction per kind.
fn file(work: &mut WorkingSet, cache: &RtBundleCache, archive_key: &str, infos: &[Info]) {
    let (mut plans, mut structs, mut doses) = (Vec::new(), Vec::new(), Vec::new());
    for info in infos {
        match info.clone() {
            Info::Plan(p) => {
                work.plans.insert(p.sop_uid.clone(), p.clone());
                plans.push(p);
            }
            Info::Struct(s) => {
                work.structs.insert(s.sop_uid.clone(), s.clone());
                structs.push(s);
            }
            Info::Dose(d) => {
                work.doses.insert(d.sop_uid.clone(), d.clone());
                doses.push(d);
            }
        }
    }
    cache.put_plans(archive_key, &plans);
    cache.put_structs(archive_key, &structs);
    cache.put_doses(archive_key, &doses);
}

#[cfg(test)]
mod tests {
    use dicom_dictionary_std::tags;
    use std::path::PathBuf;
    use std::sync::Mutex;

    use dicom_object::{DefaultDicomObject, FileMetaTableBuilder};

    use super::super::extract::tests::{answer_through, full_dose, full_plan, full_struct};
    use super::*;
    use crate::backend::{BackendError, Instance, Patient, RetrieveOutcome, Series, StudyQuery};

    const STRUCT_CLASS: &str = "1.2.840.10008.5.1.4.1.1.481.3";

    /// How the fake archive answers the enriched query.
    #[derive(Clone, Copy, PartialEq)]
    enum Answers {
        /// Every key, every item (dicom-gateway).
        Perfect,
        /// Structure sets' contour image lists cut to their first item.
        TruncatedImages,
        /// Every enriched query refused.
        Refused,
        /// The backend cannot ask.
        CannotAsk,
    }

    struct Fake {
        answers: Answers,
        /// SOP UID → (series, the archive's object).
        objects: BTreeMap<String, (String, InMemDicomObject)>,
        reads: Mutex<Vec<String>>,
        queries: Mutex<usize>,
    }

    impl Fake {
        fn new(answers: Answers) -> Self {
            let mut objects = BTreeMap::new();
            for (sop, images) in [("SS1", 4), ("SS2", 6)] {
                objects.insert(sop.to_owned(), ("SE.SS".to_owned(), full_struct(images)));
            }
            Self {
                answers,
                objects,
                reads: Mutex::new(Vec::new()),
                queries: Mutex::new(0),
            }
        }

        fn reads(&self) -> Vec<String> {
            self.reads.lock().unwrap().clone()
        }
    }

    impl DicomBackend for Fake {
        fn name(&self) -> &str {
            "fake"
        }
        fn query_studies(&self, _: &StudyQuery) -> Result<Vec<Patient>, BackendError> {
            Ok(Vec::new())
        }
        fn query_series(&self, _: &str) -> Result<Vec<Series>, BackendError> {
            Ok(Vec::new())
        }
        fn query_instances(
            &self,
            _: &str,
            _: &str,
            _: &str,
        ) -> Result<Vec<Instance>, BackendError> {
            Ok(Vec::new())
        }
        fn query_instances_with_keys(
            &self,
            _: &str,
            series: &str,
            _: &str,
            keys: &InMemDicomObject,
        ) -> Result<Option<Vec<(Instance, InMemDicomObject)>>, BackendError> {
            *self.queries.lock().unwrap() += 1;
            match self.answers {
                Answers::CannotAsk => return Ok(None),
                Answers::Refused => {
                    return Err(BackendError("C-FIND failed: status 0xC000".to_owned()));
                }
                _ => {}
            }
            Ok(Some(
                self.objects
                    .iter()
                    .filter(|(_, (se, _))| se == series)
                    .map(|(sop, (_, obj))| {
                        let answer = if self.answers == Answers::TruncatedImages {
                            // The archive's own ROI items, but one image.
                            let mut a = answer_through(keys, &full_struct(1));
                            a.put(
                                obj.element(tags::STRUCTURE_SET_ROI_SEQUENCE)
                                    .unwrap()
                                    .clone(),
                            );
                            a
                        } else {
                            answer_through(keys, obj)
                        };
                        let inst = Instance {
                            sop_instance_uid: sop.clone(),
                            sop_class_uid: STRUCT_CLASS.to_owned(),
                            instance_number: String::new(),
                            attributes: Vec::new(),
                        };
                        (inst, answer)
                    })
                    .collect(),
            ))
        }
        fn get_instance_objects(
            &self,
            items: &[InstanceRef],
            _: Option<dicom_core::Tag>,
            on_instance: &mut dyn FnMut(RetrieveOutcome),
        ) -> Result<(), BackendError> {
            for (index, item) in items.iter().enumerate() {
                self.reads.lock().unwrap().push(item.sop_uid.clone());
                let meta = FileMetaTableBuilder::new()
                    .media_storage_sop_class_uid(STRUCT_CLASS)
                    .media_storage_sop_instance_uid(&item.sop_uid)
                    .transfer_syntax("1.2.840.10008.1.2.1")
                    .build()
                    .unwrap();
                let obj: DefaultDicomObject =
                    self.objects[&item.sop_uid].1.clone().with_exact_meta(meta);
                on_instance(RetrieveOutcome {
                    item,
                    index,
                    object: Ok(obj),
                });
            }
            Ok(())
        }
        fn store_instance(&self, _: &std::path::Path) -> Result<(), BackendError> {
            Ok(())
        }
        fn store_instance_object(&self, _: &DefaultDicomObject) -> Result<(), BackendError> {
            Ok(())
        }
    }

    struct TempCache {
        cache: RtBundleCache,
        dir: PathBuf,
    }

    impl Drop for TempCache {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn tmp_cache(tag: &str) -> TempCache {
        let dir = std::env::temp_dir().join(format!(
            "dicom_browser_rt_query_test_{tag}_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        TempCache {
            cache: RtBundleCache::at(dir.join("rt_bundle_cache.db")),
            dir,
        }
    }

    fn live(fake: &Fake) -> RtInstanceLookup {
        fake.objects
            .iter()
            .map(|(sop, (series, _))| {
                (
                    sop.clone(),
                    (
                        "ST".to_owned(),
                        series.clone(),
                        STRUCT_CLASS.to_owned(),
                        "RTSTRUCT".to_owned(),
                    ),
                )
            })
            .collect()
    }

    fn run(fake: &Fake, cache: &RtBundleCache) -> (QueryOutcome, WorkingSet) {
        let live = live(fake);
        let mut fetch: Vec<String> = live.keys().cloned().collect();
        fetch.sort();
        let mut work = WorkingSet::default();
        let out = resolve_by_query(fake, cache, "k", &live, &fetch, true, &mut work);
        (out, work)
    }

    /// Answers that match a header read: one verification read (of the
    /// structure set with the most images), then every instance resolved
    /// without a retrieve — and on the next run, none at all.
    #[test]
    fn a_matching_answer_is_verified_and_resolves_everything() {
        let t = tmp_cache("verified");
        let fake = Fake::new(Answers::Perfect);
        let (out, work) = run(&fake, &t.cache);
        assert_eq!(fake.reads(), ["SS2"], "the sample with the most items");
        assert_eq!(out.resolved.len(), 2);
        assert_eq!(out.verdicts[1], Some(QueryVerdict::Verified));
        assert_eq!(work.structs["SS2"].referenced_images.len(), 6);
        assert_eq!(
            t.cache.query_verdict("k", RtKind::Struct),
            Some(QueryVerdict::Verified)
        );
        assert_eq!(t.cache.scope_rows("k", &["ST".to_owned()]).structs.len(), 2);

        let fake = Fake::new(Answers::Perfect);
        let (out, _) = run(&fake, &t.cache);
        assert!(fake.reads().is_empty(), "verified: no read on later runs");
        assert_eq!(out.resolved.len(), 2);
    }

    /// Answers cut to one contour image pass the completeness check but not
    /// the comparison: the kind is marked unsupported, only the sample's own
    /// header read is kept, and every other instance falls back to a retrieve.
    #[test]
    fn a_truncated_answer_marks_the_kind_unsupported() {
        let t = tmp_cache("truncated");
        let fake = Fake::new(Answers::TruncatedImages);
        let (out, work) = run(&fake, &t.cache);
        assert_eq!(out.verdicts[1], Some(QueryVerdict::Unsupported));
        // Every truncated answer weighs the same: the first is the sample.
        assert_eq!(fake.reads(), ["SS1"]);
        assert_eq!(out.resolved, HashSet::from(["SS1".to_owned()]));
        assert_eq!(
            work.structs["SS1"].referenced_images.len(),
            4,
            "the sample is filed from its header, not its answer"
        );
        assert!(!work.structs.contains_key("SS2"), "SS2 falls back");

        // Unsupported: not asked again.
        let fake = Fake::new(Answers::Perfect);
        let (out, _) = run(&fake, &t.cache);
        assert_eq!(*fake.queries.lock().unwrap(), 0);
        assert!(out.resolved.is_empty());
    }

    /// Refused everywhere: unsupported, so later runs pay no failed queries.
    #[test]
    fn refusals_everywhere_mark_the_kind_unsupported() {
        let t = tmp_cache("refused");
        let fake = Fake::new(Answers::Refused);
        let (out, _) = run(&fake, &t.cache);
        assert!(out.resolved.is_empty());
        assert!(fake.reads().is_empty());
        assert_eq!(
            t.cache.query_verdict("k", RtKind::Struct),
            Some(QueryVerdict::Unsupported)
        );
    }

    /// A backend that cannot ask resolves nothing and decides nothing.
    #[test]
    fn a_backend_that_cannot_ask_changes_nothing() {
        let t = tmp_cache("cannot_ask");
        let fake = Fake::new(Answers::CannotAsk);
        let (out, work) = run(&fake, &t.cache);
        assert!(out.unavailable);
        assert!(out.resolved.is_empty() && work.structs.is_empty());
        assert_eq!(t.cache.query_verdict("k", RtKind::Struct), None);
    }

    /// The builders agree on full objects of every kind — the infos the
    /// query path files are the ones the retrieve path would.
    #[test]
    fn every_kind_builds_the_same_info_from_a_perfect_answer() {
        let item = InstanceRef::new("ST", "SE", "SOP", STRUCT_CLASS);
        for (kind, obj) in [
            (RtKind::Plan, full_plan()),
            (RtKind::Struct, full_struct(3)),
            (RtKind::Dose, full_dose()),
        ] {
            let answer = answer_through(&query_keys(kind), &obj);
            let a = Info::build(kind, &item, &answer);
            let b = Info::build(kind, &item, &obj);
            assert!(a.differing_fields(&b).is_empty(), "{}", kind.name());
        }
    }
}
