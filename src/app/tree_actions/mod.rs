mod anonymize_actions;
mod deface_actions;
mod delete_actions;
mod download_actions;
mod fhir_actions;
mod locator_actions;
mod patient_overview_open;
mod remote_open;
pub(in crate::app) use remote_open::retrieve_for_view;
mod rt_bundles;
mod scope_open;
mod selection_actions;
mod series_overview;
mod viewer_open;

pub(in crate::app) use patient_overview_open::{OVERVIEW_LABEL_STALE, overview_rt_bundles};
pub(in crate::app) use viewer_open::patient_info_from_tag;
mod zip_actions;

use std::sync::Arc;

use crate::backend::LoadState;
use crate::backend::references::RefsLoadState;
use crate::model::RtDoseInfo;
use crate::ui::attribute_editor::AttributeEditorDialog;
use crate::ui::mpr_viewer::LoadedInstanceRef;
use crate::ui::structure_view::StructureViewContent;
use crate::ui::tree_view::{TreeAction, TreeSelection};

use super::DicomBrowserApp;
use super::dose_worker::{FirstImageGate, load_dose_selection};
use super::tree_update::StudyKey;
use super::types::{
    DiffSelection, DiffSource, SpecializedViewAction, TabContent, TaskResult, ViewerTabInit,
};

/// The instance-level action that opens `viewer` for one instance of a series.
/// `None` for the whole-series viewers, which are not addressed per instance.
fn per_instance_view_action(
    viewer: crate::backend::SeriesViewer,
    pi: usize,
    si: usize,
    ri: usize,
    ii: usize,
) -> Option<TreeAction> {
    use crate::backend::SeriesViewer;
    match viewer {
        SeriesViewer::ImageStack | SeriesViewer::Segmentation => None,
        SeriesViewer::StructureSet => Some(TreeAction::ViewRtStructureSet(pi, si, ri, ii)),
        SeriesViewer::Dose => Some(TreeAction::ViewDose { pi, si, ri, ii }),
        SeriesViewer::Registration => Some(TreeAction::ViewRegistration(pi, si, ri, ii)),
        SeriesViewer::KeyObject => Some(TreeAction::ViewKeyObjectSelection { pi, si, ri, ii }),
        // An RT Plan has two viewers; the MLC one is the primary.
        SeriesViewer::RtPlan => Some(TreeAction::ViewMlcLeaves { pi, si, ri, ii }),
    }
}

