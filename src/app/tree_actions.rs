use std::sync::Arc;

use crate::app::TempDirGuard;
use crate::backend::references::RefsLoadState;
use crate::backend::{self, LoadState};
use crate::model::{RtBundlePhase, RtBundleState, RtDoseInfo};
use crate::ui::attribute_editor::AttributeEditorDialog;
use crate::ui::create_zip_tab::{CreateZipTab, ZipMsg};
use crate::ui::mpr_viewer::{LoadedInstanceRef, MprViewer, PatientInfo, RtBundleDisplayInfo};
use crate::ui::sr_viewer::SrViewer;
use crate::ui::structure_view::StructureViewContent;
use crate::ui::tree_view::{TreeAction, TreeSelection};

use super::DicomBrowserApp;
use super::dose_worker::load_dose_selection;
use super::kos_worker::load_kos_into_mpr;
use super::reg_worker::load_registration;
use super::rtstruct_worker::load_rtstruct_into_mpr;
use super::seg_worker::load_seg_into_mpr;
use super::series_worker::decode_series_frames;
use super::types::{
    DiffSelection, DiffSource, SpecializedViewAction, TabContent, TaskResult, ViewerTab,
};

/// What a Delete tab should enumerate on its worker thread.
enum DeleteRequest {
    /// Every instance under a hierarchy scope (Patient / Study / Series / Instance).
    Scope(crate::backend::delete::DeleteScope),
    /// The transitive outgoing-reference closure of one instance.
    ReferenceTree(String),
}

