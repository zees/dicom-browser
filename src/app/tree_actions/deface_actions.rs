//! The defacing hand-off between MPR viewers and the anonymize tab (plan-57
//! §6). The anonymize tab is the hub; viewers author geometry for it. Both
//! sides address each other by [`TabId`] — positions shift when a tab closes.

use crate::app::spawn::spawn_stream;
use std::sync::Arc;

use crate::model::deface::DefaceSpec;
use crate::ui::anonymize_tab::DefineRequest;
use crate::ui::mpr_viewer::MprViewer;

use super::super::DicomBrowserApp;
use super::super::series_worker::decode_series_frames;
use super::super::types::{TabContent, TabId, ViewerTabInit};
use super::viewer_open::patient_info_of;

impl DicomBrowserApp {
    /// Open (or bring forward) the MPR viewer of image series `(pi, si, ri)` of
    /// the active browser tab. Returns the viewer's tab index. A newly opened
    /// tab starts in the stack grid when `start_in_grid`; an already open one
    /// keeps the view it shows.
    pub(in crate::app) fn open_series_mpr(
        &mut self,
        pi: usize,
        si: usize,
        ri: usize,
        start_in_grid: bool,
    ) -> Option<usize> {
        let (Some(study), Some(series)) = (
            self.browser().study(pi, si),
            self.browser().series(pi, si, ri),
        ) else {
            self.tree_node_gone();
            return None;
        };
        let head = SeriesHead {
            study_uid: study.study_instance_uid.clone(),
            series_uid: series.series_instance_uid.clone(),
            description: series.series_description.clone(),
            date: series.series_date.clone(),
            time: series.series_time.clone(),
            modality: series.modality.clone(),
            // Use the known count if instances are already loaded; otherwise 0
            // (updated as frames arrive).
            total_instances: series.instances.len(),
        };
        self.open_mpr_on(pi, head, start_in_grid)
    }

    /// Open (or bring forward) the MPR viewer of a series of patient `pi` of
    /// the active browser tab. The series need not be in the tree: a study
    /// loads its series list only when expanded, and the viewer streams from
    /// the backend by UID either way.
    fn open_mpr_on(&mut self, pi: usize, head: SeriesHead, start_in_grid: bool) -> Option<usize> {
        let backend = Arc::clone(self.browser().backend.as_ref()?);
        let SeriesHead {
            study_uid,
            series_uid,
            description: series_desc,
            date: series_date,
            time: series_time,
            modality,
            total_instances,
        } = head;

        // Deduplicate by series UID, across every viewer a series can be in:
        // a series converted to the radial viewer is still that series.
        let already_open = self.series_tab_open(&series_uid);
        if let Some(idx) = already_open {
            self.active_tab = idx;
            self.show_viewer = true;
            return Some(idx);
        }

        let tab_label = if series_desc.is_empty() {
            modality.clone()
        } else {
            series_desc.clone()
        };
        let Some(patient) = self.browser().patient(pi) else {
            self.tree_node_gone();
            return None;
        };
        let mut mpr_viewer = MprViewer::new(patient_info_of(patient));
        // The series-metadata modality is also a fine hint for the
        // streaming-build path; the worker will also send a
        // SeriesViewerModality message but seeding here avoids the
        // race when the build kicks off before the message lands.
        if !modality.is_empty() {
            mpr_viewer.pending.modality = Some(modality.clone());
        }
        if !series_desc.is_empty() {
            mpr_viewer.series_description = Some(series_desc.clone());
        }
        mpr_viewer.series_date = series_date;
        mpr_viewer.series_time = series_time;
        if start_in_grid {
            mpr_viewer.start_in_grid();
        }

        let (tab_idx, tab_id) = self.push_tab(ViewerTabInit {
            origin_address: self.active_origin_address(),
            group: self.patient_group(pi),
            label: tab_label,
            detail: None,
            content: TabContent::Mpr {
                series_uid: series_uid.clone(),
                viewer: Box::new(mpr_viewer),
                loading: true,
                total_frames: 0,
                retrieved_instances: 0,
                total_instances,
                reg_sop_uid: None,
            },
        });
        self.active_tab = tab_idx;
        self.show_viewer = true;

        spawn_stream("decode_series_frames", self.worker(), move |w| {
            decode_series_frames(backend, study_uid, series_uid, tab_id, w);
        });
        Some(tab_idx)
    }

