//! The combined Patient Overview tab: Series Overview on the left, RT Bundles
//! on the right of a resizable split. Lives in the Viewer, one tab per patient,
//! always sorted to the front of that patient's tabs — see
//! `src/doc/plan-39-patient-overview-tab.md`.
//!
//! Replaces the old Structure View placement, whose `rt_bundle_state` /
//! `series_overview_state` were singletons on `BrowserTab`: only one of each
//! could exist at a time, so a second patient's query silently discarded the
//! first's. Here each patient's state is its own `PatientOverviewTab`, owned by
//! that patient's `ViewerTab`, so any number can run independently.

use std::collections::HashSet;

use egui::{Color32, RichText, Ui};

use crate::backend::Patient;
use crate::model::{OverviewSort, OverviewViewOptions, RtBundleState, SeriesOverviewState};
use crate::ui::overview_common::sort_controls;
use crate::ui::rt_bundle_viewer::show_rt_bundles;
use crate::ui::series_overview::{
    SeriesOverviewAction, SeriesOverviewPanel, ThumbTextureCache, show_series_overview,
};
use crate::ui::tree_view::TreeAction;

/// Display state for one patient's combined tab. Backend handles and worker
/// plumbing (`Arc<dyn DicomBackend>`, the thumbnail queue/cancel handle, the
/// originating browser tab id) live as sibling fields on
/// `app::types::TabContent::PatientOverview` instead, next to `viewer` — the
/// same split `Anonymize`/`Delete` tabs use, since this module cannot see
/// `app`-private types.
///
/// `series`/`rt_bundles` are `None` until their half has actually been run.
/// "Patient Overview" starts both at once, so in practice both are `Some` from
/// the first frame; the `None` arms are the honest empty state for a tab whose
/// runs have not been dispatched yet, rather than a "querying" spinner for work
/// nobody started.
pub struct PatientOverviewTab {
    pub patient_id: String,
    pub series: Option<SeriesOverviewState>,
    pub rt_bundles: Option<RtBundleState>,
    pub series_textures: ThumbTextureCache,
    pub rt_bundle_textures: ThumbTextureCache,
    /// Fraction of the tab's width given to the Series half.
    pub split: f32,
    /// The one filter and sort control shared by both halves. They live here
    /// (rather than being read off whichever half happens to be populated) so
    /// they still have a home when either half is `None`.
    pub filter: String,
    pub sort: OverviewSort,
    pub sort_descending: bool,
}

impl PatientOverviewTab {
    pub fn new(patient_id: String) -> Self {
        let default_view = OverviewViewOptions::default();
        Self {
            patient_id,
            series: None,
            rt_bundles: None,
            series_textures: ThumbTextureCache::default(),
            rt_bundle_textures: ThumbTextureCache::default(),
            split: 0.5,
            filter: default_view.filter,
            sort: default_view.sort,
            sort_descending: default_view.descending,
        }
    }
}

/// What the panel asks the app to do once drawing is finished (deferred-
/// mutation convention, same as every other panel in this app).
pub enum PatientOverviewAction {
    /// Rescan requested (RT Bundles half's ↻): re-run the RT query with
    /// `ignore_cache: true` over the tab's own stored scope.
    RescanRtBundles,
    /// Rescan requested (Series half's ↻): drop the patient's cached
    /// thumbnails and re-run the series query over the tab's own stored scope.
    RescanSeries,
    /// Stop the Series Overview thumbnail queue.
    StopSeriesThumbs,
    /// Resume the Series Overview thumbnail queue.
    ResumeSeriesThumbs,
    /// A series card was selected whose study is not resolvable in the
    /// current tree (address-based navigation is the fallback).
    SelectSeries {
        study_uid: String,
        series_uid: String,
    },
    /// A registration link in the Series Overview's registration view was
    /// asked to open its REG instance (plan-44). `pi` indexes the origin
    /// browser tab's patients.
    OpenRegistration {
        pi: usize,
        study_uid: String,
        series_uid: String,
        sop_uid: String,
        sop_class_uid: String,
    },
    /// The banner's Reload: the server reported a change this tab could not
    /// apply incrementally (a new study, or a truncated feed), so the origin
    /// browser tab is re-queried and both halves re-run over the new scope.
    ReloadFromServer,
}

/// Everything the panel needs from outside, assembled by the caller each frame.
pub struct PatientOverviewCtx<'a> {
    /// The origin browser tab's patient tree, for resolving series cards to
    /// `(pi, si, ri)`. Empty when that browser tab could not be found (closed).
    pub patients: &'a [Patient],
    /// Index of this tab's patient in `patients`, resolved by the caller each
    /// frame via identity match — this tab is not tied to any one browser
    /// tab's tree, so tree indices cannot be cached across frames.
    pub pi: Option<usize>,
    pub has_delete_backend: bool,
    /// Whether the Series Overview thumbnail pool is currently running.
    pub thumbs_running: bool,
    /// The server reported a change this tab could not apply incrementally
    /// (plan-43 §6). Drives the reload banner.
    pub stale: bool,
}

/// Everything the panel produced, for the caller to apply.
#[derive(Default)]
pub struct PatientOverviewOutput {
    /// The same `TreeAction`s a tree row's menu or double-click would raise —
    /// card actions on either half are indistinguishable from the tree's own.
    pub tree_actions: Vec<TreeAction>,
    pub actions: Vec<PatientOverviewAction>,
    /// Series currently on screen, for the caller to forward to the thumbnail
    /// queue so visible cards are fetched first.
    pub visible_series: HashSet<String>,
}

