use std::sync::Arc;

use egui::{Color32, RichText, Ui};

use crate::model::matrix4::is_identity;
use crate::model::{DeformableInfo, RigidComponents, decompose_rigid};

use super::super::MprViewer;
use super::super::types::PaneDirtyFlags;
use super::TEXT_SECONDARY;

pub(super) fn render_registration_overlay(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    _vol_dims: Option<(usize, usize, usize)>,
    _geom: &crate::model::VolumeGeometry,
    dirty: &mut PaneDirtyFlags,
) {
    if viewer.reg.secondary.is_none() {
        ui.label(
            RichText::new("No registration overlay loaded.")
                .small()
                .italics()
                .color(TEXT_SECONDARY),
        );
        return;
    }

    // Data-set names follow IHE-RO: MMRO-III (rigid) says *primary* (shares the
    // REG's Frame of Reference, identity matrix, establishes the Registered
    // Frame of Reference) and *secondary* (transformed into it); DRRO
    // (deformable) says *Registered* and *Source* image set.
    let mut changed = false;
    const BLUE_COL: Color32 = Color32::from_rgb(0, 90, 255);
    const AMBER_COL: Color32 = Color32::from_rgb(255, 191, 0);
    let deformable = viewer
        .reg
        .deformable
        .as_ref()
        .map(|(_, info)| Arc::clone(info));
    let (primary_name, secondary_name, primary_tip, secondary_tip) = if deformable.is_some() {
        (
            "Registered",
            "Source",
            "Registered image set: the space the Source is deformed into",
            "Source image set: warped onto the Registered image set through the \
             deformation vector field",
        )
    } else {
        (
            "Primary",
            "Secondary",
            "Primary image set: establishes the Registered Frame of Reference (identity matrix)",
            "Secondary image set: transformed into the Registered Frame of Reference",
        )
    };
    const DRAG_TIP: &str = "Right-drag in the viewports adjusts this window";

    egui::Grid::new("reg_window_rows")
        .num_columns(7)
        .spacing([4.0, 2.0])
        .show(ui, |ui| {
            let rows = [
                (false, BLUE_COL, primary_name, primary_tip),
                (true, AMBER_COL, secondary_name, secondary_tip),
            ];
            for (secondary, col, name, tip) in rows {
                ui.radio_value(&mut viewer.reg.drag_secondary, secondary, "")
                    .on_hover_text(DRAG_TIP);
                ui.label(RichText::new("■").color(col).small())
                    .on_hover_text(tip);
                ui.label(RichText::new(name).small()).on_hover_text(tip);
                let (wc, ww) = if secondary {
                    (&mut viewer.reg.secondary_wc, &mut viewer.reg.secondary_ww)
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
            .checkbox(&mut viewer.reg.show_primary, "")
            .on_hover_text(format!(
                "Show the {} image set",
                primary_name.to_lowercase()
            ))
            .changed()
        {
            changed = true;
        }
        ui.label(RichText::new("■").color(BLUE_COL).small())
            .on_hover_text(primary_tip);
        if ui
            .add(
                egui::Slider::new(&mut viewer.reg.blend, 0.0..=1.0)
                    .show_value(false)
                    .clamping(egui::SliderClamping::Always),
            )
            .on_hover_text(format!(
                "Blend: 0 = {} only, 1 = {} only",
                primary_name.to_lowercase(),
                secondary_name.to_lowercase()
            ))
            .changed()
        {
            changed = true;
        }
        ui.label(RichText::new("■").color(AMBER_COL).small())
            .on_hover_text(secondary_tip);
        if ui
            .checkbox(&mut viewer.reg.show_secondary, "")
            .on_hover_text(format!(
                "Show the {} image set",
                secondary_name.to_lowercase()
            ))
            .changed()
        {
            changed = true;
        }
    });

    ui.separator();
    if deformable.is_some() {
        ui.horizontal(|ui| {
            if ui
                .toggle_value(&mut viewer.reg.show_undeformed, "⇄ Undeformed")
                .on_hover_text(
                    "Switch between the deformed Source image set and the \
                     undeformed one, mapped through the rigid pre-deformation \
                     matrix alone (deformation vector field off).",
                )
                .changed()
            {
                changed = true;
            }
            let (text, col) = if viewer.reg.show_undeformed {
                ("undeformed", TEXT_SECONDARY)
            } else {
                ("deformed", AMBER_COL)
            };
            ui.label(RichText::new(text).small().color(col));
        });
        render_field_controls(viewer, ui);
    }
    if viewer.reg.matrix_loaded.is_some() {
        ui.horizontal(|ui| {
            ui.toggle_value(&mut viewer.reg.edit_mode, "✏ Edit")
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

    if let Some(info) = deformable {
        render_deformable_info(ui, &info);
    } else if let Some(m) = viewer.reg.matrix_fwd.as_ref() {
        render_rigid_components(ui, &decompose_rigid(m));
        ui.add_space(4.0);
        ui.label(RichText::new("Matrix").small()).on_hover_text(
            "Frame of Reference Transformation Matrix of the secondary image set \
             (secondary → Registered Frame of Reference): as stored in the Spatial \
             Registration object, or with your edits applied.",
        );
        render_matrix(ui, "reg_matrix", m);
    }
}

/// A 4×4 matrix, row by row, as it appears in the DICOM attribute.
fn render_matrix(ui: &mut Ui, id: &str, m: &[[f32; 4]; 4]) {
    egui::Grid::new(id)
        .num_columns(4)
        .spacing([6.0, 0.0])
        .show(ui, |ui| {
            for row in m {
                for &v in row {
                    ui.label(RichText::new(fmt_matrix_entry(v)).small().monospace());
                }
                ui.end_row();
            }
        });
}

/// Six decimals, right-aligned to a common width; float noise below the
/// display resolution shows as `+0.000000` rather than `-0.000000`.
fn fmt_matrix_entry(v: f32) -> String {
    let v = if v.abs() < 5e-7 { 0.0 } else { v };
    format!("{v:>+12.6}")
}

/// Deformation-field display controls (plan-51 phase 2): arrows and grid,
/// sharing one spacing and one length factor. They draw over the viewports,
/// independent of the fusion and of the deformed/undeformed switch.
fn render_field_controls(viewer: &mut MprViewer, ui: &mut Ui) {
    const ARROW_TIP: &str = "Draw the in-plane part of the deformation vector Δ \
        as arrows on a regular screen lattice. An arrow starts at a Registered \
        point and points to where the Source is sampled for it. A dot: less than \
        2 px in-plane, e.g. motion through the plane. No mark: outside the grid \
        or no vector (NaN).";
    const GRID_TIP: &str = "Draw the lattice as a grid whose every point is moved \
        by its in-plane Δ, i.e. the arrow tips joined up: straight lines where \
        nothing deforms, bent ones where it does. Lines break where there is no \
        vector.";
    let f = &mut viewer.reg.field;
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new("Field").small().color(TEXT_SECONDARY));
        ui.checkbox(&mut f.arrows, RichText::new("Arrows").small())
            .on_hover_text(ARROW_TIP);
        ui.checkbox(&mut f.grid, RichText::new("Grid").small())
            .on_hover_text(GRID_TIP);
    });
    let on = f.arrows || f.grid;
    ui.horizontal(|ui| {
        ui.add_enabled(
            on,
            egui::Slider::new(&mut f.spacing, super::super::field_layer::SPACING_RANGE)
                .clamping(egui::SliderClamping::Always)
                .step_by(1.0)
                .suffix(" px"),
        )
        .on_hover_text("Distance between the arrows and between the grid lines on screen");
        ui.add_enabled(
            on,
            egui::DragValue::new(&mut f.gain)
                .speed(0.05)
                .range(0.1..=50.0)
                .prefix("×"),
        )
        .on_hover_text(
            "Displacement drawn relative to the image: ×1 = true length, larger \
             values exaggerate small deformations",
        );
    });
}

/// Read-only description of a deformable registration (plan-51): content,
/// type, pre-deformation matrix, grid, field statistics and the DRRO
/// conformance findings.
fn render_deformable_info(ui: &mut Ui, info: &DeformableInfo) {
    let row = |ui: &mut Ui, key: &str, value: String| {
        ui.label(RichText::new(key).small().color(TEXT_SECONDARY));
        ui.label(RichText::new(value).small());
        ui.end_row();
    };
    let g = &info.grid;
    let far = g.far_corner();
    egui::Grid::new("reg_deformable_info")
        .num_columns(2)
        .spacing([10.0, 2.0])
        .show(ui, |ui| {
            row(ui, "Kind", "Deformable (DRRO)".to_owned());
            if !info.label.is_empty() {
                row(ui, "Label", info.label.clone());
            }
            if !info.description.is_empty() {
                row(ui, "Description", info.description.clone());
            }
            if !info.registration_type.is_empty() {
                row(ui, "Type", info.registration_type.clone());
            }
            row(
                ui,
                "Grid",
                format!(
                    "{}×{}×{} @ {:.2}×{:.2}×{:.2} mm",
                    g.dims[0], g.dims[1], g.dims[2], g.res[0], g.res[1], g.res[2]
                ),
            );
            row(
                ui,
                "Extent",
                format!(
                    "({:.1}, {:.1}, {:.1}) – ({:.1}, {:.1}, {:.1}) mm",
                    g.origin[0], g.origin[1], g.origin[2], far[0], far[1], far[2]
                ),
            );
            row(
                ui,
                "|Δ|",
                format!(
                    "max {:.2} mm, mean {:.2} mm",
                    info.stats.max_mm, info.stats.mean_mm
                ),
            );
            if info.stats.nan_count > 0 {
                row(
                    ui,
                    "No vector",
                    format!("{} grid points (NaN)", info.stats.nan_count),
                );
            }
        });

    if is_identity(&info.pre) {
        ui.label(RichText::new("Pre-deformation matrix: identity").small())
            .on_hover_text(PRE_TIP);
    } else {
        ui.label(RichText::new("Pre-deformation (Registered → Source)").small())
            .on_hover_text(PRE_TIP);
        render_component_grid(ui, "reg_pre_components", &decompose_rigid(&info.pre));
    }
    if info.post_applied {
        ui.label(
            RichText::new("Post-deformation matrix applied (non-identity)")
                .small()
                .color(WARN_COL),
        );
    }

    if !info.warnings.is_empty() {
        ui.add_space(4.0);
        ui.label(
            RichText::new("Conformance (IHE-RO DRRO)")
                .small()
                .color(WARN_COL),
        )
        .on_hover_text(
            "Deviations from the DRRO profile. The registration is displayed \
                 anyway; check the result.",
        );
        for w in &info.warnings {
            ui.label(
                RichText::new(format!("• {w}"))
                    .small()
                    .color(TEXT_SECONDARY),
            );
        }
    }
}

const WARN_COL: Color32 = Color32::from_rgb(230, 150, 30);
const PRE_TIP: &str = "Rigid matrix applied before the deformation: \
    x_source = M_pre · x + Δ(x), with Δ looked up at x in the Registered frame. \
    It maps Registered → Source, the opposite direction of a rigid REG matrix.";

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
    render_component_grid(ui, "reg_rigid_components", c);
}

/// Shift / rotation table of a rigid matrix.
fn render_component_grid(ui: &mut Ui, id: &str, c: &RigidComponents) {
    egui::Grid::new(id)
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
