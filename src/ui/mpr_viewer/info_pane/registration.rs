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

    // Data-set names follow IHE-RO MMRO-III: the *primary* image set shares the
    // REG's Frame of Reference (identity matrix) and so establishes the
    // Registered Frame of Reference; the *secondary* image set is transformed
    // into it.
    let mut changed = false;
    const BLUE_COL: Color32 = Color32::from_rgb(0, 90, 255);
    const AMBER_COL: Color32 = Color32::from_rgb(255, 191, 0);
    const PRIMARY_TIP: &str =
        "Primary image set: establishes the Registered Frame of Reference (identity matrix)";
    const SECONDARY_TIP: &str =
        "Secondary image set: transformed into the Registered Frame of Reference";
    const DRAG_TIP: &str = "Right-drag in the viewports adjusts this window";

    egui::Grid::new("reg_window_rows")
        .num_columns(7)
        .spacing([4.0, 2.0])
        .show(ui, |ui| {
            let rows = [
                (false, BLUE_COL, "Primary", PRIMARY_TIP),
                (true, AMBER_COL, "Secondary", SECONDARY_TIP),
            ];
            for (secondary, col, name, tip) in rows {
                ui.radio_value(&mut viewer.reg_drag_secondary, secondary, "")
                    .on_hover_text(DRAG_TIP);
                ui.label(RichText::new("■").color(col).small())
                    .on_hover_text(tip);
                ui.label(RichText::new(name).small()).on_hover_text(tip);
                let (wc, ww) = if secondary {
                    (&mut viewer.reg_secondary_wc, &mut viewer.reg_secondary_ww)
                } else {
                    (&mut viewer.window_center, &mut viewer.window_width)
                };
                ui.label(RichText::new("WC").small());
                if ui.add(egui::DragValue::new(wc).speed(1.0)).changed() {
                    changed = true;
                }
                ui.label(RichText::new("WW").small());
                if ui
                    .add(egui::DragValue::new(ww).speed(1.0).range(1.0..=f64::MAX))
                    .changed()
                {
                    changed = true;
                }
                ui.end_row();
            }
        });

    ui.horizontal(|ui| {
        if ui
            .checkbox(&mut viewer.reg_show_primary, "")
            .on_hover_text("Show the primary image set")
            .changed()
        {
            changed = true;
        }
        ui.label(RichText::new("■").color(BLUE_COL).small())
            .on_hover_text(PRIMARY_TIP);
        if ui
            .add(
                egui::Slider::new(&mut viewer.reg_blend, 0.0..=1.0)
                    .show_value(false)
                    .clamping(egui::SliderClamping::Always),
            )
            .on_hover_text("Blend: 0 = primary only, 1 = secondary only")
            .changed()
        {
            changed = true;
        }
        ui.label(RichText::new("■").color(AMBER_COL).small())
            .on_hover_text(SECONDARY_TIP);
        if ui
            .checkbox(&mut viewer.reg_show_secondary, "")
            .on_hover_text("Show the secondary image set")
            .changed()
        {
            changed = true;
        }
    });

    ui.separator();
    if viewer.reg_matrix_loaded.is_some() {
        ui.horizontal(|ui| {
            ui.toggle_value(&mut viewer.reg_edit_mode, "✏ Edit")
                .on_hover_text(
                    "Edit the registration: left-drag in the viewports moves the \
                     secondary image set while the primary stays fixed. A drag \
                     starting inside the dashed circle shifts it; one starting \
                     outside rotates it about the axis through the crosshair, \
                     perpendicular to the viewport. The Spatial Registration \
                     object itself is not changed.",
                );
            if ui
                .add_enabled(viewer.reg_adjusted(), egui::Button::new("↺ Reset"))
                .on_hover_text("Discard the edits: back to the registration as loaded")
                .clicked()
            {
                viewer.reset_registration_adjustment();
                changed = true;
            }
            let mut original = viewer.reg_showing_original();
            let toggled = ui
                .add_enabled_ui(viewer.reg_adjusted(), |ui| {
                    ui.toggle_value(&mut original, "⇄ Original")
                        .on_hover_text(
                            "Switch between the registration as loaded and the \
                             edited one. The edits are kept; dragging in edit mode \
                             switches back to them.",
                        )
                        .changed()
                })
                .inner;
            if toggled {
                viewer.set_reg_show_original(original);
                changed = true;
            }
            if viewer.reg_showing_original() {
                ui.label(RichText::new("original").small().color(TEXT_SECONDARY))
                    .on_hover_text("The values below are the registration as loaded");
            } else if viewer.reg_adjusted() {
                ui.label(RichText::new("edited").small().color(AMBER_COL))
                    .on_hover_text("The values below include your edits");
            }
        });
    }

    if changed {
        dirty.mark_all();
    }

    if let Some(m) = viewer.reg_matrix_fwd.as_ref() {
        render_rigid_components(ui, &decompose_rigid(m));
    }
}

/// Read-only translations and rotations of the secondary image set's matrix
/// into the Registered Frame of Reference.
fn render_rigid_components(ui: &mut Ui, c: &RigidComponents) {
    ui.label(RichText::new("Secondary → Registered Frame of Reference").small())
        .on_hover_text(
            "Rigid transformation of the secondary image set into the Registered \
             Frame of Reference (that of the primary image set), from the Spatial \
             Registration object. Patient coordinates (LPS: +x left, +y posterior, \
             +z superior). Rotations are about the patient axes through the patient \
             origin, applied x, then y, then z (R = Rz·Ry·Rx).",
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
