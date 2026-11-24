use crate::app::types::TabId;
use std::sync::{Arc, mpsc};

use std::path::PathBuf;

use dicom_object::open_file;

use crate::backend::{DicomBackend, InstanceRef};
use crate::model::DoseReferenceOverview;

use super::types::TaskResult;
use crate::dicomhelper::rt::plan::{parse_dose_reference_overview, parse_rtplan, plan_image_refs};

pub(super) fn load_rtplan_into_mpr(
    backend: Arc<dyn DicomBackend>,
    plan_ref: InstanceRef,
    tab_id: TabId,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
) {
    let Ok(obj) = backend.get_object(&plan_ref) else {
        ctx.request_repaint();
        return;
    };

    let Some(plan) = parse_rtplan(&obj) else {
        ctx.request_repaint();
        return;
    };
    // The DRRs the beams name; the tab resolves them against the archive's
    // RT Image list when it has one (opened from a bundle).
    let image_refs = plan_image_refs(&obj);

    let _ = tx.send(TaskResult::RtPlanReady {
        tab_id,
        plan,
        image_refs,
    });
    ctx.request_repaint();
}

/// Load an RT Plan and parse it for the in-pane MLC Viewer tab. Always emits a
/// result — `None` on failure — so the tab's loading spinner is cleared.
pub(super) fn load_rtplan_for_mlc_tab(
    backend: Arc<dyn DicomBackend>,
    plan_ref: InstanceRef,
    tab_id: TabId,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
) {
    let plan = backend
        .get_object(&plan_ref)
        .ok()
        .and_then(|obj| parse_rtplan(&obj))
        .filter(|plan| !plan.beams.is_empty());

    let _ = tx.send(TaskResult::RtPlanForMlcTab { tab_id, plan });
    ctx.request_repaint();
}

/// Open a local RT Plan file directly (no backend) and parse it for the MLC
/// Viewer tab. Used when the plan was loaded from disk (e.g. double-clicked /
/// passed on the command line) and is therefore not available through any
/// active backend.
pub(super) fn load_rtplan_for_mlc_tab_from_path(
    path: PathBuf,
    tab_id: TabId,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
) {
    let plan = open_file(&path)
        .ok()
        .and_then(|obj| parse_rtplan(&obj))
        .filter(|plan| !plan.beams.is_empty());

    let _ = tx.send(TaskResult::RtPlanForMlcTab { tab_id, plan });
    ctx.request_repaint();
}

/// Load an RT Plan and parse its dose-reference overview for the in-pane
/// DoseReference Viewer tab. Always emits a result (with an empty overview on
/// failure) so the tab's loading spinner is cleared.
pub(super) fn load_dose_ref_overview(
    backend: Arc<dyn DicomBackend>,
    plan_ref: InstanceRef,
    tab_id: TabId,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
) {
    let overview = backend
        .get_object(&plan_ref)
        .ok()
        .and_then(|obj| parse_dose_reference_overview(&obj))
        .unwrap_or_else(|| DoseReferenceOverview {
            plan_label: "RT Plan".to_owned(),
            plan_datetime: String::new(),
            references: Vec::new(),
        });

    let _ = tx.send(TaskResult::DoseRefOverviewReady { tab_id, overview });
    ctx.request_repaint();
}

/// Open a local RT Plan file directly (no backend) and parse its dose-reference
/// overview for the in-pane DoseReference Viewer tab. Mirrors
/// [`load_dose_ref_overview`] for plans loaded from disk. Always emits a result
/// (with an empty overview on failure) so the tab's loading spinner is cleared.
pub(super) fn load_dose_ref_overview_from_path(
    path: PathBuf,
    tab_id: TabId,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
) {
    let overview = open_file(&path)
        .ok()
        .and_then(|obj| parse_dose_reference_overview(&obj))
        .unwrap_or_else(|| DoseReferenceOverview {
            plan_label: "RT Plan".to_owned(),
            plan_datetime: String::new(),
            references: Vec::new(),
        });

    let _ = tx.send(TaskResult::DoseRefOverviewReady { tab_id, overview });
    ctx.request_repaint();
}
