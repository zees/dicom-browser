use std::sync::Arc;

use crate::backend;
use crate::ui::mpr_viewer::{LoadedInstanceRef, MprViewer, PatientInfo, RtBundleDisplayInfo};

use super::super::DicomBrowserApp;
use super::super::dose_worker::{FirstImageGate, load_dose_selection};
use super::super::kos_worker::{load_baseline_into_mpr, load_kos_into_mpr};
use super::super::rtstruct_worker::load_rtstruct_into_mpr;
use super::super::seg_worker::load_seg_into_mpr;
use super::super::types::{PatientTag, TabContent, TabGroup, TabId, ViewerTabInit};

/// Bundle the four patient-demographic fields from a `Patient` into the
/// `PatientInfo` the MPR viewer expects. Used at every MPR tab construction
/// site so we don't have to repeat four `clone()` lines.
pub(super) fn patient_info_of(p: &backend::Patient) -> PatientInfo {
    patient_info_from_tag(&PatientTag::from_patient(p))
}

/// The same conversion from the demographics a viewer tab already carries, so
/// the tab's patient group and the MPR viewer's patient pane cannot drift.
pub(in crate::app) fn patient_info_from_tag(t: &PatientTag) -> PatientInfo {
    PatientInfo {
        name: t.name.clone(),
        id: t.id.clone(),
        birth_date: t.birth_date.clone(),
        sex: t.sex.clone(),
    }
}

