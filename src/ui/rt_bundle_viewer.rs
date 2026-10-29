//! The RT Bundles panel: one entry per treatment bundle (RT Plan + RT
//! Structure Set + RT Dose), as a card grid or as detailed rows.
//!
//! It wears the same chrome as the Series Overview — header row, control row,
//! card geometry, all from `ui::overview_common` — because both panels answer
//! the same question about a patient over different objects.
//!
//! **`bundles` is never reordered or filtered in place.** The rows' collapsing
//! state is keyed by position in it, so sorting and filtering build a vector of
//! indices each frame and address the model through that.

use std::collections::HashMap;
use std::sync::Arc;

use egui::{Align2, Color32, FontId, Rect, RichText, Sense, Ui, Vec2};

use crate::dicomhelper::datetime::format_dicom_datetime;
use crate::model::{
    OverviewViewMode, PlanDoseTopology, RtBundle, RtBundlePhase, RtBundleState, RtDoseInfo,
    RtFetchStage, RtImageLocations, ThumbImage, classify_plan_doses,
};
use crate::ui::overview_common::{
    ACCENT, CARD_GAP, CARD_H, CARD_W, CardColors, TextCursor, card_box_rect, card_colors,
    card_menu_rect, grid_columns, paint_card_bg, paint_card_menu, show_panel_header,
};
use crate::ui::series_overview::ThumbTextureCache;
use crate::ui::tree_view::{TreeAction, wire_row_menu};

/// Which dose(s) to load when a bundle is viewed, driven by the PLAN dose
/// topology. Returns the anchor dose (tab identity / bundle lookup) and the
/// SOP UIDs to load initially — empty when the PLAN doses overlap and the
/// user must decide.
pub(crate) fn initial_dose_selection(doses: &[RtDoseInfo]) -> (&RtDoseInfo, Vec<String>) {
    let plans: Vec<&RtDoseInfo> = doses.iter().filter(|d| d.is_plan_family()).collect();
    match plans.len() {
        // No PLAN dose: fall back to the first dose (typically a beam dose).
        0 => (&doses[0], vec![doses[0].sop_uid.clone()]),
        // Exactly one PLAN dose: the composite is the natural default.
        1 => (plans[0], vec![plans[0].sop_uid.clone()]),
        _ => match classify_plan_doses(doses) {
            // Disjoint tiles: their sum is a lossless composite — auto-load.
            PlanDoseTopology::DisjointTiles => {
                (plans[0], plans.iter().map(|d| d.sop_uid.clone()).collect())
            }
            // Overlapping (or unknown geometry): the user has to decide.
            _ => (plans[0], Vec::new()),
        },
    }
}

const GREEN_OK: Color32 = Color32::from_rgb(0x22, 0xaa, 0x44);
const GRAY: Color32 = Color32::from_gray(140);

