//! Registered image sets on an RT bundle tab (plan-52).
//!
//! The Patient Overview already knows which series are registered to which:
//! its registration scan (plan-44) lays them out as trees. A bundle tab (an MPR
//! tab keyed `RTSTRUCT:{sop}` or `RTDOSE:{sop}`) takes the tree that holds its
//! CT and offers every other image set in it as the background, each placed by
//! the transform composed along the tree path.
//!
//! The list is rebuilt whenever its inputs change — the bundle opens, the
//! overview's rows or registrations land or refresh, the RT bundle scan lands —
//! and the viewer keeps load state and selection across rebuilds by series UID.
//! A set's volume loads only when it is selected, on its own thread, from the
//! overview's backend.

use crate::app::types::TabId;
use std::collections::HashMap;
use std::sync::{Arc, mpsc};

use log::{debug, warn};

use crate::backend::DicomBackend;
use crate::dicomhelper::datetime::format_dicom_datetime;
use crate::model::matrix4::identity4;
use crate::model::{
    ImageSetCandidate, RtBundle, RtBundlePhase, SeriesOverviewPhase, SeriesPreviewRow,
    build_forest, registered_image_sets,
};
use crate::ui::mpr_viewer::{
    BaseImageSet, BaseSetState, BundleImageSets, BundleImageSetsStatus, LoadedBaseSet,
};

use super::DicomBrowserApp;
use super::types::{TabContent, TabGroup, TaskResult};

const KEY_RTSTRUCT: &str = "RTSTRUCT:";
const KEY_RTDOSE: &str = "RTDOSE:";

/// Load one alternate image set's volume and report `BaseImageSetLoaded`.
pub(super) fn load_base_image_set(
    backend: Arc<dyn DicomBackend>,
    study_uid: String,
    series_uid: String,
    tab_id: TabId,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
) {
    std::thread::spawn(move || {
        let result =
            super::reg_worker::build_series_volume(backend, &study_uid, &series_uid).map(|sv| {
                LoadedBaseSet {
                    volume: sv.volume,
                    iop: sv.iop,
                    wc: sv.wc,
                    ww: sv.ww,
                }
            });
        if let Err(e) = &result {
            warn!("[images] image set {series_uid}: {e}");
        }
        if tx
            .send(TaskResult::BaseImageSetLoaded {
                tab_id,
                series_uid,
                result,
            })
            .is_ok()
        {
            ctx.request_repaint();
        }
    });
}

/// The overview's view of one patient, borrowed for a rebuild.
struct OverviewView<'a> {
    rows: &'a [SeriesPreviewRow],
    links: &'a [crate::model::RegLink],
    scanning: bool,
    bundles: Option<(&'a [RtBundle], bool)>,
}

impl DicomBrowserApp {
    /// Mark `tab_id` as an RT bundle tab fed by the Patient Overview of
    /// browser tab `browser_id`, and fill its Images pane.
    pub(super) fn attach_bundle_image_sets(&mut self, tab_id: TabId, browser_id: u64) {
        let Some(tab) = self.tab_by_id_mut(tab_id) else {
            return;
        };
        let TabContent::Mpr { viewer, .. } = &mut tab.content else {
            return;
        };
        if viewer.bundle_image_sets.is_none() {
            viewer.bundle_image_sets = Some(BundleImageSets {
                browser_id,
                status: BundleImageSetsStatus::NoOverview,
            });
        }
        let group = tab.group.clone();
        self.refresh_bundle_image_sets(&group, browser_id);
    }

    /// Rebuild the Images list of every bundle tab of the overview at
    /// `overview`, after its rows, registrations or bundles changed.
    pub(super) fn refresh_bundle_image_sets_for_overview(&mut self, overview: TabId) {
        let Some(tab) = self.tab_by_id(overview) else {
            return;
        };
        let TabContent::PatientOverview { browser_id, .. } = &tab.content else {
            return;
        };
        let (group, browser_id) = (tab.group.clone(), *browser_id);
        self.refresh_bundle_image_sets(&group, browser_id);
    }

