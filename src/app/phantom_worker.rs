//! Renders a synthetic head phantom into an MPR tab (plan-58 §6.2).
//!
//! An in-memory volume: the worker sends `MprVolumeReady` and the ROIs as
//! `Structures3DReady`, and never `SeriesViewerDone` (that would rebuild the
//! volume from the empty streamed-frame inbox).

use std::ops::ControlFlow;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Instant;

use log::{info, warn};
use phantom::{Anatomy, CtRenderer, RenderError, roi_masks};

use super::DicomBrowserApp;
use super::tab_ids::CancelOnDrop;
use super::tree_actions::patient_info_from_tag;
use super::types::{PatientTag, TabContent, TabGroup, TabId, TaskResult, ViewerTabInit};
use crate::model::phantom::{
    PhantomRecipe, default_patient_id, default_patient_name, to_image_volume, to_structures,
};
use crate::model::structures::StructureSource;
use crate::ui::mpr_viewer::MprViewer;
use crate::ui::phantom_tab::PhantomTab;

/// Progress resolution: the tab's progress bar moves in steps of 0.5 %.
const PROGRESS_STEPS: usize = 200;

/// Dedup-key prefix of a phantom's MPR tab: `phantom:<recipe fingerprint>`.
pub(super) const PHANTOM_TAB_PREFIX: &str = "phantom:";

/// Brain window (centre, width) the phantom opens with.
const BRAIN_WINDOW: (f64, f64) = (40.0, 80.0);

impl DicomBrowserApp {
    /// *Tools → Generate Phantom…*: focus the phantom form, or open one.
    pub(super) fn open_phantom_tab(&mut self) {
        let existing = self
            .instance_tabs
            .iter()
            .position(|t| matches!(t.content, TabContent::Phantom { .. }));
        let idx = existing.unwrap_or_else(|| {
            self.push_tab(ViewerTabInit {
                label: "Generate Phantom".to_owned(),
                detail: None,
                content: TabContent::Phantom {
                    viewer: Box::new(PhantomTab::new()),
                },
                origin_address: String::new(),
                group: TabGroup::Misc,
            })
            .0
        });
        self.active_tab = idx;
        self.show_viewer = true;
    }

    /// Open an MPR tab for `recipe` and start rendering into it. The same
    /// recipe again focuses the tab it already has.
    pub(super) fn open_phantom_preview(&mut self, recipe: PhantomRecipe, ctx: &egui::Context) {
        let series_uid = format!("{PHANTOM_TAB_PREFIX}{}", recipe.fingerprint());
        let label = tab_label(&recipe);
        if let Some(idx) = self.instance_tabs.iter().position(
            |t| matches!(&t.content, TabContent::Mpr { series_uid: u, .. } if *u == series_uid),
        ) {
            // The same phantom, perhaps renamed since.
            self.instance_tabs[idx].label = label;
            self.active_tab = idx;
            self.show_viewer = true;
            return;
        }

        let seed = recipe.seed();
        let patient = PatientTag {
            id: default_patient_id(seed),
            name: default_patient_name(seed),
            birth_date: String::new(),
            sex: String::new(),
        };
        let viewer = MprViewer::new(patient_info_from_tag(&patient));
        let (idx, tab_id) = self.push_tab(ViewerTabInit {
            label,
            detail: Some(format!(
                "Synthetic phantom, recipe {}",
                recipe.fingerprint()
            )),
            content: TabContent::Mpr {
                series_uid,
                viewer: Box::new(viewer),
                loading: true,
                total_frames: 0,
                retrieved_instances: 0,
                total_instances: 0,
                reg_sop_uid: None,
            },
            origin_address: String::new(),
            group: TabGroup::of(patient),
        });
        self.active_tab = idx;
        self.show_viewer = true;

        let cancel = Arc::new(AtomicBool::new(false));
        self.tab_pending
            .workers
            .insert(tab_id, CancelOnDrop(Arc::clone(&cancel)));
        let tx = self.task_tx.clone();
        self.status = format!("Rendering {}…", recipe.title());
        let ctx = ctx.clone();
        std::thread::spawn(move || render_into_tab(recipe, tab_id, tx, ctx, cancel));
    }
}

