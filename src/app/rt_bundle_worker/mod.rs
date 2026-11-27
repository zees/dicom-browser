//! RT bundle discovery: find every RTPLAN / RTSTRUCT / RTDOSE in a scope,
//! read the bundle-level metadata out of each, and group them into bundles.
//! Dose baselines (plan-73) join them: the dose Parametric Maps in `RT` series
//! and, when there are any, the Key Object Selections that tie each to its
//! structures and images.
//!
//! The expensive step is reading the metadata. Over C-MOVE the stop tags
//! below bound *parsing*, not *transfer* — the archive sends the whole object,
//! a full contour payload or dose grid for a handful of scalars. Backends that
//! stop the transfer at the stop tag (`DicomBackend::stop_tag_bounds_transfer`:
//! DICOMweb, FHIR, filesystem, DIMSE C-GET) read the doses header-only
//! instead. Either way results are
//! cached per archive in [`rt_bundle_cache`](crate::rt_bundle_cache) and a
//! re-open retrieves only what is genuinely new (plan-37).
//!
//! The run has six stages:
//!
//! - **Phase 0** paints bundles rebuilt from the cache, before any query runs.
//! - **Phase A** re-queries series and instances — the cheap part, and the
//!   freshness check. Its result is diffed against the cache. It also lists
//!   the instances of every RTIMAGE series, only to locate the RT Images the
//!   plans reference (plan-53); those are never retrieved here, and the plans'
//!   references to them are only read when a bundle is viewed (plan-57 §7).
//! - **Query** ([`query`], plan-57): for each series holding something new,
//!   one more instance query asking for the reference sequences. What the
//!   archive answers completely — and, once per archive and kind, verifiably
//!   — is resolved without a retrieve. The rest goes on to Phases 1 and 2.
//! - **Phase 1** retrieves the new RTPLANs, then the new RTSTRUCTs.
//! - **Phase 2** retrieves the new RTDOSEs — header-only where that bounds
//!   the transfer — then the new Parametric Maps (always header-only: the
//!   pixels sort after the functional groups) and, only when the scope holds
//!   a Parametric Map, the new Key Object Selections (plan-73).
//! - **Phase 3** ([`preview_pass`]) fills in, in the background, what the
//!   sweep did not read in full: each bundle's anchor dose and structure set
//!   to draw its card (after a header-only Phase 2, or for anything resolved
//!   by query), and every plan and structure set whose contents the bundle
//!   tree has not got yet (plan-72). It yields to anything else retrieving
//!   from the archive, and returns at once when there is nothing to do.
//!
//! Phases 1 and 2 re-send the bundles as objects arrive (throttled): on a slow
//! link a whole phase can take minutes, and the panel would otherwise sit
//! unchanged through it. A plan's bundle appears with the plan, and its
//! structure set and doses join it as they land.
//!
//! Phases 1 and 2 also *render* what they read: a structure set's contours,
//! and a dose grid when one was read, are in hand by the time `extract` takes
//! its scalars from them. `preview` turns them into a card image on the way
//! past, at no retrieval cost — see that module. Likewise they keep the
//! contents of every plan, and of every structure set read in full, for the
//! bundle tree (plan-72).
//!
//! Each phase re-derives the whole bundle list with
//! [`assemble_bundles`](crate::model::assemble_bundles) rather than patching
//! the previous one. Assembly is pure and cheap, and re-deriving is the only
//! way "a plan appeared for a structure set we already knew" and "a plan was
//! deleted" both come out right.

mod diff;
mod extract;
mod preview;
mod preview_pass;
mod query;

use crate::app::spawn::{WorkerCtx, spawn_stream};
use crate::app::types::TabId;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use log::{debug, error, info, warn};

use crate::backend::{
    DicomBackend, InstanceRef, QueryCancel, Series, TransferMeter, is_rtdose, is_rtimage,
    is_rtplan, is_rtstruct,
};
use crate::model::rt_bundle::SOP_PARAMETRIC_MAP;
use crate::model::{
    KosInfo, RtBundle, RtDoseInfo, RtFetchProgress, RtFetchStage, RtImageLocations, RtObjectDetail,
    RtPlanInfo, RtStructInfo, RtTransferProgress, ThumbImage, assemble_bundles,
};
use crate::rt_bundle_cache::{CachedRtScope, DetailRow, PreviewBlob, RtBundleCache, RtKind};

use self::diff::{RtInstanceLookup, ScopeDiff, diff_scope};
use self::extract::{
    TAG_STOP_KOS, TAG_STOP_RTDOSE, TAG_STOP_RTDOSE_HEADER, TAG_STOP_RTPLAN, TAG_STOP_RTSTRUCT,
    TAG_STOP_RTSTRUCT_HEADER,
};
#[cfg(test)]
pub(in crate::app) use self::extract::{dose_info, plan_info, rtstruct_info};

