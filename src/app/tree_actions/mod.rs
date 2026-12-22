mod anonymize_actions;
mod deface_actions;
mod delete_actions;
mod download_actions;
mod extract_actions;
mod fhir_actions;
mod locator_actions;
mod patient_overview_open;
mod remote_open;
pub(in crate::app) use remote_open::retrieve_for_view;
mod rt_bundles;
mod scope_open;
mod selection_actions;
mod series_overview;
mod tree_load;
mod viewer_open;

pub(in crate::app) use patient_overview_open::{OVERVIEW_LABEL_STALE, overview_rt_bundles};
pub(in crate::app) use viewer_open::patient_info_from_tag;
mod zip_actions;

use std::sync::Arc;

use crate::ui::structure_view::StructureViewContent;
use crate::ui::tree_view::{TreeAction, TreeSelection};

use super::DicomBrowserApp;

/// The instance-level action that opens `viewer` for one instance of a series.
/// `None` for the whole-series viewers, which are not addressed per instance.
pub(super) fn per_instance_view_action(
    viewer: crate::backend::SeriesViewer,
    pi: usize,
    si: usize,
    ri: usize,
    ii: usize,
) -> Option<TreeAction> {
    use crate::backend::SeriesViewer;
    match viewer {
        SeriesViewer::ImageStack | SeriesViewer::Segmentation | SeriesViewer::RtImageSet => None,
        SeriesViewer::StructureSet => Some(TreeAction::ViewRtStructureSet(pi, si, ri, ii)),
        SeriesViewer::Dose => Some(TreeAction::ViewDose { pi, si, ri, ii }),
        SeriesViewer::Registration => Some(TreeAction::ViewRegistration(pi, si, ri, ii)),
        SeriesViewer::KeyObject => Some(TreeAction::ViewKeyObjectSelection { pi, si, ri, ii }),
        // An RT Plan has two viewers; the MLC one is the primary.
        SeriesViewer::RtPlan => Some(TreeAction::ViewMlcLeaves { pi, si, ri, ii }),
    }
}

impl DicomBrowserApp {
    /// The address of the tree instance at `(pi, si, ri, ii)` in the active
    /// browser tab.
    pub(in crate::app) fn tree_instance_ref(
        &self,
        pi: usize,
        si: usize,
        ri: usize,
        ii: usize,
    ) -> Option<crate::backend::InstanceRef> {
        let tab = self.browser();
        let study = tab.study(pi, si)?;
        let series = tab.series(pi, si, ri)?;
        let instance = tab.instance(pi, si, ri, ii)?;
        Some(crate::backend::InstanceRef::new(
            &study.study_instance_uid,
            &series.series_instance_uid,
            &instance.sop_instance_uid,
            &instance.sop_class_uid,
        ))
    }

    /// A tree action named a node that is no longer there: the tree was
    /// re-queried or reloaded between the click and now. The action is
    /// dropped, as when no backend is connected.
    pub(in crate::app) fn tree_node_gone(&mut self) {
        self.status = "That item is no longer in the tree — it was refreshed.".to_owned();
    }

