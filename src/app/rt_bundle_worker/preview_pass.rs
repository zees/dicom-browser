//! Phase 3 of the RT bundle sweep: what the earlier phases did not read in
//! full — card previews, and the plan / structure set contents the bundle
//! tree shows (plan-72).
//!
//! Previews: only where the backend stops a transfer at the stop tag
//! (`DicomBackend::stop_tag_bounds_transfer`), or for objects resolved by
//! query, do the earlier phases skip the structure sets' contours and the
//! doses' grids; this pass then fetches them for the cards that draw them, and
//! only for cards with no preview cached:
//!
//! - a bundle with doses: its anchor dose — the one the card shows and View
//!   opens — and, first, its structure set, whose contours are drawn over it;
//! - a bundle without doses: its structure set, drawn as outlines.
//!
//! Details: every plan and structure set whose contents are neither cached
//! nor collected by the sweep — one resolved by query, read header-only, or
//! cached before details existed. A structure set fetched for its preview
//! yields its detail on the way past.
//!
//! Plans go first: they are small and unlock the tree's Plan branches. Then
//! structure sets, far smaller than doses, so every card gets its outline
//! fallback early. One object at a time: it is background work and must leave
//! the link to whatever the user does next.
//!
//! It yields to the user. While anything retrieves from the same archive — a
//! viewer loading, from whichever tab — it waits, and an object already on the
//! wire is dropped and re-queued at the front: on a slow link finishing it
//! would hold the bandwidth for minutes. Nothing resumes a WADO-RS body, so
//! the re-queued object starts over. The pass resumes once the archive has been
//! quiet for [`RESUME_QUIET`], since one viewer load is several retrieves in a
//! row.

use crate::app::types::TabId;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use dicom_core::Tag;
use dicom_object::DefaultDicomObject;
use log::{debug, info, warn};

use crate::app::types::TaskResult;
use crate::backend::activity::{ArchiveActivity, run_in_background};
use crate::backend::{BackendError, DicomBackend, InstanceRef, QueryCancel, TransferMeter};
use crate::model::{
    RtDoseInfo, RtObjectDetail, RtPlanInfo, RtPreviewPass, RtStructInfo, ThumbImage,
};
use crate::rt_bundle_cache::{DetailRow, PreviewBlob, RtBundleCache};
use crate::ui::rt_bundle_viewer::initial_dose_selection;

use super::extract::{TAG_STOP_RTDOSE, TAG_STOP_RTPLAN, TAG_STOP_RTSTRUCT};
use super::{WorkingSet, keep_detail, keep_preview, preview};

/// How long the archive must see no foreground retrieve before the pass
/// (re)starts an object.
const RESUME_QUIET: Duration = Duration::from_secs(3);

/// How often a waiting pass re-checks the archive and its cancel token.
const POLL: Duration = Duration::from_millis(200);

pub(super) struct PreviewPass<'a> {
    pub backend: &'a dyn DicomBackend,
    pub cache: &'a RtBundleCache,
    pub archive_key: &'a str,
    pub tab_id: TabId,
    pub generation: u64,
    pub tx: &'a mpsc::Sender<TaskResult>,
    pub ctx: &'a egui::Context,
    pub cancel: &'a QueryCancel,
    /// Mutable for its outlines: a structure set fetched here is drawn over
    /// the doses fetched after it.
    pub work: &'a mut WorkingSet,
}

/// One object to fetch in full.
#[derive(Debug, Clone)]
enum Job {
    /// For its contents only: the tree's Plan branch.
    Plan(RtPlanInfo),
    /// For its contours — the card's outline fallback, and the overlay on its
    /// bundle's dose preview — and for its contents, the tree's Structures
    /// branch.
    Struct(RtStructInfo),
    Dose(RtDoseInfo),
}