use super::types::{RtBundleUpdate, TaskResult};
use crate::dicomhelper::stop_tags;
use dicom_dictionary_std::tags;

/// Minimum gap between two progress updates. Each one re-assembles and
/// re-sends every bundle, so a fast link retrieving hundreds of objects must
/// not turn into hundreds of UI updates; a slow one still shows each object as
/// it lands.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

/// The modality of the series that hold dose Parametric Maps (beside a
/// vendor's private plan objects, which are never read), and of Key Object
/// Selections — as the sweep files them in its live lookup (plan-73).
const MODALITY_RT: &str = "RT";
const MODALITY_KO: &str = "KO";

/// Everything one RT bundle run needs. Assembled by `tree_actions`, which is
/// the only place that knows about the browser tab.
pub(in crate::app) struct RtBundleRequest {
    pub backend: Arc<dyn DicomBackend>,
    /// Index of the `PatientOverview` viewer tab that asked, so a late reply
    /// lands on the tab that started the query rather than on whichever is
    /// active when it lands.
    pub tab_id: TabId,
    /// Bumped per open; results from a superseded run are dropped by the UI.
    pub generation: u64,
    pub archive_key: String,
    pub study_uids: Vec<String>,
    pub cache: RtBundleCache,
    /// Rescan: drop this scope's cached rows first and retrieve everything.
    pub ignore_cache: bool,
    pub tx: mpsc::Sender<TaskResult>,
    pub ctx: egui::Context,
    /// Stops the run between steps — above all the background preview pass,
    /// which on a slow link can run for minutes after the sweep. Held by an
    /// [`RtRunHandle`] on the tab.
    pub cancel: QueryCancel,
}

/// Cancels its run when dropped: when the next run replaces it, or when the
/// tab holding it closes. Not `Clone`, so exactly one owner decides.
pub(in crate::app) struct RtRunHandle(QueryCancel);

impl RtRunHandle {
    /// A handle and the token the worker watches.
    pub(in crate::app) fn new() -> (Self, QueryCancel) {
        let cancel = QueryCancel::new();
        (Self(cancel.clone()), cancel)
    }
}

impl Drop for RtRunHandle {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// The infos gathered so far, in the deterministic order the UI shows them.
///
/// Rebuilt from scratch for every phase, from `cached ∪ fetched` — never
/// patched. Keeping it a plain struct of the three info sets is what lets
/// assembly stay a pure function.
#[derive(Default)]
struct WorkingSet {
    plans: HashMap<String, RtPlanInfo>,
    structs: HashMap<String, RtStructInfo>,
    doses: HashMap<String, RtDoseInfo>,
    /// Key Object Selections, nested ones included (plan-73).
    kos: HashMap<String, KosInfo>,
    /// SOP UID → error for retrievals that failed, live or remembered.
    failed: Vec<(String, String)>,
    /// Rendered card previews, keyed by the SOP UID they were rendered from —
    /// the RTDOSE for a bundle that has one, the RTSTRUCT otherwise. Loaded
    /// from the cache and added to as the sweep renders new ones.
    previews: HashMap<String, Arc<ThumbImage>>,
    /// RTSTRUCT SOP UID → its drawable outlines, for the length of this sweep
    /// only. Phase 1 fills it; Phase 2's doses draw from it. Never cached: the
    /// rendered PNG is what is worth keeping.
    outlines: HashMap<String, preview::StructOutlines>,
    /// Bundle keys that already have a dose preview this sweep — see
    /// [`WorkingSet::wants_dose_preview`].
    previewed_bundles: HashSet<String>,
    /// Doses whose grid arrived but could not be drawn (a compressed grid,
    /// say), remembered in the cache so the preview pass does not fetch them
    /// again on every open. A Rescan forgets them with the other previews.
    unrenderable: HashSet<String>,
    /// Plan / structure set contents for the bundle tree, by SOP UID
    /// (plan-72). Loaded from the cache and added to wherever the sweep or the
    /// background pass holds the full object.
    details: HashMap<String, Arc<RtObjectDetail>>,
    /// Every RT Image the live query listed, by SOP UID — what lets a viewed
    /// bundle find the images its plan references. Kept apart from the RT
    /// instances the sweep reads: none of these is ever retrieved, diffed or
    /// cached. Empty until Phase A has run.
    image_locations: Arc<RtImageLocations>,
}

impl WorkingSet {
    /// Seed from the cache, keeping only what this run may use.
    fn from_cache(cached: &CachedRtScope, usable: &HashSet<String>) -> Self {
        let keep = |uid: &String| usable.contains(uid.as_str());
        let mut failed: Vec<(String, String)> = cached
            .failed
            .iter()
            .filter(|(uid, _)| keep(uid))
            .map(|(uid, f)| (uid.clone(), f.message.clone()))
            .collect();
        failed.sort();
        Self {
            plans: cached
                .plans
                .iter()
                .filter(|(uid, _)| keep(uid))
                .map(|(uid, info)| (uid.clone(), info.clone()))
                .collect(),
            structs: cached
                .structs
                .iter()
                .filter(|(uid, _)| keep(uid))
                .map(|(uid, info)| (uid.clone(), info.clone()))
                .collect(),
            doses: cached
                .doses
                .iter()
                .filter(|(uid, _)| keep(uid))
                .map(|(uid, info)| (uid.clone(), info.clone()))
                .collect(),
            kos: cached
                .kos
                .iter()
                .filter(|(uid, _)| keep(uid))
                .map(|(uid, info)| (uid.clone(), info.clone()))
                .collect(),
            failed,
            previews: HashMap::new(),
            outlines: HashMap::new(),
            previewed_bundles: HashSet::new(),
            unrenderable: HashSet::new(),
            details: HashMap::new(),
            image_locations: Arc::default(),
        }
    }