/// Bundle the four patient-demographic fields from a `Patient` into the
/// `PatientInfo` the MPR viewer expects. Used at every MPR tab construction
/// site so we don't have to repeat four `clone()` lines.
fn patient_info_of(p: &backend::Patient) -> PatientInfo {
    PatientInfo {
        name: p.patient_name.clone(),
        id: p.patient_id.clone(),
        birth_date: p.birth_date.clone(),
        sex: p.sex.clone(),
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
                    // A Segmentation series is not a plain image stack — decoding
                    // its frames as images yields garbage. Route it to the SEG
                    // viewer, which reconstructs the segments and opens the
                    // underlying image set.
                    if crate::backend::is_segmentation(
                        &self.browser_tabs[self.active_browser].patients[pi].studies[si].series[ri]
                            .modality,
                    ) {
                        let study_uid = self.browser_tabs[self.active_browser].patients[pi].studies
                            [si]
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
                    let study = &self.browser_tabs[self.active_browser].patients[pi].studies[si];
                    let series = &study.series[ri];
                    let series_uid = series.series_instance_uid.clone();
                    let series_desc = series.series_description.clone();
                    let series_date = series.series_date.clone();
                    let series_time = series.series_time.clone();
                    let modality = series.modality.clone();

                    // Deduplicate by series UID
                    let already_open = self.instance_tabs.iter().position(|t| {
                        matches!(&t.content, TabContent::Mpr { series_uid: u, .. } if *u == series_uid)
                    });
                    if let Some(idx) = already_open {
                        self.active_tab = idx;
                        self.show_viewer = true;
                        continue;
                    }

                    let tab_label = if series_desc.is_empty() {
                        modality.clone()
                    } else {
                        series_desc.clone()
                    };
                    let tab_idx = self.instance_tabs.len();
                    let patient = &self.browser_tabs[self.active_browser].patients[pi];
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

                    self.instance_tabs.push(ViewerTab {
                        label: tab_label,
                        content: TabContent::Mpr {
                            series_uid: series_uid.clone(),
                            viewer: Box::new(mpr_viewer),
                            loading: true,
                            total_frames: 0,
                            retrieved_instances: 0,
                            // Use the known count if instances are already
                            // loaded; otherwise 0 (updated as frames arrive).
                            total_instances: series.instances.len(),
                            reg_sop_uid: None,
                        },
                    });
                    self.active_tab = tab_idx;
                    self.show_viewer = true;

                    let study_uid = study.study_instance_uid.clone();
                    let tx = self.task_tx.clone();
                    let ctx = ui.ctx().clone();
                    let backend = Arc::clone(
                        self.browser_tabs[self.active_browser]
                            .backend
                            .as_ref()
                            .unwrap(),
                    );
                    std::thread::spawn(move || {
                        decode_series_frames(backend, study_uid, series_uid, tab_idx, tx, ctx);
                    });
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
                    std::thread::spawn(move || {
                        let tx_item = tx.clone();
                        let ctx_item = ctx.clone();
                        let result = backend.query_series_stream(&uid, &mut |series| {
                            let _ = tx_item.send(TaskResult::SeriesStreamItem {
                                browser_id,
                                query_gen,
                                pi,
                                si,
                                series,
                            });
                            ctx_item.request_repaint();
                        });
                        let _ = tx.send(TaskResult::SeriesStreamDone {
                            browser_id,
                            query_gen,
                            pi,
                            si,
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
                    std::thread::spawn(move || {
                        let result = backend.query_instances(&study_uid, &series_uid, &modality);
                        let _ = tx.send(TaskResult::InstancesLoaded {
                            browser_id,
                            query_gen,
                            pi,
                            si,
                            ri,
                            search_gen: None,
                            result,
                        });
                        ctx.request_repaint();
                    });
                }
                TreeAction::OpenSearch { pi, si, ri, ii } => {
                    self.browser_tabs[self.active_browser].search.active = true;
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
                    self.structure_view_content = StructureViewContent::QueryAttributes;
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
                    let tx = self.task_tx.clone();
                    let ctx = ui.ctx().clone();
                    std::thread::spawn(move || {
                        super::rtplan_worker::load_rtplan_for_mlc_dialog(
                            backend,
                            study_uid,
                            series_uid,
                            sop_uid,
                            sop_class_uid,
                            tx,
                            ctx,
                        );
                    });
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
                    let tab_idx = self.open_rtstruct_viewer(
                        ui,
                        pi,
                        study_uid,
                        series_uid,
                        sop_uid,
                        sop_class_uid,
                    );
                    self.set_loaded_instances(tab_idx, vec![inst]);
                    self.set_rt_bundle_display_info(tab_idx, None, None, Some(&ss_sop));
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
                            "RT Plan BEV requires a linked RT Structure Set with image data."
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
                    let tab_idx =
                        self.open_rtstruct_viewer(ui, pi, ss_study, ss_series, ss_sop, ss_cls);
                    self.spawn_rtplan_load(
                        ui,
                        study_uid,
                        series_uid,
                        sop_uid,
                        sop_class_uid,
                        tab_idx,
                    );
                    self.set_loaded_instances(tab_idx, instances);
                    self.set_rt_bundle_display_info(tab_idx, Some(&plan_sop), None, None);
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
                        .rt_bundle_state
                        .as_ref()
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

                    let tab_idx = if has_rtstruct {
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
                        std::thread::spawn(move || {
                            load_dose_selection(
                                backend,
                                selection,
                                std::collections::HashMap::new(),
                                as_primary,
                                tab_idx,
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
                            tab_idx,
                        );
                    }
                    self.set_loaded_instances(tab_idx, instances);
                    self.set_rt_bundle_display_info(
                        tab_idx,
                        plan_sop_for_lookup.as_deref(),
                        Some(&dose_sop_for_lookup),
                        None,
                    );
                    // Install the dose list for the selection UI (no-op when
                    // the bundle has fewer than two doses).
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx)
                        && let TabContent::Mpr { viewer, .. } = &mut tab.content
                    {
                        viewer.init_dose_selection(
                            bundle_doses,
                            &initial_dose_sop_uids,
                            as_primary,
                        );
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

                    let tab_idx = self.instance_tabs.len();
                    self.instance_tabs.push(ViewerTab {
                        label: modality.clone(),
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
                    std::thread::spawn(move || {
                        let result = backend.get_instance_object(
                            &study_uid,
                            &series_uid,
                            &sop_uid,
                            &sop_class_uid,
                        );
                        let _ = tx.send(TaskResult::InstanceFileReady {
                            series_desc,
                            inst_num,
                            tab_idx,
                            result,
                        });
                        ctx.request_repaint();
                    });
                }
                TreeAction::OpenInstanceAttributesByUid {
                    pi: _pi,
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

                    let tab_idx = self.instance_tabs.len();
                    self.instance_tabs.push(ViewerTab {
                        label: modality.clone(),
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
                            },
                            specialized_view: SpecializedViewAction::for_instance(
                                &modality,
                                &sop_class_uid,
                            ),
                            viewer: Box::new(AttributeEditorDialog::default()),
                            loading: true,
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
                    let series_desc = modality.clone();
                    std::thread::spawn(move || {
                        let result = backend.get_instance_object(
                            &study_uid,
                            &series_uid,
                            &sop_uid,
                            &sop_class_uid,
                        );
                        let _ = tx.send(TaskResult::InstanceFileReady {
                            series_desc,
                            inst_num: String::new(),
                            tab_idx,
                            result,
                        });
                        ctx.request_repaint();
                    });
                }
                TreeAction::ViewRtData { pi, si } => {
                    let Some(backend) = self.browser_tabs[self.active_browser].backend.as_ref()
                    else {
                        self.status = "No active backend".to_owned();
                        continue;
                    };
                    let patient = &self.browser_tabs[self.active_browser].patients[pi];

                    // Collect study UIDs for the requested scope.
                    let study_uids: Vec<String> = if let Some(si) = si {
                        vec![patient.studies[si].study_instance_uid.clone()]
                    } else {
                        patient
                            .studies
                            .iter()
                            .map(|s| s.study_instance_uid.clone())
                            .collect()
                    };

                    if study_uids.is_empty() {
                        self.status =
                            "No studies loaded — expand the patient node first.".to_owned();
                        continue;
                    }

                    let scope_label = if let Some(si) = si {
                        let study = &patient.studies[si];
                        if study.study_description.is_empty() {
                            format!("Study: {}", study.study_instance_uid)
                        } else {
                            format!("Study: {}", study.study_description)
                        }
                    } else {
                        format!("Patient: {}", patient.patient_name)
                    };

                    self.rt_bundle_state = Some(RtBundleState {
                        bundles: vec![],
                        phase: RtBundlePhase::Phase1InProgress,
                        scope_label,
                        pi,
                    });
                    self.structure_view_content = StructureViewContent::RtBundles;
                    self.show_structure_view = true;

                    let tx = self.task_tx.clone();
                    let ctx = ui.ctx().clone();
                    let backend = Arc::clone(backend);
                    std::thread::spawn(move || {
                        super::rt_bundle_worker::run_rt_bundle_worker(backend, study_uids, tx, ctx);
                    });
                    self.status = "Querying RT data…".to_owned();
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
                                            .scroll_to_selection = true;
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
                TreeAction::ExtractDataStudy { pi, si } => {
                    let study = &self.browser_tabs[self.active_browser].patients[pi].studies[si];
                    let label = format!("{} – {}", study.study_date, study.study_description);
                    let tab = crate::ui::extract_data_tab::ExtractDataTab::new(
                        crate::model::extract_data::ExtractionScope::Study { pi, si },
                        label.clone(),
                    );
                    self.instance_tabs.push(crate::app::types::ViewerTab {
                        label,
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
                    self.instance_tabs.push(crate::app::types::ViewerTab {
                        label,
                        content: crate::app::types::TabContent::ExtractData {
                            viewer: Box::new(tab),
                        },
                    });
                    self.active_tab = self.instance_tabs.len() - 1;
                    self.show_viewer = true;
                }
                TreeAction::CreateZip { pi, si, ri, ii } => {
                    self.handle_create_zip(pi, si, ri, ii, ui);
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
                        self.open_fhir_imaging_study(ui.ctx(), uid);
                    } else {
                        self.status = "Study has no Study Instance UID.".to_owned();
                    }
                }
            }
        }
    }

    /// The `FhirConfig` of the active browser tab, if it is a FHIR connection.
    /// Used both to gate the "Create Notification" menu item and to resolve the
    /// target server for the created subscription.
    pub(super) fn active_fhir_config(&self) -> Option<crate::config::FhirConfig> {
        let tab = &self.browser_tabs[self.active_browser];
        // Only when a backend is actually connected.
        tab.backend.as_ref()?;
        match tab.connection.as_ref() {
            Some(crate::config::Connection::Fhir(cfg)) => Some(cfg.clone()),
            _ => None,
        }
    }

    /// Create a FHIR Subscription scoped to a specific patient (`si == None`) or
    /// a specific study (`si == Some`), reusing the webhook base/port/client-id
    /// defaults held in `fhir_state` (the same ones the FHIR Subscriptions
    /// dialog uses). Targets by DICOM identifier because tree nodes carry the
    /// DICOM PatientID / Study Instance UID, not the FHIR logical id.
    fn handle_create_notification(&mut self, pi: usize, si: Option<usize>) {
        let Some(cfg) = self.active_fhir_config() else {
            self.status = "Create Notification requires an active FHIR connection.".to_owned();
            return;
        };
        let Some(patient) = self.browser_tabs[self.active_browser].patients.get(pi) else {
            return;
        };

        let (criteria, scope) = match si {
            None => {
                let pid = patient.patient_id.trim();
                if pid.is_empty() {
                    self.status = "Cannot subscribe: patient has no identifier.".to_owned();
                    return;
                }
                (
                    format!("Patient?identifier={pid}"),
                    format!("Patient {pid}"),
                )
            }
            Some(si) => {
                let Some(study) = patient.studies.get(si) else {
                    return;
                };
                let uid = study.study_instance_uid.trim();
                if uid.is_empty() {
                    self.status = "Cannot subscribe: study has no Study Instance UID.".to_owned();
                    return;
                }
                // FHIR token search `system|value`; mirrors how the FHIR backend
                // already queries ImagingStudy by DICOM UID.
                (
                    format!("ImagingStudy?identifier=urn:dicom:uid|{uid}"),
                    format!("Study {uid}"),
                )
            }
        };

        self.fhir_state.create(&cfg, &criteria);
        // Surface the create result (from fhir_state.status) in the main status bar.
        self.status = format!("{} [{scope}]", self.fhir_state.status);
    }

    /// Open a "Create Zip file…" tab for the selected scope and spawn the
    /// background query + retrieval worker.
    fn handle_create_zip(
        &mut self,
        pi: usize,
        si: Option<usize>,
        ri: Option<usize>,
        ii: Option<usize>,
        ui: &mut egui::Ui,
    ) {
        use super::create_zip_worker::{ZipWorkerScope, run_zip_worker};

        let Some(_backend) = self.browser_tabs[self.active_browser].backend.as_ref() else {
            self.status = "No active backend".to_owned();
            return;
        };
        let patient = &self.browser_tabs[self.active_browser].patients[pi];
        let patient_name = patient.patient_name.clone();
        let patient_id = patient.patient_id.clone();

        // Per-tab temporary folder for retrieved instances. Wrapped in a
        // shared guard so it is removed only once both the tab and the worker
        // have released it. `cancel` lets the tab stop the worker on close.
        let temp_dir =
            std::env::temp_dir().join(format!("dicom-browser-zip-{}", uuid::Uuid::new_v4()));
        if let Err(e) = std::fs::create_dir_all(&temp_dir) {
            self.status = format!("Failed to create temp folder: {e}");
            return;
        }
        let temp_guard = Arc::new(TempDirGuard { path: temp_dir });
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));

        // Tab strip label + hover label for the chosen scope.
        let (tab_label, context_label) = match (si, ri, ii) {
            (Some(si), Some(ri), Some(ii)) => {
                let series = &patient.studies[si].series[ri];
                let inst = &series.instances[ii];
                (
                    format!("Zip: #{}", inst.instance_number),
                    format!(
                        "Instance #{} of [{}] {}",
                        inst.instance_number, series.modality, series.series_description
                    ),
                )
            }
            (Some(si), Some(ri), None) => {
                let series = &patient.studies[si].series[ri];
                (
                    format!("Zip: [{}] {}", series.modality, series.series_description),
                    format!(
                        "Series [{}] {} ({} img)",
                        series.modality,
                        series.series_description,
                        series.instances.len()
                    ),
                )
            }
            (Some(si), _, _) => {
                let study = &patient.studies[si];
                (
                    format!("Zip: {}", study.study_description),
                    format!("Study {} – {}", study.study_date, study.study_description),
                )
            }
            _ => (
                format!("Zip: {}", patient_name),
                format!("Patient {} [{}]", patient_name, patient_id),
            ),
        };

        let (tx, rx) = std::sync::mpsc::channel::<ZipMsg>();
        let mut tab = CreateZipTab::new(
            context_label,
            patient_name,
            patient_id,
            Arc::clone(&temp_guard),
            Arc::clone(&cancel),
            rx,
        );

        // Seed the initial tree from the in-memory model and build the worker scope.
        let scope = match (si, ri, ii) {
            // Patient scope: every study of the patient.
            (None, _, _) => {
                let mut uids = Vec::new();
                for study in &patient.studies {
                    tab.seed_study(
                        study.study_instance_uid.clone(),
                        study.study_date.clone(),
                        study.study_description.clone(),
                        true,
                        true,
                    );
                    uids.push(study.study_instance_uid.clone());
                }
                ZipWorkerScope::Studies(uids)
            }
            // Study scope.
            (Some(si), None, _) => {
                let study = &patient.studies[si];
                tab.seed_study(
                    study.study_instance_uid.clone(),
                    study.study_date.clone(),
                    study.study_description.clone(),
                    true,
                    true,
                );
                ZipWorkerScope::Studies(vec![study.study_instance_uid.clone()])
            }
            // Series scope.
            (Some(si), Some(ri), None) => {
                let study = &patient.studies[si];
                let series = &study.series[ri];
                tab.seed_study(
                    study.study_instance_uid.clone(),
                    study.study_date.clone(),
                    study.study_description.clone(),
                    false,
                    true,
                );
                tab.seed_series(
                    &study.study_instance_uid,
                    series.series_instance_uid.clone(),
                    series.modality.clone(),
                    series.series_description.clone(),
                    true,
                    true,
                );
                ZipWorkerScope::Series(vec![(
                    study.study_instance_uid.clone(),
                    series.series_instance_uid.clone(),
                    series.modality.clone(),
                )])
            }
            // Instance scope.
            (Some(si), Some(ri), Some(ii)) => {
                let study = &patient.studies[si];
                let series = &study.series[ri];
                let inst = &series.instances[ii];
                tab.seed_study(
                    study.study_instance_uid.clone(),
                    study.study_date.clone(),
                    study.study_description.clone(),
                    false,
                    true,
                );
                tab.seed_series(
                    &study.study_instance_uid,
                    series.series_instance_uid.clone(),
                    series.modality.clone(),
                    series.series_description.clone(),
                    false,
                    true,
                );
                tab.seed_instance(
                    &study.study_instance_uid,
                    &series.series_instance_uid,
                    inst.sop_instance_uid.clone(),
                    inst.sop_class_uid.clone(),
                    inst.instance_number.clone(),
                );
                ZipWorkerScope::Instances(vec![(
                    study.study_instance_uid.clone(),
                    series.series_instance_uid.clone(),
                    inst.sop_instance_uid.clone(),
                    inst.sop_class_uid.clone(),
                )])
            }
        };

        self.instance_tabs.push(ViewerTab {
            label: tab_label,
            content: TabContent::CreateZip {
                viewer: Box::new(tab),
            },
        });
        self.active_tab = self.instance_tabs.len() - 1;
        self.show_viewer = true;

        let backend = Arc::clone(
            self.browser_tabs[self.active_browser]
                .backend
                .as_ref()
                .unwrap(),
        );
        let ctx = ui.ctx().clone();
        std::thread::spawn(move || {
            run_zip_worker(backend, scope, temp_guard, cancel, tx, ctx);
        });
    }

    /// Open a Delete confirmation tab for a hierarchy scope (Patient / Study /
    /// Series / Instance) and enumerate the affected instances in the background.
    fn handle_delete_scope(
        &mut self,
        pi: usize,
        si: Option<usize>,
        ri: Option<usize>,
        ii: Option<usize>,
        ui: &mut egui::Ui,
    ) {
        use crate::backend::delete::DeleteScope;

        let patient = &self.browser_tabs[self.active_browser].patients[pi];
        let patient_name = patient.patient_name.clone();
        let patient_id = patient.patient_id.clone();
        let (scope, context_label, tab_label) = match (si, ri, ii) {
            (Some(si), Some(ri), Some(ii)) => {
                let study = &patient.studies[si];
                let series = &study.series[ri];
                let inst = &series.instances[ii];
                (
                    DeleteScope::Instance {
                        study_uid: study.study_instance_uid.clone(),
                        series_uid: series.series_instance_uid.clone(),
                        sop_uid: inst.sop_instance_uid.clone(),
                    },
                    format!(
                        "Instance #{} of [{}] {}",
                        inst.instance_number, series.modality, series.series_description
                    ),
                    format!("Delete: #{}", inst.instance_number),
                )
            }
            (Some(si), Some(ri), None) => {
                let study = &patient.studies[si];
                let series = &study.series[ri];
                (
                    DeleteScope::Series {
                        study_uid: study.study_instance_uid.clone(),
                        series_uid: series.series_instance_uid.clone(),
                    },
                    format!("Series [{}] {}", series.modality, series.series_description),
                    format!(
                        "Delete: [{}] {}",
                        series.modality, series.series_description
                    ),
                )
            }
            (Some(si), _, _) => {
                let study = &patient.studies[si];
                (
                    DeleteScope::Study {
                        study_uid: study.study_instance_uid.clone(),
                    },
                    format!("Study {} – {}", study.study_date, study.study_description),
                    format!("Delete: {}", study.study_description),
                )
            }
            _ => (
                DeleteScope::Patient(patient_id.clone()),
                format!("Patient {patient_name} [{patient_id}]"),
                format!("Delete: {patient_name}"),
            ),
        };
        self.open_delete_tab(
            DeleteRequest::Scope(scope),
            context_label,
            tab_label,
            patient_name,
            patient_id,
            ui,
        );
    }

    /// Open a Delete-tree confirmation tab for the reference closure of an
    /// instance and enumerate that closure in the background.
    fn handle_delete_tree(
        &mut self,
        pi: usize,
        si: usize,
        ri: usize,
        ii: usize,
        ui: &mut egui::Ui,
    ) {
        let patient = &self.browser_tabs[self.active_browser].patients[pi];
        let patient_name = patient.patient_name.clone();
        let patient_id = patient.patient_id.clone();
        let series = &patient.studies[si].series[ri];
        let inst = &series.instances[ii];
        let context_label = format!(
            "Reference tree of #{} [{}] {}",
            inst.instance_number, series.modality, series.series_description
        );
        let tab_label = format!("Delete tree: #{}", inst.instance_number);
        let sop_uid = inst.sop_instance_uid.clone();
        self.open_delete_tab(
            DeleteRequest::ReferenceTree(sop_uid),
            context_label,
            tab_label,
            patient_name,
            patient_id,
            ui,
        );
    }

    /// Shared plumbing: push an empty Delete tab, make it active, and spawn a
    /// worker that enumerates the delete set and reports it back via
    /// `TaskResult::DeleteSetReady`.
    fn open_delete_tab(
        &mut self,
        request: DeleteRequest,
        context_label: String,
        tab_label: String,
        patient_name: String,
        patient_id: String,
        ui: &mut egui::Ui,
    ) {
        use crate::backend::delete::CoverLevel;

        let Some(delete_backend) = self.browser_tabs[self.active_browser]
            .delete_backend
            .as_ref()
        else {
            self.status = "Delete is not available for this backend.".to_owned();
            return;
        };

        let max_cover = match &request {
            DeleteRequest::Scope(scope) => scope.max_cover(),
            // A reference closure is an arbitrary instance set; never coalesce
            // it into series/study-level requests (filesystem-only anyway).
            DeleteRequest::ReferenceTree(_) => CoverLevel::Instance,
        };
        let tab = crate::ui::delete_tab::DeleteTab::new(
            context_label,
            patient_name,
            patient_id,
            delete_backend.removal_mode(),
            max_cover,
        );
        self.instance_tabs.push(ViewerTab {
            label: tab_label,
            content: TabContent::Delete {
                viewer: Box::new(tab),
                backend: Arc::clone(delete_backend),
                browser_id: self.browser_tabs[self.active_browser].id,
            },
        });
        self.active_tab = self.instance_tabs.len() - 1;
        self.show_viewer = true;
        let tab_idx = self.active_tab;

        let delete_backend = Arc::clone(delete_backend);
        let tx = self.task_tx.clone();
        let ctx = ui.ctx().clone();
        std::thread::spawn(move || {
            let result = match request {
                DeleteRequest::Scope(scope) => delete_backend.collect_scope(&scope),
                DeleteRequest::ReferenceTree(sop_uid) => {
                    delete_backend.collect_reference_closure(&sop_uid)
                }
            };
            let targets = match result {
                Ok(targets) => targets,
                Err(e) => {
                    log::warn!("[APP] delete enumeration failed: {e}");
                    Vec::new()
                }
            };
            let _ = tx.send(TaskResult::DeleteSetReady { tab_idx, targets });
            ctx.request_repaint();
        });
    }

    fn create_dicom_locator(
        &mut self,
        pi: usize,
        si: usize,
        ri: Option<usize>,
        ii: Option<usize>,
        ctx: &egui::Context,
    ) {
        use crate::config::Connection;

        let study = &self.browser_tabs[self.active_browser].patients[pi].studies[si];
        let study_uid = study.study_instance_uid.clone();

        let nav_path = match (ri, ii) {
            (Some(ri), Some(ii)) => {
                let series = &study.series[ri];
                let sop_uid = &series.instances[ii].sop_instance_uid;
                format!(
                    "/study/{}/series/{}/instance/{}",
                    study_uid, series.series_instance_uid, sop_uid
                )
            }
            (Some(ri), None) => {
                format!(
                    "/study/{}/series/{}",
                    study_uid, study.series[ri].series_instance_uid
                )
            }
            _ => format!("/study/{}", study_uid),
        };

        let current = self.address_bar.current.clone();
        let conn = self
            .address_bar
            .history
            .iter()
            .find(|c| c.address() == current.as_str());

        let locator = match conn {
            Some(Connection::Dimse(cfg)) => {
                let scheme = if cfg.use_tls { "dimses" } else { "dimse" };
                format!("{}://{}{}", scheme, cfg.address, nav_path)
            }
            Some(Connection::DicomWeb(cfg)) => {
                format!("{}{}", cfg.address.trim_end_matches('/'), nav_path)
            }
            Some(Connection::Fhir(cfg)) => {
                format!("{}{}", cfg.address.trim_end_matches('/'), nav_path)
            }
            Some(Connection::FileSystem(cfg)) => {
                format!(
                    "dicomfile://{}{}",
                    cfg.address.trim_end_matches('/'),
                    nav_path
                )
            }
            None => format!("{}{}", current.trim_end_matches('/'), nav_path),
        };

        ctx.copy_text(locator.clone());
        self.status = format!("Copied DicomLocator: {}", locator);
    }

    fn create_file_locator(
        &mut self,
        pi: usize,
        si: usize,
        ri: usize,
        ii: usize,
        ctx: &egui::Context,
    ) {
        let study = &self.browser_tabs[self.active_browser].patients[pi].studies[si];
        let series = &study.series[ri];
        let instance = &series.instances[ii];

        let Some(backend) = self.browser_tabs[self.active_browser].backend.as_ref() else {
            return;
        };

        match backend.get_instance(
            &study.study_instance_uid,
            &series.series_instance_uid,
            &instance.sop_instance_uid,
            &instance.sop_class_uid,
        ) {
            Ok(path) => {
                let locator = format!("file://{}", path.display());
                ctx.copy_text(locator.clone());
                self.status = format!("Copied FileLocator: {}", locator);
            }
            Err(e) => {
                self.status = format!("Failed to get file path: {e}");
            }
        }
    }

    /// Open (or focus) an RTSTRUCT MPR viewer tab, spawn the loading thread,
    /// and return the tab index so callers can attach additional overlays.
    fn open_rtstruct_viewer(
        &mut self,
        ui: &mut egui::Ui,
        pi: usize,
        study_uid: String,
        series_uid: String,
        sop_uid: String,
        sop_class_uid: String,
    ) -> usize {
        let tab_series_uid = format!("RTSTRUCT:{sop_uid}");
        let already_open = self.instance_tabs.iter().position(
            |t| matches!(&t.content, TabContent::Mpr { series_uid: u, .. } if *u == tab_series_uid),
        );
        if let Some(idx) = already_open {
            self.active_tab = idx;
            self.show_viewer = true;
            return idx;
        }

        let patient = &self.browser_tabs[self.active_browser].patients[pi];
        let viewer = MprViewer::new(patient_info_of(patient));

        let tab_idx = self.instance_tabs.len();
        self.instance_tabs.push(ViewerTab {
            label: "RTSTRUCT".to_owned(),
            content: TabContent::Mpr {
                series_uid: tab_series_uid,
                viewer: Box::new(viewer),
                loading: true,
                total_frames: 0,
                retrieved_instances: 0,
                total_instances: 0,
                reg_sop_uid: None,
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
        std::thread::spawn(move || {
            load_rtstruct_into_mpr(
                backend,
                study_uid,
                series_uid,
                sop_uid,
                sop_class_uid,
                tab_idx,
                tx,
                ctx,
            );
        });

        tab_idx
    }

    /// Open (or focus) a Segmentation (SEG) MPR viewer tab: opens the resolved
    /// source images as the background volume and overlays all segments from
    /// every SEG instance in the series as 3D objects.
    fn open_seg_viewer(
        &mut self,
        ui: &mut egui::Ui,
        pi: usize,
        study_uid: String,
        series_uid: String,
    ) -> usize {
        let tab_series_uid = format!("SEG:{series_uid}");
        let already_open = self.instance_tabs.iter().position(
            |t| matches!(&t.content, TabContent::Mpr { series_uid: u, .. } if *u == tab_series_uid),
        );
        if let Some(idx) = already_open {
            self.active_tab = idx;
            self.show_viewer = true;
            return idx;
        }

        let patient = &self.browser_tabs[self.active_browser].patients[pi];
        let viewer = MprViewer::new(patient_info_of(patient));

        let tab_idx = self.instance_tabs.len();
        self.instance_tabs.push(ViewerTab {
            label: "SEG".to_owned(),
            content: TabContent::Mpr {
                series_uid: tab_series_uid,
                viewer: Box::new(viewer),
                loading: true,
                total_frames: 0,
                retrieved_instances: 0,
                total_instances: 0,
                reg_sop_uid: None,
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
        std::thread::spawn(move || {
            load_seg_into_mpr(backend, study_uid, series_uid, tab_idx, tx, ctx);
        });

        tab_idx
    }

    /// Open (or focus) a Key Object Selection (KO) MPR viewer tab: resolves the
    /// KOS references and composites the referenced images (background volume),
    /// SEG segments, RTSTRUCT contours, and RTDOSE overlays into a single tab.
    fn open_kos_viewer(
        &mut self,
        ui: &mut egui::Ui,
        pi: usize,
        study_uid: String,
        series_uid: String,
        sop_uid: String,
        sop_class_uid: String,
    ) -> usize {
        let tab_series_uid = format!("KOS:{sop_uid}");
        let already_open = self.instance_tabs.iter().position(
            |t| matches!(&t.content, TabContent::Mpr { series_uid: u, .. } if *u == tab_series_uid),
        );
        if let Some(idx) = already_open {
            self.active_tab = idx;
            self.show_viewer = true;
            return idx;
        }

        let patient = &self.browser_tabs[self.active_browser].patients[pi];
        let viewer = MprViewer::new(patient_info_of(patient));

        let tab_idx = self.instance_tabs.len();
        self.instance_tabs.push(ViewerTab {
            label: "KOS".to_owned(),
            content: TabContent::Mpr {
                series_uid: tab_series_uid,
                viewer: Box::new(viewer),
                loading: true,
                total_frames: 0,
                retrieved_instances: 0,
                total_instances: 0,
                reg_sop_uid: None,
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
        let reference_backend = self.browser_tabs[self.active_browser]
            .reference_backend
            .as_ref()
            .map(Arc::clone);
        std::thread::spawn(move || {
            load_kos_into_mpr(
                backend,
                reference_backend,
                study_uid,
                series_uid,
                sop_uid,
                sop_class_uid,
                tab_idx,
                tx,
                ctx,
            );
        });

        tab_idx
    }

    /// Open an RTDOSE-only MPR viewer tab (no RTSTRUCT in bundle). The caller
    /// spawns the dose load (`load_dose_selection`); `loading` is false when
    /// nothing is loaded yet because the dose choice is ambiguous.
    fn open_dose_viewer(&mut self, pi: usize, sop_uid: String, loading: bool) -> usize {
        let tab_series_uid = format!("RTDOSE:{sop_uid}");
        let already_open = self.instance_tabs.iter().position(
            |t| matches!(&t.content, TabContent::Mpr { series_uid: u, .. } if *u == tab_series_uid),
        );
        if let Some(idx) = already_open {
            self.active_tab = idx;
            self.show_viewer = true;
            return idx;
        }

        let patient = &self.browser_tabs[self.active_browser].patients[pi];
        let viewer = MprViewer::new(patient_info_of(patient));

        let tab_idx = self.instance_tabs.len();
        self.instance_tabs.push(ViewerTab {
            label: "RTDOSE".to_owned(),
            content: TabContent::Mpr {
                series_uid: tab_series_uid,
                viewer: Box::new(viewer),
                loading,
                total_frames: 0,
                retrieved_instances: 0,
                total_instances: 0,
                reg_sop_uid: None,
            },
        });

        self.active_tab = tab_idx;
        self.show_viewer = true;

        tab_idx
    }

    /// Open (or focus) an in-pane DoseReference Viewer tab for an RT Plan and
    /// spawn the background parse. Returns the tab index.
    /// Open (or focus) the FHIR notifications tree tab. Singleton — its data
    /// lives in the shared `fhir_state`, so the tab only carries view state.
    pub(super) fn open_fhir_notifications(&mut self) {
        if let Some(idx) = self
            .instance_tabs
            .iter()
            .position(|t| matches!(&t.content, TabContent::FhirNotifications { .. }))
        {
            self.active_tab = idx;
            self.show_viewer = true;
            return;
        }
        let tab_idx = self.instance_tabs.len();
        self.instance_tabs.push(ViewerTab {
            label: "FHIR".to_owned(),
            content: TabContent::FhirNotifications {
                viewer: Box::new(
                    crate::ui::fhir_notifications_view::FhirNotificationsView::default(),
                ),
            },
        });
        self.active_tab = tab_idx;
        self.show_viewer = true;
    }

    /// Open (or focus) a tab showing the FHIR `ImagingStudy` resource for
    /// `study_uid`. Uses the resource already cached by the FHIR backend when the
    /// tree was listed (no network, works on any server); only falls back to a
    /// per-study query if it isn't cached.
    pub(super) fn open_fhir_imaging_study(&mut self, ctx: &egui::Context, study_uid: String) {
        if let Some(idx) = self.instance_tabs.iter().position(|t| {
            matches!(&t.content, TabContent::FhirResource { study_uid: u, .. } if *u == study_uid)
        }) {
            self.active_tab = idx;
            self.show_viewer = true;
            return;
        }

        // Preferred path: the raw ImagingStudy is already cached in the backend
        // from when the study tree was populated. Open the tab fully loaded.
        if let Some(resource) = self.browser_tabs[self.active_browser]
            .backend
            .as_ref()
            .and_then(|b| b.fhir_imaging_study(&study_uid))
        {
            let mut viewer = crate::ui::fhir_resource_view::FhirResourceView::default();
            viewer.set_resource(resource);
            let label = viewer
                .tab_label()
                .unwrap_or_else(|| "ImagingStudy".to_owned());
            let tab_idx = self.instance_tabs.len();
            self.instance_tabs.push(ViewerTab {
                label,
                content: TabContent::FhirResource {
                    study_uid,
                    viewer: Box::new(viewer),
                    loading: false,
                },
            });
            self.active_tab = tab_idx;
            self.show_viewer = true;
            return;
        }

        // Fallback: not cached — fetch it from the active FHIR connection async.
        let Some(cfg) = self.active_fhir_config() else {
            self.status =
                "View ImagingStudy: study not cached and no active FHIR connection.".to_owned();
            return;
        };

        let tab_idx = self.instance_tabs.len();
        self.instance_tabs.push(ViewerTab {
            label: "ImagingStudy".to_owned(),
            content: TabContent::FhirResource {
                study_uid: study_uid.clone(),
                viewer: Box::new(crate::ui::fhir_resource_view::FhirResourceView::default()),
                loading: true,
            },
        });
        self.active_tab = tab_idx;
        self.show_viewer = true;

        let base = cfg.address.trim_end_matches('/').to_owned();
        let token = cfg.jwt_token.clone();
        let tx = self.task_tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let url = format!("{base}/ImagingStudy?identifier=urn:dicom:uid|{study_uid}");
            let result = crate::backend::fhir::updates::get_fhir_json(&url, token.as_deref())
                .and_then(|bundle| extract_imaging_study(&bundle, &study_uid));
            let _ = tx.send(TaskResult::FhirResourceReady { tab_idx, result });
            ctx.request_repaint();
        });
    }

    pub(super) fn open_dose_ref_viewer(
        &mut self,
        ctx: &egui::Context,
        study_uid: String,
        series_uid: String,
        sop_uid: String,
        sop_class_uid: String,
    ) -> usize {
        let already_open = self.instance_tabs.iter().position(
            |t| matches!(&t.content, TabContent::DoseReference { sop_uid: u, .. } if *u == sop_uid),
        );
        if let Some(idx) = already_open {
            self.active_tab = idx;
            self.show_viewer = true;
            return idx;
        }

        let tab_idx = self.instance_tabs.len();
        self.instance_tabs.push(ViewerTab {
            label: "Dose Ref".to_owned(),
            content: TabContent::DoseReference {
                sop_uid: sop_uid.clone(),
                viewer: Box::new(crate::ui::dose_ref_viewer::DoseRefViewer::default()),
                loading: true,
            },
        });
        self.active_tab = tab_idx;
        self.show_viewer = true;

        let tx = self.task_tx.clone();
        let ctx = ctx.clone();
        let backend = Arc::clone(
            self.browser_tabs[self.active_browser]
                .backend
                .as_ref()
                .unwrap(),
        );
        std::thread::spawn(move || {
            super::rtplan_worker::load_dose_ref_overview(
                backend,
                study_uid,
                series_uid,
                sop_uid,
                sop_class_uid,
                tab_idx,
                tx,
                ctx,
            );
        });

        tab_idx
    }

    fn spawn_rtplan_load(
        &self,
        ui: &egui::Ui,
        study_uid: String,
        series_uid: String,
        sop_uid: String,
        sop_class_uid: String,
        tab_idx: usize,
    ) {
        let Some(backend) = self.browser_tabs[self.active_browser]
            .backend
            .as_ref()
            .map(Arc::clone)
        else {
            return;
        };
        let tx = self.task_tx.clone();
        let ctx = ui.ctx().clone();
        std::thread::spawn(move || {
            super::rtplan_worker::load_rtplan_into_mpr(
                backend,
                study_uid,
                series_uid,
                sop_uid,
                sop_class_uid,
                tab_idx,
                tx,
                ctx,
            );
        });
    }

    fn set_loaded_instances(&mut self, tab_idx: usize, instances: Vec<LoadedInstanceRef>) {
        if let Some(tab) = self.instance_tabs.get_mut(tab_idx)
            && let TabContent::Mpr { viewer, .. } = &mut tab.content
        {
            viewer.loaded_instances = instances;
        }
    }

    /// Derive the plan/date display info from the RT bundle that contains the
    /// given plan, dose, or struct SOP UID, and store it on the viewer.
    fn set_rt_bundle_display_info(
        &mut self,
        tab_idx: usize,
        plan_sop_uid: Option<&str>,
        dose_sop_uid: Option<&str>,
        ss_sop_uid: Option<&str>,
    ) {
        let Some(state) = self.rt_bundle_state.as_ref() else {
            return;
        };

        let bundle = state.bundles.iter().find(|b| {
            plan_sop_uid.is_some_and(|u| b.plan.as_ref().is_some_and(|p| p.sop_uid == u))
                || dose_sop_uid.is_some_and(|u| b.doses.iter().any(|d| d.sop_uid == u))
                || ss_sop_uid
                    .is_some_and(|u| b.structure_set.as_ref().is_some_and(|s| s.sop_uid == u))
        });
        let Some(bundle) = bundle else {
            return;
        };

        let info = if let Some(plan) = &bundle.plan {
            RtBundleDisplayInfo {
                label: plan.plan_label.clone(),
                date: plan.plan_date.clone(),
                time: plan.plan_time.clone(),
            }
        } else if let Some(ss) = &bundle.structure_set {
            RtBundleDisplayInfo {
                label: ss.ss_label.clone(),
                date: ss.ss_date.clone(),
                time: ss.ss_time.clone(),
            }
        } else if let Some(dose) = bundle.doses.first() {
            RtBundleDisplayInfo {
                label: dose.dose_comment.clone(),
                date: String::new(),
                time: String::new(),
            }
        } else {
            return;
        };

        if let Some(tab) = self.instance_tabs.get_mut(tab_idx)
            && let TabContent::Mpr { viewer, .. } = &mut tab.content
        {
            viewer.rt_bundle_info = Some(info);
        }
    }

    pub(super) fn find_instance_indices_by_selection(
        &self,
        selection: &DiffSelection,
    ) -> Option<(usize, usize, usize, usize)> {
        for (pi, patient) in self.browser_tabs[self.active_browser]
            .patients
            .iter()
            .enumerate()
        {
            for (si, study) in patient.studies.iter().enumerate() {
                if study.study_instance_uid != selection.study_uid {
                    continue;
                }
                for (ri, series) in study.series.iter().enumerate() {
                    if series.series_instance_uid != selection.series_uid {
                        continue;
                    }
                    if let Some(ii) = series
                        .instances
                        .iter()
                        .position(|inst| inst.sop_instance_uid == selection.sop_uid)
                    {
                        return Some((pi, si, ri, ii));
                    }
                }
            }
        }
        None
    }

    pub(super) fn find_instance_indices_by_sop_uid(
        &self,
        sop_uid: &str,
    ) -> Option<(usize, usize, usize, usize)> {
        for (pi, patient) in self.browser_tabs[self.active_browser]
            .patients
            .iter()
            .enumerate()
        {
            for (si, study) in patient.studies.iter().enumerate() {
                for (ri, series) in study.series.iter().enumerate() {
                    if let Some(ii) = series
                        .instances
                        .iter()
                        .position(|inst| inst.sop_instance_uid == sop_uid)
                    {
                        return Some((pi, si, ri, ii));
                    }
                }
            }
        }
        None
    }

    pub(super) fn open_remote_instance_view(
        &mut self,
        pi: usize,
        si: usize,
        ri: usize,
        ii: usize,
        ctx: &egui::Context,
    ) {
        let Some(_backend) = self.browser_tabs[self.active_browser].backend.as_ref() else {
            self.status = "No active backend".to_owned();
            return;
        };
        let patient = &self.browser_tabs[self.active_browser].patients[pi];
        let study = &patient.studies[si];
        let series = &study.series[ri];
        let instance = &series.instances[ii];
        let study_uid = study.study_instance_uid.clone();
        let series_uid = series.series_instance_uid.clone();
        let sop_uid = instance.sop_instance_uid.clone();
        let sop_class_uid = instance.sop_class_uid.clone();
        let modality = series.modality.clone();
        let series_desc = series.series_description.clone();
        let inst_num = instance.instance_number.clone();

        let already_open = self.instance_tabs.iter().position(|t| {
            matches!(
                &t.content,
                TabContent::Attribute { sop_uid: u, .. }
                    | TabContent::StructuredReport { sop_uid: u, .. }
                    if *u == sop_uid
            )
        });
        if let Some(idx) = already_open {
            self.active_tab = idx;
            self.show_viewer = true;
            return;
        }

        let tab_idx = self.instance_tabs.len();
        if backend::is_structured_report(&modality) {
            self.instance_tabs.push(ViewerTab {
                label: modality.clone(),
                content: TabContent::StructuredReport {
                    sop_uid: sop_uid.clone(),
                    diff_source: self.make_diff_source(pi, si, ri, ii),
                    viewer: SrViewer::default(),
                    loading: true,
                },
            });
        } else {
            self.instance_tabs.push(ViewerTab {
                label: modality.clone(),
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
                },
            });
        }

        self.active_tab = tab_idx;
        self.show_viewer = true;

        let tx = self.task_tx.clone();
        let ctx = ctx.clone();
        let backend = Arc::clone(
            self.browser_tabs[self.active_browser]
                .backend
                .as_ref()
                .unwrap(),
        );
        std::thread::spawn(move || {
            let result =
                backend.get_instance_object(&study_uid, &series_uid, &sop_uid, &sop_class_uid);
            let _ = tx.send(TaskResult::InstanceFileReady {
                series_desc,
                inst_num,
                tab_idx,
                result,
            });
            ctx.request_repaint();
        });
    }

    pub(super) fn open_remote_structured_report_view(
        &mut self,
        pi: usize,
        si: usize,
        ri: usize,
        ii: usize,
        ctx: &egui::Context,
    ) {
        let Some(_backend) = self.browser_tabs[self.active_browser].backend.as_ref() else {
            self.status = "No active backend".to_owned();
            return;
        };
        let study = &self.browser_tabs[self.active_browser].patients[pi].studies[si];
        let series = &study.series[ri];
        let instance = &series.instances[ii];
        let study_uid = study.study_instance_uid.clone();
        let series_uid = series.series_instance_uid.clone();
        let sop_uid = instance.sop_instance_uid.clone();
        let sop_class_uid = instance.sop_class_uid.clone();
        let series_desc = series.series_description.clone();
        let inst_num = instance.instance_number.clone();

        if let Some(idx) = self.instance_tabs.iter().position(|t| {
            matches!(&t.content, TabContent::StructuredReport { sop_uid: u, .. } if *u == sop_uid)
        }) {
            self.active_tab = idx;
            self.show_viewer = true;
            return;
        }

        let tab_idx = self.instance_tabs.len();
        self.instance_tabs.push(ViewerTab {
            label: series.modality.clone(),
            content: TabContent::StructuredReport {
                sop_uid: sop_uid.clone(),
                diff_source: self.make_diff_source(pi, si, ri, ii),
                viewer: SrViewer::default(),
                loading: true,
            },
        });

        self.active_tab = tab_idx;
        self.show_viewer = true;

        let tx = self.task_tx.clone();
        let ctx = ctx.clone();
        let backend = Arc::clone(
            self.browser_tabs[self.active_browser]
                .backend
                .as_ref()
                .unwrap(),
        );
        std::thread::spawn(move || {
            let result =
                backend.get_instance_object(&study_uid, &series_uid, &sop_uid, &sop_class_uid);
            let _ = tx.send(TaskResult::InstanceFileReady {
                series_desc,
                inst_num,
                tab_idx,
                result,
            });
            ctx.request_repaint();
        });
    }

    pub(super) fn open_remote_registration_view(
        &mut self,
        pi: usize,
        si: usize,
        ri: usize,
        ii: usize,
        ctx: &egui::Context,
    ) {
        let Some(_backend) = self.browser_tabs[self.active_browser].backend.as_ref() else {
            self.status = "No active backend".to_owned();
            return;
        };
        let patient = &self.browser_tabs[self.active_browser].patients[pi];
        let study = &patient.studies[si];
        let series = &study.series[ri];
        let inst = &series.instances[ii];

        let sop_uid = inst.sop_instance_uid.clone();
        let sop_class_uid = inst.sop_class_uid.clone();
        let study_uid = study.study_instance_uid.clone();
        let series_uid = series.series_instance_uid.clone();

        let already_open = self.instance_tabs.iter().position(
            |t| matches!(&t.content, TabContent::Mpr { reg_sop_uid: Some(u), .. } if *u == sop_uid),
        );
        if let Some(idx) = already_open {
            self.active_tab = idx;
            self.show_viewer = true;
            return;
        }

        let tab_idx = self.instance_tabs.len();
        let mpr_viewer = MprViewer::new(patient_info_of(patient));

        self.instance_tabs.push(ViewerTab {
            label: "REG".to_owned(),
            content: TabContent::Mpr {
                series_uid: series_uid.clone(),
                viewer: Box::new(mpr_viewer),
                loading: true,
                total_frames: 0,
                retrieved_instances: 0,
                total_instances: 0,
                reg_sop_uid: Some(sop_uid.clone()),
            },
        });
        self.active_tab = tab_idx;
        self.show_viewer = true;

        let tx = self.task_tx.clone();
        let ctx = ctx.clone();
        let backend = Arc::clone(
            self.browser_tabs[self.active_browser]
                .backend
                .as_ref()
                .unwrap(),
        );
        let patients = self.browser_tabs[self.active_browser].patients.clone();
        std::thread::spawn(move || {
            load_registration(
                backend,
                study_uid,
                series_uid,
                sop_uid,
                sop_class_uid,
                patients,
                tab_idx,
                tx,
                ctx,
            );
        });
    }
}

/// Pull the `ImagingStudy` resource matching `uid` out of a search-result
/// `Bundle`; prefer an exact StudyInstanceUID match, else fall back to the first
/// ImagingStudy in the bundle.
fn extract_imaging_study(
    bundle: &serde_json::Value,
    uid: &str,
) -> Result<serde_json::Value, String> {
    use serde_json::Value;
    let Some(entries) = bundle.get("entry").and_then(Value::as_array) else {
        return Err(format!("ImagingStudy {uid} not found (empty response)."));
    };
    let mut first: Option<Value> = None;
    for e in entries {
        let Some(res) = e.get("resource") else {
            continue;
        };
        if res.get("resourceType").and_then(Value::as_str) != Some("ImagingStudy") {
            continue;
        }
        if crate::backend::fhir::updates::imaging_study_uid(res).as_deref() == Some(uid) {
            return Ok(res.clone());
        }
        if first.is_none() {
            first = Some(res.clone());
        }
    }
    first.ok_or_else(|| format!("ImagingStudy with StudyInstanceUID {uid} not found."))
}