impl Job {
    fn item(&self) -> InstanceRef {
        match self {
            Job::Plan(p) => {
                InstanceRef::new(&p.study_uid, &p.series_uid, &p.sop_uid, &p.sop_class_uid)
            }
            Job::Struct(s) => {
                InstanceRef::new(&s.study_uid, &s.series_uid, &s.sop_uid, &s.sop_class_uid)
            }
            Job::Dose(d) => {
                InstanceRef::new(&d.study_uid, &d.series_uid, &d.sop_uid, &d.sop_class_uid)
            }
        }
    }

    fn stop_tag(&self) -> Tag {
        match self {
            Job::Plan(_) => TAG_STOP_RTPLAN,
            Job::Struct(_) => TAG_STOP_RTSTRUCT,
            Job::Dose(_) => TAG_STOP_RTDOSE,
        }
    }

    fn describe(&self) -> String {
        match self {
            Job::Plan(p) => format!("plan {}", p.sop_uid),
            Job::Struct(s) => format!("structure set {}", s.sop_uid),
            Job::Dose(d) => format!("dose {}", d.sop_uid),
        }
    }
}

/// How one attempt at an object ended.
enum Fetch {
    Done(Box<DefaultDicomObject>),
    /// Dropped for a foreground retrieve; to be tried again.
    Yielded,
    Cancelled,
    Failed(BackendError),
}

pub(super) fn run(mut p: PreviewPass) {
    let jobs = jobs(p.work);
    if jobs.is_empty() {
        return;
    }
    let total = jobs.len();
    let activity = ArchiveActivity::for_archive(p.archive_key);
    info!("[rt_bundle_worker] preview pass: {total} object(s) to fetch in full");

    let status = |done, paused| RtPreviewPass {
        done,
        total,
        paused,
        fraction: 0.0,
        bytes: 0,
        bytes_per_sec: 0.0,
        indeterminate: false,
    };
    let mut queue: VecDeque<Job> = jobs.into();
    let mut done = 0;
    send(&p, Some(status(done, false)), Vec::new(), Vec::new());

    while let Some(job) = queue.pop_front() {
        let resumed = wait_for_quiet(&activity, p.cancel, &mut |paused| {
            send(&p, Some(status(done, paused)), Vec::new(), Vec::new());
        });
        if !resumed {
            break;
        }
        let mut rendered = Vec::new();
        let mut details = Vec::new();
        match fetch(&p, &activity, &job, done, total) {
            Fetch::Done(obj) => {
                match &job {
                    Job::Plan(plan) => {
                        let detail = crate::dicomhelper::rt::plan::plan_detail(&obj);
                        details = collect_detail(
                            &mut p,
                            &plan.sop_uid,
                            &plan.study_uid,
                            RtObjectDetail::Plan(detail),
                        );
                    }
                    Job::Struct(s) => {
                        rendered = render_struct(&mut p, s, &obj);
                        let detail = crate::dicomhelper::rt::structure_set::struct_detail(&obj);
                        details = collect_detail(
                            &mut p,
                            &s.sop_uid,
                            &s.study_uid,
                            RtObjectDetail::Struct(detail),
                        );
                    }
                    Job::Dose(d) => rendered = render_dose(&p, d, &obj),
                }
                done += 1;
            }
            Fetch::Yielded => {
                info!(
                    "[rt_bundle_worker] preview pass: dropped {} mid-transfer for a \
                     foreground load; re-queued",
                    job.describe()
                );
                queue.push_front(job);
                continue;
            }
            Fetch::Cancelled => break,
            Fetch::Failed(e) => {
                // Not remembered: a network failure is worth another try on
                // the next open, unlike an object that cannot be drawn.
                warn!(
                    "[rt_bundle_worker] preview pass: {} failed: {e}",
                    job.describe()
                );
                done += 1;
            }
        }
        send(&p, Some(status(done, false)), rendered, details);
    }

    if p.cancel.is_cancelled() {
        info!("[rt_bundle_worker] preview pass cancelled after {done}/{total}");
    } else {
        info!("[rt_bundle_worker] preview pass done: {done}/{total}");
    }
    send(&p, None, Vec::new(), Vec::new());
}