/// Render the RT Bundle panel inside the Structure View.
///
/// This is the body of the "RT Bundles" Structure View tab; leaving it is the
/// tab strip's job (select another tab, or close this one to discard `state`).
/// `pi`: index of this overview's patient in the tree the card actions
/// address, resolved by the caller each frame (identity match, since the
/// Patient Overview tab is not tied to any one browser tab's tree). `None`
/// when it cannot currently be resolved — card actions that need it degrade
/// to read-only.
///
/// `rescan_requested`: set to `true` when the user pressed Rescan; the caller
/// re-runs the query with `ignore_cache: true` over this tab's own stored
/// scope.
///
/// `selected`: set to a bundle's [`RtBundle::key`] when its card or row was
/// clicked; the caller stores it as `state.highlight` (deferred, like every
/// other mutation here).
pub fn show_rt_bundles(
    ui: &mut Ui,
    state: Option<&mut RtBundleState>,
    textures: &mut ThumbTextureCache,
    pi: Option<usize>,
    actions: &mut Vec<TreeAction>,
    rescan_requested: &mut bool,
    selected: &mut Option<String>,
) {
    let Some(state) = state else {
        // Not yet initialised.
        ui.centered_and_justified(|ui| {
            ui.add(egui::Spinner::new());
        });
        return;
    };

    // ── Header ──────────────────────────────────────────────────────────────
    //
    // No title of its own: one row with the layout switch on the left and
    // Rescan on the right.
    let busy = matches!(
        state.phase,
        RtBundlePhase::Phase1InProgress | RtBundlePhase::Phase2InProgress
    );
    show_panel_header(
        ui,
        &mut state.view,
        false,
        |_ui| {},
        |ui| {
            // Rescan re-reads every object in the scope, ignoring the cached
            // metadata. It is the escape hatch for an object edited in place
            // under an unchanged SOP Instance UID, and for retrying a failed
            // read.
            if ui
                .add_enabled(!busy, egui::Button::new("↻").small())
                .on_hover_text("Rescan: re-read every RT object in this patient")
                .on_disabled_hover_text("A scan is already running")
                .clicked()
            {
                *rescan_requested = true;
            }
        },
    );

    ui.separator();

    // One-shot: consumed whether or not the bundle is on screen this frame
    // (it may be filtered out), so it can never scroll the panel later.
    let scroll = std::mem::take(&mut state.scroll_to_highlight);

    // Everything below only reads the state.
    let state = &*state;
    let mut sel = Selection {
        key: state.highlight.as_deref(),
        scroll,
        clicked: selected,
    };

    // ── Loading / error states ───────────────────────────────────────────────
    //
    // A failed sweep does not clear what is already on screen: bundles rebuilt
    // from the cache plus a banner beat an empty panel when the archive is
    // unreachable.
    match &state.phase {
        RtBundlePhase::Error(msg) => {
            ui.label(RichText::new(format!("⚠ {msg}")).color(Color32::from_rgb(200, 60, 60)));
            if state.bundles.is_empty() {
                return;
            }
            ui.label(
                RichText::new("Showing the last known RT data for this scope.")
                    .small()
                    .italics()
                    .color(GRAY),
            );
            ui.add_space(2.0);
        }
        // Say how far along the sweep is, above the list so it is visible
        // without scrolling: the bundles fill in as objects arrive.
        _ if busy => {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(12.0));
                let text = match state.progress {
                    // Bundles painted from the cache, not yet confirmed by the
                    // live query. Say so rather than let them pass for fresh.
                    None if state.from_cache => {
                        "Cached — checking the archive for new RT data…".to_owned()
                    }
                    None => "Querying the archive for RT data…".to_owned(),
                    Some(p) => {
                        let what = match p.stage {
                            RtFetchStage::Plans => "RT plans",
                            RtFetchStage::Structures => "RT structure sets",
                            RtFetchStage::Doses => "RT doses",
                        };
                        let mut text = format!("Retrieving {what}… {} / {}", p.done, p.total);
                        if let Some(t) = state.transfer {
                            text.push_str(&rate_suffix(t.bytes, t.bytes_per_sec));
                        }
                        text
                    }
                };
                ui.label(RichText::new(text).small().color(GRAY));
                if let Some(p) = state.progress {
                    // Whole objects done, or — mid-object — the received share
                    // of what is still arriving, whichever is further along.
                    let by_objects = p.done as f32 / p.total.max(1) as f32;
                    let by_bytes = state.transfer.map_or(0.0, |t| t.fraction);
                    progress_bar(
                        ui,
                        by_objects.max(by_bytes),
                        state.transfer.is_some_and(|t| t.indeterminate),
                    );
                }
            });
            ui.ctx().request_repaint();
            ui.add_space(2.0);
        }
        // The bundles are final; the card previews are still being fetched in
        // the background, one dose per card.
        RtBundlePhase::Complete if state.preview_pass.is_some() => {
            let pass = state.preview_pass.expect("guarded by is_some");
            ui.horizontal(|ui| {
                let text = if pass.paused {
                    format!(
                        "Previews paused while a viewer loads… {} / {}",
                        pass.done, pass.total
                    )
                } else {
                    format!(
                        "Fetching previews… {} / {}{}",
                        pass.done,
                        pass.total,
                        rate_suffix(pass.bytes, pass.bytes_per_sec)
                    )
                };
                ui.label(RichText::new(text).small().color(GRAY));
                let fill = (pass.done as f32 + pass.fraction) / pass.total.max(1) as f32;
                progress_bar(ui, fill, pass.indeterminate && !pass.paused);
            });
            ui.ctx().request_repaint();
            ui.add_space(2.0);
        }
        _ => {}
    }

    // Objects whose retrieval failed are remembered as failures and not retried
    // on the next open, so the panel has to say they are missing.
    if !state.failed_scans.is_empty() {
        let detail = state
            .failed_scans
            .iter()
            .map(|(sop, msg)| format!("{sop}: {msg}"))
            .collect::<Vec<_>>()
            .join("\n");
        ui.label(
            RichText::new(format!(
                "⚠ {} RT object(s) could not be read — press ↻ to retry",
                state.failed_scans.len()
            ))
            .small()
            .color(Color32::from_rgb(190, 130, 40)),
        )
        .on_hover_text(detail);
        ui.add_space(2.0);
    }

    // ── Bundle list ──────────────────────────────────────────────────────────
    let pending = Pending {
        structures: state.phase == RtBundlePhase::Phase1InProgress,
        doses: busy,
    };

    if state.bundles.is_empty() {
        if busy {
            return; // the banner above says the sweep is still looking
        }
        ui.centered_and_justified(|ui| {
            ui.label(
                RichText::new("No RT bundles found in this scope.")
                    .italics()
                    .color(GRAY),
            );
        });
        return;
    }

    let shown = visible_bundles(state);
    if shown.is_empty() {
        ui.centered_and_justified(|ui| {
            ui.label(
                RichText::new("No RT bundles match the filter.")
                    .italics()
                    .color(GRAY),
            );
        });
        return;
    }

    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .id_salt("rt_bundle_scroll")
        .show(ui, |ui| {
            match state.view.view {
                // This panel never offers the registration or timeline view.
                OverviewViewMode::Grid
                | OverviewViewMode::Registrations
                | OverviewViewMode::Timeline => {
                    let cols = grid_columns(ui);
                    for chunk in shown.chunks(cols) {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::splat(CARD_GAP);
                            for &idx in chunk {
                                show_bundle_card(
                                    ui,
                                    &state.bundles[idx],
                                    idx,
                                    pending,
                                    pi,
                                    &state.image_locations,
                                    &mut Previews {
                                        images: &state.previews,
                                        textures,
                                    },
                                    actions,
                                    &mut sel,
                                );
                            }
                        });
                        ui.add_space(CARD_GAP);
                    }
                }
                OverviewViewMode::List => {
                    for &idx in &shown {
                        show_bundle_row(
                            ui,
                            &state.bundles[idx],
                            idx,
                            pending,
                            pi,
                            &state.image_locations,
                            actions,
                            &mut sel,
                        );
                        ui.add_space(4.0);
                    }
                }
            }
        });
}

/// The bundles to draw, in display order — indices into `state.bundles`.
///
/// Display-only: the model keeps its assembly order, which is what the rows'
/// persistent ids are keyed on. Ties break on the label and then the index, so
/// two identically named bundles keep a stable order.
const PROGRESS_BAR_SIZE: Vec2 = Vec2::new(120.0, 6.0);