    /// *Define in viewer* / *Preview* / *Define here instead* on a coverage
    /// row: open a viewer on that series, in the browser tab the anonymize
    /// tab came from, pointed at the anonymize tab.
    pub(in crate::app) fn open_deface_viewer(
        &mut self,
        anon_tab_idx: usize,
        request: DefineRequest,
    ) {
        let Some((target, browser_id)) =
            self.instance_tabs
                .get(anon_tab_idx)
                .and_then(|t| match &t.content {
                    TabContent::Anonymize { browser_id, .. } => Some((t.id, *browser_id)),
                    _ => None,
                })
        else {
            return;
        };
        let Some(bi) = self.browser_idx_by_id(browser_id) else {
            self.status = "The browser tab this scope came from is closed.".to_owned();
            return;
        };
        // The scope tree fetches series on its own, so a series it lists may
        // be missing from a browser study that was never expanded. Fall back
        // to the study and open the viewer from what the coverage row knows.
        let located = match self.locate_series(bi, &request.study_uid, &request.series_uid) {
            Some((pi, si, ri)) => Some((pi, Some((si, ri)))),
            None => self
                .locate_study_in(bi, &request.study_uid)
                .map(|(pi, _)| (pi, None)),
        };
        let Some((pi, at)) = located else {
            self.status = format!(
                "The study of series {} is not in the browser tab's tree.",
                request.label
            );
            return;
        };
        let previous = self.active_browser;
        self.active_browser = bi;
        let opened = match at {
            // Defacing is authored in the MPR layout, never the grid.
            Some((si, ri)) => self.open_series_mpr(pi, si, ri, false),
            None => self.open_mpr_on(
                pi,
                SeriesHead {
                    study_uid: request.study_uid.clone(),
                    series_uid: request.series_uid.clone(),
                    description: request.description.clone(),
                    date: String::new(),
                    time: String::new(),
                    modality: request.modality.clone(),
                    total_instances: 0,
                },
                false,
            ),
        };
        self.active_browser = previous;
        let Some(idx) = opened else {
            self.status = "No active backend".to_owned();
            return;
        };
        if let Some(TabContent::Mpr { viewer, .. }) =
            self.instance_tabs.get_mut(idx).map(|t| &mut t.content)
        {
            viewer.show_mpr_layout();
            viewer.deface.attach(target, request.spec, request.preview);
            viewer.deface.offer_no_face = request.confirm_no_face;
        }
    }

    /// *Show in viewer*: bring the viewer that authored a frame forward.
    pub(in crate::app) fn show_tab_by_id(&mut self, id: TabId) {
        if let Some(idx) = self.tab_idx_by_id(id) {
            self.active_tab = idx;
            self.show_viewer = true;
        }
    }