/// What the cards and the tree still need: plans, then structure sets, then
/// doses; see the module comment. A card with a preview already — cached, or
/// known to be undrawable — needs no dose; an object whose detail is in hand
/// needs nothing for the tree. Each object is queued once, whatever needs it.
fn jobs(work: &WorkingSet) -> Vec<Job> {
    let covered = |sop: &str| work.previews.contains_key(sop) || work.unrenderable.contains(sop);
    let has_detail = |sop: &str| work.details.contains_key(sop);
    let mut seen = HashSet::new();
    let mut plans = Vec::new();
    let mut structs = Vec::new();
    let mut doses = Vec::new();
    for b in work.bundles() {
        if let Some(plan) = &b.plan
            && !has_detail(&plan.sop_uid)
            && seen.insert(plan.sop_uid.clone())
        {
            plans.push(Job::Plan(plan.clone()));
        }

        let card_covered = b.doses.iter().any(|d| covered(&d.sop_uid));
        if let Some(ss) = &b.structure_set {
            let for_preview = if b.doses.is_empty() {
                !covered(&ss.sop_uid) && !work.outlines.contains_key(&ss.sop_uid)
            } else {
                // Its contours are drawn over the dose, whether or not its own
                // outline preview is cached.
                !card_covered
                    && !work.unrenderable.contains(&ss.sop_uid)
                    && !work.outlines.contains_key(&ss.sop_uid)
            };
            if (for_preview || !has_detail(&ss.sop_uid)) && seen.insert(ss.sop_uid.clone()) {
                structs.push(Job::Struct(ss.clone()));
            }
        }

        if b.doses.is_empty() || card_covered {
            continue;
        }
        let anchor = initial_dose_selection(&b.doses).0;
        if seen.insert(anchor.sop_uid.clone()) {
            doses.push(Job::Dose(anchor.clone()));
        }
    }
    plans.extend(structs);
    plans.extend(doses);
    plans
}

/// Block until the archive has been quiet for [`RESUME_QUIET`]. `on_pause`
/// hears `true` when a foreground retrieve holds the pass up and `false` when
/// it may go on; the quiet hold-off alone (right after this run's own sweep,
/// say) is not reported as a pause. `false` when cancelled meanwhile.
fn wait_for_quiet(
    activity: &ArchiveActivity,
    cancel: &QueryCancel,
    on_pause: &mut dyn FnMut(bool),
) -> bool {
    let mut paused = false;
    while !activity.is_quiet_for(RESUME_QUIET) {
        if cancel.is_cancelled() {
            return false;
        }
        if activity.is_busy() && !paused {
            paused = true;
            info!("[rt_bundle_worker] preview pass paused: a viewer is loading from this archive");
            on_pause(true);
        }
        std::thread::sleep(POLL);
    }
    if paused {
        info!("[rt_bundle_worker] preview pass resuming");
        on_pause(false);
    }
    !cancel.is_cancelled()
}

/// Fetch one object in full, as background work that aborts the moment a
/// foreground retrieve starts on the archive or the run is cancelled.
fn fetch(
    p: &PreviewPass,
    activity: &Arc<ArchiveActivity>,
    job: &Job,
    done: usize,
    total: usize,
) -> Fetch {
    let item = job.item();
    let meter = {
        let (tx, ctx) = (p.tx.clone(), p.ctx.clone());
        let (tab_id, generation) = (p.tab_id, p.generation);
        let (cancel, busy) = (p.cancel.clone(), Arc::clone(activity));
        TransferMeter::new(1, move |s| {
            let pass = RtPreviewPass {
                done,
                total,
                paused: false,
                fraction: s.fraction,
                bytes: s.bytes,
                bytes_per_sec: s.bytes_per_sec,
                indeterminate: s.indeterminate,
            };
            let msg = TaskResult::RtBundlePreviewPass {
                tab_id,
                generation,
                pass: Some(pass),
                previews: Vec::new(),
                details: Vec::new(),
            };
            if tx.send(msg).is_ok() {
                ctx.request_repaint();
            }
        })
        .with_abort(move || cancel.is_cancelled() || busy.is_busy())
    };

    let mut object = None;
    let batch = run_in_background(|| {
        p.backend.get_instance_objects_metered(
            std::slice::from_ref(&item),
            Some(job.stop_tag()),
            &meter,
            &mut |out| object = Some(out.object),
        )
    });
    let result = match (object, batch) {
        (Some(r), _) => r,
        (None, Err(e)) => Err(e),
        (None, Ok(())) => Err(BackendError("the archive returned nothing".to_owned())),
    };
    match result {
        Ok(obj) => Fetch::Done(Box::new(obj)),
        Err(_) if p.cancel.is_cancelled() => Fetch::Cancelled,
        Err(_) if activity.is_busy() => Fetch::Yielded,
        Err(e) => Fetch::Failed(e),
    }
}