/// ` · 22.4 MB at 0.37 MB/s`, or nothing before the first byte.
fn rate_suffix(bytes: u64, bytes_per_sec: f64) -> String {
    if bytes == 0 {
        return String::new();
    }
    format!(
        " · {:.1} MB at {:.2} MB/s",
        bytes as f64 / 1e6,
        bytes_per_sec / 1e6
    )
}

/// A filling bar at `fill`, or — when the total is unknown but bytes are
/// flowing — an [`indeterminate_bar`] filled up to it.
fn progress_bar(ui: &mut Ui, fill: f32, indeterminate: bool) {
    if indeterminate {
        indeterminate_bar(ui, fill);
    } else {
        ui.add(
            egui::ProgressBar::new(fill)
                .desired_width(PROGRESS_BAR_SIZE.x)
                .desired_height(PROGRESS_BAR_SIZE.y),
        );
    }
}

/// A progress bar for bytes of unknown total (a chunked response): filled up
/// to `fill`, with a stripe sweeping the rest so a long download still shows
/// movement. The caller keeps repainting while the sweep runs.
fn indeterminate_bar(ui: &mut Ui, fill: f32) {
    let (rect, _) = ui.allocate_exact_size(PROGRESS_BAR_SIZE, Sense::hover());
    let radius = rect.height() / 2.0;
    let visuals = ui.visuals();
    let bar = visuals.selection.bg_fill;
    let painter = ui.painter();
    painter.rect_filled(rect, radius, visuals.extreme_bg_color);

    let split = rect.left() + rect.width() * fill.clamp(0.0, 1.0);
    if split > rect.left() {
        let done = Rect::from_min_max(rect.min, egui::pos2(split, rect.bottom()));
        painter.rect_filled(done, radius, bar);
    }

    let rest = rect.right() - split;
    if rest > 0.0 {
        let stripe = (rest * 0.3).max(radius * 2.0).min(rest);
        let phase = (ui.input(|i| i.time) * 0.6).fract() as f32;
        // Sweeps in from beyond the left edge and out beyond the right, clipped
        // to the unfilled part so it never covers finished work.
        let x = split - stripe + (rest + stripe) * phase;
        let sweep = Rect::from_min_max(
            egui::pos2(x.max(split), rect.top()),
            egui::pos2((x + stripe).min(rect.right()), rect.bottom()),
        );
        if sweep.width() > 0.0 {
            painter.rect_filled(sweep, radius, bar.gamma_multiply(0.6));
        }
    }
}

fn visible_bundles(state: &RtBundleState) -> Vec<usize> {
    let needle = state.view.needle();
    let mut shown: Vec<usize> = (0..state.bundles.len())
        .filter(|&i| state.bundles[i].matches_filter(&needle))
        .collect();
    shown.sort_by(|&a, &b| {
        let (ba, bb) = (&state.bundles[a], &state.bundles[b]);
        state
            .view
            .compare(
                (ba.label.as_str(), ba.sort_key()),
                (bb.label.as_str(), bb.sort_key()),
            )
            .then_with(|| ba.label.cmp(&bb.label))
            .then_with(|| a.cmp(&b))
    });
    shown
}

// ---------------------------------------------------------------------------
// Shared per-bundle bits
// ---------------------------------------------------------------------------

/// What double-clicking bundle `idx` opens, for views outside this panel (the
/// Series Overview's timeline markers, plan-71) — the same action, and the same
/// "not while the sweep is still assembling it" rule, as a card's double-click.
pub(crate) fn bundle_open_action(
    state: &RtBundleState,
    idx: usize,
    pi: Option<usize>,
) -> Option<TreeAction> {
    let busy = matches!(
        state.phase,
        RtBundlePhase::Phase1InProgress | RtBundlePhase::Phase2InProgress
    );
    if busy {
        return None;
    }
    view_action(state.bundles.get(idx)?, pi?, &state.image_locations)
}

/// The view action for a bundle, following DICOM reference priority:
/// RT Dose → RT Plan → RT Structure Set.
fn view_action(bundle: &RtBundle, pi: usize, images: &Arc<RtImageLocations>) -> Option<TreeAction> {
    if !bundle.doses.is_empty() {
        let ss = bundle.structure_set.as_ref();
        let plan = bundle.plan.as_ref();
        let (anchor, initial_dose_sop_uids) = initial_dose_selection(&bundle.doses);
        Some(TreeAction::ViewRtDose {
            pi,
            study_uid: anchor.study_uid.clone(),
            series_uid: anchor.series_uid.clone(),
            sop_uid: anchor.sop_uid.clone(),
            sop_class_uid: anchor.sop_class_uid.clone(),
            initial_dose_sop_uids,
            rtplan_study_uid: plan.map(|p| p.study_uid.clone()),
            rtplan_series_uid: plan.map(|p| p.series_uid.clone()),
            rtplan_sop_uid: plan.map(|p| p.sop_uid.clone()),
            rtplan_sop_class_uid: plan.map(|p| p.sop_class_uid.clone()),
            rtstruct_study_uid: ss.map(|s| s.study_uid.clone()),
            rtstruct_series_uid: ss.map(|s| s.series_uid.clone()),
            rtstruct_sop_uid: ss.map(|s| s.sop_uid.clone()),
            rtstruct_sop_class_uid: ss.map(|s| s.sop_class_uid.clone()),
            rt_image_locations: Arc::clone(images),
        })
    } else if let Some(plan) = &bundle.plan {
        let ss = bundle.structure_set.as_ref();
        Some(TreeAction::ViewRtPlan {
            pi,
            study_uid: plan.study_uid.clone(),
            series_uid: plan.series_uid.clone(),
            sop_uid: plan.sop_uid.clone(),
            sop_class_uid: plan.sop_class_uid.clone(),
            rtstruct_study_uid: ss.map(|s| s.study_uid.clone()),
            rtstruct_series_uid: ss.map(|s| s.series_uid.clone()),
            rtstruct_sop_uid: ss.map(|s| s.sop_uid.clone()),
            rtstruct_sop_class_uid: ss.map(|s| s.sop_class_uid.clone()),
            rt_image_locations: Arc::clone(images),
        })
    } else {
        bundle
            .structure_set
            .as_ref()
            .map(|ss| TreeAction::ViewRtStructureSetFromBundle {
                pi,
                study_uid: ss.study_uid.clone(),
                series_uid: ss.series_uid.clone(),
                sop_uid: ss.sop_uid.clone(),
                sop_class_uid: ss.sop_class_uid.clone(),
            })
    }
}