    /// Everything cached for the scope, for the Phase 0 paint (no live query
    /// has run yet, so nothing can be excluded).
    fn from_whole_cache(cached: &CachedRtScope) -> Self {
        let all: HashSet<String> = cached.all_uids().into_iter().collect();
        Self::from_cache(cached, &all)
    }

    /// Re-derive the bundle list. Ordering is by (study, series, SOP UID)
    /// throughout, so a cached open and a cold open agree — the info maps are
    /// `HashMap`s and their iteration order must never reach the UI.
    fn bundles(&self) -> Vec<RtBundle> {
        fn key<'a>(study: &'a str, series: &'a str, sop: &'a str) -> (&'a str, &'a str, &'a str) {
            (study, series, sop)
        }

        let mut plans: Vec<RtPlanInfo> = self.plans.values().cloned().collect();
        plans.sort_by(|a, b| {
            key(&a.study_uid, &a.series_uid, &a.sop_uid).cmp(&key(
                &b.study_uid,
                &b.series_uid,
                &b.sop_uid,
            ))
        });

        let mut doses: Vec<RtDoseInfo> = self.doses.values().cloned().collect();
        doses.sort_by(|a, b| {
            key(&a.study_uid, &a.series_uid, &a.sop_uid).cmp(&key(
                &b.study_uid,
                &b.series_uid,
                &b.sop_uid,
            ))
        });

        // Only structure sets we actually resolved are candidates for a
        // standalone bundle: one whose retrieval failed would otherwise become
        // an empty "Unknown Bundle" row with nothing in it.
        let mut structs: Vec<&RtStructInfo> = self.structs.values().collect();
        structs.sort_by(|a, b| {
            key(&a.study_uid, &a.series_uid, &a.sop_uid).cmp(&key(
                &b.study_uid,
                &b.series_uid,
                &b.sop_uid,
            ))
        });
        let struct_uids: Vec<String> = structs.iter().map(|s| s.sop_uid.clone()).collect();

        let mut kos: Vec<KosInfo> = self.kos.values().cloned().collect();
        kos.sort_by(|a, b| {
            key(&a.study_uid, &a.series_uid, &a.sop_uid).cmp(&key(
                &b.study_uid,
                &b.series_uid,
                &b.sop_uid,
            ))
        });

        assemble_bundles(&plans, &self.structs, &doses, &struct_uids, &kos)
    }

    fn update(&self, generation: u64) -> RtBundleUpdate {
        RtBundleUpdate {
            generation,
            bundles: self.bundles(),
            failed: self.failed.clone(),
            previews: self.previews.clone(),
            details: self.details.clone(),
            progress: None,
            image_locations: Arc::clone(&self.image_locations),
        }
    }

    /// Every SOP UID a card could anchor a preview on, in this working set.
    fn preview_anchors(&self) -> Vec<String> {
        let mut uids: Vec<String> = self
            .doses
            .keys()
            .chain(self.structs.keys())
            .cloned()
            .collect();
        uids.sort();
        uids.dedup();
        uids
    }

    /// Fill `previews` from the cache for everything already known.
    ///
    /// Decoding happens here, on the worker thread: the UI thread must never
    /// decode an image while laying out a frame.
    fn load_cached_previews(&mut self, cache: &RtBundleCache, archive_key: &str) {
        let anchors = self.preview_anchors();
        let blobs = cache.previews(archive_key, &anchors);
        for (uid, blob) in blobs {
            if blob.is_unrenderable_marker() {
                self.unrenderable.insert(uid);
                continue;
            }
            match crate::app::series_overview::thumb::decode_cached_png(&blob.png, blob.w, blob.h) {
                Ok(img) => {
                    self.previews.insert(uid, Arc::new(img));
                }
                Err(e) => debug!("[rt_bundle_worker] cached preview {uid} unreadable: {e}"),
            }
        }
    }