    /// Process all tree actions produced by `tree_view::show_tree` in a single frame.
    pub(super) fn handle_tree_actions(&mut self, actions: Vec<TreeAction>, ui: &mut egui::Ui) {
        for action in actions {
            match action {
                TreeAction::InstanceActivated(pi, si, ri, ii) => {
                    self.open_remote_instance_view(pi, si, ri, ii);
                }
                TreeAction::PreviewPdf(pi, si, ri, ii) => {
                    self.open_remote_pdf_view(pi, si, ri, ii);
                }
                TreeAction::OpenPdfExternally(pi, si, ri, ii) => {
                    self.open_remote_pdf_externally(pi, si, ri, ii);
                }
                TreeAction::SelectDiffBase(pi, si, ri, ii) => {
                    let Some(base) = self.make_diff_source(pi, si, ri, ii) else {
                        self.tree_node_gone();
                        continue;
                    };
                    self.status = format!("Diff file A selected: {}", base.label());
                    self.diff_base = Some(base);
                }
                TreeAction::CompareWithDiffBase(pi, si, ri, ii) => {
                    let Some(base) = self.diff_base.clone() else {
                        self.status = "No diff file A selected yet. Right-click an instance and choose 'Set as Diff File A'.".to_owned();
                        continue;
                    };
                    let Some(right) = self.make_diff_source(pi, si, ri, ii) else {
                        self.tree_node_gone();
                        continue;
                    };
                    self.open_diff_between(base, right);
                }
                TreeAction::CompareWithOpenFile(pi, si, ri, ii, open_sop_uid) => {
                    let Some(right) = self.make_diff_source(pi, si, ri, ii) else {
                        self.tree_node_gone();
                        continue;
                    };

                    if let Some(left) = self.find_open_diff_source_by_sop_uid(&open_sop_uid) {
                        self.open_diff_between(left, right);
                        continue;
                    }

                    self.status = "Selected open file is no longer available for diff".to_owned();
                }
                TreeAction::ViewSeries(pi, si, ri) => {
                    self.view_series(pi, si, ri, ui);
                }
                TreeAction::LoadSeries(pi, si) => {
                    self.load_series(pi, si);
                }
                TreeAction::LoadInstances(pi, si, ri) => {
                    self.load_instances(pi, si, ri);
                }
                TreeAction::OpenSearch { pi, si, ri, ii } => {
                    self.open_search_panel(pi, si, ri, ii);
                }
                TreeAction::OpenTransMove { pi, si, ri, ii } => {
                    self.open_trans_move(pi, si, ri, ii);
                }
                TreeAction::LoadReferences(pi, si, ri, ii) => {
                    self.load_references(pi, si, ri, ii);
                }
                TreeAction::ViewRegistration(pi, si, ri, ii) => {
                    self.open_remote_registration_view(pi, si, ri, ii);
                }
                TreeAction::ViewMlcLeaves { pi, si, ri, ii } => {
                    self.view_mlc_leaves(pi, si, ri, ii);
                }
                TreeAction::ViewDoseReferences { pi, si, ri, ii } => {
                    self.view_dose_references(pi, si, ri, ii);
                }
                TreeAction::ViewRtStructureSet(pi, si, ri, ii) => {
                    self.view_rt_structure_set(pi, si, ri, ii);
                }
                TreeAction::PhantomFromStructureSet(pi, si, ri, ii) => {
                    self.phantom_from_structure_set(pi, si, ri, ii);
                }
                TreeAction::ViewSegmentation(pi, si, ri, _ii) => {
                    self.view_segmentation(pi, si, ri);
                }
                TreeAction::ViewDose { pi, si, ri, ii } => {
                    self.view_dose(pi, si, ri, ii);
                }
                TreeAction::ViewKeyObjectSelection { pi, si, ri, ii } => {
                    self.view_key_object_selection(pi, si, ri, ii);
                }
                TreeAction::ViewRtStructureSetFromBundle { pi, rtstruct } => {
                    self.view_rt_structure_set_from_bundle(pi, rtstruct);
                }
                TreeAction::ViewRtPlan {
                    pi,
                    plan,
                    rtstruct,
                    rt_image_locations,
                } => {
                    self.view_rt_plan(pi, plan, rtstruct, rt_image_locations);
                }
                TreeAction::ViewRtDose(request) => {
                    self.view_rt_dose(request);
                }
                TreeAction::ViewBaselineBundle {
                    pi,
                    kos,
                    primary_dose_sop_uid,
                    initial_dose_sop_uid,
                } => {
                    self.view_baseline_bundle(pi, kos, primary_dose_sop_uid, initial_dose_sop_uid);
                }
                TreeAction::ViewInstanceAttributes(pi, si, ri, ii) => {
                    self.view_instance_attributes(pi, si, ri, ii);
                }
                TreeAction::OpenInstanceAttributesByUid {
                    pi,
                    instance: target,
                    modality,
                } => {
                    self.open_instance_attributes_by_uid(pi, target, modality);
                }
                TreeAction::ViewPatientOverview { pi } => {
                    self.start_patient_overview(pi, ui.ctx());
                }
                TreeAction::NavigateToSop {
                    sop_uid,
                    study_uid,
                    series_uid,
                } => {
                    self.navigate_to_sop(sop_uid, study_uid, series_uid);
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
                    self.open_extract_data_study(pi, si);
                }
                TreeAction::ExtractDataSeries { pi, si, ri } => {
                    self.open_extract_data_series(pi, si, ri);
                }
                TreeAction::OpenSelection { pi, si, ri } => {
                    self.handle_open_selection(pi, si, ri);
                }
                TreeAction::OpenMultiSelection => {
                    self.handle_open_multi_selection();
                }
                TreeAction::SelectWithReferences { pi, si, ri, ii } => {
                    self.handle_select_with_references(Some((pi, si, ri, ii)));
                }
                TreeAction::SelectPickedWithReferences => {
                    self.handle_select_with_references(None);
                }
                TreeAction::CreateZip { pi, si, ri, ii } => {
                    self.handle_create_zip(pi, si, ri, ii);
                }
                TreeAction::Download { pi, si, ri, ii } => {
                    self.handle_download(pi, si, ri, ii, ui.ctx());
                }
                TreeAction::Anonymize { pi, si, ri, ii } => {
                    self.handle_anonymize(pi, si, ri, ii);
                }
                TreeAction::DeleteScope { pi, si, ri, ii } => {
                    self.handle_delete_scope(pi, si, ri, ii);
                }
                TreeAction::DeleteTree { pi, si, ri, ii } => {
                    self.handle_delete_tree(pi, si, ri, ii);
                }
                TreeAction::CreateNotification { pi, si } => {
                    self.handle_create_notification(pi, si);
                }
                TreeAction::ViewImagingStudy { pi, si } => {
                    self.view_imaging_study(pi, si);
                }
                TreeAction::ReloadPatient { pi } => {
                    self.start_patient_reload(self.active_browser, pi);
                }
                TreeAction::ReloadStudy { pi, si } => {
                    self.start_study_reload(self.active_browser, pi, si);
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
                TreeAction::DragStarted { pi, si, ri, ii } => {
                    self.start_tree_drag(pi, si, ri, ii, ui.ctx());
                }
            }
        }
    }

    pub(super) fn open_search_panel(
        &mut self,
        pi: usize,
        si: Option<usize>,
        ri: Option<usize>,
        ii: Option<usize>,
    ) {
        self.browser_mut().search.active = true;
        // Move keyboard focus into the search field so the user can
        // start typing immediately once the panel opens.
        self.browser_mut().search.focus_request = true;
        // Select the node the search was opened on so both the displayed
        // attributes and the search scope (derived from the selection at
        // search time) reflect it.
        self.browser_mut().selection = TreeSelection {
            patient_idx: Some(pi),
            study_idx: si,
            series_idx: ri,
            instance_idx: ii,
        };
        self.show_structure_view = true;
        self.browser_mut().structure_view_content = StructureViewContent::QueryAttributes;
    }

    pub(super) fn open_trans_move(
        &mut self,
        pi: usize,
        si: Option<usize>,
        ri: Option<usize>,
        ii: Option<usize>,
    ) {
        if let Some(spec) = self.build_trans_move_spec(pi, si, ri, ii) {
            let Some(backend) = self.browser().backend.as_ref() else {
                self.status = "No active backend to move from.".to_owned();
                return;
            };
            let first_addr = self
                .address_bar
                .history
                .first()
                .map(|c| c.address().to_owned());
            if !self.trans_move_dialog.open_for(
                spec,
                crate::backend::trans_move::TransMoveSource::Backend(Arc::clone(backend)),
                first_addr.as_deref(),
            ) {
                self.status = super::trans_move::TRANSFER_BUSY.to_owned();
            }
        } else {
            self.status = "No active backend to move from.".to_owned();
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
