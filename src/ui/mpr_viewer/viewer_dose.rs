use egui::{Color32, RichText};

use crate::model::OverlayLayer;

use super::{MprViewer, types::RtDoseSelection};

impl MprViewer {
    pub fn push_overlay(&mut self, overlay: OverlayLayer) {
        self.overlays.push(overlay);
        self.refresh_isocenter_markers();
        self.invalidate_dvh_cache();
    }

    /// Replace the dose-wash overlay (the first `Colormap::Wash` layer, or push
    /// if none exists) and invalidate every consumer of the dose grid. Unlike
    /// [`push_overlay`](Self::push_overlay) this runs long after the initial
    /// load, so the viewports must be invalidated explicitly.
    ///
    /// The colour scale is **never silently re-anchored**: the previous
    /// overlay's stops (including user edits), alpha, visibility, and lower
    /// display threshold carry over. When the new dose exceeds the palette's
    /// top stop (a sum), magenta/white extension stops are appended so the
    /// excess is visible in colours the base scale could not produce; a
    /// smaller dose keeps the base scale (see the Dose pane's rescale button).
    pub fn set_dose_overlay(&mut self, mut overlay: OverlayLayer) {
        match self
            .overlays
            .iter_mut()
            .find(|o| o.colormap == crate::model::Colormap::Wash)
        {
            Some(slot) => {
                // The incoming overlay's display_range.1 is the displayed max.
                let new_max = overlay.display_range.1;
                let mut stops = slot.dose_stops.clone();
                let extended = crate::model::extend_dose_stops(&mut stops, new_max);
                overlay.dose_stops = stops;
                overlay.display_range = (
                    slot.display_range.0,
                    if extended {
                        new_max
                    } else {
                        slot.display_range.1
                    },
                );
                overlay.alpha = slot.alpha;
                overlay.visible = slot.visible;
                *slot = overlay;
            }
            None => self.overlays.push(overlay),
        }
        self.refresh_isocenter_markers();
        self.invalidate_dvh_cache();
        self.invalidate_bev();
        for vp in &mut self.viewports {
            vp.invalidate();
        }
    }

    /// Install the bundle's dose list for the selection UI. `initial_shown`
    /// holds the SOP UIDs being loaded initially; empty means the topology is
    /// ambiguous — nothing is shown and the selection dialog opens.
    pub fn init_dose_selection(
        &mut self,
        available: Vec<crate::model::RtDoseInfo>,
        initial_shown: &[String],
        as_primary: bool,
    ) {
        if available.len() < 2 {
            self.rt_dose_selection = None;
            return;
        }
        let topology = crate::model::classify_plan_doses(&available);
        let shown: Vec<bool> = available
            .iter()
            .map(|d| initial_shown.contains(&d.sop_uid))
            .collect();
        let ambiguous = initial_shown.is_empty();
        self.rt_dose_selection = Some(RtDoseSelection {
            staged: shown.clone(),
            shown,
            available,
            topology,
            dialog_open: ambiguous,
            loading: !ambiguous,
            as_primary,
            pending_apply: None,
        });
    }

