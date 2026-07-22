use egui::{Color32, RichText, Ui};

use super::super::MprViewer;
use super::super::types::PaneDirtyFlags;
use super::TEXT_SECONDARY;

pub(super) fn render_dose_wash(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    _vol_dims: Option<(usize, usize, usize)>,
    _spacing: (f32, f32, f32),
    dirty: &mut PaneDirtyFlags,
) {
    show_dose_selection_section(viewer, ui);

    let Some(ov) = viewer.overlays.iter_mut().find(|overlay| overlay.visible) else {
        let dose_is_primary = viewer
            .rt_dose_selection
            .as_ref()
            .is_some_and(|s| s.as_primary);
        if !dose_is_primary {
            ui.label(
                RichText::new("No visible dose overlay.")
                    .small()
                    .italics()
                    .color(TEXT_SECONDARY),
            );
        }
        return;
    };

    let mut changed = false;
    let max_gy = ov.display_range.1;

    egui::Grid::new("dose_stops_grid")
        .num_columns(2)
        .spacing([6.0, 2.0])
        .striped(true)
        .show(ui, |ui| {
            ui.label(
                RichText::new("Dose (Gy)")
                    .small()
                    .color(super::TEXT_SECONDARY),
            );
            ui.label(RichText::new("Colour").small().color(super::TEXT_SECONDARY));
            ui.end_row();

            for stop in ov.dose_stops.iter_mut().rev() {
                ui.scope(|ui| {
                    ui.style_mut().visuals.override_text_color = Some(Color32::BLACK);
                    if ui
                        .add(
                            egui::DragValue::new(&mut stop.dose_gy)
                                .speed(0.1)
                                .suffix(" Gy")
                                .range(0.0..=max_gy),
                        )
                        .changed()
                    {
                        changed = true;
                    }
                });
                if egui::color_picker::color_edit_button_srgba(
                    ui,
                    &mut stop.color,
                    egui::color_picker::Alpha::Opaque,
                )
                .changed()
                {
                    changed = true;
                }
                ui.end_row();
            }
        });

    // Note when the palette carries the dynamic top-of-scale extension
    // (summed dose exceeding the base scale → magenta/white).
    let has_extension = ov
        .dose_stops
        .iter()
        .any(|s| s.color == crate::model::DOSE_EXT_MAGENTA || s.color == crate::model::DOSE_EXT_WHITE);
    if has_extension {
        let base_top = ov
            .dose_stops
            .iter()
            .filter(|s| {
                s.color != crate::model::DOSE_EXT_MAGENTA && s.color != crate::model::DOSE_EXT_WHITE
            })
            .map(|s| s.dose_gy)
            .fold(0.0_f32, f32::max);
        ui.add_space(2.0);
        ui.label(
            RichText::new(format!(
                "Scale extended: magenta/white mark doses above {base_top:.1} Gy \
                 (the base palette keeps its meaning)."
            ))
            .small()
            .color(TEXT_SECONDARY),
        );
    }

    // Explicit re-anchoring: colours only change meaning when the user asks.
    ui.add_space(4.0);
    if ui
        .small_button("Rescale palette to displayed dose")
        .on_hover_text(
            "Rebuild the colour stops from the maximum of the currently displayed dose. \
             The colours change their Gy meaning — this never happens automatically.",
        )
        .clicked()
    {
        let max = ov
            .volume
            .data
            .iter()
            .copied()
            .fold(0.0_f32, f32::max)
            .max(1.0);
        ov.dose_stops = crate::model::default_dose_stops(max);
        ov.display_range = (0.1 * max, max);
        changed = true;
    }

    if changed {
        dirty.mark_all();
        viewer.invalidate_bev();
    }
}

/// "Displayed dose" section shown when the RT bundle offers more than one
/// RTDOSE: names what is on screen (with a `Σ` badge for sums) and opens the
/// selection dialog.
fn show_dose_selection_section(viewer: &mut MprViewer, ui: &mut Ui) {
    let Some(sel) = viewer.rt_dose_selection.as_mut() else {
        return;
    };

    const SUM_BADGE: Color32 = Color32::from_rgb(230, 160, 30);
    let summary = sel.shown_summary();
    let n_shown = sel.shown.iter().filter(|&&s| s).count();

    ui.label(
        RichText::new("Displayed dose")
            .small()
            .color(TEXT_SECONDARY),
    );
    let color = if n_shown > 1 {
        SUM_BADGE
    } else {
        Color32::from_rgb(240, 240, 240)
    };
    let resp = ui.label(RichText::new(&summary).color(color));
    if n_shown > 1 {
        resp.on_hover_text(sel.shown_labels().join("\n"));
    }

    if sel.loading {
        ui.horizontal(|ui| {
            ui.add(egui::Spinner::new().size(12.0));
            ui.label(RichText::new("Loading dose…").small().color(TEXT_SECONDARY));
        });
    } else if ui.small_button("Select doses…").clicked() {
        sel.staged = sel.shown.clone();
        sel.dialog_open = true;
    }
    ui.separator();
}