    /// Rebuild the Images list of every bundle tab of `group` opened from
    /// browser tab `browser_id`.
    pub(super) fn refresh_bundle_image_sets(&mut self, group: &TabGroup, browser_id: u64) {
        let bundle_tabs: Vec<usize> = self
            .instance_tabs
            .iter()
            .enumerate()
            .filter(|(_, t)| t.group.same_tab(group))
            .filter_map(|(i, t)| match &t.content {
                TabContent::Mpr { viewer, .. }
                    if viewer
                        .bundle_image_sets
                        .is_some_and(|b| b.browser_id == browser_id) =>
                {
                    Some(i)
                }
                _ => None,
            })
            .collect();
        if bundle_tabs.is_empty() {
            return;
        }

        let overview = self.instance_tabs.iter().find_map(|t| match &t.content {
            TabContent::PatientOverview {
                viewer,
                browser_id: owner,
                ..
            } if *owner == browser_id && t.group.same_tab(group) => Some(viewer),
            _ => None,
        });
        let Some(view) = overview.map(|o| OverviewView {
            rows: o.series.as_ref().map_or(&[][..], |s| &s.rows),
            links: o
                .series
                .as_ref()
                .map_or(&[][..], |s| &s.registrations.links),
            scanning: o
                .series
                .as_ref()
                .is_none_or(|s| s.registrations.scanning || s.phase != SeriesOverviewPhase::Ready),
            bundles: o.rt_bundles.as_ref().map(|b| {
                (
                    &b.bundles[..],
                    matches!(b.phase, RtBundlePhase::Complete | RtBundlePhase::Error(_)),
                )
            }),
        }) else {
            for i in bundle_tabs {
                if let TabContent::Mpr { viewer, .. } = &mut self.instance_tabs[i].content
                    && let Some(b) = viewer.bundle_image_sets.as_mut()
                {
                    // Keep a list already built; just say where it came from.
                    if viewer.alt_bases.is_empty() {
                        b.status = BundleImageSetsStatus::NoOverview;
                    }
                }
            }
            return;
        };

        // `rows` is newest first, the order the Series Overview builds with.
        let order: Vec<&str> = view
            .rows
            .iter()
            .map(|r| r.series_instance_uid.as_str())
            .collect();
        let forest = build_forest(view.links, &order);
        let rows: HashMap<&str, &SeriesPreviewRow> = view
            .rows
            .iter()
            .map(|r| (r.series_instance_uid.as_str(), r))
            .collect();

        let mut updates: Vec<(usize, Vec<BaseImageSet>, BundleImageSetsStatus)> = Vec::new();
        for i in bundle_tabs {
            let TabContent::Mpr { series_uid, .. } = &self.instance_tabs[i].content else {
                continue;
            };
            let anchor = view
                .bundles
                .and_then(|(bundles, _)| bundle_for_tab(bundles, series_uid))
                .map(bundle_anchor);
            let bundles_done = view.bundles.is_some_and(|(_, done)| done);
            let candidates = anchor.as_ref().and_then(|(series, frame)| {
                registered_image_sets(&forest, series.as_deref().unwrap_or(""), frame.as_deref())
            });
            let sets: Vec<BaseImageSet> = candidates
                .unwrap_or_default()
                .into_iter()
                .map(|c| base_set_from(c, &rows))
                .collect();
            let status = if view.scanning || (anchor.is_none() && !bundles_done) {
                BundleImageSetsStatus::Scanning
            } else {
                BundleImageSetsStatus::Listed
            };
            updates.push((i, sets, status));
        }

        for (i, sets, status) in updates {
            if let TabContent::Mpr { viewer, .. } = &mut self.instance_tabs[i].content {
                if let Some(b) = viewer.bundle_image_sets.as_mut() {
                    b.status = status;
                }
                let n = sets.len();
                viewer.update_bundle_image_sets(sets);
                debug!("[images] bundle tab {i}: {n} registered image set(s), {status:?}");
            }
        }
    }

    /// Start loading the image set an Images selection on `tab_id` asked
    /// for. The volume comes from the bundle's Patient Overview backend.
    pub(super) fn start_base_set_load(
        &mut self,
        tab_id: TabId,
        study_uid: String,
        series_uid: String,
        ctx: &egui::Context,
    ) {
        let Some(backend) = self.bundle_backend(tab_id) else {
            let why = "the Patient Overview whose archive holds this image set is closed";
            self.on_base_image_set_loaded(tab_id, series_uid, Err(why.to_owned()));
            return;
        };
        self.status = "Loading image set…".to_owned();
        load_base_image_set(
            backend,
            study_uid,
            series_uid,
            tab_id,
            self.task_tx.clone(),
            ctx.clone(),
        );
    }