    /// Fill `details` from the cache for every plan and structure set known.
    fn load_cached_details(&mut self, cache: &RtBundleCache, archive_key: &str) {
        let mut uids: Vec<String> = self
            .plans
            .keys()
            .chain(self.structs.keys())
            .cloned()
            .collect();
        uids.sort();
        self.details.extend(cache.details(archive_key, &uids));
    }

    /// Whether this dose is worth rendering a preview for.
    ///
    /// A plan with 30 beam doses would otherwise render 30 images to show one:
    /// the card anchors on the PLAN-family dose whenever there is one
    /// (`initial_dose_selection`), so those always render, and a non-PLAN dose
    /// renders only when nothing has covered its bundle yet — which is what
    /// gives a beam-dose-only bundle an image. Ordering within a batch is not
    /// guaranteed, so at worst one extra render per bundle happens when a beam
    /// dose is seen before its plan dose.
    fn wants_dose_preview(&mut self, dose: &RtDoseInfo) -> bool {
        if dose.is_plan_family() {
            return true;
        }
        let key = dose
            .referenced_plan_uid
            .clone()
            .or_else(|| dose.referenced_rtstruct_uid.clone())
            .unwrap_or_else(|| dose.sop_uid.clone());
        self.previewed_bundles.insert(key)
    }

    /// The outlines a dose should draw, resolved the same way the bundle
    /// grouping resolves a dose to a structure set: its own reference first,
    /// then its plan's.
    fn outlines_for_dose(&self, dose: &RtDoseInfo) -> Option<&preview::StructOutlines> {
        let via_dose = dose
            .referenced_rtstruct_uid
            .as_deref()
            .and_then(|uid| self.outlines.get(uid));
        via_dose.or_else(|| {
            let plan_uid = dose.referenced_plan_uid.as_deref()?;
            let ss_uid = self
                .plans
                .get(plan_uid)?
                .referenced_rtstruct_uid
                .as_deref()?;
            self.outlines.get(ss_uid)
        })
    }
}