impl DicomBrowserApp {
    /// Open (or focus) an RTSTRUCT MPR viewer tab, spawn the loading thread,
    /// and return the tab's id so callers can attach additional overlays.
    pub(super) fn open_rtstruct_viewer(
        &mut self,
        ui: &mut egui::Ui,
        pi: usize,
        rtstruct: backend::InstanceRef,
    ) -> TabId {
        let tab_series_uid = format!("RTSTRUCT:{}", rtstruct.sop_uid);
        let already_open = self.instance_tabs.iter().position(
            |t| matches!(&t.content, TabContent::Mpr { series_uid: u, .. } if *u == tab_series_uid),
        );
        if let Some(idx) = already_open {
            self.active_tab = idx;
            self.show_viewer = true;
            return self.instance_tabs[idx].id;
        }

        let patient = &self.browser_tabs[self.active_browser].patients[pi];
        let viewer = MprViewer::new(patient_info_of(patient));

        let (tab_idx, tab_id) = self.push_tab(ViewerTabInit {
            origin_address: self.active_origin_address(),
            group: self.patient_group(pi),
            label: "RTSTRUCT".to_owned(),
            detail: None,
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
        // A structure set the patient's RT Bundles have scanned lists its
        // images, so they can start arriving before the structure set does.
        let cached = self.rtstruct_info_for_patient(pi, &rtstruct.sop_uid);
        std::thread::spawn(move || {
            load_rtstruct_into_mpr(backend, rtstruct, cached, tab_id, tx, ctx);
        });

        tab_id
    }

    /// Open (or focus) a Segmentation (SEG) MPR viewer tab: opens the resolved
    /// source images as the background volume and overlays all segments from
    /// every SEG instance in the series as 3D objects.
    pub(super) fn open_seg_viewer(
        &mut self,
        ui: &mut egui::Ui,
        pi: usize,
        study_uid: String,
        series_uid: String,
    ) -> TabId {
        let tab_series_uid = format!("SEG:{series_uid}");
        let already_open = self.instance_tabs.iter().position(
            |t| matches!(&t.content, TabContent::Mpr { series_uid: u, .. } if *u == tab_series_uid),
        );
        if let Some(idx) = already_open {
            self.active_tab = idx;
            self.show_viewer = true;
            return self.instance_tabs[idx].id;
        }

        let patient = &self.browser_tabs[self.active_browser].patients[pi];
        let viewer = MprViewer::new(patient_info_of(patient));

        let (tab_idx, tab_id) = self.push_tab(ViewerTabInit {
            origin_address: self.active_origin_address(),
            group: self.patient_group(pi),
            label: "SEG".to_owned(),
            detail: None,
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
            load_seg_into_mpr(backend, study_uid, series_uid, tab_id, tx, ctx);
        });

        tab_id
    }

    /// Open (or focus) a Key Object Selection (KO) MPR viewer tab: resolves the
    /// KOS references and composites the referenced images (background volume),
    /// SEG segments, RTSTRUCT contours, and RTDOSE overlays into a single tab.
    pub(super) fn open_kos_viewer(
        &mut self,
        ui: &mut egui::Ui,
        pi: usize,
        kos: backend::InstanceRef,
    ) -> TabId {
        let tab_series_uid = format!("KOS:{}", kos.sop_uid);
        let already_open = self.instance_tabs.iter().position(
            |t| matches!(&t.content, TabContent::Mpr { series_uid: u, .. } if *u == tab_series_uid),
        );
        if let Some(idx) = already_open {
            self.active_tab = idx;
            self.show_viewer = true;
            return self.instance_tabs[idx].id;
        }

        let patient = &self.browser_tabs[self.active_browser].patients[pi];
        let viewer = MprViewer::new(patient_info_of(patient));

        let (tab_idx, tab_id) = self.push_tab(ViewerTabInit {
            origin_address: self.active_origin_address(),
            group: self.patient_group(pi),
            label: "KOS".to_owned(),
            detail: None,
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
            load_kos_into_mpr(backend, reference_backend, kos, tab_id, tx, ctx);
        });

        tab_id
    }

    /// Open (or focus) the MPR tab of a dose-baseline bundle (plan-73) and spawn
    /// its load. `doses` is the bundle's list, the primary first; `initial`
    /// indexes the dose shown first.
    pub(super) fn open_baseline_viewer(
        &mut self,
        ui: &mut egui::Ui,
        pi: usize,
        label: &str,
        kos: backend::InstanceRef,
        doses: Vec<crate::model::RtDoseInfo>,
        initial: usize,
    ) -> (TabId, bool) {
        let tab_series_uid = format!(
            "BASELINE:{}",
            doses.first().map_or("", |d| d.sop_uid.as_str())
        );
        let already_open = self.instance_tabs.iter().position(
            |t| matches!(&t.content, TabContent::Mpr { series_uid: u, .. } if *u == tab_series_uid),
        );
        if let Some(idx) = already_open {
            self.active_tab = idx;
            self.show_viewer = true;
            return (self.instance_tabs[idx].id, false);
        }

        let patient = &self.browser_tabs[self.active_browser].patients[pi];
        let viewer = MprViewer::new(patient_info_of(patient));

        let (tab_idx, tab_id) = self.push_tab(ViewerTabInit {
            origin_address: self.active_origin_address(),
            group: self.patient_group(pi),
            label: label.to_owned(),
            detail: None,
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
            load_baseline_into_mpr(
                backend,
                reference_backend,
                kos,
                doses,
                initial,
                tab_id,
                tx,
                ctx,
            );
        });

        (tab_id, true)
    }

    /// Open an RTDOSE-only MPR viewer tab (no RTSTRUCT in bundle). The caller
    /// spawns the dose load (`load_dose_selection`); `loading` is false when
    /// nothing is loaded yet because the dose choice is ambiguous.
    pub(super) fn open_dose_viewer(&mut self, pi: usize, sop_uid: String, loading: bool) -> TabId {
        let tab_series_uid = format!("RTDOSE:{sop_uid}");
        let already_open = self.instance_tabs.iter().position(
            |t| matches!(&t.content, TabContent::Mpr { series_uid: u, .. } if *u == tab_series_uid),
        );
        if let Some(idx) = already_open {
            self.active_tab = idx;
            self.show_viewer = true;
            return self.instance_tabs[idx].id;
        }

        let patient = &self.browser_tabs[self.active_browser].patients[pi];
        let viewer = MprViewer::new(patient_info_of(patient));

        let (tab_idx, tab_id) = self.push_tab(ViewerTabInit {
            origin_address: self.active_origin_address(),
            group: self.patient_group(pi),
            label: "RTDOSE".to_owned(),
            detail: None,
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

        tab_id
    }

    /// Open (or focus) an in-pane MLC Viewer tab for an RT Plan and spawn the
    /// background parse. Returns the tab's id.
    ///
    /// The backend is passed in rather than taken from the active browser tab:
    /// a plan opened from an instance tab fetches from the backend that tab was
    /// opened on, which need not be the one in front now.
    pub(in crate::app) fn open_mlc_viewer(
        &mut self,
        ctx: &egui::Context,
        backend: Arc<dyn crate::backend::DicomBackend>,
        plan: backend::InstanceRef,
        // Patient of the plan this was opened from: the tree node's patient, or
        // the originating tab's group when opened from a tab menu.
        group: TabGroup,
        // Beam Number to open on, when the caller asked for a particular beam.
        preselect_beam: Option<i32>,
    ) -> TabId {
        let already_open = self.instance_tabs.iter().position(
            |t| matches!(&t.content, TabContent::MlcLeaves { sop_uid: u, .. } if *u == plan.sop_uid),
        );
        if let Some(idx) = already_open {
            self.active_tab = idx;
            self.show_viewer = true;
            if let Some(number) = preselect_beam
                && let Some(TabContent::MlcLeaves { viewer, .. }) =
                    self.instance_tabs.get_mut(idx).map(|t| &mut t.content)
            {
                viewer.request_beam_number(number);
            }
            return self.instance_tabs[idx].id;
        }

        let mut viewer = Box::new(crate::ui::mlc_view::MlcView::default());
        if let Some(number) = preselect_beam {
            viewer.request_beam_number(number);
        }
        let (tab_idx, tab_id) = self.push_tab(ViewerTabInit {
            origin_address: self.active_origin_address(),
            group,
            label: "MLC".to_owned(),
            detail: None,
            content: TabContent::MlcLeaves {
                sop_uid: plan.sop_uid.clone(),
                viewer,
                loading: true,
            },
        });
        self.active_tab = tab_idx;
        self.show_viewer = true;

        let tx = self.task_tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            super::super::rtplan_worker::load_rtplan_for_mlc_tab(backend, plan, tab_id, tx, ctx);
        });

        tab_id
    }

    /// Open (or focus) an in-pane DoseReference Viewer tab for an RT Plan and
    /// spawn the background parse. Returns the tab's id.
    pub(in crate::app) fn open_dose_ref_viewer(
        &mut self,
        ctx: &egui::Context,
        plan: backend::InstanceRef,
        // Patient of the plan this was opened from (see `open_mlc_viewer`).
        group: TabGroup,
    ) -> TabId {
        let already_open = self.instance_tabs.iter().position(
            |t| matches!(&t.content, TabContent::DoseReference { sop_uid: u, .. } if *u == plan.sop_uid),
        );
        if let Some(idx) = already_open {
            self.active_tab = idx;
            self.show_viewer = true;
            return self.instance_tabs[idx].id;
        }

        let (tab_idx, tab_id) = self.push_tab(ViewerTabInit {
            origin_address: self.active_origin_address(),
            group,
            label: "Dose Ref".to_owned(),
            detail: None,
            content: TabContent::DoseReference {
                sop_uid: plan.sop_uid.clone(),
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
            super::super::rtplan_worker::load_dose_ref_overview(backend, plan, tab_id, tx, ctx);
        });

        tab_id
    }

    pub(super) fn spawn_rtplan_load(
        &self,
        ui: &egui::Ui,
        plan: backend::InstanceRef,
        tab_id: TabId,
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
            super::super::rtplan_worker::load_rtplan_into_mpr(backend, plan, tab_id, tx, ctx);
        });
    }

    pub(super) fn set_loaded_instances(
        &mut self,
        tab_id: TabId,
        instances: Vec<LoadedInstanceRef>,
    ) {
        if let Some(tab) = self.tab_by_id_mut(tab_id)
            && let TabContent::Mpr { viewer, .. } = &mut tab.content
        {
            viewer.loaded_instances = instances;
        }
    }

    /// Hand the bundle's located RT Images to the MPR tab at `tab_id`, which
    /// resolves its plan's references against them once the plan has loaded
    /// (plan-57 §7). Nothing loads until the MLC pane asks.
    pub(super) fn set_rt_image_locations(
        &mut self,
        tab_id: TabId,
        locations: std::sync::Arc<crate::model::RtImageLocations>,
    ) {
        if let Some(tab) = self.tab_by_id_mut(tab_id)
            && let TabContent::Mpr { viewer, .. } = &mut tab.content
        {
            viewer.set_rt_image_locations(locations);
        }
    }

    /// Derive the plan/date display info from the RT bundle that contains the
    /// given plan, dose, or struct SOP UID, and store it on the viewer.
    pub(super) fn set_rt_bundle_display_info(
        &mut self,
        tab_id: TabId,
        plan_sop_uid: Option<&str>,
        dose_sop_uid: Option<&str>,
        ss_sop_uid: Option<&str>,
    ) {
        // The RT Bundles state now lives on the patient's own `PatientOverview`
        // tab rather than a per-connection singleton — find that tab by the
        // same patient group the newly-opened tab (`tab_id`) was just filed
        // under, from the browser tab it was opened from (the active one).
        let Some(group) = self.tab_by_id(tab_id).map(|t| t.group.clone()) else {
            return;
        };
        let browser_id = self.browser_tabs[self.active_browser].id;
        // The Images pane lists the image sets registered to the bundle's CT,
        // from the same overview (plan-52).
        self.attach_bundle_image_sets(tab_id, browser_id);
        let Some(state) = self
            .instance_tabs
            .iter()
            .find_map(|t| super::overview_rt_bundles(t, &group, browser_id).flatten())
        else {
            return;
        };

        // The bundle the dose is the key of first: a baseline's earlier-treatment
        // dose is listed by later baselines too (plan-73).
        let bundle = state
            .bundles
            .iter()
            .find(|b| dose_sop_uid.is_some() && b.key() == dose_sop_uid)
            .or_else(|| {
                state.bundles.iter().find(|b| {
                    plan_sop_uid.is_some_and(|u| b.plan.as_ref().is_some_and(|p| p.sop_uid == u))
                        || dose_sop_uid.is_some_and(|u| b.doses.iter().any(|d| d.sop_uid == u))
                        || ss_sop_uid.is_some_and(|u| {
                            b.structure_set.as_ref().is_some_and(|s| s.sop_uid == u)
                        })
                })
            });
        let Some(bundle) = bundle else {
            return;
        };

        let info = if let Some(b) = &bundle.baseline {
            RtBundleDisplayInfo {
                label: bundle.label.clone(),
                date: b.kos.content_date.clone(),
                time: b.kos.content_time.clone(),
            }
        } else if let Some(plan) = &bundle.plan {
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

        if let Some(tab) = self.tab_by_id_mut(tab_id)
            && let TabContent::Mpr { viewer, .. } = &mut tab.content
        {
            viewer.rt_bundle_info = Some(info);
        }
    }
}

impl DicomBrowserApp {
    pub(super) fn view_series(&mut self, pi: usize, si: usize, ri: usize, ui: &mut egui::Ui) {
        let Some(_backend) = self.browser_tabs[self.active_browser].backend.as_ref() else {
            self.status = "No active backend".to_owned();
            return;
        };
        // Only an image stack can be decoded frame-by-frame into an
        // MPR volume. Every other modality either has its own viewer
        // (route to it) or none at all (say so instead of opening a
        // tab that never finishes loading). The tree menu already
        // offers the right entry — this is the guard for every other
        // caller of the generic "open this series" action.
        let series_modality = self.browser_tabs[self.active_browser].patients[pi].studies[si]
            .series[ri]
            .modality
            .clone();
        match crate::backend::series_viewer(&series_modality) {
            Some(crate::backend::SeriesViewer::ImageStack) => {}
            Some(crate::backend::SeriesViewer::Segmentation) => {
                // A Segmentation series is not a plain image stack —
                // decoding its frames as images yields garbage. The
                // SEG viewer reconstructs the segments and opens the
                // underlying image set.
                let study_uid = self.browser_tabs[self.active_browser].patients[pi].studies[si]
                    .study_instance_uid
                    .clone();
                let series_uid = self.browser_tabs[self.active_browser].patients[pi].studies[si]
                    .series[ri]
                    .series_instance_uid
                    .clone();
                self.open_seg_viewer(ui, pi, study_uid, series_uid);
                return;
            }
            Some(viewer) => {
                // Per-instance viewer: usable without a pick only
                // when the series holds exactly one instance.
                let single = (self.browser_tabs[self.active_browser].patients[pi].studies[si]
                    .series[ri]
                    .instances
                    .len()
                    == 1)
                    .then(|| super::per_instance_view_action(viewer, pi, si, ri, 0))
                    .flatten();
                match single {
                    Some(follow_up) => self.handle_tree_actions(vec![follow_up], ui),
                    None => {
                        self.status = format!(
                            "{series_modality} has no series-level viewer — pick an instance in the series context menu"
                        );
                    }
                }
                return;
            }
            None => {
                // A document series previews its first PDF; the
                // others stay in the tree (plan-63 §6 item 5).
                let first_pdf = self.browser_tabs[self.active_browser].patients[pi].studies[si]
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
                        self.status =
                            format!("{series_modality} series cannot be viewed as an image");
                    }
                }
                return;
            }
        }
        self.open_series_mpr(pi, si, ri, ui.ctx());
    }