/// "Open attributes" for one component of a bundle.
fn open_attributes(
    study_uid: &str,
    series_uid: &str,
    sop_uid: &str,
    sop_class_uid: &str,
    modality: &str,
    pi: usize,
) -> TreeAction {
    TreeAction::OpenInstanceAttributesByUid {
        pi,
        study_uid: study_uid.to_owned(),
        series_uid: series_uid.to_owned(),
        sop_uid: sop_uid.to_owned(),
        sop_class_uid: sop_class_uid.to_owned(),
        modality: modality.to_owned(),
    }
}

/// The bundle's date, formatted — plan date, else structure set date.
pub(crate) fn bundle_date(bundle: &RtBundle) -> String {
    if let Some(p) = &bundle.plan
        && !p.plan_date.trim().is_empty()
    {
        return format_dicom_datetime(&p.plan_date, &p.plan_time);
    }
    if let Some(s) = &bundle.structure_set {
        return format_dicom_datetime(&s.ss_date, &s.ss_time);
    }
    String::new()
}

/// "42 ROIs · 3 doses" — the counts, with absent components left out.
fn bundle_counts(bundle: &RtBundle) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(s) = &bundle.structure_set {
        parts.push(format!(
            "{} ROI{}",
            s.num_rois,
            if s.num_rois == 1 { "" } else { "s" }
        ));
    }
    if !bundle.doses.is_empty() {
        parts.push(format!(
            "{} dose{}",
            bundle.doses.len(),
            if bundle.doses.len() == 1 { "" } else { "s" }
        ));
    }
    parts.join(" · ")
}

/// The plan line: the RT Plan Name and the beam count, or what stands in for a
/// bundle without a plan.
///
/// RT Plan Name (300A,0003) is the planning system's own name for the plan and
/// often differs from the RT Plan Label (300A,0002) the card is titled with —
/// `PROST_70/28` against `Prostate`, say. It is shown when it adds something and
/// dropped when it would only repeat the title.
fn bundle_plan_line(bundle: &RtBundle) -> String {
    let Some(p) = &bundle.plan else {
        return if bundle.structure_set.is_some() {
            "Structure set only".to_owned()
        } else {
            "Dose only".to_owned()
        };
    };
    let name = p.plan_name.trim();
    let name = (!name.is_empty() && name != bundle.label.trim()).then_some(name);
    match (name, tx_beams(p)) {
        (Some(name), Some(beams)) => format!("{name} · {beams}"),
        (Some(name), None) => name.to_owned(),
        (None, Some(beams)) => beams,
        // Nothing to add to the title, but the line still says what it is.
        (None, None) => "RT plan".to_owned(),
    }
}

/// "Plan: Label (Name)" — both spellings, with the parenthetical dropped when
/// the plan carries only one of them, or the same text in both.
fn plan_names(p: &crate::model::RtPlanInfo) -> String {
    let (label, name) = (p.plan_label.trim(), p.plan_name.trim());
    match (label.is_empty(), name.is_empty()) {
        (false, false) if label != name => format!("{label} ({name})"),
        (false, _) => label.to_owned(),
        (true, false) => name.to_owned(),
        (true, true) => "—".to_owned(),
    }
}

/// The ⋮ menu shared by the card and the row: view the bundle, then open each
/// component's attributes. One body, so the two layouts cannot drift.
fn bundle_menu(
    ui: &mut Ui,
    bundle: &RtBundle,
    pi: Option<usize>,
    images: &Arc<RtImageLocations>,
    pending: Pending,
    actions: &mut Vec<TreeAction>,
) {
    if let Some(pi) = pi
        && let Some(action) = view_action(bundle, pi, images)
    {
        if ui
            .add_enabled(!pending.any(), egui::Button::new("View"))
            .on_disabled_hover_text("Wait for the RTDOSE query to finish")
            .clicked()
        {
            actions.push(action);
            ui.close();
        }
        ui.separator();
    }
    let Some(pi) = pi else { return };
    if let Some(p) = &bundle.plan
        && ui.button("Open RT Plan attributes").clicked()
    {
        actions.push(open_attributes(
            &p.study_uid,
            &p.series_uid,
            &p.sop_uid,
            &p.sop_class_uid,
            "RTPLAN",
            pi,
        ));
        ui.close();
    }
    if let Some(s) = &bundle.structure_set
        && ui.button("Open RT Structure Set attributes").clicked()
    {
        actions.push(open_attributes(
            &s.study_uid,
            &s.series_uid,
            &s.sop_uid,
            &s.sop_class_uid,
            "RTSTRUCT",
            pi,
        ));
        ui.close();
    }
    for (n, dose) in bundle.doses.iter().enumerate() {
        let label = if bundle.doses.len() == 1 {
            "Open RT Dose attributes".to_owned()
        } else {
            format!("Open RT Dose {} attributes", n + 1)
        };
        if ui
            .button(label)
            .on_hover_text(dose.selection_label())
            .clicked()
        {
            actions.push(open_attributes(
                &dose.study_uid,
                &dose.series_uid,
                &dose.sop_uid,
                &dose.sop_class_uid,
                "RTDOSE",
                pi,
            ));
            ui.close();
        }
    }
}

