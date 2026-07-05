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
    let Some(ov) = viewer.overlays.iter_mut().find(|overlay| overlay.visible) else {
        ui.label(
            RichText::new("No visible dose overlay.")
                .small()
                .italics()
                .color(TEXT_SECONDARY),
        );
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

    if changed {
        dirty.mark_all();
        viewer.invalidate_bev();
    }
}
