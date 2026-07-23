use egui::{Color32, RichText, Ui};

use crate::model::{
    PlanDoseTopology, RtBundle, RtBundlePhase, RtBundleState, RtDoseInfo, classify_plan_doses,
};
use crate::ui::tree_view::TreeAction;

/// Which dose(s) to load when a bundle is viewed, driven by the PLAN dose
/// topology. Returns the anchor dose (tab identity / bundle lookup) and the
/// SOP UIDs to load initially — empty when the PLAN doses overlap and the
/// user must decide.
fn initial_dose_selection(doses: &[RtDoseInfo]) -> (&RtDoseInfo, Vec<String>) {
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

// Accent colour matching the rest of the Structure View.
const ACCENT: Color32 = Color32::from_rgb(0x18, 0x5f, 0xa5);
const GREEN_OK: Color32 = Color32::from_rgb(0x22, 0xaa, 0x44);
const GRAY: Color32 = Color32::from_gray(140);

/// Render the RT Bundle panel inside the Structure View.
///
/// Returns `true` when the user clicks the "<- Back" button (caller should
/// switch back to `StructureViewContent::QueryAttributes`).
pub fn show_rt_bundles(
    ui: &mut Ui,
    state: Option<&RtBundleState>,
    actions: &mut Vec<TreeAction>,
) -> bool {
    let mut back_clicked = false;

    // ── Header ──────────────────────────────────────────────────────────────
    ui.horizontal(|ui| {
        ui.heading("RT Bundles");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button("<- Back").clicked() {
                back_clicked = true;
            }
        });
    });
    // Scope (e.g. patient name) on its own line below the heading, left-aligned.
    if let Some(state) = state {
        ui.label(RichText::new(&state.scope_label).small().color(ACCENT));
    }
    ui.separator();

    let Some(state) = state else {
        // Not yet initialised.
        ui.centered_and_justified(|ui| {
            ui.add(egui::Spinner::new());
        });
        return back_clicked;
    };

    // ── Loading / error states ───────────────────────────────────────────────
    match &state.phase {
        RtBundlePhase::Error(msg) => {
            ui.label(RichText::new(format!("⚠ {msg}")).color(Color32::from_rgb(200, 60, 60)));
            return back_clicked;
        }
        RtBundlePhase::Phase1InProgress if state.bundles.is_empty() => {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(16.0));
                ui.label(
                    RichText::new("Querying RT plans and structures…")
                        .small()
                        .color(GRAY),
                );
            });
            ui.ctx().request_repaint();
            return back_clicked;
        }
        _ => {}
    }

    // ── Bundle list ──────────────────────────────────────────────────────────
    let phase2_pending = matches!(
        state.phase,
        RtBundlePhase::Phase1InProgress | RtBundlePhase::Phase2InProgress
    );

    if state.bundles.is_empty() {
        ui.centered_and_justified(|ui| {
            ui.label(
                RichText::new("No RT bundles found in this scope.")
                    .italics()
                    .color(GRAY),
            );
        });
    } else {
        egui::ScrollArea::vertical()
            .id_salt("rt_bundle_scroll")
            .show(ui, |ui| {
                let mut sorted_indices: Vec<usize> = (0..state.bundles.len()).collect();
                sorted_indices.sort_by(|&a, &b| {
                    state.bundles[a]
                        .label
                        .to_ascii_lowercase()
                        .cmp(&state.bundles[b].label.to_ascii_lowercase())
                });
                for idx in sorted_indices {
                    show_bundle(
                        ui,
                        &state.bundles[idx],
                        idx,
                        phase2_pending,
                        state.pi,
                        actions,
                    );
                    ui.add_space(4.0);
                }

                // Footer spinner while Phase 2 is still running.
                if phase2_pending {
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().size(14.0));
                        ui.label(
                            RichText::new("Querying RTDOSE instances…")
                                .small()
                                .color(GRAY),
                        );
                    });
                    ui.ctx().request_repaint();
                }
            });
    }

    back_clicked
}

// ---------------------------------------------------------------------------
// Per-bundle rendering
// ---------------------------------------------------------------------------

fn show_bundle(
    ui: &mut Ui,
    bundle: &RtBundle,
    idx: usize,
    phase2_pending: bool,
    pi: usize,
    actions: &mut Vec<TreeAction>,
) {
    let has_all_three =
        bundle.plan.is_some() && bundle.structure_set.is_some() && !bundle.doses.is_empty();

    // Build the collapsing header title.
    let title_rich = if has_all_three {
        RichText::new(format!("✓  {}", bundle.label))
            .color(GREEN_OK)
            .strong()
    } else {
        RichText::new(bundle.label.clone()).strong()
    };

    // Determine the view action following DICOM reference priority:
    // RT Dose → RT Plan → RT Structure Set.
    let view_action: Option<TreeAction> = if !bundle.doses.is_empty() {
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
    };

    let id = ui.make_persistent_id(("rt_bundle", idx));
    let state =
        egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, true);
    state
        .show_header(ui, |ui| {
            ui.strong(title_rich);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(action) = view_action
                    && ui
                        .add_enabled(!phase2_pending, egui::Button::new("View").small())
                        .clicked()
                {
                    actions.push(action);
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
                    ui.label(
                        RichText::new(format!(", {} beam(s)", plan.num_beams))
                            .small()
                            .color(GRAY),
                    );
                    ui.label(
                        RichText::new(format!(
                            ", …{}",
                            &plan.sop_uid[plan.sop_uid.len().saturating_sub(8)..]
                        ))
                        .monospace()
                        .small()
                        .color(GRAY),
                    );
                    if ui.small_button("Open").clicked() {
                        actions.push(TreeAction::OpenInstanceAttributesByUid {
                            pi,
                            study_uid: plan.study_uid.clone(),
                            series_uid: plan.series_uid.clone(),
                            sop_uid: plan.sop_uid.clone(),
                            sop_class_uid: plan.sop_class_uid.clone(),
                            modality: "RTPLAN".to_owned(),
                        });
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
                    if ui.small_button("Open").clicked() {
                        actions.push(TreeAction::OpenInstanceAttributesByUid {
                            pi,
                            study_uid: ss.study_uid.clone(),
                            series_uid: ss.series_uid.clone(),
                            sop_uid: ss.sop_uid.clone(),
                            sop_class_uid: ss.sop_class_uid.clone(),
                            modality: "RTSTRUCT".to_owned(),
                        });
                    }
                });
            } else if bundle
                .plan
                .as_ref()
                .and_then(|p| p.referenced_rtstruct_uid.as_ref())
                .is_some()
            {
                // Plan references a RTSTRUCT that wasn't found.
                ui.label(
                    RichText::new("(referenced structure set not available)")
                        .small()
                        .italics()
                        .color(GRAY),
                );
            }

            // ── RT Doses ─────────────────────────────────────────────────
            if bundle.doses.is_empty() {
                if phase2_pending {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().size(12.0));
                        ui.label(RichText::new("Querying doses…").small().color(GRAY));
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
                        if ui.small_button("Open").clicked() {
                            actions.push(TreeAction::OpenInstanceAttributesByUid {
                                pi,
                                study_uid: dose.study_uid.clone(),
                                series_uid: dose.series_uid.clone(),
                                sop_uid: dose.sop_uid.clone(),
                                sop_class_uid: dose.sop_class_uid.clone(),
                                modality: "RTDOSE".to_owned(),
                            });
                        }
                    });
                }
            }
        });
}