// ---------------------------------------------------------------------------
// Grid card
// ---------------------------------------------------------------------------

/// Paint the rendered preview into the card's box, fitted and centred.
fn paint_preview(
    ui: &Ui,
    box_rect: Rect,
    key: &str,
    img: &ThumbImage,
    textures: &mut ThumbTextureCache,
    c: &CardColors,
) {
    ui.painter().rect_filled(box_rect, 3.0, c.box_bg);
    if img.w == 0 || img.h == 0 {
        return;
    }
    let tex = textures.get_or_upload(ui.ctx(), key, img);
    let edge = box_rect.width();
    let scale = (edge / img.w as f32).min(box_rect.height() / img.h as f32);
    let size = Vec2::new(img.w as f32 * scale, img.h as f32 * scale);
    ui.painter().image(
        tex.id(),
        Rect::from_center_size(box_rect.center(), size),
        Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
        Color32::WHITE,
    );
}

/// The completeness badges over a preview: a translucent strip along the bottom
/// of the image, so what the bundle is made of survives even when the image
/// takes the box.
fn paint_badge_strip(ui: &Ui, box_rect: Rect, bundle: &RtBundle) {
    let strip = Rect::from_min_max(
        egui::pos2(box_rect.left(), box_rect.bottom() - 18.0),
        box_rect.max,
    );
    ui.painter()
        .rect_filled(strip, 0.0, Color32::from_black_alpha(150));

    let mut x = strip.left() + 5.0;
    if bundle.is_complete() {
        ui.painter().text(
            egui::pos2(x, strip.center().y),
            Align2::LEFT_CENTER,
            "✓",
            FontId::proportional(13.0),
            GREEN_OK,
        );
        x += 14.0;
    }
    for (text, present) in component_badges(bundle) {
        let color = if present {
            Color32::from_rgb(210, 225, 240)
        } else {
            Color32::from_gray(110)
        };
        let galley = ui
            .painter()
            .layout_no_wrap(text, FontId::proportional(11.0), color);
        let w = galley.size().x;
        ui.painter().galley(
            egui::pos2(x, strip.center().y - galley.size().y / 2.0),
            galley,
            color,
        );
        x += w + 7.0;
    }
}

/// The P / S / D labels and whether each component is present. A bundle with
/// several doses says so on the badge itself.
fn component_badges(bundle: &RtBundle) -> [(String, bool); 3] {
    let dose = if bundle.doses.len() > 1 {
        format!("D×{}", bundle.doses.len())
    } else {
        "D".to_owned()
    };
    [
        ("P".to_owned(), bundle.plan.is_some()),
        ("S".to_owned(), bundle.structure_set.is_some()),
        (dose, !bundle.doses.is_empty()),
    ]
}

/// Paint a bundle's status box — the card's answer to a thumbnail.
///
/// A bundle has no pixel data, so the box says what the bundle *is made of*: a
/// ✓ when plan, structure set and dose are all present, and a badge per
/// component, filled when present and outlined when missing.
fn paint_status_box(ui: &Ui, box_rect: Rect, bundle: &RtBundle, c: &CardColors) {
    ui.painter().rect_filled(box_rect, 3.0, c.box_bg);

    let complete = bundle.is_complete();
    ui.painter().text(
        egui::pos2(box_rect.center().x, box_rect.top() + 34.0),
        Align2::CENTER_CENTER,
        if complete { "✓" } else { "RT" },
        FontId::proportional(if complete { 34.0 } else { 24.0 }),
        if complete { GREEN_OK } else { c.weak },
    );

    let badges = component_badges(bundle);
    let (bw, bh, gap) = (30.0_f32, 22.0_f32, 6.0_f32);
    let total = bw * badges.len() as f32 + gap * (badges.len() as f32 - 1.0);
    let mut x = box_rect.center().x - total / 2.0;
    let y = box_rect.bottom() - 34.0;
    for (text, present) in &badges {
        let (text, present) = (text.as_str(), *present);
        let r = Rect::from_min_size(egui::pos2(x, y), Vec2::new(bw, bh));
        if present {
            ui.painter().rect_filled(r, 3.0, ACCENT);
            ui.painter().text(
                r.center(),
                Align2::CENTER_CENTER,
                text,
                FontId::proportional(12.0),
                Color32::WHITE,
            );
        } else {
            ui.painter().rect_stroke(
                r,
                3.0,
                egui::Stroke::new(1.0, c.weak),
                egui::StrokeKind::Inside,
            );
            ui.painter().text(
                r.center(),
                Align2::CENTER_CENTER,
                text,
                FontId::proportional(12.0),
                c.weak,
            );
        }
        x += bw + gap;
    }
}

/// The previews on hand plus the textures they upload into — the card's two
/// halves of "draw this bundle's image".
struct Previews<'a> {
    images: &'a HashMap<String, Arc<ThumbImage>>,
    textures: &'a mut ThumbTextureCache,
}

impl Previews<'_> {
    /// The preview to show for a bundle, and the key it is cached under.
    ///
    /// The anchor dose first — the one `View` would open, so the card shows what
    /// clicking it gives — then any other dose that has one, then the structure
    /// set's outline-only fallback.
    fn lookup(&self, bundle: &RtBundle) -> Option<(String, Arc<ThumbImage>)> {
        let anchor = (!bundle.doses.is_empty())
            .then(|| initial_dose_selection(&bundle.doses).0.sop_uid.clone());
        let candidates = anchor
            .into_iter()
            .chain(bundle.doses.iter().map(|d| d.sop_uid.clone()))
            .chain(bundle.structure_set.iter().map(|s| s.sop_uid.clone()));
        for key in candidates {
            if let Some(img) = self.images.get(&key) {
                return Some((key, Arc::clone(img)));
            }
        }
        None
    }
}