/// Keep a structure set's outlines for the doses after it, and render and
/// cache its outline preview. One with nothing to draw is cached as such.
fn render_struct(
    p: &mut PreviewPass,
    ss: &RtStructInfo,
    obj: &DefaultDicomObject,
) -> Vec<(String, Arc<ThumbImage>)> {
    let outlines = preview::outlines_from_rtstruct(obj);
    let rendered = preview::render_outline_preview(&outlines);
    p.work.outlines.insert(ss.sop_uid.clone(), outlines);
    match rendered {
        Some(rendered) => keep_and_cache(p, &ss.sop_uid, &ss.study_uid, rendered),
        None => {
            debug!(
                "[rt_bundle_worker] preview pass: structure set {} has no outlines",
                ss.sop_uid
            );
            p.cache.put_previews(
                p.archive_key,
                &[PreviewBlob::unrenderable(&ss.sop_uid, &ss.study_uid)],
            );
            Vec::new()
        }
    }
}

/// Render and cache one dose's card preview, returning it for the UI. A grid
/// that cannot be drawn is cached as such, so it is not fetched again.
fn render_dose(
    p: &PreviewPass,
    dose: &RtDoseInfo,
    obj: &DefaultDicomObject,
) -> Vec<(String, Arc<ThumbImage>)> {
    let rendered = match dose.encoding {
        crate::model::DoseEncoding::RtDose => {
            preview::render_dose_preview(obj, p.work.outlines_for_dose(dose))
        }
        crate::model::DoseEncoding::ParametricMap => preview::render_dose_pm_preview(obj),
    };
    match rendered {
        Ok(rendered) => keep_and_cache(p, &dose.sop_uid, &dose.study_uid, rendered),
        Err(e) => {
            debug!(
                "[rt_bundle_worker] preview pass: dose {} cannot be drawn: {e}",
                dose.sop_uid
            );
            p.cache.put_previews(
                p.archive_key,
                &[PreviewBlob::unrenderable(&dose.sop_uid, &dose.study_uid)],
            );
            Vec::new()
        }
    }
}

/// Cache a rendered preview and hand it back for the UI.
fn keep_and_cache(
    p: &PreviewPass,
    sop_uid: &str,
    study_uid: &str,
    rendered: preview::RenderedPreview,
) -> Vec<(String, Arc<ThumbImage>)> {
    let mut blobs = Vec::new();
    let mut images = HashMap::new();
    keep_preview(&mut blobs, &mut images, sop_uid, study_uid, rendered);
    p.cache.put_previews(p.archive_key, &blobs);
    images.into_iter().collect()
}

/// Keep and cache a plan / structure set detail, returning it for the UI.
fn collect_detail(
    p: &mut PreviewPass,
    sop_uid: &str,
    study_uid: &str,
    detail: RtObjectDetail,
) -> Vec<(String, Arc<RtObjectDetail>)> {
    let mut rows: Vec<DetailRow> = Vec::new();
    keep_detail(&mut rows, &mut p.work.details, sop_uid, study_uid, detail);
    p.cache.put_details(p.archive_key, &rows);
    rows.into_iter().map(|r| (r.sop_uid, r.detail)).collect()
}