    /// The backend of the Patient Overview the RT bundle tab `tab_id` was
    /// opened from — the archive its bundle was read from. `None` when the tab
    /// is not a bundle tab or that overview has been closed.
    pub(super) fn bundle_backend(&self, tab_id: TabId) -> Option<Arc<dyn DicomBackend>> {
        let tab = self.tab_by_id(tab_id)?;
        let TabContent::Mpr { viewer, .. } = &tab.content else {
            return None;
        };
        let id = viewer.bundle_image_sets.map(|b| b.browser_id)?;
        self.instance_tabs.iter().find_map(|t| match &t.content {
            TabContent::PatientOverview {
                backend,
                browser_id: owner,
                ..
            } if *owner == id && t.group.same_tab(&tab.group) => Some(Arc::clone(backend)),
            _ => None,
        })
    }

    pub(super) fn on_base_image_set_loaded(
        &mut self,
        tab_id: TabId,
        series_uid: String,
        result: Result<LoadedBaseSet, String>,
    ) {
        let Some(tab) = self.tab_by_id_mut(tab_id) else {
            return;
        };
        let TabContent::Mpr { viewer, .. } = &mut tab.content else {
            return;
        };
        match viewer.apply_base_set_loaded(&series_uid, result) {
            Some(Ok(())) => self.status = "Image set loaded".to_owned(),
            Some(Err(e)) => self.status = format!("Could not load the image set: {e}"),
            None => {} // the tab moved on
        }
    }
}

/// The bundle a tab shows, by its `RTSTRUCT:` / `RTDOSE:` key.
fn bundle_for_tab<'a>(bundles: &'a [RtBundle], key: &str) -> Option<&'a RtBundle> {
    if let Some(sop) = key.strip_prefix(KEY_RTSTRUCT) {
        bundles
            .iter()
            .find(|b| b.structure_set.as_ref().is_some_and(|s| s.sop_uid == sop))
    } else if let Some(sop) = key.strip_prefix(KEY_RTDOSE) {
        bundles
            .iter()
            .find(|b| b.doses.iter().any(|d| d.sop_uid == sop))
    } else {
        None
    }
}

/// `(image series, frame of reference)` a bundle stands on: the series its
/// structure set references most, and its doses' frame. A dose-only bundle
/// has no series and anchors through the frame alone.
fn bundle_anchor(bundle: &RtBundle) -> (Option<String>, Option<String>) {
    let series = bundle.structure_set.as_ref().and_then(|ss| {
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for r in ss.referenced_images.iter() {
            *counts.entry(r.series_uid.as_str()).or_default() += 1;
        }
        counts
            .into_iter()
            .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(a.0)))
            .map(|(s, _)| s.to_owned())
    });
    let frame = bundle
        .doses
        .iter()
        .map(|d| d.frame_of_reference_uid.as_str())
        .find(|f| !f.is_empty())
        .map(str::to_owned);
    (series, frame)
}

/// The viewer's entry for one candidate, labelled from its overview row.
fn base_set_from(c: ImageSetCandidate, rows: &HashMap<&str, &SeriesPreviewRow>) -> BaseImageSet {
    let row = rows.get(c.series_uid.as_str());
    let modality = row.map(|r| r.modality.clone()).unwrap_or_default();
    let description = row
        .map(|r| r.series_description.clone())
        .unwrap_or_default();
    let date = row
        .map(|r| format_dicom_datetime(&r.series_date, &r.series_time))
        .unwrap_or_default();
    let label = [modality.as_str(), description.as_str(), date.as_str()]
        .iter()
        .filter(|s| !s.trim().is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join(" · ");

    let mut details = vec![
        ("Modality".to_owned(), modality),
        ("Description".to_owned(), description),
        ("Date".to_owned(), date),
    ];
    let placement = if c.path_regs.is_empty() {
        "same frame of reference".to_owned()
    } else {
        format!("registered through {} REG(s)", c.path_regs.len())
    };
    details.push(("Placement".to_owned(), placement));
    for (k, reg) in c.path_regs.iter().enumerate() {
        let name = if reg.label.is_empty() {
            reg.sop_uid.clone()
        } else {
            reg.label.clone()
        };
        let when = format_dicom_datetime(&reg.date, &reg.time);
        details.push((
            format!("REG {}", k + 1),
            format!("{name} ({}, {when})", reg.kind.label()),
        ));
    }

    let (to_ref_inv, unplaceable) = match c.to_ref_inv {
        Ok(m) => (m, None),
        Err(why) => (identity4(), Some(why.reason().to_owned())),
    };
    BaseImageSet {
        label: if label.is_empty() {
            c.series_uid.clone()
        } else {
            label
        },
        study_uid: row
            .map(|r| r.study_instance_uid.clone())
            .unwrap_or_default(),
        series_uid: c.series_uid,
        depth: c.depth,
        details,
        to_ref_inv,
        unplaceable,
        on_demand: true,
        state: BaseSetState::NotLoaded,
    }
}