/// What the running sweep may still add to a bundle, so an incomplete bundle
/// reads as "still loading" rather than "missing" until the sweep is over.
#[derive(Clone, Copy)]
struct Pending {
    /// Plans or structure sets are still being retrieved.
    structures: bool,
    /// Anything, doses included, is still being retrieved.
    doses: bool,
}

impl Pending {
    fn any(self) -> bool {
        self.structures || self.doses
    }
}

/// The selected bundle as the entries see it: which one to outline, whether to
/// scroll it into view, and where a click on an entry is reported.
struct Selection<'a> {
    key: Option<&'a str>,
    scroll: bool,
    clicked: &'a mut Option<String>,
}

impl Selection<'_> {
    fn is(&self, bundle: &RtBundle) -> bool {
        self.key.is_some() && bundle.key() == self.key
    }

    /// Scroll `rect` into view if it is the selected entry and a scroll was
    /// asked for. Called before the off-screen early return, which is exactly
    /// the case it is for.
    fn scroll_to(&mut self, ui: &Ui, rect: Rect, bundle: &RtBundle) {
        if self.scroll && self.is(bundle) {
            ui.scroll_to_rect(rect, Some(egui::Align::Center));
            self.scroll = false;
        }
    }

    fn click(&mut self, bundle: &RtBundle) {
        *self.clicked = bundle.key().map(str::to_owned);
    }
}

/// The outline of the selected entry, in the selection colour.
fn paint_selected(ui: &Ui, rect: Rect) {
    ui.painter().rect_stroke(
        rect,
        4.0,
        egui::Stroke::new(2.0, ui.visuals().selection.bg_fill),
        egui::StrokeKind::Inside,
    );
}

#[allow(clippy::too_many_arguments)]
fn show_bundle_card(
    ui: &mut Ui,
    bundle: &RtBundle,
    idx: usize,
    pending: Pending,
    pi: Option<usize>,
    images: &Arc<RtImageLocations>,
    previews: &mut Previews<'_>,
    actions: &mut Vec<TreeAction>,
    sel: &mut Selection<'_>,
) {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(CARD_W, CARD_H), Sense::click());
    sel.scroll_to(ui, rect, bundle);
    if !ui.is_rect_visible(rect) {
        return;
    }
    let hovered = resp.hovered();
    let c = card_colors(ui, hovered);
    paint_card_bg(ui, rect, hovered, &c);
    if sel.is(bundle) {
        paint_selected(ui, rect);
    }
    if resp.clicked() {
        sel.click(bundle);
    }

    let box_rect = card_box_rect(rect);
    match previews.lookup(bundle) {
        Some((key, img)) => {
            paint_preview(ui, box_rect, &key, &img, previews.textures, &c);
            paint_badge_strip(ui, box_rect, bundle);
        }
        // Nothing rendered for this bundle — a dose that could not be decoded,
        // a plan with neither dose nor structure set, or a preview evicted from
        // the cache. The status box says what the bundle is made of instead.
        None => paint_status_box(ui, box_rect, bundle, &c),
    }
    // The sweep may still add to this bundle: mark it as filling in. Painted,
    // not added: `ui.put` would advance the row's layout cursor to the
    // spinner, back inside this card, and the next card would overlap it.
    if pending.any() && !bundle.is_complete() {
        egui::Spinner::new().size(14.0).paint_at(
            ui,
            Rect::from_min_size(box_rect.min + Vec2::splat(5.0), Vec2::splat(14.0)),
        );
        ui.ctx().request_repaint();
    }

    let mut text = TextCursor::new(rect.left() + 8.0, box_rect.bottom() + 5.0, CARD_W - 16.0);
    text.line(
        ui,
        bundle.label.clone(),
        FontId::proportional(12.0),
        if bundle.is_complete() {
            GREEN_OK
        } else {
            c.strong
        },
    );
    text.line(
        ui,
        bundle_plan_line(bundle),
        FontId::proportional(12.0),
        c.normal,
    );
    let date = bundle_date(bundle);
    text.line(
        ui,
        if date.is_empty() {
            "(no date)".to_owned()
        } else {
            date
        },
        FontId::proportional(11.0),
        c.weak,
    );
    let counts = bundle_counts(bundle);
    if !counts.is_empty() {
        text.line(ui, counts, FontId::proportional(11.0), c.weak);
    }

    finish_bundle_entry(
        ui, rect, resp, bundle, idx, pending, pi, images, actions, &c,
    );
}