    /// Modal-style dialog for choosing which RT Dose(s) to display. One
    /// selection is shown directly; several are shown as a voxel-wise sum.
    pub(super) fn show_dose_selection_dialog(&mut self, ctx: &egui::Context) {
        // A dose-baseline tab (plan-73) places doses from other frames of
        // reference through its registrations; one none reaches cannot be shown.
        let placement = self.dose_placement.clone();
        let Some(sel) = self.rt_dose_selection.as_mut() else {
            return;
        };
        if !sel.dialog_open {
            return;
        }

        // Display order: PLAN-family first, then BEAM by beam number, then the
        // rest — display-only; `available` indices stay authoritative.
        let mut order: Vec<usize> = (0..sel.available.len()).collect();
        order.sort_by_key(|&i| {
            let d = &sel.available[i];
            let class = if d.is_plan_family() {
                0
            } else if d.dose_summation_type.eq_ignore_ascii_case("BEAM") {
                1
            } else {
                2
            };
            (class, d.referenced_beam_number.unwrap_or(i32::MAX), i)
        });

        // Snapshot + deferred-changes: mutate a staged copy inside the closure.
        let mut staged = sel.staged.clone();
        let mut apply = false;
        let mut cancel = false;

        egui::Window::new("Select RT Doses")
            .id(egui::Id::unique("rt_dose_select_dialog"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_max_width(420.0);

                // Topology context line.
                let plan_count = sel.available.iter().filter(|d| d.is_plan_family()).count();
                match sel.topology {
                    crate::model::PlanDoseTopology::Overlapping if plan_count >= 2 => {
                        let identical = sel
                            .available
                            .iter()
                            .filter(|d| d.is_plan_family())
                            .collect::<Vec<_>>()
                            .windows(2)
                            .all(|w| crate::model::extents_identical(w[0], w[1], 1.0));
                        let msg = if identical {
                            "These PLAN doses cover the same region — they are likely \
                             alternative calculations. Select one, or sum explicitly."
                        } else {
                            "These PLAN doses overlap; an automatic composite is not \
                             possible. Choose which to display."
                        };
                        ui.label(RichText::new(msg).small());
                        ui.add_space(4.0);
                    }
                    crate::model::PlanDoseTopology::DisjointTiles => {
                        ui.label(
                            RichText::new(
                                "These PLAN doses tile disjoint regions; their sum is a \
                                 lossless composite.",
                            )
                            .small(),
                        );
                        ui.add_space(4.0);
                    }
                    _ => {}
                }

                // Checkbox list.
                egui::ScrollArea::vertical()
                    .id_salt("rt_dose_select_list")
                    .max_height(260.0)
                    .show(ui, |ui| {
                        for &i in &order {
                            let dose = &sel.available[i];
                            let frame = placement
                                .as_deref()
                                .map(|p| p.frame_of(&dose.frame_of_reference_uid));
                            let mut label = dose.selection_label();
                            match frame {
                                Some(crate::model::DoseFrame::Registered(_)) => {
                                    label.push_str(" (registered)");
                                }
                                Some(crate::model::DoseFrame::Unregistered) => {
                                    staged[i] = false;
                                    ui.add_enabled(false, egui::Checkbox::new(&mut staged[i], label))
                                        .on_disabled_hover_text(
                                            "Its frame of reference is not registered to the                                              image, so it cannot be placed on it.",
                                        );
                                    continue;
                                }
                                _ => {}
                            }
                            ui.checkbox(&mut staged[i], label);
                        }
                    });

                ui.add_space(4.0);
                ui.label(
                    RichText::new(
                        "One selection is shown directly; multiple selections are shown \
                         as a voxel-wise sum.",
                    )
                    .small()
                    .color(Color32::GRAY),
                );

                // Live warnings on the staged set.
                let staged_doses: Vec<&crate::model::RtDoseInfo> = sel
                    .available
                    .iter()
                    .zip(&staged)
                    .filter(|&(_, &s)| s)
                    .map(|(d, _)| d)
                    .collect();
                let n_staged = staged_doses.len();

                let mixes_plan_beam = staged_doses.iter().any(|d| d.is_plan_family())
                    && staged_doses.iter().any(|d| !d.is_plan_family());
                let staged_plans: Vec<&&crate::model::RtDoseInfo> =
                    staged_doses.iter().filter(|d| d.is_plan_family()).collect();
                let plan_overlap = (0..staged_plans.len()).any(|i| {
                    (i + 1..staged_plans.len())
                        .any(|j| crate::model::extents_overlap(staged_plans[i], staged_plans[j]))
                });
                let for_conflict = {
                    let mut fo_refs = staged_doses
                        .iter()
                        .map(|d| d.frame_of_reference_uid.as_str())
                        .filter(|f| !f.is_empty());
                    let first = fo_refs.next();
                    first.is_some_and(|f| fo_refs.any(|g| g != f))
                };

                const WARN: Color32 = Color32::from_rgb(230, 160, 30);
                const ERR: Color32 = Color32::from_rgb(220, 80, 80);
                if n_staged > 1 && mixes_plan_beam {
                    ui.label(
                        RichText::new(
                            "⚠ Mixing PLAN and BEAM doses — the sum may double-count dose.",
                        )
                        .small()
                        .color(WARN),
                    );
                }
                if n_staged > 1 && plan_overlap {
                    ui.label(
                        RichText::new(
                            "⚠ Overlapping PLAN doses — the sum double-counts dose in the \
                             overlap region.",
                        )
                        .small()
                        .color(WARN),
                    );
                }
                if for_conflict {
                    ui.label(
                        RichText::new("✗ Doses in different frames of reference cannot be summed.")
                            .small()
                            .color(ERR),
                    );
                }

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let can_apply =
                        n_staged >= 1 && staged != sel.shown && !sel.loading && !for_conflict;
                    if ui
                        .add_enabled(can_apply, egui::Button::new("Apply"))
                        .clicked()
                    {
                        apply = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                    if sel.loading {
                        ui.add(egui::Spinner::new().size(14.0));
                        ui.label(RichText::new("Loading dose…").small().color(Color32::GRAY));
                    }
                });
            });

        sel.staged = staged;
        if apply {
            let indices: Vec<usize> = sel
                .staged
                .iter()
                .enumerate()
                .filter(|&(_, &s)| s)
                .map(|(i, _)| i)
                .collect();
            sel.pending_apply = Some(indices);
            sel.loading = true;
            sel.dialog_open = false;
        } else if cancel {
            sel.dialog_open = false;
        }
    }

    pub(super) fn invalidate_bev(&mut self) {
        self.bev_state.invalidate();
    }
}