    pub(super) fn view_mlc_leaves(
        &mut self,
        pi: usize,
        si: usize,
        ri: usize,
        ii: usize,
        ctx: &egui::Context,
    ) {
        if self.browser_tabs[self.active_browser].backend.is_none() {
            self.status = "No active backend".to_owned();
            return;
        }
        let plan = self.tree_instance_ref(pi, si, ri, ii);
        let backend = Arc::clone(
            self.browser_tabs[self.active_browser]
                .backend
                .as_ref()
                .unwrap(),
        );
        self.open_mlc_viewer(ctx, backend, plan, self.patient_group(pi), None);
        self.status = "Loading MLC leaves…".to_owned();
    }

    pub(super) fn view_dose_references(
        &mut self,
        pi: usize,
        si: usize,
        ri: usize,
        ii: usize,
        ctx: &egui::Context,
    ) {
        if self.browser_tabs[self.active_browser].backend.is_none() {
            self.status = "No active backend".to_owned();
            return;
        }
        let plan = self.tree_instance_ref(pi, si, ri, ii);
        self.open_dose_ref_viewer(ctx, plan, self.patient_group(pi));
        self.status = "Loading dose references…".to_owned();
    }

    pub(super) fn view_rt_structure_set(
        &mut self,
        pi: usize,
        si: usize,
        ri: usize,
        ii: usize,
        ui: &mut egui::Ui,
    ) {
        if self.browser_tabs[self.active_browser].backend.is_none() {
            self.status = "No active backend".to_owned();
            return;
        }
        let rtstruct = self.tree_instance_ref(pi, si, ri, ii);
        self.open_rtstruct_viewer(ui, pi, rtstruct);
    }