/// The ⋮ menu, the double-click and the hover card of a grid card. The detailed
/// row uses the collapsing body instead, so this is the card's route to the
/// component-level actions.
#[allow(clippy::too_many_arguments)]
fn finish_bundle_entry(
    ui: &mut Ui,
    rect: Rect,
    resp: egui::Response,
    bundle: &RtBundle,
    idx: usize,
    pending: Pending,
    pi: Option<usize>,
    images: &Arc<RtImageLocations>,
    actions: &mut Vec<TreeAction>,
    c: &CardColors,
) {
    let menu_rect = card_menu_rect(rect);
    let menu_resp = ui.interact(
        menu_rect,
        ui.id().with(("rt_bundle_card_menu", idx)),
        Sense::click(),
    );
    paint_card_menu(ui, menu_rect, resp.hovered(), &menu_resp, c);
    let menu_resp = menu_resp.on_hover_text("More actions (or right-click the card)");
    wire_row_menu(&resp, &menu_resp, |ui: &mut Ui| {
        bundle_menu(ui, bundle, pi, images, pending, actions);
    });

    if resp.double_clicked()
        && !pending.any()
        && let Some(pi) = pi
        && let Some(action) = view_action(bundle, pi, images)
    {
        actions.push(action);
    }

    let _ = resp.on_hover_ui(|ui| {
        ui.label(RichText::new(&bundle.label).strong());
        if let Some(p) = &bundle.plan {
            match tx_beams(p) {
                Some(beams) => ui.label(format!("Plan: {} · {beams}", plan_names(p))),
                None => ui.label(format!("Plan: {}", plan_names(p))),
            };
        }
        if let Some(s) = &bundle.structure_set {
            ui.label(format!("Struct: {} · {} ROI(s)", s.ss_label, s.num_rois));
        }
        for d in &bundle.doses {
            ui.label(format!("Dose: {}", d.selection_label()));
        }
        let date = bundle_date(bundle);
        if !date.is_empty() {
            ui.label(format!("Date: {date}"));
        }
        ui.label(
            RichText::new("Double-click to open · ⋮ for more actions")
                .small()
                .weak(),
        );
    });
}

// ---------------------------------------------------------------------------
// Detailed row
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn show_bundle_row(
    ui: &mut Ui,
    bundle: &RtBundle,
    idx: usize,
    pending: Pending,
    pi: Option<usize>,
    images: &Arc<RtImageLocations>,
    actions: &mut Vec<TreeAction>,
    sel: &mut Selection<'_>,
) {
    let has_all_three = bundle.is_complete();

    // Build the collapsing header title.
    let title_rich = if has_all_three {
        RichText::new(format!("✓  {}", bundle.label))
            .color(GREEN_OK)
            .strong()
    } else {
        RichText::new(bundle.label.clone()).strong()
    };

    let action = pi.and_then(|pi| view_action(bundle, pi, images));

    let id = ui.make_persistent_id(("rt_bundle", idx));
    let state =
        egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, true);
    let (_, header, body) = state
        .show_header(ui, |ui| {
            ui.strong(title_rich);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(action) = action
                    && ui
                        .add_enabled(!pending.any(), egui::Button::new("View").small())
                        .clicked()
                {
                    actions.push(action);
                }
                let date = bundle_date(bundle);
                if !date.is_empty() {
                    ui.label(RichText::new(date).small().color(GRAY));
                }
            });
        })
        .body(|ui| {
            // ── RT Plan ───────────────────────────────────────────────────
            if let Some(plan) = &bundle.plan {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("Plan:").strong().color(ACCENT));
                    ui.label(&plan.plan_label);
                    if !plan.plan_name.is_empty() && plan.plan_name != plan.plan_label {
                        ui.label(
                            RichText::new(format!("({})", plan.plan_name))
                                .color(GRAY)
                                .small(),
                        );
                    }
                    if let Some(beams) = tx_beams(plan) {
                        ui.label(RichText::new(format!(", {beams}")).small().color(GRAY));
                    }
                    ui.label(
                        RichText::new(format!(
                            ", …{}",
                            &plan.sop_uid[plan.sop_uid.len().saturating_sub(8)..]
                        ))
                        .monospace()
                        .small()
                        .color(GRAY),
                    );
                    if let Some(pi) = pi
                        && ui.small_button("Open").clicked()
                    {
                        actions.push(open_attributes(
                            &plan.study_uid,
                            &plan.series_uid,
                            &plan.sop_uid,
                            &plan.sop_class_uid,
                            "RTPLAN",
                            pi,
                        ));
                    }
                });
            }

            // ── RT Structure Set ─────────────────────────────────────────
            if let Some(ss) = &bundle.structure_set {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("Struct:").strong().color(ACCENT));
                    ui.label(&ss.ss_label);
                    ui.label(
                        RichText::new(format!(", {} ROI(s)", ss.num_rois))
                            .small()
                            .color(GRAY),
                    );
                    ui.label(
                        RichText::new(format!(
                            ", …{}",
                            &ss.sop_uid[ss.sop_uid.len().saturating_sub(8)..]
                        ))
                        .monospace()
                        .small()
                        .color(GRAY),
                    );
                    if let Some(pi) = pi
                        && ui.small_button("Open").clicked()
                    {
                        actions.push(open_attributes(
                            &ss.study_uid,
                            &ss.series_uid,
                            &ss.sop_uid,
                            &ss.sop_class_uid,
                            "RTSTRUCT",
                            pi,
                        ));
                    }
                });
            } else if bundle
                .plan
                .as_ref()
                .and_then(|p| p.referenced_rtstruct_uid.as_ref())
                .is_some()
            {
                if pending.structures {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().size(12.0));
                        ui.label(
                            RichText::new("Retrieving structure set…")
                                .small()
                                .color(GRAY),
                        );
                    });
                } else {
                    // Plan references a RTSTRUCT that wasn't found.
                    ui.label(
                        RichText::new("(referenced structure set not available)")
                            .small()
                            .italics()
                            .color(GRAY),
                    );
                }
            }

            // ── RT Doses ─────────────────────────────────────────────────
            if bundle.doses.is_empty() {
                if pending.doses {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().size(12.0));
                        ui.label(RichText::new("Retrieving doses…").small().color(GRAY));
                    });
                } else {
                    ui.label(RichText::new("No RT Dose").small().italics().color(GRAY));
                }
            } else {
                for dose in &bundle.doses {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("Dose:").strong().color(ACCENT));
                        let display = if !dose.dose_comment.is_empty() {
                            dose.dose_comment.clone()
                        } else if !dose.dose_type.is_empty() {
                            dose.dose_type.clone()
                        } else {
                            "—".to_owned()
                        };
                        ui.label(display);
                        if !dose.dose_summation_type.is_empty() {
                            ui.label(
                                RichText::new(format!(", {}", dose.dose_summation_type))
                                    .small()
                                    .color(GRAY),
                            );
                        }
                        ui.label(
                            RichText::new(format!(
                                "│ …{}",
                                &dose.sop_uid[dose.sop_uid.len().saturating_sub(8)..]
                            ))
                            .monospace()
                            .small()
                            .color(GRAY),
                        );
                        if let Some(pi) = pi
                            && ui.small_button("Open").clicked()
                        {
                            actions.push(open_attributes(
                                &dose.study_uid,
                                &dose.series_uid,
                                &dose.sop_uid,
                                &dose.sop_class_uid,
                                "RTDOSE",
                                pi,
                            ));
                        }
                    });
                }
            }
        });

    // The whole entry — header plus open body — is what is outlined and
    // scrolled to. A row is not itself a way to select: a click area over the
    // header would sit on top of its View button and the collapse toggle.
    let rect = body.map_or(header.response.rect, |b| {
        header.response.rect.union(b.response.rect)
    });
    sel.scroll_to(ui, rect, bundle);
    if sel.is(bundle) {
        paint_selected(ui, rect.expand(2.0));
    }
}