fn send(
    p: &PreviewPass,
    pass: Option<RtPreviewPass>,
    previews: Vec<(String, Arc<ThumbImage>)>,
    details: Vec<(String, Arc<RtObjectDetail>)>,
) {
    let msg = TaskResult::RtBundlePreviewPass {
        tab_id: p.tab_id,
        generation: p.generation,
        pass,
        previews,
        details,
    };
    if p.tx.send(msg).is_ok() {
        p.ctx.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::RtPlanInfo;

    fn plan(sop: &str, ss: Option<&str>) -> RtPlanInfo {
        RtPlanInfo {
            sop_uid: sop.to_owned(),
            study_uid: "ST".to_owned(),
            series_uid: format!("SE.{sop}"),
            sop_class_uid: "1.2.840.10008.5.1.4.1.1.481.5".to_owned(),
            plan_label: sop.to_owned(),
            plan_name: String::new(),
            num_tx_beams: Some(2),
            referenced_rtstruct_uid: ss.map(str::to_owned),
            plan_date: String::new(),
            plan_time: String::new(),
        }
    }

    fn ss(sop: &str) -> RtStructInfo {
        RtStructInfo {
            sop_uid: sop.to_owned(),
            study_uid: "ST".to_owned(),
            series_uid: format!("SE.{sop}"),
            sop_class_uid: "1.2.840.10008.5.1.4.1.1.481.3".to_owned(),
            ss_label: sop.to_owned(),
            num_rois: 3,
            ss_date: String::new(),
            ss_time: String::new(),
            referenced_images: Arc::from(Vec::new()),
        }
    }

    fn dose(sop: &str, plan: &str, summation: &str) -> RtDoseInfo {
        RtDoseInfo {
            sop_uid: sop.to_owned(),
            study_uid: "ST".to_owned(),
            series_uid: format!("SE.{sop}"),
            sop_class_uid: "1.2.840.10008.5.1.4.1.1.481.2".to_owned(),
            dose_comment: String::new(),
            dose_type: "PHYSICAL".to_owned(),
            dose_summation_type: summation.to_owned(),
            referenced_plan_uid: Some(plan.to_owned()),
            referenced_rtstruct_uid: None,
            referenced_beam_number: None,
            frame_of_reference_uid: String::new(),
            extent_mm: None,
            grid: None,
            dose_units: String::new(),
            encoding: crate::model::DoseEncoding::RtDose,
            content_label: String::new(),
        }
    }

    /// Plans P1..P3 without a structure set, plus `doses`. The plans' details
    /// are in hand, so only previews are at stake.
    fn work(doses: &[RtDoseInfo]) -> WorkingSet {
        let mut work = WorkingSet::default();
        for uid in ["P1", "P2", "P3"] {
            work.plans.insert(uid.to_owned(), plan(uid, None));
        }
        with_details(&mut work, &["P1", "P2", "P3"]);
        for d in doses {
            work.doses.insert(d.sop_uid.clone(), d.clone());
        }
        work
    }

    /// Mark these objects' details as collected (the kind does not matter to
    /// `jobs`).
    fn with_details(work: &mut WorkingSet, uids: &[&str]) {
        for uid in uids {
            work.details.insert(
                (*uid).to_owned(),
                Arc::new(RtObjectDetail::Struct(crate::model::RtStructDetail {
                    rois: Vec::new(),
                })),
            );
        }
    }

    fn sops(jobs: Vec<Job>) -> Vec<String> {
        jobs.into_iter()
            .map(|j| match j {
                Job::Plan(p) => format!("plan:{}", p.sop_uid),
                Job::Struct(s) => format!("ss:{}", s.sop_uid),
                Job::Dose(d) => d.sop_uid,
            })
            .collect()
    }

    fn img() -> Arc<ThumbImage> {
        Arc::new(ThumbImage {
            rgba: Vec::new(),
            w: 0,
            h: 0,
        })
    }

    /// One dose per bundle, the one the card shows: never the beam doses of
    /// a plan that has a plan dose.
    #[test]
    fn only_each_bundles_anchor_dose_is_fetched() {
        let w = work(&[
            dose("D1-beam1", "P1", "BEAM"),
            dose("D1-plan", "P1", "PLAN"),
            dose("D1-beam2", "P1", "BEAM"),
            dose("D2-beam", "P2", "BEAM"),
        ]);
        let mut got = sops(jobs(&w));
        got.sort();
        assert_eq!(got, ["D1-plan", "D2-beam"]);
    }

    /// A bundle whose card already has a dose preview, or whose dose is
    /// known to be undrawable, costs no transfer.
    #[test]
    fn bundles_with_a_preview_or_an_undrawable_dose_are_skipped() {
        let mut w = work(&[
            dose("D1", "P1", "PLAN"),
            dose("D2-plan", "P2", "PLAN"),
            dose("D2-beam", "P2", "BEAM"),
            dose("D3", "P3", "PLAN"),
        ]);
        // Even a non-anchor dose's preview covers the card.
        w.previews.insert("D2-beam".to_owned(), img());
        w.unrenderable.insert("D3".to_owned());
        assert_eq!(sops(jobs(&w)), ["D1"]);
    }

    /// The structure set comes before its dose, for the contours drawn over
    /// it — even when its own outline preview is cached.
    #[test]
    fn a_dose_bundles_structure_set_is_fetched_first() {
        let mut w = work(&[dose("D1", "P1", "PLAN")]);
        w.plans.insert("P1".to_owned(), plan("P1", Some("SS1")));
        w.structs.insert("SS1".to_owned(), ss("SS1"));
        w.previews.insert("SS1".to_owned(), img());
        assert_eq!(sops(jobs(&w)), ["ss:SS1", "D1"]);

        // Outlines and detail already in hand: only the dose.
        w.outlines
            .insert("SS1".to_owned(), preview::StructOutlines::default());
        with_details(&mut w, &["SS1"]);
        assert_eq!(sops(jobs(&w)), ["D1"]);
    }

    /// A structure set on its own is fetched for its outline preview, unless
    /// that is cached or known to be empty.
    #[test]
    fn a_lone_structure_set_needs_its_outline_preview() {
        let mut w = WorkingSet::default();
        for uid in ["SS1", "SS2", "SS3"] {
            w.structs.insert(uid.to_owned(), ss(uid));
        }
        w.previews.insert("SS2".to_owned(), img());
        w.unrenderable.insert("SS3".to_owned());
        with_details(&mut w, &["SS1", "SS2", "SS3"]);
        assert_eq!(sops(jobs(&w)), ["ss:SS1"]);
    }

    /// A fully drawn card still has its plan and structure set fetched for
    /// the tree when their details are missing — caches written before details
    /// existed must fill in. Plans come first.
    #[test]
    fn missing_details_are_fetched_even_for_a_drawn_card() {
        let mut w = WorkingSet::default();
        w.plans.insert("P1".to_owned(), plan("P1", Some("SS1")));
        w.structs.insert("SS1".to_owned(), ss("SS1"));
        let d = dose("D1", "P1", "PLAN");
        w.doses.insert("D1".to_owned(), d);
        w.previews.insert("D1".to_owned(), img());
        assert_eq!(sops(jobs(&w)), ["plan:P1", "ss:SS1"]);

        with_details(&mut w, &["P1", "SS1"]);
        assert!(jobs(&w).is_empty(), "everything in hand: nothing to do");
    }

    /// Two plans sharing a structure set queue it once.
    #[test]
    fn a_shared_structure_set_is_queued_once() {
        let mut w = WorkingSet::default();
        w.plans.insert("P1".to_owned(), plan("P1", Some("SS1")));
        w.plans.insert("P2".to_owned(), plan("P2", Some("SS1")));
        w.structs.insert("SS1".to_owned(), ss("SS1"));
        w.previews.insert("SS1".to_owned(), img());
        assert_eq!(sops(jobs(&w)), ["plan:P1", "plan:P2", "ss:SS1"]);
    }
}