    /// A viewer's *Use for anonymization* / *Anonymize study with
    /// defacing…*. With a target, the spec goes to that anonymize tab; without
    /// one, an anonymize tab is opened on the viewer's study and seeded.
    pub(in crate::app) fn deliver_deface_spec(
        &mut self,
        viewer_idx: usize,
        target: Option<TabId>,
        spec: DefaceSpec,
    ) {
        let Some(viewer_id) = self.instance_tabs.get(viewer_idx).map(|t| t.id) else {
            return;
        };
        if let Some(target) = target {
            match self.tab_by_id_mut(target).map(|t| &mut t.content) {
                Some(TabContent::Anonymize { viewer, .. }) => {
                    viewer.receive_deface_spec(spec, viewer_id);
                    self.status = "Defacing geometry sent to the anonymize tab.".to_owned();
                }
                _ => {
                    self.status = "The anonymize tab was closed.".to_owned();
                }
            }
            return;
        }

        // Open the study of the viewer's primary series.
        let Some(study_uid) = self
            .instance_tabs
            .get(viewer_idx)
            .and_then(|t| match &t.content {
                TabContent::Mpr { viewer, .. } => viewer
                    .native_instance_ref
                    .as_ref()
                    .map(|r| r.instance.study_uid.clone()),
                _ => None,
            })
        else {
            self.status = "The viewer's study is not known yet.".to_owned();
            return;
        };
        let Some((bi, pi, si)) = self.locate_study(&study_uid) else {
            self.status = "This study is not in any browser tab's tree.".to_owned();
            return;
        };
        let previous = self.active_browser;
        self.active_browser = bi;
        let before = self.instance_tabs.len();
        self.handle_anonymize(pi, Some(si), None, None);
        self.active_browser = previous;
        if self.instance_tabs.len() <= before {
            return;
        }
        let new_idx = self.instance_tabs.len() - 1;
        let new_id = self.instance_tabs[new_idx].id;
        if let TabContent::Anonymize { viewer, .. } = &mut self.instance_tabs[new_idx].content {
            viewer.seed_deface(spec, viewer_id);
        }
        if let Some(TabContent::Mpr { viewer, .. }) =
            self.tab_by_id_mut(viewer_id).map(|t| &mut t.content)
        {
            viewer.deface.target = Some(new_id);
        }
    }

    /// A viewer's *Confirm: no face* (Strict): hand it to the anonymize tab
    /// that asked for it.
    pub(in crate::app) fn deliver_no_face(
        &mut self,
        viewer_idx: usize,
        target: TabId,
        for_uid: String,
    ) {
        let Some(viewer_id) = self.instance_tabs.get(viewer_idx).map(|t| t.id) else {
            return;
        };
        match self.tab_by_id_mut(target).map(|t| &mut t.content) {
            Some(TabContent::Anonymize { viewer, .. }) => {
                viewer.confirm_no_face(for_uid, viewer_id);
                self.status = "Confirmed in the anonymize tab: no face in this frame.".to_owned();
            }
            _ => {
                self.status = "The anonymize tab was closed.".to_owned();
            }
        }
    }

    /// `(pi, si, ri)` of a series in browser tab `bi`, by UID.
    fn locate_series(
        &self,
        bi: usize,
        study_uid: &str,
        series_uid: &str,
    ) -> Option<(usize, usize, usize)> {
        for (pi, p) in self.browser_tabs[bi].patients.iter().enumerate() {
            for (si, st) in p.studies.iter().enumerate() {
                if st.study_instance_uid != study_uid {
                    continue;
                }
                if let Some(ri) = st
                    .series
                    .iter()
                    .position(|s| s.series_instance_uid == series_uid)
                {
                    return Some((pi, si, ri));
                }
            }
        }
        None
    }

    /// `(pi, si)` of a study in browser tab `bi`, by UID.
    fn locate_study_in(&self, bi: usize, study_uid: &str) -> Option<(usize, usize)> {
        self.browser_tabs[bi]
            .patients
            .iter()
            .enumerate()
            .find_map(|(pi, p)| {
                p.studies
                    .iter()
                    .position(|s| s.study_instance_uid == study_uid)
                    .map(|si| (pi, si))
            })
    }

    /// `(browser, pi, si)` of a study, preferring the active browser tab.
    fn locate_study(&self, study_uid: &str) -> Option<(usize, usize, usize)> {
        std::iter::once(self.active_browser)
            .chain((0..self.browser_tabs.len()).filter(|&b| b != self.active_browser))
            .find_map(|bi| {
                self.locate_study_in(bi, study_uid)
                    .map(|(pi, si)| (bi, pi, si))
            })
    }
}

/// What an MPR tab needs to know about its series up front.
struct SeriesHead {
    study_uid: String,
    series_uid: String,
    description: String,
    date: String,
    time: String,
    modality: String,
    total_instances: usize,
}