/// "3 Tx beams": the beams the fraction groups deliver. `None` when the plan
/// does not say (no Fraction Group Sequence): no count is shown, never 0.
fn tx_beams(p: &crate::model::RtPlanInfo) -> Option<String> {
    p.num_tx_beams
        .map(|n| format!("{n} Tx beam{}", if n == 1 { "" } else { "s" }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::RtPlanInfo;

    fn plan(label: &str, name: &str, beams: usize) -> RtPlanInfo {
        plan_with(label, name, Some(beams))
    }

    fn plan_with(label: &str, name: &str, beams: Option<usize>) -> RtPlanInfo {
        RtPlanInfo {
            sop_uid: "P1".to_owned(),
            study_uid: "ST1".to_owned(),
            series_uid: "SE1".to_owned(),
            sop_class_uid: String::new(),
            plan_label: label.to_owned(),
            plan_name: name.to_owned(),
            num_tx_beams: beams,
            referenced_rtstruct_uid: None,
            plan_date: String::new(),
            plan_time: String::new(),
        }
    }

    fn bundle_with(plan: Option<RtPlanInfo>) -> RtBundle {
        RtBundle {
            label: RtBundle::compute_label(plan.as_ref(), &[], None),
            plan,
            structure_set: None,
            doses: Vec::new(),
        }
    }

    #[test]
    fn the_card_shows_the_plan_name_beside_the_beam_count() {
        let b = bundle_with(Some(plan("Prostate", "PROST_70/28", 7)));
        assert_eq!(bundle_plan_line(&b), "PROST_70/28 · 7 Tx beams");
    }

    /// A plan without fraction groups has no known beam count: none is shown,
    /// never 0.
    #[test]
    fn an_unknown_beam_count_is_left_out() {
        let b = bundle_with(Some(plan_with("Prostate", "PROST_70/28", None)));
        assert_eq!(bundle_plan_line(&b), "PROST_70/28");
        let b = bundle_with(Some(plan_with("Prostate", "", None)));
        assert_eq!(bundle_plan_line(&b), "RT plan");
        assert_eq!(tx_beams(&plan_with("P", "", None)), None);
    }

    #[test]
    fn a_plan_name_that_only_repeats_the_title_is_left_out() {
        // The card is titled with the label, so printing the same text again
        // under it costs a line and says nothing.
        let b = bundle_with(Some(plan("Prostate", "Prostate", 7)));
        assert_eq!(bundle_plan_line(&b), "7 Tx beams");
        let b = bundle_with(Some(plan("Prostate", "", 7)));
        assert_eq!(bundle_plan_line(&b), "7 Tx beams");
    }

    #[test]
    fn a_plan_with_only_a_name_still_shows_it() {
        // No label: `compute_label` falls back past the plan, so the name is the
        // only thing identifying it and must not be dropped.
        let b = bundle_with(Some(plan("", "PROST_70/28", 1)));
        assert_eq!(bundle_plan_line(&b), "PROST_70/28 · 1 Tx beam");
    }

    #[test]
    fn a_bundle_without_a_plan_says_what_it_is_instead() {
        let mut b = bundle_with(None);
        assert_eq!(bundle_plan_line(&b), "Dose only");
        b.structure_set = Some(crate::model::RtStructInfo {
            sop_uid: "S1".to_owned(),
            study_uid: "ST1".to_owned(),
            series_uid: "SE2".to_owned(),
            sop_class_uid: String::new(),
            ss_label: "OARs".to_owned(),
            num_rois: 3,
            ss_date: String::new(),
            ss_time: String::new(),
            referenced_images: Default::default(),
        });
        assert_eq!(bundle_plan_line(&b), "Structure set only");
    }

    #[test]
    fn the_hover_text_carries_both_spellings() {
        assert_eq!(
            plan_names(&plan("Prostate", "PROST_70/28", 1)),
            "Prostate (PROST_70/28)"
        );
        assert_eq!(plan_names(&plan("Prostate", "Prostate", 1)), "Prostate");
        assert_eq!(plan_names(&plan("Prostate", "", 1)), "Prostate");
        assert_eq!(plan_names(&plan("", "PROST_70/28", 1)), "PROST_70/28");
        assert_eq!(plan_names(&plan("", "", 1)), "—");
    }
}