    pub(super) fn view_segmentation(&mut self, pi: usize, si: usize, ri: usize, ui: &mut egui::Ui) {
        if self.browser_tabs[self.active_browser].backend.is_none() {
            self.status = "No active backend".to_owned();
            return;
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

    pub(super) fn view_dose(
        &mut self,
        pi: usize,
        si: usize,
        ri: usize,
        ii: usize,
        ctx: &egui::Context,
    ) {
        if self.browser_tabs[self.active_browser].backend.is_none() {
            self.status = "No active backend".to_owned();
            return;
        }
        let patient = &self.browser_tabs[self.active_browser].patients[pi];
        let study = &patient.studies[si];
        let series = &study.series[ri];
        let instance = &series.instances[ii];
        // A dose opened straight from the tree has no bundle context:
        // no plan, no structure set, no CT. It becomes the primary
        // volume of its own tab (the dose-only bundle mode).
        let dose = crate::model::RtDoseInfo {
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
        let loaded_instance = LoadedInstanceRef::of_modality("RTDOSE", (&dose).into());
        let tab_id = self.open_dose_viewer(pi, dose.sop_uid.clone(), true);
        self.set_loaded_instances(tab_id, vec![loaded_instance]);

        let tx = self.task_tx.clone();
        let ctx = ctx.clone();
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

    pub(super) fn view_key_object_selection(
        &mut self,
        pi: usize,
        si: usize,
        ri: usize,
        ii: usize,
        ui: &mut egui::Ui,
    ) {
        if self.browser_tabs[self.active_browser].backend.is_none() {
            self.status = "No active backend".to_owned();
            return;
        }
        let kos = self.tree_instance_ref(pi, si, ri, ii);
        self.open_kos_viewer(ui, pi, kos);
    }
}
