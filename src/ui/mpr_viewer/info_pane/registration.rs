use egui::{Color32, RichText, Ui};

use crate::model::{RigidComponents, decompose_rigid};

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

    if let Some(m) = viewer.reg_matrix_fwd.as_ref() {
        ui.separator();
        render_rigid_components(ui, &decompose_rigid(m));
    }
}

/// Read-only translations and rotations of the secondary→primary matrix.
fn render_rigid_components(ui: &mut Ui, c: &RigidComponents) {
    ui.label(RichText::new("Registration (secondary → primary)").small())
        .on_hover_text(
            "Rigid transform from the REG matrix, in patient coordinates (LPS: \
             +x left, +y posterior, +z superior). Rotations are about the patient \
             axes through the patient origin, applied x, then y, then z \
             (R = Rz·Ry·Rx).",
        );
    egui::Grid::new("reg_rigid_components")
        .num_columns(4)
        .spacing([10.0, 2.0])
        .show(ui, |ui| {
            ui.label("");
            for axis in ["x", "y", "z"] {
                ui.label(RichText::new(axis).small().color(TEXT_SECONDARY));
            }
            ui.end_row();

            ui.label(RichText::new("Shift mm").small());
            for v in c.translation_mm {
                ui.label(RichText::new(fmt_component(v)).small().monospace());
            }
            ui.end_row();

            ui.label(RichText::new("Rot °").small());
            for v in c.rotation_deg {
                ui.label(RichText::new(fmt_component(v)).small().monospace());
            }
            ui.end_row();
        });
}

/// Two decimals with an explicit sign; float noise below the display
/// resolution shows as `+0.00` rather than `-0.00`.
fn fmt_component(v: f32) -> String {
    let v = if v.abs() < 0.005 { 0.0 } else { v };
    format!("{v:+.2}")
}