pub fn show_patient_overview(
    ui: &mut Ui,
    tab: &mut PatientOverviewTab,
    ctx: PatientOverviewCtx<'_>,
) -> PatientOverviewOutput {
    let mut out = PatientOverviewOutput::default();

    // ── Shared header: the one filter and sort control that drive both halves.
    // No patient banner — the tab already sits in that patient's tab group.
    // One copy of each, not one per panel, so the two can never disagree.
    let mut view = OverviewViewOptions {
        filter: std::mem::take(&mut tab.filter),
        sort: tab.sort,
        descending: tab.sort_descending,
        ..Default::default()
    };
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut view.filter)
                .hint_text("Filter series and RT bundles…")
                .desired_width(220.0),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            sort_controls(ui, &mut view, "patient_overview");
        });
    });

    // The change feed reported something this tab cannot merge — a study it was
    // not opened across, or a feed that lost entries. Changes it *could* merge
    // are already on screen and never raise this.
    if ctx.stale {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("✚")
                    .color(Color32::from_rgb(0xE8, 0xA3, 0x3D))
                    .small(),
            );
            ui.label("New data on the server that this view cannot show.");
            if ui
                .small_button("Reload")
                .on_hover_text(
                    "Re-query the archive and rebuild both halves over the patient's \
                     current studies.",
                )
                .clicked()
            {
                out.actions.push(PatientOverviewAction::ReloadFromServer);
            }
        });
    }

    ui.separator();
    tab.filter = view.filter.clone();
    tab.sort = view.sort;
    tab.sort_descending = view.descending;

    // Keep both halves in step with the shared controls every frame, so the
    // filter and "Date"/"Name" apply to both columns alike. Each side's
    // grid/list choice stays independent.
    if let Some(series) = tab.series.as_mut() {
        sync_shared(&view, &mut series.view);
    }
    if let Some(rt_bundles) = tab.rt_bundles.as_mut() {
        sync_shared(&view, &mut rt_bundles.view);
    }

    let avail = ui.available_size();
    const DIVIDER_W: f32 = 6.0;
    const MIN_PANE: f32 = 220.0;
    let total_w = avail.x.max(2.0 * MIN_PANE + DIVIDER_W);
    let mut split = tab.split;
    let left_w = ((total_w - DIVIDER_W) * split).clamp(MIN_PANE, total_w - DIVIDER_W - MIN_PANE);

    let mut series_actions: Vec<SeriesOverviewAction> = Vec::new();

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;

        ui.allocate_ui_with_layout(
            egui::vec2(left_w, avail.y),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                ui.set_max_width(left_w);
                let mut panel = SeriesOverviewPanel {
                    state: tab.series.as_mut(),
                    textures: &mut tab.series_textures,
                    visible: &mut out.visible_series,
                    actions: &mut series_actions,
                    patients: ctx.patients,
                    tree_actions: &mut out.tree_actions,
                    has_delete_backend: ctx.has_delete_backend,
                    thumbs_running: ctx.thumbs_running,
                    pi: ctx.pi,
                    rt_bundles: tab.rt_bundles.as_ref(),
                };
                show_series_overview(ui, &mut panel);
            },
        );

        // Draggable divider, same drag mechanic the Structure View panel uses
        // for its own width.
        let (rect, resp) =
            ui.allocate_exact_size(egui::vec2(DIVIDER_W, avail.y), egui::Sense::drag());
        if resp.hovered() || resp.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        if resp.dragged() {
            split = (split + resp.drag_delta().x / total_w).clamp(0.15, 0.85);
        }
        let stroke = if resp.dragged() {
            ui.style().visuals.widgets.active.fg_stroke
        } else if resp.hovered() {
            ui.style().visuals.widgets.hovered.fg_stroke
        } else {
            ui.style().visuals.widgets.noninteractive.bg_stroke
        };
        ui.painter().vline(rect.center().x, rect.y_range(), stroke);

        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), avail.y),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                let mut rescan_requested = false;
                let mut selected = None;
                show_rt_bundles(
                    ui,
                    tab.rt_bundles.as_mut(),
                    &mut tab.rt_bundle_textures,
                    ctx.pi,
                    &mut out.tree_actions,
                    &mut rescan_requested,
                    &mut selected,
                );
                if rescan_requested {
                    out.actions.push(PatientOverviewAction::RescanRtBundles);
                }
                if let (Some(key), Some(rt)) = (selected, tab.rt_bundles.as_mut()) {
                    rt.highlight = Some(key);
                }
            },
        );
    });
    tab.split = split;

    for action in series_actions {
        out.actions.push(match action {
            // A marker in the timeline selects its bundle in the other half —
            // both halves live in this tab, so the app never hears of it.
            SeriesOverviewAction::SelectRtBundle(key) => {
                if let Some(rt) = tab.rt_bundles.as_mut() {
                    rt.highlight = Some(key);
                    rt.scroll_to_highlight = true;
                }
                continue;
            }
            SeriesOverviewAction::Select {
                study_uid,
                series_uid,
            } => PatientOverviewAction::SelectSeries {
                study_uid,
                series_uid,
            },
            SeriesOverviewAction::OpenRegistration {
                pi,
                study_uid,
                series_uid,
                sop_uid,
                sop_class_uid,
            } => PatientOverviewAction::OpenRegistration {
                pi,
                study_uid,
                series_uid,
                sop_uid,
                sop_class_uid,
            },
            SeriesOverviewAction::Rescan => PatientOverviewAction::RescanSeries,
            SeriesOverviewAction::Stop => PatientOverviewAction::StopSeriesThumbs,
            SeriesOverviewAction::Resume => PatientOverviewAction::ResumeSeriesThumbs,
        });
    }

    out
}

fn sync_shared(from: &OverviewViewOptions, to: &mut OverviewViewOptions) {
    to.filter.clone_from(&from.filter);
    to.sort = from.sort;
    to.descending = from.descending;
}
