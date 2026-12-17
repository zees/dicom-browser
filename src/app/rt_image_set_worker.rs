//! Opens an RT Image series in the RT Image set viewer and fills it (plan-87).
//!
//! The whole objects are retrieved: here the header *is* the payload (the
//! Exposure Sequence, the beam reference, the angles), so a stop-tag fetch
//! would not do. Each object is decoded and parsed on this worker, together
//! with its filmstrip thumbnail, and sent as it arrives. This is not the
//! streamed-frame path — nothing here sends `SeriesViewerTotal` /
//! `SeriesViewerDone` or `MprVolumeReady`, and no volume is ever built.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use dicom_dictionary_std::tags;

use super::DicomBrowserApp;
use super::spawn::{WorkerCtx, spawn_stream};
use super::tab_ids::CancelOnDrop;
use super::types::{PatientTag, TabContent, TabGroup, TabId, TaskResult, ViewerTabInit};
use crate::backend::DicomBackend;
use crate::dicomhelper::read::prim_str;
use crate::ui::mpr_viewer::PatientInfo;
use crate::ui::rt_image_viewer::{RtImageSetItem, RtImageViewer, make_thumbnail};

/// More images than this is unusual for an RT Image series; logged, not
/// capped (plan-87 §2).
const MANY_IMAGES: usize = 200;

/// What an RT Image set tab is opened from.
pub(super) struct RtImageSetOpen {
    pub backend: Arc<dyn DicomBackend>,
    pub group: TabGroup,
    pub patient: PatientInfo,
    pub study_uid: String,
    pub series_uid: String,
    pub label: String,
    pub description: Option<String>,
}

impl DicomBrowserApp {
    /// *View RT Images* on series `(pi, si, ri)` of the active browser tab.
    pub(in crate::app) fn open_rt_image_set(&mut self, pi: usize, si: usize, ri: usize) {
        let Some(backend) = self.browser().backend.as_ref().map(Arc::clone) else {
            self.status = "No active backend".to_owned();
            return;
        };
        let (Some(patient), Some(study), Some(series)) = (
            self.browser().patient(pi),
            self.browser().study(pi, si),
            self.browser().series(pi, si, ri),
        ) else {
            self.tree_node_gone();
            return;
        };
        let description = Some(series.series_description.clone()).filter(|d| !d.is_empty());
        let open = RtImageSetOpen {
            backend,
            group: self.patient_group(pi),
            patient: super::tree_actions::patient_info_from_tag(&PatientTag::from_patient(patient)),
            study_uid: study.study_instance_uid.clone(),
            series_uid: series.series_instance_uid.clone(),
            label: description.clone().unwrap_or_else(|| "RTIMAGE".to_owned()),
            description,
        };
        if let Some(idx) = self.series_tab_open(&open.series_uid) {
            self.active_tab = idx;
            self.show_viewer = true;
            return;
        }
        let tab_id = self.open_rt_image_set_tab(open);
        if let Some(idx) = self.tab_idx_by_id(tab_id) {
            self.active_tab = idx;
            self.show_viewer = true;
        }
    }

    /// Push the tab and start its worker. Does not dedup or focus: the tree
    /// entry and the workspace restore each do what they need first.
    pub(in crate::app) fn open_rt_image_set_tab(&mut self, open: RtImageSetOpen) -> TabId {
        let RtImageSetOpen {
            backend,
            group,
            patient,
            study_uid,
            series_uid,
            label,
            description,
        } = open;
        let viewer = RtImageViewer::new(patient, description);
        let (_, tab_id) = self.push_tab(ViewerTabInit {
            origin_address: self.active_origin_address(),
            group,
            label,
            detail: None,
            content: TabContent::RtImages {
                series_uid: series_uid.clone(),
                study_uid: study_uid.clone(),
                viewer: Box::new(viewer),
            },
        });
        let cancel = Arc::new(AtomicBool::new(false));
        self.tab_pending
            .workers
            .insert(tab_id, CancelOnDrop(Arc::clone(&cancel)));
        spawn_stream("rt-image-set", self.worker(), move |w| {
            load_rt_image_set(backend, study_uid, series_uid, tab_id, w, cancel);
        });
        tab_id
    }