/// The canonical DICOM spelling of an RT modality this worker handles, or
/// `None` for a series it does not care about.
fn canonical_rt_modality(modality: &str) -> Option<&'static str> {
    if is_rtplan(modality) {
        Some("RTPLAN")
    } else if is_rtstruct(modality) {
        Some("RTSTRUCT")
    } else if is_rtdose(modality) {
        Some("RTDOSE")
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

pub(in crate::app) fn run_rt_bundle_worker(req: RtBundleRequest) {
    // `PreviewPass` still carries the channel and context separately; the
    // wrapper's own `WorkerCtx` is there for the thread name and a panic.
    let wctx = WorkerCtx::new(req.tx.clone(), req.ctx.clone());
    spawn_stream("rt-bundle-scan", wctx, move |_| run(req));
}

fn run(req: RtBundleRequest) {
    let RtBundleRequest {
        backend,
        tab_id,
        generation,
        archive_key,
        study_uids,
        cache,
        ignore_cache,
        tx,
        ctx,
        cancel,
    } = req;

    let send = |msg: TaskResult| {
        if tx.send(msg).is_ok() {
            ctx.request_repaint();
        }
    };

    // ------------------------------------------------------------------
    // Phase 0: paint whatever the cache already holds
    // ------------------------------------------------------------------

    if ignore_cache {
        info!(
            "[rt_bundle_worker] rescan: dropping cached rows for {} study(ies)",
            study_uids.len()
        );
        cache.forget_studies(&archive_key, &study_uids);
    }
    let cached = cache.scope_rows(&archive_key, &study_uids);
    if !cached.is_empty() {
        let mut seed = WorkingSet::from_whole_cache(&cached);
        // Cached previews paint with the cached bundles, so a re-open shows the
        // cards complete before any query has run.
        seed.load_cached_previews(&cache, &archive_key);
        seed.load_cached_details(&cache, &archive_key);
        debug!(
            "[rt_bundle_worker] cache hit: {} plan(s), {} struct(s), {} dose(s), {} KOS",
            seed.plans.len(),
            seed.structs.len(),
            seed.doses.len(),
            seed.kos.len()
        );
        send(TaskResult::RtBundlesCached {
            tab_id,
            update: seed.update(generation),
        });
    }

    // ------------------------------------------------------------------
    // Phase A: the freshness sweep — cheap queries only
    // ------------------------------------------------------------------

    let mut series_by_study: HashMap<String, Vec<Series>> = HashMap::new();
    for study_uid in &study_uids {
        match backend.query_series(study_uid) {
            Ok(series) => {
                series_by_study.insert(study_uid.clone(), series);
            }
            Err(e) => {
                warn!("[rt_bundle_worker] query_series failed for study {study_uid}: {e}");
                // Continue with other studies; partial results are fine.
            }
        }
    }

    if series_by_study.is_empty() {
        // Anything painted from the cache stays on screen behind the banner.
        send(TaskResult::RtBundlesError {
            tab_id,
            generation,
            message: "No series could be queried for the selected scope.".to_owned(),
        });
        return;
    }

    // Every RT instance the archive lists, and the series we managed to ask.
    // Both modalities' instance queries happen here rather than being split
    // across the phases: the diff needs the full live set before it can decide
    // what to retrieve.
    let mut live: RtInstanceLookup = HashMap::new();
    let mut queried_series: HashSet<String> = HashSet::new();
    // RT Images go into their own map, never into `live`: `diff_scope` would
    // schedule them for retrieval and `mark_seen` would track them. This
    // C-FIND is all the sweep ever does with them.
    let mut image_locations = RtImageLocations::new();
    // Key Object Selection series, listed only once a Parametric Map shows
    // there is a dose baseline to find (plan-73).
    let mut ko_series: Vec<(&String, &Series)> = Vec::new();
    for (study_uid, series) in &series_by_study {
        for s in series {
            if s.modality.eq_ignore_ascii_case(MODALITY_KO) {
                ko_series.push((study_uid, s));
                continue;
            }
            if is_rtimage(&s.modality) {
                match backend.query_instances(study_uid, &s.series_instance_uid, "RTIMAGE") {
                    Ok(instances) => {
                        for inst in instances {
                            image_locations.insert(
                                inst.sop_instance_uid,
                                (
                                    study_uid.clone(),
                                    s.series_instance_uid.clone(),
                                    inst.sop_class_uid,
                                ),
                            );
                        }
                    }
                    // The bundles simply show no images from this series.
                    Err(e) => warn!(
                        "[rt_bundle_worker] query_instances failed for RT Image series {}: {e}",
                        s.series_instance_uid
                    ),
                }
                continue;
            }
            // The canonical spelling, not the archive's: some backends pass the
            // modality straight into a C-FIND key, and an archive that reported
            // "rtplan" must not turn into a query that matches nothing.
            let pm_series = s.modality.eq_ignore_ascii_case(MODALITY_RT);
            let Some(modality) = (if pm_series {
                Some(MODALITY_RT)
            } else {
                canonical_rt_modality(&s.modality)
            }) else {
                continue;
            };
            match backend.query_instances(study_uid, &s.series_instance_uid, modality) {
                Ok(instances) => {
                    queried_series.insert(s.series_instance_uid.clone());
                    for inst in instances {
                        // An `RT` series also holds a vendor's private plan
                        // objects: only its Parametric Maps are ever read.
                        if pm_series && inst.sop_class_uid != SOP_PARAMETRIC_MAP {
                            continue;
                        }
                        live.insert(
                            inst.sop_instance_uid.clone(),
                            (
                                study_uid.clone(),
                                s.series_instance_uid.clone(),
                                inst.sop_class_uid.clone(),
                                modality.to_owned(),
                            ),
                        );
                    }
                }
                Err(e) => {
                    // Not recorded in `queried_series`, so this series' cached
                    // rows are held over rather than reported as gone.
                    warn!(
                        "[rt_bundle_worker] query_instances failed for series {}: {e}",
                        s.series_instance_uid
                    );
                }
            }
        }
    }

    // The gate (plan-73): without a Parametric Map there is no dose baseline,
    // and an archive without one is not asked for anything more than before.
    let has_dose_maps = live
        .values()
        .any(|(_, _, class, _)| class == SOP_PARAMETRIC_MAP);
    if has_dose_maps {
        for (study_uid, s) in ko_series {
            match backend.query_instances(study_uid, &s.series_instance_uid, MODALITY_KO) {
                Ok(instances) => {
                    queried_series.insert(s.series_instance_uid.clone());
                    for inst in instances {
                        live.insert(
                            inst.sop_instance_uid.clone(),
                            (
                                study_uid.clone(),
                                s.series_instance_uid.clone(),
                                inst.sop_class_uid.clone(),
                                MODALITY_KO.to_owned(),
                            ),
                        );
                    }
                }
                Err(e) => warn!(
                    "[rt_bundle_worker] query_instances failed for KO series {}: {e}",
                    s.series_instance_uid
                ),
            }
        }
    } else if !ko_series.is_empty() {
        debug!(
            "[rt_bundle_worker] no Parametric Map in scope: {} KO series not read",
            ko_series.len()
        );
    }

    let ScopeDiff {
        usable,
        fetch,
        unseen,
    } = diff_scope(&live, &cached, &queried_series);
    info!(
        "[rt_bundle_worker] {} RT instance(s) live, {} reused from cache, {} to retrieve, {} no longer listed",
        live.len(),
        usable.len(),
        fetch.len(),
        unseen.len()
    );

    let mut work = WorkingSet::from_cache(&cached, &usable);
    work.load_cached_previews(&cache, &archive_key);
    work.load_cached_details(&cache, &archive_key);
    debug!(
        "[rt_bundle_worker] {} RT Image(s) listed (located only, never retrieved)",
        image_locations.len()
    );
    work.image_locations = Arc::new(image_locations);

    // Where the backend stops the transfer at the stop tag, structure sets
    // and doses are read header-only: every bundle-level attribute sits before
    // the contours and the grid, and those are megabytes (a dose grid 150 MB)
    // that a slow link takes minutes over just to learn how the objects link
    // up. The card previews, which do need them, follow in the background
    // pass below. Elsewhere (C-MOVE) the whole object crosses the wire anyway,
    // so it is parsed and drawn on the way past, as before.
    let header_only = backend.stop_tag_bounds_transfer();

    // ------------------------------------------------------------------
    // Query: resolve what the archive can answer without a retrieve
    // ------------------------------------------------------------------

    let by_query = query::resolve_by_query(
        &*backend,
        &cache,
        &archive_key,
        &live,
        &fetch,
        header_only,
        &mut work,
    );
    if !by_query.resolved.is_empty() {
        // The bundles of everything resolved, at once: on an archive that
        // answers everything, this is the sweep's last word before the end.
        send(TaskResult::RtBundlesProgress {
            tab_id,
            update: work.update(generation),
        });
    }
    let by_retrieve = fetch.len() - by_query.resolved.len();
    if by_query.unavailable {
        info!("[rt_bundle_worker] {by_retrieve} by retrieve (no metadata query on this backend)");
    } else {
        info!(
            "[rt_bundle_worker] {} resolved by query, {by_retrieve} by retrieve ({} incomplete \
             answers), verdicts {}",
            by_query.resolved.len(),
            by_query.incomplete,
            by_query.verdict_summary()
        );
    }

    // Partition the retrieval list by modality, keeping the sorted order.
    let by_modality = |pred: fn(&str) -> bool| -> Vec<String> {
        fetch
            .iter()
            .filter(|uid| !by_query.resolved.contains(*uid))
            .filter(|uid| live.get(*uid).is_some_and(|(_, _, _, m)| pred(m)))
            .cloned()
            .collect()
    };

    // ------------------------------------------------------------------
    // Phases 1 and 2: retrieve, streaming the bundles as objects arrive
    // ------------------------------------------------------------------
    //
    // Plans first, so every plan's bundle is on screen early; then the
    // structure sets fill them in; then the doses. Each stage opens with an
    // update (which also replaces the Phase 0 paint with the live-confirmed
    // set), then re-sends after each object, throttled. A stage's last object
    // is left to whatever update follows it at once.

    let last_sent = Cell::new(Instant::now());
    let send_progress = |work: &WorkingSet, progress: RtFetchProgress| {
        last_sent.set(Instant::now());
        send(TaskResult::RtBundlesProgress {
            tab_id,
            update: RtBundleUpdate {
                progress: Some(progress),
                ..work.update(generation)
            },
        });
    };
    let fetch_stage = |work: &mut WorkingSet,
                       stage: RtFetchStage,
                       kind: RtKind,
                       sop_uids: &[String],
                       stop_tag: dicom_core::Tag| {
        let total = sop_uids.len();
        if total == 0 {
            return;
        }
        let at = |done| RtFetchProgress { stage, done, total };
        send_progress(work, at(0));
        // Bytes as they arrive, pushed from the download threads while this
        // one is blocked in the batch: a few large doses over a slow link
        // otherwise show no movement for minutes. Throttled by the meter.
        let meter = {
            let (tx, ctx) = (tx.clone(), ctx.clone());
            TransferMeter::new(total, move |s| {
                let transfer = RtTransferProgress {
                    stage,
                    fraction: s.fraction,
                    bytes: s.bytes,
                    bytes_per_sec: s.bytes_per_sec,
                    indeterminate: s.indeterminate,
                };
                let msg = TaskResult::RtBundlesTransfer {
                    tab_id,
                    generation,
                    transfer,
                };
                if tx.send(msg).is_ok() {
                    ctx.request_repaint();
                }
            })
        };
        retrieve(
            &*backend,
            &cache,
            &archive_key,
            kind,
            sop_uids,
            &live,
            stop_tag,
            &meter,
            work,
            &mut |work, done| {
                if done < total && last_sent.get().elapsed() >= PROGRESS_INTERVAL {
                    send_progress(work, at(done));
                }
            },
        );
    };

    fetch_stage(
        &mut work,
        RtFetchStage::Plans,
        RtKind::Plan,
        &by_modality(is_rtplan),
        TAG_STOP_RTPLAN,
    );
    fetch_stage(
        &mut work,
        RtFetchStage::Structures,
        RtKind::Struct,
        &by_modality(is_rtstruct),
        if header_only {
            TAG_STOP_RTSTRUCT_HEADER
        } else {
            TAG_STOP_RTSTRUCT
        },
    );
    fetch_stage(
        &mut work,
        RtFetchStage::Doses,
        RtKind::Dose,
        &by_modality(is_rtdose),
        if header_only {
            TAG_STOP_RTDOSE_HEADER
        } else {
            TAG_STOP_RTDOSE
        },
    );

    // Plan-73: dose Parametric Maps, header-only whatever the backend (the
    // float pixels sort after the functional groups), then the Key Object
    // Selections that make them baselines — only listed when a map is there.
    fetch_stage(
        &mut work,
        RtFetchStage::Doses,
        RtKind::Dose,
        &by_modality(|m| m == MODALITY_RT),
        stop_tags::PARAMETRIC_MAP_HEADER,
    );
    fetch_stage(
        &mut work,
        RtFetchStage::Baselines,
        RtKind::Kos,
        &by_modality(|m| m == MODALITY_KO),
        TAG_STOP_KOS,
    );

    send(TaskResult::RtBundlesPhase2 {
        tab_id,
        update: work.update(generation),
    });

    // Confirm liveness for everything the archive listed. Rows *not* listed are
    // deliberately left alone — see `RtBundleCache::mark_seen`.
    let live_uids: Vec<String> = live.keys().cloned().collect();
    cache.mark_seen(&archive_key, &live_uids);

    // ------------------------------------------------------------------
    // Phase 3: card previews and bundle-tree details, in the background
    // ------------------------------------------------------------------
    //
    // Previews are needed wherever objects arrived without their contours or
    // grid: a header-only Phase 2, or anything resolved by query. On C-MOVE
    // the latter replaces "move every dose grid during the sweep" with "move
    // one anchor dose per card, in the background". Details are needed for
    // every plan and structure set none of that read in full — including,
    // over an existing cache, ones this run never retrieved. So the pass
    // always runs; it decides what is missing and returns when nothing is.
    preview_pass::run(preview_pass::PreviewPass {
        backend: &*backend,
        cache: &cache,
        archive_key: &archive_key,
        tab_id,
        generation,
        tx: &tx,
        ctx: &ctx,
        cancel: &cancel,
        work: &mut work,
    });
}

/// File a rendered preview twice: as a blob for the cache, and as decoded RGBA
/// for the UI. Encoding once and decoding the PNG we just made would be wasted
/// work, so the renderer hands back both forms.
fn keep_preview(
    blobs: &mut Vec<PreviewBlob>,
    live: &mut HashMap<String, Arc<ThumbImage>>,
    sop_uid: &str,
    study_uid: &str,
    rendered: preview::RenderedPreview,
) {
    live.insert(
        sop_uid.to_owned(),
        Arc::new(ThumbImage {
            rgba: rendered.rgba,
            w: rendered.w,
            h: rendered.h,
        }),
    );
    blobs.push(PreviewBlob {
        sop_uid: sop_uid.to_owned(),
        study_uid: study_uid.to_owned(),
        png: rendered.png,
        w: rendered.w,
        h: rendered.h,
    });
}

/// File a plan / structure set detail twice, like [`keep_preview`]: as a row
/// for the cache and into the working set the UI is sent.
fn keep_detail(
    rows: &mut Vec<DetailRow>,
    live: &mut HashMap<String, Arc<RtObjectDetail>>,
    sop_uid: &str,
    study_uid: &str,
    detail: RtObjectDetail,
) {
    let detail = Arc::new(detail);
    live.insert(sop_uid.to_owned(), Arc::clone(&detail));
    rows.push(DetailRow {
        sop_uid: sop_uid.to_owned(),
        study_uid: study_uid.to_owned(),
        detail,
    });
}

/// Retrieve one modality's new instances, extract their metadata, write it to
/// the cache and fold it into the working set.
///
/// Batched so the backend's concurrency policy applies instead of one
/// association per object (plan-32 §4). A single instance failing does not stop
/// the batch: the failure is cached so it is not paid for again, and the run
/// continues without that object.
///
/// `on_progress` is called after each instance, success or failure, with the
/// working set as it now stands and how many of `sop_uids` are done.
#[allow(clippy::too_many_arguments)]
fn retrieve(
    backend: &dyn DicomBackend,
    cache: &RtBundleCache,
    archive_key: &str,
    kind: RtKind,
    sop_uids: &[String],
    live: &RtInstanceLookup,
    stop_tag: dicom_core::Tag,
    meter: &TransferMeter,
    work: &mut WorkingSet,
    on_progress: &mut dyn FnMut(&WorkingSet, usize),
) {
    if sop_uids.is_empty() {
        return;
    }
    let items: Vec<InstanceRef> = sop_uids
        .iter()
        .filter_map(|sop_uid| {
            let (study_uid, series_uid, sop_class_uid, _) = live.get(sop_uid)?;
            Some(InstanceRef::new(
                study_uid,
                series_uid,
                sop_uid,
                sop_class_uid,
            ))
        })
        .collect();

    let mut plans: Vec<RtPlanInfo> = Vec::new();
    let mut structs: Vec<RtStructInfo> = Vec::new();
    let mut doses: Vec<RtDoseInfo> = Vec::new();
    let mut kos: Vec<KosInfo> = Vec::new();
    let mut previews: Vec<PreviewBlob> = Vec::new();
    let mut details: Vec<DetailRow> = Vec::new();
    let mut done = 0;
    // The full structure set read reaches past RT ROI Observations; the
    // header-only one stops before the contours and has no types to offer.
    let struct_read_in_full = stop_tag == TAG_STOP_RTSTRUCT;

    let batch = backend.get_instance_objects_metered(&items, Some(stop_tag), meter, &mut |out| {
        let sop_uid = out.item.sop_uid.clone();
        match out.object {
            Ok(obj) => match kind {
                RtKind::Plan => {
                    let info = extract::plan_info(out.item, &obj);
                    // `TAG_STOP_RTPLAN` already reads past the dose references,
                    // fraction groups and beams: the tree's detail is free.
                    let detail =
                        RtObjectDetail::Plan(crate::dicomhelper::rt::plan::plan_detail(&obj));
                    keep_detail(
                        &mut details,
                        &mut work.details,
                        &info.sop_uid,
                        &info.study_uid,
                        detail,
                    );
                    work.plans.insert(sop_uid, info.clone());
                    plans.push(info);
                }
                RtKind::Struct => {
                    let info = extract::rtstruct_info(out.item, &obj);
                    // When the contours were read, they are in hand exactly
                    // here: render the fallback preview and keep the outlines
                    // for Phase 2's doses to draw over. A header-only read
                    // leaves both to the preview pass.
                    let has_contours = obj
                        .element_opt(tags::ROI_CONTOUR_SEQUENCE)
                        .ok()
                        .flatten()
                        .is_some();
                    if has_contours {
                        let outlines = preview::outlines_from_rtstruct(&obj);
                        if let Some(rendered) = preview::render_outline_preview(&outlines) {
                            keep_preview(
                                &mut previews,
                                &mut work.previews,
                                &info.sop_uid,
                                &info.study_uid,
                                rendered,
                            );
                        }
                        work.outlines.insert(sop_uid.clone(), outlines);
                    }
                    if struct_read_in_full {
                        let detail = RtObjectDetail::Struct(
                            crate::dicomhelper::rt::structure_set::struct_detail(&obj),
                        );
                        keep_detail(
                            &mut details,
                            &mut work.details,
                            &info.sop_uid,
                            &info.study_uid,
                            detail,
                        );
                    }
                    work.structs.insert(sop_uid, info.clone());
                    structs.push(info);
                }
                RtKind::Dose if out.item.sop_class_uid == SOP_PARAMETRIC_MAP => {
                    // Header only: the card preview comes from the background
                    // pass, like a header-only RT Dose's.
                    let info = extract::dose_pm_info(out.item, &obj);
                    work.doses.insert(sop_uid, info.clone());
                    doses.push(info);
                }
                RtKind::Kos => {
                    let info = extract::kos_info(out.item, &obj);
                    work.kos.insert(sop_uid, info.clone());
                    kos.push(info);
                }
                RtKind::Dose => {
                    let info = extract::dose_info(out.item, &obj);
                    // A header-only read has no grid to draw: the preview
                    // pass fetches it later. Asked only when there is one,
                    // since `wants_dose_preview` books the bundle as covered.
                    let has_grid = obj.element_opt(tags::PIXEL_DATA).ok().flatten().is_some();
                    if has_grid && work.wants_dose_preview(&info) {
                        match preview::render_dose_preview(&obj, work.outlines_for_dose(&info)) {
                            Ok(rendered) => keep_preview(
                                &mut previews,
                                &mut work.previews,
                                &info.sop_uid,
                                &info.study_uid,
                                rendered,
                            ),
                            // A preview is a nicety: the card falls back to its
                            // status box and the bundle is unaffected.
                            Err(e) => debug!("[rt_bundle_worker] no preview for {sop_uid}: {e}"),
                        }
                    }
                    work.doses.insert(sop_uid, info.clone());
                    doses.push(info);
                }
            },
            Err(e) => {
                let message = e.to_string();
                error!("[rt_bundle_worker] retrieve {sop_uid} failed: {message}");
                cache.put_failure(archive_key, kind, out.item, &message);
                work.failed.push((sop_uid, message));
                work.failed.sort();
            }
        }
        done += 1;
        on_progress(work, done);
    });
    if let Err(e) = batch {
        error!("[rt_bundle_worker] {kind:?} batch failed: {e}");
    }
    cache.put_previews(archive_key, &previews);
    cache.put_details(archive_key, &details);

    // One transaction per modality rather than one per object.
    match kind {
        RtKind::Plan => cache.put_plans(archive_key, &plans),
        RtKind::Struct => cache.put_structs(archive_key, &structs),
        RtKind::Dose => cache.put_doses(archive_key, &doses),
        RtKind::Kos => cache.put_kos(archive_key, &kos),
    }
}