impl DicomBrowserApp {
    /// Start a phantom export. The active connection is resolved now, so an
    /// export keeps its target even if the user switches browser tabs.
    pub(super) fn start_phantom_export(
        &mut self,
        request: crate::ui::phantom_tab::PhantomExportRequest,
        ctx: &egui::Context,
    ) {
        let connection = self.browser_tabs.get(self.active_browser).and_then(|t| {
            t.backend
                .as_ref()
                .map(|be| (Arc::clone(be), t.address.clone()))
        });
        let ctx = ctx.clone();
        std::thread::spawn(move || super::phantom_export::run_export(request, connection, ctx));
        self.status = "Exporting phantom…".to_owned();
    }
}

/// A phantom's viewer tab and ROI source: its name, or "Phantom N".
fn tab_label(recipe: &PhantomRecipe) -> String {
    recipe
        .dicom_name()
        .unwrap_or_else(|| format!("Phantom {}", recipe.seed()))
}

/// Render `recipe` and hand the result to tab `tab_id`. Stops early once
/// `cancel` is set (the tab was closed).
pub(super) fn render_into_tab(
    recipe: PhantomRecipe,
    tab_id: TabId,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
    cancel: Arc<AtomicBool>,
) {
    let started = Instant::now();
    let anatomy = Anatomy::build(&recipe.anatomy);
    let grid = recipe.grid.grid(&anatomy.bounds());
    info!(
        "[PHANTOM] seed {} on {:?} ({:.1} M voxels), recipe {}",
        recipe.seed(),
        grid.dims,
        grid.len() as f64 / 1e6,
        recipe.fingerprint()
    );

    let shown = AtomicUsize::new(0);
    let progress = |fraction: f32| {
        if cancel.load(Ordering::Relaxed) {
            return ControlFlow::Break(());
        }
        let step = (fraction * PROGRESS_STEPS as f32) as usize;
        // Called from many threads: only ever move the bar forward.
        if shown.fetch_max(step, Ordering::Relaxed) < step {
            let _ = tx.send(TaskResult::MprBuildProgress {
                tab_id,
                done: step,
                total: PROGRESS_STEPS,
            });
            ctx.request_repaint();
        }
        ControlFlow::Continue(())
    };

    let out = match CtRenderer::new(recipe.ct.clone()).render(&anatomy, &grid, Some(&progress)) {
        Ok(out) => out,
        Err(RenderError::Cancelled) => {
            info!("[PHANTOM] tab {tab_id} closed, render cancelled");
            return;
        }
        Err(e) => {
            warn!("[PHANTOM] render failed: {e}");
            let _ = tx.send(TaskResult::SeriesViewerError {
                tab_id,
                error: format!("Phantom render failed: {e}"),
            });
            ctx.request_repaint();
            return;
        }
    };
    let rendered = started.elapsed();

    let (wc, ww) = BRAIN_WINDOW;
    let _ = tx.send(TaskResult::SeriesViewerWl { tab_id, wc, ww });
    let _ = tx.send(TaskResult::MprVolumeReady {
        tab_id,
        volume: to_image_volume(&out.hu),
    });
    ctx.request_repaint();

    let label = tab_label(&recipe);
    let source = StructureSource {
        modality: "PHANTOM".to_owned(),
        label: label.clone(),
        key: recipe.fingerprint(),
    };
    let masks = roi_masks(&out.labels, &out.structures);
    let structures = to_structures(masks, &out.structures, &grid, &source);
    let _ = tx.send(TaskResult::Structures3DReady {
        tab_id,
        structures,
        label,
    });
    ctx.request_repaint();
    info!(
        "[PHANTOM] tab {tab_id}: rendered in {:.1} s, ready in {:.1} s",
        rendered.as_secs_f64(),
        started.elapsed().as_secs_f64()
    );
}