    /// The open viewer tab of a series, whichever series viewer holds it —
    /// MPR, radial or RT Image set. A series is open at most once.
    pub(in crate::app) fn series_tab_open(&self, series_uid: &str) -> Option<usize> {
        self.instance_tabs.iter().position(|t| match &t.content {
            TabContent::Mpr { series_uid: u, .. }
            | TabContent::Radial { series_uid: u, .. }
            | TabContent::RtImages { series_uid: u, .. } => u == series_uid,
            _ => false,
        })
    }

    fn rt_image_viewer(&mut self, tab_id: TabId) -> Option<&mut RtImageViewer> {
        match &mut self.tab_by_id_mut(tab_id)?.content {
            TabContent::RtImages { viewer, .. } => Some(viewer),
            _ => None,
        }
    }

    pub(super) fn on_rt_image_set_total(&mut self, tab_id: TabId, total: usize) {
        if let Some(v) = self.rt_image_viewer(tab_id) {
            v.set_total(total);
        }
    }

    pub(super) fn on_rt_image_set_item(&mut self, tab_id: TabId, item: RtImageSetItem) {
        if let Some(v) = self.rt_image_viewer(tab_id) {
            v.push_item(item);
        }
    }

    pub(super) fn on_rt_image_set_failed(&mut self, tab_id: TabId, sop_uid: String, error: String) {
        if let Some(v) = self.rt_image_viewer(tab_id) {
            v.push_failed(sop_uid, error);
        }
    }

    pub(super) fn on_rt_image_set_done(&mut self, tab_id: TabId, error: Option<String>) {
        self.tab_pending.workers.remove(&tab_id);
        if let Some(err) = &error {
            self.status = format!("RT Images could not be retrieved: {err}");
        }
        if let Some(v) = self.rt_image_viewer(tab_id) {
            v.set_done(error);
        }
    }
}

/// Retrieve the series and decode each image as it arrives. Stops decoding
/// once `cancel` is set (the tab closed); the retrieval itself runs out.
fn load_rt_image_set(
    backend: Arc<dyn DicomBackend>,
    study_uid: String,
    series_uid: String,
    tab_id: TabId,
    wctx: &WorkerCtx,
    cancel: Arc<AtomicBool>,
) {
    let mut received = 0usize;
    let mut failed = 0usize;
    let result = backend.get_series_objects_with_total(
        &study_uid,
        &series_uid,
        &mut |total| {
            if total > MANY_IMAGES {
                tracing::warn!(images = total, "unusually large RT Image series");
            }
            wctx.send(TaskResult::RtImageSetTotal { tab_id, total });
        },
        &mut |obj| {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            received += 1;
            let sop_uid = prim_str(&obj, tags::SOP_INSTANCE_UID);
            let msg = match super::rtimage_worker::rt_image_from_object(&sop_uid, &obj) {
                Ok(image) => {
                    let thumb = make_thumbnail(&image);
                    TaskResult::RtImageSetItem {
                        tab_id,
                        item: Box::new(RtImageSetItem {
                            image: Arc::new(image),
                            thumb,
                        }),
                    }
                }
                Err(error) => {
                    failed += 1;
                    tracing::warn!(%error, "RT Image could not be decoded");
                    TaskResult::RtImageSetFailed {
                        tab_id,
                        sop_uid,
                        error,
                    }
                }
            };
            wctx.send(msg);
        },
    );
    tracing::info!(images = received, failed, "RT Image set loaded");
    let error = match result {
        Ok(()) => None,
        Err(e) => {
            tracing::warn!(error = %e, "RT Image set retrieval failed");
            Some(e.to_string())
        }
    };
    wctx.send(TaskResult::RtImageSetDone { tab_id, error });
}
