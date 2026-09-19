use egui::{Color32, RichText, Ui};

use super::super::MprViewer;
use super::super::types::PaneDirtyFlags;
use super::TEXT_SECONDARY;

pub(super) fn render_registration_overlay(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    _vol_dims: Option<(usize, usize, usize)>,
    _spacing: (f32, f32, f32),
    dirty: &mut PaneDirtyFlags,
) {
    if viewer.reg_secondary.is_none() {
        ui.label(
            RichText::new("No registration overlay loaded.")
                .small()
                .italics()
                .color(TEXT_SECONDARY),
        );
        return;
    }

    let mut changed = false;
    const BLUE_COL: Color32 = Color32::from_rgb(0, 90, 255);
    const AMBER_COL: Color32 = Color32::from_rgb(255, 191, 0);

    const DRAG_TIP: &str = "Right-drag in the viewports adjusts this window";

    ui.horizontal(|ui| {
        ui.radio_value(&mut viewer.reg_drag_secondary, false, "")
            .on_hover_text(DRAG_TIP);
        ui.label(RichText::new("■").color(BLUE_COL).small());
        ui.label(RichText::new("WC").small());
        if ui
            .add(egui::DragValue::new(&mut viewer.window_center).speed(1.0))
            .changed()
        {
            changed = true;
        }
        ui.label(RichText::new("WW").small());
        if ui
            .add(
                egui::DragValue::new(&mut viewer.window_width)
                    .speed(1.0)
                    .range(1.0..=f64::MAX),
            )
            .changed()
        {
            changed = true;
        }
    });

    ui.horizontal(|ui| {
        ui.radio_value(&mut viewer.reg_drag_secondary, true, "")
            .on_hover_text(DRAG_TIP);
        ui.label(RichText::new("■").color(AMBER_COL).small());
        ui.label(RichText::new("WC").small());
        if ui
            .add(egui::DragValue::new(&mut viewer.reg_secondary_wc).speed(1.0))
            .changed()
        {
            changed = true;
        }
        ui.label(RichText::new("WW").small());
        if ui
            .add(
                egui::DragValue::new(&mut viewer.reg_secondary_ww)
                    .speed(1.0)
                    .range(1.0..=f64::MAX),
            )
            .changed()
        {
            changed = true;
        }
    });

    ui.horizontal(|ui| {
        if ui.checkbox(&mut viewer.reg_show_primary, "").changed() {
            changed = true;
        }
        ui.label(RichText::new("■").color(BLUE_COL).small());
        if ui
            .add(
                egui::Slider::new(&mut viewer.reg_blend, 0.0..=1.0)
                    .show_value(false)
                    .clamping(egui::SliderClamping::Always),
            )
            .changed()
        {
            changed = true;
        }
        ui.label(RichText::new("■").color(AMBER_COL).small());
        if ui.checkbox(&mut viewer.reg_show_secondary, "").changed() {
            changed = true;
        }
    });

    if changed {
        dirty.mark_all();
    }
}