impl DicomBrowserApp {
    /// Process all tree actions produced by `tree_view::show_tree` in a single frame.
    pub(super) fn handle_tree_actions(&mut self, actions: Vec<TreeAction>, ui: &mut egui::Ui) {
        for action in actions {
            match action {
                TreeAction::InstanceActivated(pi, si, ri, ii) => {
                    self.open_remote_instance_view(pi, si, ri, ii, ui.ctx());
                }
                TreeAction::PreviewPdf(pi, si, ri, ii) => {
                    self.open_remote_pdf_view(pi, si, ri, ii, ui.ctx());
                }
                TreeAction::OpenPdfExternally(pi, si, ri, ii) => {
                    self.open_remote_pdf_externally(pi, si, ri, ii, ui.ctx());
                }
                TreeAction::SelectDiffBase(pi, si, ri, ii) => {
                    let base = self.make_diff_source(pi, si, ri, ii);
                    self.status = format!("Diff file A selected: {}", base.label());
                    self.diff_base = Some(base);
                }
                TreeAction::CompareWithDiffBase(pi, si, ri, ii) => {
                    let Some(base) = self.diff_base.clone() else {
                        self.status = "No diff file A selected yet. Right-click an instance and choose 'Set as Diff File A'.".to_owned();
                        continue;
                    };
                    let right = self.make_diff_source(pi, si, ri, ii);
                    self.open_diff_between(base, right, ui.ctx());
                }
                TreeAction::CompareWithOpenFile(pi, si, ri, ii, open_sop_uid) => {
                    let right = self.make_diff_source(pi, si, ri, ii);

                    if let Some(left) = self.find_open_diff_source_by_sop_uid(&open_sop_uid) {
                        self.open_diff_between(left, right, ui.ctx());
                        continue;
                    }

                    self.status = "Selected open file is no longer available for diff".to_owned();
                }
                TreeAction::ViewSeries(pi, si, ri) => {
                    let Some(_backend) = self.browser_tabs[self.active_browser].backend.as_ref()
                    else {
                        self.status = "No active backend".to_owned();
                        continue;
                    };
                    // Only an image stack can be decoded frame-by-frame into an
                    // MPR volume. Every other modality either has its own viewer
                    // (route to it) or none at all (say so instead of opening a
                    // tab that never finishes loading). The tree menu already
                    // offers the right entry — this is the guard for every other
                    // caller of the generic "open this series" action.
                    let series_modality =
                        self.browser_tabs[self.active_browser].patients[pi].studies[si].series[ri]
                            .modality
                            .clone();
                    match crate::backend::series_viewer(&series_modality) {
                        Some(crate::backend::SeriesViewer::ImageStack) => {}
                        Some(crate::backend::SeriesViewer::Segmentation) => {
                            // A Segmentation series is not a plain image stack —
                            // decoding its frames as images yields garbage. The
                            // SEG viewer reconstructs the segments and opens the
                            // underlying image set.
                            let study_uid = self.browser_tabs[self.active_browser].patients[pi]
                                .studies[si]
                                .study_instance_uid
                                .clone();
                            let series_uid = self.browser_tabs[self.active_browser].patients[pi]
                                .studies[si]
                                .series[ri]
                                .series_instance_uid
                                .clone();
                            self.open_seg_viewer(ui, pi, study_uid, series_uid);
                            continue;
                        }
                        Some(viewer) => {
                            // Per-instance viewer: usable without a pick only
                            // when the series holds exactly one instance.
                            let single = (self.browser_tabs[self.active_browser].patients[pi]
                                .studies[si]
                                .series[ri]
                                .instances
                                .len()
                                == 1)
                                .then(|| per_instance_view_action(viewer, pi, si, ri, 0))
                                .flatten();
                            match single {
                                Some(follow_up) => self.handle_tree_actions(vec![follow_up], ui),
                                None => {
                                    self.status = format!(
                                        "{series_modality} has no series-level viewer — pick an instance in the series context menu"
                                    );
                                }
                            }
                            continue;
                        }
                        None => {
                            // A document series previews its first PDF; the
                            // others stay in the tree (plan-63 §6 item 5).
                            let first_pdf = self.browser_tabs[self.active_browser].patients[pi]
                                .studies[si]
                                .series[ri]
                                .instances
                                .iter()
                                .position(|inst| {
                                    crate::dicomhelper::encapsulated_doc::is_encapsulated_pdf(
                                        &inst.sop_class_uid,
                                        None,
                                    )
                                });
                            match first_pdf {
                                Some(ii) => self.open_remote_pdf_view(pi, si, ri, ii, ui.ctx()),
                                None => {
                                    self.status = format!(
                                        "{series_modality} series cannot be viewed as an image"
                                    );
                                }
                            }
                            continue;
                        }
                    }
                    self.open_series_mpr(pi, si, ri, ui.ctx());
                }
                TreeAction::LoadSeries(pi, si) => {
                    if self.browser_tabs[self.active_browser].patients[pi].studies[si].load_state
                        == LoadState::Loading
                    {
                        continue; // already in flight
                    }
                    let Some(_backend) = self.browser_tabs[self.active_browser].backend.as_ref()
                    else {
                        self.status = "No active backend".to_owned();
                        continue;
                    };
                    self.browser_tabs[self.active_browser].patients[pi].studies[si].load_state =
                        LoadState::Loading;
                    let uid = self.browser_tabs[self.active_browser].patients[pi].studies[si]
                        .study_instance_uid
                        .clone();
                    let browser_id = self.browser_tabs[self.active_browser].id;
                    let query_gen = self.browser_tabs[self.active_browser].query_generation;
                    let tx = self.task_tx.clone();
                    let ctx = ui.ctx().clone();
                    let backend = Arc::clone(
                        self.browser_tabs[self.active_browser]
                            .backend
                            .as_ref()
                            .unwrap(),
                    );
                    let study =
                        StudyKey::of(&self.browser_tabs[self.active_browser].patients, pi, si);
                    std::thread::spawn(move || {
                        let tx_item = tx.clone();
                        let ctx_item = ctx.clone();
                        let result = backend.query_series_stream(&uid, &mut |series| {
                            let _ = tx_item.send(TaskResult::SeriesStreamItem {
                                browser_id,
                                query_gen,
                                study: study.clone(),
                                series,
                            });
                            ctx_item.request_repaint();
                        });
                        let _ = tx.send(TaskResult::SeriesStreamDone {
                            browser_id,
                            query_gen,
                            study,
                            result,
                        });
                        ctx.request_repaint();
                    });
                }
                TreeAction::LoadInstances(pi, si, ri) => {
                    if self.browser_tabs[self.active_browser].patients[pi].studies[si].series[ri]
                        .load_state
                        == LoadState::Loading
                    {
                        continue; // already in flight
                    }
                    let Some(_backend) = self.browser_tabs[self.active_browser].backend.as_ref()
                    else {
                        self.status = "No active backend".to_owned();
                        continue;
                    };
                    self.browser_tabs[self.active_browser].patients[pi].studies[si].series[ri]
                        .load_state = LoadState::Loading;
                    let study_uid = self.browser_tabs[self.active_browser].patients[pi].studies[si]
                        .study_instance_uid
                        .clone();
                    let series_uid =
                        self.browser_tabs[self.active_browser].patients[pi].studies[si].series[ri]
                            .series_instance_uid
                            .clone();
                    let modality = self.browser_tabs[self.active_browser].patients[pi].studies[si]
                        .series[ri]
                        .modality
                        .clone();
                    let browser_id = self.browser_tabs[self.active_browser].id;
                    let query_gen = self.browser_tabs[self.active_browser].query_generation;
                    let tx = self.task_tx.clone();
                    let ctx = ui.ctx().clone();
                    let backend = Arc::clone(
                        self.browser_tabs[self.active_browser]
                            .backend
                            .as_ref()
                            .unwrap(),
                    );
                    let study =
                        StudyKey::of(&self.browser_tabs[self.active_browser].patients, pi, si);
                    std::thread::spawn(move || {
                        let result = backend.query_instances(&study_uid, &series_uid, &modality);
                        let _ = tx.send(TaskResult::InstancesLoaded {
                            browser_id,
                            query_gen,
                            study,
                            series_uid,
                            search_gen: None,
                            result,
                        });
                        ctx.request_repaint();
                    });
                }
                TreeAction::OpenSearch { pi, si, ri, ii } => {
                    self.browser_tabs[self.active_browser].search.active = true;
                    // Move keyboard focus into the search field so the user can
                    // start typing immediately once the panel opens.
                    self.browser_tabs[self.active_browser].search.focus_request = true;
                    // Select the node the search was opened on so both the displayed
                    // attributes and the search scope (derived from the selection at
                    // search time) reflect it.
                    self.browser_tabs[self.active_browser].selection = TreeSelection {
                        patient_idx: Some(pi),
                        study_idx: si,
                        series_idx: ri,
                        instance_idx: ii,
                    };
                    self.show_structure_view = true;
                    self.browser_tabs[self.active_browser].structure_view_content =
                        StructureViewContent::QueryAttributes;
                }
                TreeAction::OpenTransMove { pi, si, ri, ii } => {
                    if let Some(spec) = self.build_trans_move_spec(pi, si, ri, ii) {
                        let Some(backend) = self.browser_tabs[self.active_browser].backend.as_ref()
                        else {
                            self.status = "No active backend to move from.".to_owned();
                            continue;
                        };
                        let first_addr = self
                            .address_bar
                            .history
                            .first()
                            .map(|c| c.address().to_owned());
                        self.trans_move_dialog.open_for(
                            spec,
                            crate::backend::trans_move::TransMoveSource::Backend(Arc::clone(
                                backend,
                            )),
                            first_addr.as_deref(),
                        );
                    } else {
                        self.status = "No active backend to move from.".to_owned();
                    }
                }
                TreeAction::LoadReferences(pi, si, ri, ii) => {
                    let Some(backend) = self.browser_tabs[self.active_browser]
                        .reference_backend
                        .clone()
                    else {
                        continue;
                    };
                    let sop_uid = self.browser_tabs[self.active_browser].patients[pi].studies[si]
                        .series[ri]
                        .instances[ii]
                        .sop_instance_uid
                        .clone();
                    // Skip if already loading or loaded.
                    if let Some(cached) = self.browser_tabs[self.active_browser]
                        .instance_refs
                        .get(&sop_uid)
                        && (cached.load_state == RefsLoadState::Loading
                            || cached.load_state == RefsLoadState::Loaded)
                    {
                        continue;
                    }
                    self.browser_tabs[self.active_browser]
                        .instance_refs
                        .entry(sop_uid.clone())
                        .or_default()
                        .load_state = RefsLoadState::Loading;
                    let browser_id = self.browser_tabs[self.active_browser].id;
                    let tx = self.task_tx.clone();
                    let ctx = ui.ctx().clone();
                    std::thread::spawn(move || {
                        let result = backend
                            .references_from(&sop_uid)
                            .and_then(|from| backend.references_to(&sop_uid).map(|to| (from, to)));
                        let _ = tx.send(TaskResult::ReferencesLoaded {
                            browser_id,
                            sop_uid,
                            result,
                        });
                        ctx.request_repaint();
                    });
                }
                TreeAction::ViewRegistration(pi, si, ri, ii) => {
                    self.open_remote_registration_view(pi, si, ri, ii, ui.ctx());
                }
                TreeAction::ViewMlcLeaves { pi, si, ri, ii } => {
                    if self.browser_tabs[self.active_browser].backend.is_none() {
                        self.status = "No active backend".to_owned();
                        continue;
                    }
                    let patient = &self.browser_tabs[self.active_browser].patients[pi];
                    let study = &patient.studies[si];
                    let series = &study.series[ri];
                    let instance = &series.instances[ii];
                    let (study_uid, series_uid, sop_uid, sop_class_uid) = (
                        study.study_instance_uid.clone(),
                        series.series_instance_uid.clone(),
                        instance.sop_instance_uid.clone(),
                        instance.sop_class_uid.clone(),
                    );
                    let backend = Arc::clone(
                        self.browser_tabs[self.active_browser]
                            .backend
                            .as_ref()
                            .unwrap(),
                    );
                    self.open_mlc_viewer(
                        ui.ctx(),
                        backend,
                        study_uid,
                        series_uid,
                        sop_uid,
                        sop_class_uid,
                        self.patient_group(pi),
                        None,
                    );
                    self.status = "Loading MLC leaves…".to_owned();
                }
                TreeAction::ViewDoseReferences { pi, si, ri, ii } => {
                    if self.browser_tabs[self.active_browser].backend.is_none() {
                        self.status = "No active backend".to_owned();
                        continue;
                    }
                    let patient = &self.browser_tabs[self.active_browser].patients[pi];
                    let study = &patient.studies[si];
                    let series = &study.series[ri];
                    let instance = &series.instances[ii];
                    let (study_uid, series_uid, sop_uid, sop_class_uid) = (
                        study.study_instance_uid.clone(),
                        series.series_instance_uid.clone(),
                        instance.sop_instance_uid.clone(),
                        instance.sop_class_uid.clone(),
                    );
                    self.open_dose_ref_viewer(
                        ui.ctx(),
                        study_uid,
                        series_uid,
                        sop_uid,
                        sop_class_uid,
                        self.patient_group(pi),
                    );
                    self.status = "Loading dose references…".to_owned();
                }
                TreeAction::ViewRtStructureSet(pi, si, ri, ii) => {
                    if self.browser_tabs[self.active_browser].backend.is_none() {
                        self.status = "No active backend".to_owned();
                        continue;
                    }
                    let patient = &self.browser_tabs[self.active_browser].patients[pi];
                    let study = &patient.studies[si];
                    let series = &study.series[ri];
                    let instance = &series.instances[ii];
                    let (study_uid, series_uid, sop_uid, sop_class_uid) = (
                        study.study_instance_uid.clone(),
                        series.series_instance_uid.clone(),
                        instance.sop_instance_uid.clone(),
                        instance.sop_class_uid.clone(),
                    );
                    self.open_rtstruct_viewer(
                        ui,
                        pi,
                        study_uid,
                        series_uid,
                        sop_uid,
                        sop_class_uid,
                    );
                }
                TreeAction::ViewSegmentation(pi, si, ri, _ii) => {
                    if self.browser_tabs[self.active_browser].backend.is_none() {
                        self.status = "No active backend".to_owned();
                        continue;
                    }
                    let patient = &self.browser_tabs[self.active_browser].patients[pi];
                    let study = &patient.studies[si];
                    let series = &study.series[ri];
                    let (study_uid, series_uid) = (
                        study.study_instance_uid.clone(),
                        series.series_instance_uid.clone(),
                    );
                    self.open_seg_viewer(ui, pi, study_uid, series_uid);
                }
                TreeAction::ViewDose { pi, si, ri, ii } => {
                    if self.browser_tabs[self.active_browser].backend.is_none() {
                        self.status = "No active backend".to_owned();
                        continue;
                    }
                    let patient = &self.browser_tabs[self.active_browser].patients[pi];
                    let study = &patient.studies[si];
                    let series = &study.series[ri];
                    let instance = &series.instances[ii];
                    // A dose opened straight from the tree has no bundle context:
                    // no plan, no structure set, no CT. It becomes the primary
                    // volume of its own tab (the dose-only bundle mode).
                    let dose = RtDoseInfo {
                        sop_uid: instance.sop_instance_uid.clone(),
                        study_uid: study.study_instance_uid.clone(),
                        series_uid: series.series_instance_uid.clone(),
                        sop_class_uid: instance.sop_class_uid.clone(),
                        dose_comment: String::new(),
                        dose_type: String::new(),
                        dose_summation_type: String::new(),
                        referenced_plan_uid: None,
                        referenced_rtstruct_uid: None,
                        referenced_beam_number: None,
                        frame_of_reference_uid: String::new(),
                        extent_mm: None,
                        grid: None,
                        dose_units: String::new(),
                        encoding: crate::model::DoseEncoding::RtDose,
                        content_label: String::new(),
                    };
                    let loaded_instance = LoadedInstanceRef {
                        label: "RTDOSE".to_owned(),
                        modality: "RTDOSE".to_owned(),
                        study_uid: dose.study_uid.clone(),
                        series_uid: dose.series_uid.clone(),
                        sop_uid: dose.sop_uid.clone(),
                        sop_class_uid: dose.sop_class_uid.clone(),
                    };
                    let tab_id = self.open_dose_viewer(pi, dose.sop_uid.clone(), true);
                    self.set_loaded_instances(tab_id, vec![loaded_instance]);

                    let tx = self.task_tx.clone();
                    let ctx = ui.ctx().clone();
                    let backend = Arc::clone(
                        self.browser_tabs[self.active_browser]
                            .backend
                            .as_ref()
                            .unwrap(),
                    );
                    std::thread::spawn(move || {
                        load_dose_selection(
                            backend,
                            vec![(0, dose)],
                            std::collections::HashMap::new(),
                            /* as_primary */ true,
                            None,
                            // The dose is the image; nothing to wait for.
                            FirstImageGate::open(),
                            tab_id,
                            tx,
                            ctx,
                        );
                    });
                    self.status = "Loading RT dose…".to_owned();
                }
                TreeAction::ViewKeyObjectSelection { pi, si, ri, ii } => {
                    if self.browser_tabs[self.active_browser].backend.is_none() {
                        self.status = "No active backend".to_owned();
                        continue;
                    }
                    let patient = &self.browser_tabs[self.active_browser].patients[pi];
                    let study = &patient.studies[si];
                    let series = &study.series[ri];
                    let instance = &series.instances[ii];
                    let (study_uid, series_uid, sop_uid, sop_class_uid) = (
                        study.study_instance_uid.clone(),
                        series.series_instance_uid.clone(),
                        instance.sop_instance_uid.clone(),
                        instance.sop_class_uid.clone(),
                    );
                    self.open_kos_viewer(ui, pi, study_uid, series_uid, sop_uid, sop_class_uid);
                }
                TreeAction::ViewRtStructureSetFromBundle {
                    pi,
                    study_uid,
                    series_uid,
                    sop_uid,
                    sop_class_uid,
                } => {
                    if self.browser_tabs[self.active_browser].backend.is_none() {
                        self.status = "No active backend".to_owned();
                        continue;
                    }
                    let inst = LoadedInstanceRef {
                        label: "RTSTRUCT".to_owned(),
                        modality: "RTSTRUCT".to_owned(),
                        study_uid: study_uid.clone(),
                        series_uid: series_uid.clone(),
                        sop_uid: sop_uid.clone(),
                        sop_class_uid: sop_class_uid.clone(),
                    };
                    let ss_sop = sop_uid.clone();
                    let tab_id = self.open_rtstruct_viewer(
                        ui,
                        pi,
                        study_uid,
                        series_uid,
                        sop_uid,
                        sop_class_uid,
                    );
                    self.set_loaded_instances(tab_id, vec![inst]);
                    self.set_rt_bundle_display_info(tab_id, None, None, Some(&ss_sop));
                }
                TreeAction::ViewRtPlan {
                    pi,
                    study_uid,
                    series_uid,
                    sop_uid,
                    sop_class_uid,
                    rtstruct_study_uid,
                    rtstruct_series_uid,
                    rtstruct_sop_uid,
                    rtstruct_sop_class_uid,
                    rt_image_locations,
                } => {
                    if self.browser_tabs[self.active_browser].backend.is_none() {
                        self.status = "No active backend".to_owned();
                        continue;
                    }
                    let (Some(ss_study), Some(ss_series), Some(ss_sop), Some(ss_cls)) = (
                        rtstruct_study_uid,
                        rtstruct_series_uid,
                        rtstruct_sop_uid,
                        rtstruct_sop_class_uid,
                    ) else {
                        self.status =
                            "RT Plan view requires a linked RT Structure Set with image data."
                                .to_owned();
                        continue;
                    };

                    let instances = vec![
                        LoadedInstanceRef {
                            label: "RTSTRUCT".to_owned(),
                            modality: "RTSTRUCT".to_owned(),
                            study_uid: ss_study.clone(),
                            series_uid: ss_series.clone(),
                            sop_uid: ss_sop.clone(),
                            sop_class_uid: ss_cls.clone(),
                        },
                        LoadedInstanceRef {
                            label: "RTPLAN".to_owned(),
                            modality: "RTPLAN".to_owned(),
                            study_uid: study_uid.clone(),
                            series_uid: series_uid.clone(),
                            sop_uid: sop_uid.clone(),
                            sop_class_uid: sop_class_uid.clone(),
                        },
                    ];
                    let plan_sop = sop_uid.clone();
                    let tab_id =
                        self.open_rtstruct_viewer(ui, pi, ss_study, ss_series, ss_sop, ss_cls);
                    self.spawn_rtplan_load(
                        ui,
                        study_uid,
                        series_uid,
                        sop_uid,
                        sop_class_uid,
                        tab_id,
                    );
                    self.set_loaded_instances(tab_id, instances);
                    self.set_rt_bundle_display_info(tab_id, Some(&plan_sop), None, None);
                    self.set_rt_image_locations(tab_id, rt_image_locations);
                }
                TreeAction::ViewRtDose {
                    pi,
                    study_uid,
                    series_uid,
                    sop_uid,
                    sop_class_uid,
                    initial_dose_sop_uids,
                    rtplan_study_uid,
                    rtplan_series_uid,
                    rtplan_sop_uid,
                    rtplan_sop_class_uid,
                    rtstruct_study_uid,
                    rtstruct_series_uid,
                    rtstruct_sop_uid,
                    rtstruct_sop_class_uid,
                    rt_image_locations,
                } => {
                    if self.browser_tabs[self.active_browser].backend.is_none() {
                        self.status = "No active backend".to_owned();
                        continue;
                    }

                    // Resolve the owning bundle's full dose list — it feeds the
                    // dose selection UI and the initial load. When the bundle
                    // is not found (should not happen — the action originates
                    // from the bundle panel), fall back to the anchor dose.
                    let bundle_doses: Vec<RtDoseInfo> = self
                        .rt_bundle_state_for_patient(pi)
                        .and_then(|st| {
                            st.bundles
                                .iter()
                                .find(|b| b.doses.iter().any(|d| d.sop_uid == sop_uid))
                        })
                        .map(|b| b.doses.clone())
                        .unwrap_or_else(|| {
                            vec![RtDoseInfo {
                                sop_uid: sop_uid.clone(),
                                study_uid: study_uid.clone(),
                                series_uid: series_uid.clone(),
                                sop_class_uid: sop_class_uid.clone(),
                                dose_comment: String::new(),
                                dose_type: String::new(),
                                dose_summation_type: String::new(),
                                referenced_plan_uid: None,
                                referenced_rtstruct_uid: None,
                                referenced_beam_number: None,
                                frame_of_reference_uid: String::new(),
                                extent_mm: None,
                                grid: None,
                                dose_units: String::new(),
                                encoding: crate::model::DoseEncoding::RtDose,
                                content_label: String::new(),
                            }]
                        });
                    // Indices + infos of the doses to load initially. Empty =
                    // ambiguous topology; nothing loads and the dialog opens.
                    let initial_selection: Vec<(usize, RtDoseInfo)> = bundle_doses
                        .iter()
                        .enumerate()
                        .filter(|(_, d)| {
                            initial_dose_sop_uids.contains(&d.sop_uid)
                                || (initial_dose_sop_uids.is_empty()
                                    && bundle_doses.len() == 1
                                    && d.sop_uid == sop_uid)
                        })
                        .map(|(i, d)| (i, d.clone()))
                        .collect();

                    let has_rtstruct = matches!(
                        (
                            &rtstruct_study_uid,
                            &rtstruct_series_uid,
                            &rtstruct_sop_uid,
                            &rtstruct_sop_class_uid,
                        ),
                        (Some(_), Some(_), Some(_), Some(_))
                    );

                    // Loaded-instances sidebar list (anchor dose + optional
                    // RTSTRUCT / RTPLAN), built before the UIDs are moved.
                    let mut instances = Vec::new();
                    if has_rtstruct {
                        instances.push(LoadedInstanceRef {
                            label: "RTSTRUCT".to_owned(),
                            modality: "RTSTRUCT".to_owned(),
                            study_uid: rtstruct_study_uid.clone().unwrap(),
                            series_uid: rtstruct_series_uid.clone().unwrap(),
                            sop_uid: rtstruct_sop_uid.clone().unwrap(),
                            sop_class_uid: rtstruct_sop_class_uid.clone().unwrap(),
                        });
                    }
                    instances.push(LoadedInstanceRef {
                        label: "RTDOSE".to_owned(),
                        modality: "RTDOSE".to_owned(),
                        study_uid: study_uid.clone(),
                        series_uid: series_uid.clone(),
                        sop_uid: sop_uid.clone(),
                        sop_class_uid: sop_class_uid.clone(),
                    });
                    if let (Some(ps), Some(pr), Some(pp), Some(pc)) = (
                        rtplan_study_uid.as_ref(),
                        rtplan_series_uid.as_ref(),
                        rtplan_sop_uid.as_ref(),
                        rtplan_sop_class_uid.as_ref(),
                    ) {
                        instances.push(LoadedInstanceRef {
                            label: "RTPLAN".to_owned(),
                            modality: "RTPLAN".to_owned(),
                            study_uid: ps.clone(),
                            series_uid: pr.clone(),
                            sop_uid: pp.clone(),
                            sop_class_uid: pc.clone(),
                        });
                    }

                    // Capture UIDs for bundle lookup before moves.
                    let dose_sop_for_lookup = sop_uid.clone();
                    let plan_sop_for_lookup = rtplan_sop_uid.as_deref().map(str::to_owned);
                    let as_primary = !has_rtstruct;

                    let tab_id = if has_rtstruct {
                        // open_rtstruct_viewer spawns thread 1: RTSTRUCT + CT.
                        self.open_rtstruct_viewer(
                            ui,
                            pi,
                            rtstruct_study_uid.unwrap(),
                            rtstruct_series_uid.unwrap(),
                            rtstruct_sop_uid.unwrap(),
                            rtstruct_sop_class_uid.unwrap(),
                        )
                    } else {
                        // Dose-only bundle: the dose becomes the primary volume.
                        self.open_dose_viewer(pi, sop_uid.clone(), !initial_selection.is_empty())
                    };

                    // Thread 2: the initial dose set — in parallel with the
                    // RTSTRUCT/CT thread. Nothing to spawn when the topology is
                    // ambiguous; the selection dialog opens instead.
                    if !initial_selection.is_empty() {
                        let tx = self.task_tx.clone();
                        let ctx = ui.ctx().clone();
                        let backend = Arc::clone(
                            self.browser_tabs[self.active_browser]
                                .backend
                                .as_ref()
                                .unwrap(),
                        );
                        let selection = initial_selection;
                        // With a structure set its CT loads alongside: hold the
                        // dose's pixel conversion until the first image is up.
                        let gate = match self.tab_by_id_mut(tab_id).map(|t| &mut t.content) {
                            Some(TabContent::Mpr { viewer, .. })
                                if has_rtstruct && viewer.volume.is_none() =>
                            {
                                let (gate, signal) = FirstImageGate::closed();
                                viewer.first_image_signal = Some(signal);
                                gate
                            }
                            _ => FirstImageGate::open(),
                        };
                        std::thread::spawn(move || {
                            load_dose_selection(
                                backend,
                                selection,
                                std::collections::HashMap::new(),
                                as_primary,
                                None,
                                gate,
                                tab_id,
                                tx,
                                ctx,
                            );
                        });
                    }

                    if let (Some(plan_study), Some(plan_series), Some(plan_sop), Some(plan_cls)) = (
                        rtplan_study_uid,
                        rtplan_series_uid,
                        rtplan_sop_uid,
                        rtplan_sop_class_uid,
                    ) {
                        self.spawn_rtplan_load(
                            ui,
                            plan_study,
                            plan_series,
                            plan_sop,
                            plan_cls,
                            tab_id,
                        );
                    }
                    self.set_loaded_instances(tab_id, instances);
                    self.set_rt_bundle_display_info(
                        tab_id,
                        plan_sop_for_lookup.as_deref(),
                        Some(&dose_sop_for_lookup),
                        None,
                    );
                    self.set_rt_image_locations(tab_id, rt_image_locations);
                    // Install the dose list for the selection UI (no-op when
                    // the bundle has fewer than two doses).
                    if let Some(tab) = self.tab_by_id_mut(tab_id)
                        && let TabContent::Mpr { viewer, .. } = &mut tab.content
                    {
                        viewer.init_dose_selection(
                            bundle_doses,
                            &initial_dose_sop_uids,
                            as_primary,
                        );
                    }
                }
                TreeAction::ViewBaselineBundle {
                    pi,
                    kos,
                    primary_dose_sop_uid,
                    initial_dose_sop_uid,
                } => {
                    if self.browser_tabs[self.active_browser].backend.is_none() {
                        self.status = "No active backend".to_owned();
                        continue;
                    }
                    let Some(bundle) = self.rt_bundle_state_for_patient(pi).and_then(|st| {
                        st.bundles
                            .iter()
                            .find(|b| b.key() == Some(primary_dose_sop_uid.as_str()))
                            .cloned()
                    }) else {
                        self.status =
                            "The baseline is no longer listed — rescan the RT bundles.".to_owned();
                        continue;
                    };
                    let Some(baseline) = bundle.baseline.as_deref() else {
                        continue;
                    };
                    let doses = bundle.doses.clone();
                    let initial = doses
                        .iter()
                        .position(|d| d.sop_uid == initial_dose_sop_uid)
                        .unwrap_or(0);
                    let initial_sop = doses[initial].sop_uid.clone();

                    // Loaded-instances sidebar: the KOS, the doses' maps, the SEGs.
                    let instance = |label: &str, modality: &str, r: &crate::model::KosRefInfo| {
                        LoadedInstanceRef {
                            label: label.to_owned(),
                            modality: modality.to_owned(),
                            study_uid: r.study_uid.clone(),
                            series_uid: r.series_uid.clone(),
                            sop_uid: r.sop_uid.clone(),
                            sop_class_uid: r.sop_class_uid.clone(),
                        }
                    };
                    let mut instances = vec![LoadedInstanceRef {
                        label: "KO".to_owned(),
                        modality: "KO".to_owned(),
                        study_uid: kos.study_uid.clone(),
                        series_uid: kos.series_uid.clone(),
                        sop_uid: kos.sop_uid.clone(),
                        sop_class_uid: kos.sop_class_uid.clone(),
                    }];
                    instances.extend(doses.iter().map(|d| LoadedInstanceRef {
                        label: if d.content_label.is_empty() {
                            "Dose".to_owned()
                        } else {
                            d.content_label.clone()
                        },
                        modality: "RT".to_owned(),
                        study_uid: d.study_uid.clone(),
                        series_uid: d.series_uid.clone(),
                        sop_uid: d.sop_uid.clone(),
                        sop_class_uid: d.sop_class_uid.clone(),
                    }));
                    instances.extend(baseline.segs.iter().map(|r| instance("SEG", "SEG", r)));

                    let (tab_id, opened) = self.open_baseline_viewer(
                        ui,
                        pi,
                        &bundle.label,
                        kos,
                        doses.clone(),
                        initial,
                    );
                    if !opened {
                        continue;
                    }
                    self.set_loaded_instances(tab_id, instances);
                    self.set_rt_bundle_display_info(
                        tab_id,
                        None,
                        Some(&primary_dose_sop_uid),
                        None,
                    );
                    // The worker says whether the dose ends up the primary
                    // volume (`DosePlacementReady`); an overlay until then.
                    if let Some(tab) = self.tab_by_id_mut(tab_id)
                        && let TabContent::Mpr { viewer, .. } = &mut tab.content
                    {
                        viewer.init_dose_selection(doses, &[initial_sop], false);
                    }
                }
                TreeAction::ViewInstanceAttributes(pi, si, ri, ii) => {
                    let Some(_backend) = self.browser_tabs[self.active_browser].backend.as_ref()
                    else {
                        self.status = "No active backend".to_owned();
                        continue;
                    };
                    let patient = &self.browser_tabs[self.active_browser].patients[pi];
                    let study = &patient.studies[si];
                    let series = &study.series[ri];
                    let instance = &series.instances[ii];

                    let sop_uid = instance.sop_instance_uid.clone();
                    let sop_class_uid = instance.sop_class_uid.clone();
                    let study_uid = study.study_instance_uid.clone();
                    let series_uid = series.series_instance_uid.clone();
                    let series_desc = series.series_description.clone();
                    let inst_num = instance.instance_number.clone();
                    let modality = series.modality.clone();

                    // Deduplicate: if an Attribute tab for this SOP is already open, focus it.
                    let already_open = self.instance_tabs.iter().position(|t| {
                        matches!(&t.content, TabContent::Attribute { sop_uid: u, .. } if *u == sop_uid)
                    });
                    if let Some(idx) = already_open {
                        self.active_tab = idx;
                        self.show_viewer = true;
                        continue;
                    }

                    let (tab_idx, tab_id) = self.push_tab(ViewerTabInit {
                        origin_address: self.active_origin_address(),
                        group: self.patient_group(pi),
                        label: modality.clone(),
                        detail: None,
                        content: TabContent::Attribute {
                            sop_uid: sop_uid.clone(),
                            path: std::path::PathBuf::new(),
                            diff_source: self.make_diff_source(pi, si, ri, ii),
                            specialized_view: SpecializedViewAction::for_instance(
                                &modality,
                                &sop_class_uid,
                            ),
                            viewer: Box::new(AttributeEditorDialog::default()),
                            loading: true,
                            edit: self.edit_target_of(self.active_browser),
                        },
                    });
                    self.active_tab = tab_idx;
                    self.show_viewer = true;

                    let tx = self.task_tx.clone();
                    let ctx = ui.ctx().clone();
                    let backend = Arc::clone(
                        self.browser_tabs[self.active_browser]
                            .backend
                            .as_ref()
                            .unwrap(),
                    );
                    let edit_store = self.browser_tabs[self.active_browser].edit_backend.clone();
                    std::thread::spawn(move || {
                        let (result, raw) = remote_open::retrieve_for_view(
                            &*backend,
                            &study_uid,
                            &series_uid,
                            &sop_uid,
                            &sop_class_uid,
                        );
                        let edit_path = crate::app::attr_edit::locate_for_edit(
                            edit_store.as_ref(),
                            &study_uid,
                            &series_uid,
                            &sop_uid,
                        );
                        let _ = tx.send(TaskResult::InstanceFileReady {
                            series_desc,
                            inst_num,
                            tab_id,
                            result,
                            edit_path,
                            raw,
                        });
                        ctx.request_repaint();
                    });
                }
                TreeAction::OpenInstanceAttributesByUid {
                    pi,
                    study_uid,
                    series_uid,
                    sop_uid,
                    sop_class_uid,
                    modality,
                } => {
                    if self.browser_tabs[self.active_browser].backend.is_none() {
                        self.status = "No active backend".to_owned();
                        continue;
                    }

                    let already_open = self.instance_tabs.iter().position(|t| {
                        matches!(&t.content, TabContent::Attribute { sop_uid: u, .. } if *u == sop_uid)
                    });
                    if let Some(idx) = already_open {
                        self.active_tab = idx;
                        self.show_viewer = true;
                        continue;
                    }

                    let diff_label = {
                        let tail_start = sop_uid.len().saturating_sub(8);
                        format!("{} …{}", modality, &sop_uid[tail_start..])
                    };

                    let (tab_idx, tab_id) = self.push_tab(ViewerTabInit {
                        origin_address: self.active_origin_address(),
                        group: self.patient_group(pi),
                        label: modality.clone(),
                        detail: None,
                        content: TabContent::Attribute {
                            sop_uid: sop_uid.clone(),
                            path: std::path::PathBuf::new(),
                            diff_source: DiffSource::Remote {
                                selection: DiffSelection {
                                    study_uid: study_uid.clone(),
                                    series_uid: series_uid.clone(),
                                    sop_uid: sop_uid.clone(),
                                    sop_class_uid: sop_class_uid.clone(),
                                    label: diff_label,
                                },
                                backend: Arc::clone(
                                    self.browser_tabs[self.active_browser]
                                        .backend
                                        .as_ref()
                                        .unwrap(),
                                ),
                                group: self.patient_group(pi),
                            },
                            specialized_view: SpecializedViewAction::for_instance(
                                &modality,
                                &sop_class_uid,
                            ),
                            viewer: Box::new(AttributeEditorDialog::default()),
                            loading: true,
                            edit: self.edit_target_of(self.active_browser),
                        },
                    });
                    self.active_tab = tab_idx;
                    self.show_viewer = true;

                    let tx = self.task_tx.clone();
                    let ctx = ui.ctx().clone();
                    let backend = Arc::clone(
                        self.browser_tabs[self.active_browser]
                            .backend
                            .as_ref()
                            .unwrap(),
                    );
                    let edit_store = self.browser_tabs[self.active_browser].edit_backend.clone();
                    let series_desc = modality.clone();
                    std::thread::spawn(move || {
                        let (result, raw) = remote_open::retrieve_for_view(
                            &*backend,
                            &study_uid,
                            &series_uid,
                            &sop_uid,
                            &sop_class_uid,
                        );
                        let edit_path = crate::app::attr_edit::locate_for_edit(
                            edit_store.as_ref(),
                            &study_uid,
                            &series_uid,
                            &sop_uid,
                        );
                        let _ = tx.send(TaskResult::InstanceFileReady {
                            series_desc,
                            inst_num: String::new(),
                            tab_id,
                            result,
                            edit_path,
                            raw,
                        });
                        ctx.request_repaint();
                    });
                }
                TreeAction::ViewPatientOverview { pi } => {
                    self.start_patient_overview(pi, ui.ctx());
                }
                TreeAction::NavigateToSop {
                    sop_uid,
                    study_uid,
                    series_uid,
                } => {
                    use crate::app::types::PendingNavigation;
                    // Fast path: instance is already in the in-memory tree.
                    let mut found = false;
                    'outer: for (pi, patient) in self.browser_tabs[self.active_browser]
                        .patients
                        .iter()
                        .enumerate()
                    {
                        for (si, study) in patient.studies.iter().enumerate() {
                            for (ri, series) in study.series.iter().enumerate() {
                                for (ii, inst) in series.instances.iter().enumerate() {
                                    if inst.sop_instance_uid == sop_uid {
                                        self.browser_tabs[self.active_browser].selection =
                                            TreeSelection {
                                                patient_idx: Some(pi),
                                                study_idx: Some(si),
                                                series_idx: Some(ri),
                                                instance_idx: Some(ii),
                                            };
                                        self.browser_tabs[self.active_browser]
                                            .tree_state
                                            .patients_open[pi] = true;
                                        self.browser_tabs[self.active_browser]
                                            .tree_state
                                            .studies_open[pi][si] = true;
                                        self.browser_tabs[self.active_browser]
                                            .tree_state
                                            .series_open[pi][si][ri] = true;
                                        self.browser_tabs[self.active_browser]
                                            .tree_state
                                            .scroll_to_selection =
                                            crate::ui::tree_view::PendingScroll::Center;
                                        self.browser_tabs[self.active_browser]
                                            .tree_state
                                            .refs_open
                                            .insert((pi, si, ri, ii), true);
                                        found = true;
                                        break 'outer;
                                    }
                                }
                            }
                        }
                    }
                    // Slow path: series not yet loaded – resolve study/series UIDs and hand
                    // off to pending navigation, which lazily opens study → series → instances.
                    if !found {
                        // study/series UIDs may be empty when not encoded in the reference
                        // sequence; look them up from the local DB in that case.
                        let (resolved_study, resolved_series) = if !study_uid.is_empty() {
                            (study_uid, (!series_uid.is_empty()).then_some(series_uid))
                        } else if let Some(rb) = self.browser_tabs[self.active_browser]
                            .reference_backend
                            .as_ref()
                        {
                            match rb.study_series_for_sop(&sop_uid) {
                                Ok(Some((s, r))) => (s, Some(r)),
                                _ => (String::new(), None),
                            }
                        } else {
                            (String::new(), None)
                        };

                        if !resolved_study.is_empty() {
                            self.browser_tabs[self.active_browser].pending_navigation =
                                Some(PendingNavigation::Remote {
                                    study_uid: Some(resolved_study),
                                    series_uid: resolved_series,
                                    sop_uid: Some(sop_uid),
                                });
                            // Kick off the first step immediately rather than waiting for
                            // the next background-task completion.
                            self.try_progress_pending_navigation(self.active_browser, ui.ctx());
                        }
                    }
                }
                TreeAction::CreateDicomLocator { pi, si, ri, ii } => {
                    self.create_dicom_locator(pi, si, ri, ii, ui.ctx());
                }
                TreeAction::CreateFileLocator { pi, si, ri, ii } => {
                    self.create_file_locator(pi, si, ri, ii, ui.ctx());
                }
                TreeAction::RevealInFileManager { pi, si, ri, ii } => {
                    self.reveal_instance_in_file_manager(pi, si, ri, ii);
                }
                TreeAction::ExtractDataStudy { pi, si } => {
                    let study = &self.browser_tabs[self.active_browser].patients[pi].studies[si];
                    let label = format!("{} – {}", study.study_date, study.study_description);
                    let tab = crate::ui::extract_data_tab::ExtractDataTab::new(
                        crate::model::extract_data::ExtractionScope::Study { pi, si },
                        label.clone(),
                    );
                    self.push_tab(crate::app::types::ViewerTabInit {
                        origin_address: self.active_origin_address(),
                        group: self.patient_group(pi),
                        label,
                        detail: None,
                        content: crate::app::types::TabContent::ExtractData {
                            viewer: Box::new(tab),
                        },
                    });
                    self.active_tab = self.instance_tabs.len() - 1;
                    self.show_viewer = true;
                }
                TreeAction::ExtractDataSeries { pi, si, ri } => {
                    let series =
                        &self.browser_tabs[self.active_browser].patients[pi].studies[si].series[ri];
                    let label = format!(
                        "{} [{}] {}",
                        series.modality, series.series_number, series.series_description
                    );
                    let tab = crate::ui::extract_data_tab::ExtractDataTab::new(
                        crate::model::extract_data::ExtractionScope::Series { pi, si, ri },
                        label.clone(),
                    );
                    self.push_tab(crate::app::types::ViewerTabInit {
                        origin_address: self.active_origin_address(),
                        group: self.patient_group(pi),
                        label,
                        detail: None,
                        content: crate::app::types::TabContent::ExtractData {
                            viewer: Box::new(tab),
                        },
                    });
                    self.active_tab = self.instance_tabs.len() - 1;
                    self.show_viewer = true;
                }
                TreeAction::OpenSelection { pi, si, ri } => {
                    self.handle_open_selection(pi, si, ri, ui);
                }
                TreeAction::OpenMultiSelection => {
                    self.handle_open_multi_selection();
                }
                TreeAction::SelectWithReferences { pi, si, ri, ii } => {
                    self.handle_select_with_references(Some((pi, si, ri, ii)), ui.ctx());
                }
                TreeAction::SelectPickedWithReferences => {
                    self.handle_select_with_references(None, ui.ctx());
                }
                TreeAction::CreateZip { pi, si, ri, ii } => {
                    self.handle_create_zip(pi, si, ri, ii, ui);
                }
                TreeAction::Download { pi, si, ri, ii } => {
                    self.handle_download(pi, si, ri, ii, ui.ctx());
                }
                TreeAction::Anonymize { pi, si, ri, ii } => {
                    self.handle_anonymize(pi, si, ri, ii, ui);
                }
                TreeAction::DeleteScope { pi, si, ri, ii } => {
                    self.handle_delete_scope(pi, si, ri, ii, ui);
                }
                TreeAction::DeleteTree { pi, si, ri, ii } => {
                    self.handle_delete_tree(pi, si, ri, ii, ui);
                }
                TreeAction::CreateNotification { pi, si } => {
                    self.handle_create_notification(pi, si);
                }
                TreeAction::ViewImagingStudy { pi, si } => {
                    if let Some(uid) = self.browser_tabs[self.active_browser]
                        .patients
                        .get(pi)
                        .and_then(|p| p.studies.get(si))
                        .map(|s| s.study_instance_uid.clone())
                        .filter(|u| !u.is_empty())
                    {
                        self.open_fhir_imaging_study(ui.ctx(), uid, self.patient_group(pi));
                    } else {
                        self.status = "Study has no Study Instance UID.".to_owned();
                    }
                }
                TreeAction::ReloadPatient { pi } => {
                    self.start_patient_reload(self.active_browser, pi, ui.ctx());
                }
                TreeAction::ReloadStudy { pi, si } => {
                    self.start_study_reload(self.active_browser, pi, si, ui.ctx());
                }
                TreeAction::MarkSeen {
                    patient_id,
                    study_uid,
                    series_uid,
                } => {
                    self.mark_node_seen(
                        self.active_browser,
                        &patient_id,
                        study_uid.as_deref(),
                        series_uid.as_deref(),
                    );
                }
            }
        }
    }

    /// Expanding a node is how the user says "I have seen this" (plan-47
    /// §4.3.1). Clears that node's change mark, and the patient's once its
    /// last marked descendant has been expanded.
    ///
    /// Marks are currently only ever cleared wholesale — on reconnect, on the
    /// refresh button, and when a feed reports truncation. A reload that *sets*
    /// marks makes a selective dismiss necessary: a mark that cannot be
    /// dismissed stops being a signal within an hour of use.
    fn mark_node_seen(
        &mut self,
        bi: usize,
        patient_id: &str,
        study_uid: Option<&str>,
        series_uid: Option<&str>,
    ) {
        let tab = &mut self.browser_tabs[bi];
        if let Some(uid) = series_uid {
            tab.changed_series.remove(uid);
        }
        if let Some(uid) = study_uid {
            tab.changed_studies.remove(uid);
        }
        crate::app::task_handler::drop_answered_patient_mark(tab, patient_id);
    }
}
