//! The *Structure set* section of the phantom form (plan-90 §6): the
//! source, the body layers and one row per ROI.
//!
//! Rows are shown in precedence order, highest first, so the list reads as
//! "where ROIs overlap, the one above wins"; that order is display-only, and
//! every row is addressed by its position in the recipe's `rois`. ▲/▼ swap
//! two neighbours' precedence values. List edits are collected while the
//! table draws and applied after it.

use egui::RichText;
use phantom::Tissue;
use phantom::ct::TissueTable;
use phantom::structures::Material;

use crate::model::phantom_structures::StructurePhantom;

/// Range of a fixed CT value, HU.
const HU_RANGE: std::ops::RangeInclusive<f32> = -1024.0..=3071.0;

/// The structure form's own state: what the source lookup is doing.
#[derive(Default)]
pub(super) struct StructuresForm {
    /// A structure set is being read for this form.
    pub(super) reading: bool,
    /// Why the last read failed, or the source could not be attached.
    pub(super) error: Option<String>,
}

/// What the section asks the form to do.
pub(super) enum Request {
    /// Read the source again (a loaded recipe without it).
    FindSource(String),
}

/// A change applied once the table has let go of the list.
enum Action {
    /// Swap the precedence of two rows (positions in `rois`).
    Swap(usize, usize),
    /// Settings back to the source's defaults.
    Reset,
}

impl StructuresForm {
    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        s: &mut StructurePhantom,
        tissues: &TissueTable,
    ) -> Option<Request> {
        let mut request = None;
        let mut action = None;
        ui.colored_label(
            ui.visuals().warn_fg_color,
            "⚠ Derived from a patient's structure set. Not anonymous data.",
        );
        ui.horizontal(|ui| {
            ui.label("Structure set");
            let label = s.source.label.trim();
            ui.strong(if label.is_empty() { "(no label)" } else { label });
            if self.reading {
                ui.spinner();
                ui.weak("reading…");
            } else if s.resolved.is_none() {
                if ui
                    .button("Find source")
                    .on_hover_text(
                        "Look the structure set up in the active connection's index \
                         and read it again",
                    )
                    .clicked()
                {
                    request = Some(Request::FindSource(s.source.sop_instance_uid.clone()));
                }
            } else if ui
                .button("Reset to defaults")
                .on_hover_text(
                    "Every ROI's inclusion, name, material, precedence and dose, the \
                     body layers and the face cut, back to what the structure set suggests",
                )
                .clicked()
            {
                action = Some(Action::Reset);
            }
        });
        if let Some(e) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, e);
        } else if s.resolved.is_none() && !self.reading {
            ui.colored_label(
                ui.visuals().error_fg_color,
                "The source structure set is not available: nothing can be built.",
            );
        }

        super::subsection(ui, "Body", "the External, from its surface inwards");
        body_row(ui, s, tissues);
        face_row(ui, s);

        let included = s.rois.iter().filter(|r| r.include).count();
        super::subsection(
            ui,
            &format!("ROIs ({included} of {} included)", s.rois.len()),
            "where ROIs overlap, the one higher in the list wins",
        );
        if let Some(a) = self.table(ui, s, tissues) {
            action = Some(a);
        }
        if let Some(r) = &s.resolved {
            for w in &r.warnings {
                ui.colored_label(ui.visuals().warn_fg_color, format!("⚠ {w}"));
            }
        }
        if s.external().is_none() {
            ui.colored_label(
                ui.visuals().error_fg_color,
                "No External: no ROI of type EXTERNAL or named External or Body.",
            );
        }

        match action {
            Some(Action::Swap(a, b)) => {
                let (pa, pb) = (s.rois[a].precedence, s.rois[b].precedence);
                s.rois[a].precedence = pb;
                s.rois[b].precedence = pa;
            }
            Some(Action::Reset) => {
                if let Some(r) = s.resolved.clone() {
                    *s = StructurePhantom::from_source(r);
                }
            }
            None => {}
        }
        request
    }

    fn table(
        &mut self,
        ui: &mut egui::Ui,
        s: &mut StructurePhantom,
        tissues: &TissueTable,
    ) -> Option<Action> {
        let external = s.external();
        // Display order: the External first, then by precedence, highest
        // first; equal ones in source order.
        let mut order: Vec<usize> = (0..s.rois.len()).filter(|&i| Some(i) != external).collect();
        order.sort_by_key(|&i| (std::cmp::Reverse(s.rois[i].precedence), i));
        let mut action = None;
        egui::Grid::new("phantom_structures_table")
            .num_columns(7)
            .spacing([10.0, 4.0])
            .striped(true)
            .show(ui, |ui| {
                for h in ["", "", "Name", "Type", "Material", "Order", "Dose"] {
                    ui.weak(h);
                }
                ui.end_row();
                if let Some(e) = external {
                    let r = &mut s.rois[e];
                    ui.add_enabled(false, egui::Checkbox::new(&mut true, ""))
                        .on_disabled_hover_text("The External is the body: always built");
                    swatch(ui, r.color);
                    name_edit(ui, e, &mut r.name);
                    ui.weak(&r.interpreted_type);
                    ui.weak("(body)");
                    ui.weak("—");
                    ui.weak("—");
                    ui.end_row();
                }
                for (pos, &i) in order.iter().enumerate() {
                    let r = &mut s.rois[i];
                    ui.push_id(("phantom_roi", i), |ui| {
                        ui.checkbox(&mut r.include, "").on_hover_text(
                            "Built into the phantom: in the CT (unless ROI only), \
                             the ROI list and the exports",
                        )
                    });
                    swatch(ui, r.color);
                    name_edit(ui, i, &mut r.name);
                    ui.weak(if r.interpreted_type.is_empty() {
                        "—"
                    } else {
                        &r.interpreted_type
                    });
                    material_combo(ui, ("phantom_roi_material", i), &mut r.material, tissues, true);
                    ui.horizontal(|ui| {
                        ui.push_id(("phantom_roi_order", i), |ui| {
                            let up = pos.checked_sub(1).map(|p| order[p]);
                            let down = order.get(pos + 1).copied();
                            if ui
                                .add_enabled(up.is_some(), egui::Button::new("⏶").small())
                                .on_hover_text("Higher: wins over the ROI above where they overlap")
                                .clicked()
                            {
                                action = up.map(|u| Action::Swap(i, u));
                            }
                            if ui
                                .add_enabled(down.is_some(), egui::Button::new("⏷").small())
                                .on_hover_text("Lower: the ROI below wins where they overlap")
                                .clicked()
                            {
                                action = down.map(|d| Action::Swap(i, d));
                            }
                        });
                    });
                    ui.push_id(("phantom_roi_dose", i), |ui| {
                        ui.add(
                            egui::DragValue::new(&mut r.dose_gy)
                                .range(0.0..=100.0)
                                .speed(0.05)
                                .max_decimals(2)
                                .suffix(" Gy"),
                        )
                        .on_hover_text("Prescription for the RT Plan and Dose export; 0: none")
                    });
                    ui.end_row();
                }
            });
        action
    }
}

/// Skin and fat thickness, the core's material, the background.
fn body_row(ui: &mut egui::Ui, s: &mut StructurePhantom, tissues: &TissueTable) {
    ui.horizontal(|ui| {
        for (label, v, hover) in [
            ("Skin", &mut s.body.skin_mm, "Skin under the External's surface; 0: none"),
            ("Fat", &mut s.body.fat_mm, "Subcutaneous fat under the skin; 0: none"),
        ] {
            ui.label(label);
            ui.add(
                egui::DragValue::new(v)
                    .range(0.0..=30.0)
                    .speed(0.1)
                    .max_decimals(1)
                    .suffix(" mm"),
            )
            .on_hover_text(hover);
        }
        ui.label("Core");
        material_combo(ui, "phantom_body_core", &mut s.body.core, tissues, false);
        ui.label("Outside");
        ui.add(
            egui::DragValue::new(&mut s.background_hu)
                .range(HU_RANGE)
                .speed(1.0)
                .suffix(" HU"),
        )
        .on_hover_text("CT value outside the External");
    });
}

/// The face cut: on or off, its margin, and what decides where it lies.
fn face_row(ui: &mut egui::Ui, s: &mut StructurePhantom) {
    ui.horizontal(|ui| {
        ui.checkbox(&mut s.deface.enabled, "Remove the face")
            .on_hover_text(
                "Cut the body off in front of the foremost included ROI. Every \
                 included ROI stays whole.",
            );
        if !s.deface.enabled {
            return;
        }
        ui.label("Margin");
        ui.add(
            egui::DragValue::new(&mut s.deface.margin_mm)
                .range(0.0..=100.0)
                .speed(0.1)
                .max_decimals(1)
                .suffix(" mm"),
        )
        .on_hover_text("Distance from the foremost included ROI to the cut");
        match s.deface_plane() {
            Some((p, name)) if p.removed_mm > 0.0 => {
                ui.weak(format!(
                    "{:.0} mm removed; the cut lies in front of {name}",
                    p.removed_mm
                ));
            }
            Some((_, name)) => {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    format!("⚠ Nothing is removed: {name} reaches the front of the body"),
                );
            }
            None if s.resolved.is_some() => {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    "⚠ Nothing is removed: no included ROI to place the cut by",
                );
            }
            None => {}
        }
    });
}

/// A material: *ROI only* (when `roi_only`), a tissue with its mean HU in
/// this recipe's table, or a fixed value.
fn material_combo(
    ui: &mut egui::Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    m: &mut Material,
    tissues: &TissueTable,
    roi_only: bool,
) {
    let tissue_text = |t: Tissue| format!("{} ({:.0} HU)", t.label(), tissues.get(t).mean);
    let selected = match *m {
        Material::RoiOnly => "ROI only".to_owned(),
        Material::Tissue(t) => tissue_text(t),
        Material::FixedHu(_) => "Fixed HU".to_owned(),
    };
    ui.horizontal(|ui| {
        egui::ComboBox::from_id_salt(&id)
            .selected_text(selected)
            .width(170.0)
            .show_ui(ui, |ui| {
                if roi_only {
                    ui.selectable_value(m, Material::RoiOnly, "ROI only")
                        .on_hover_text("An ROI, not in the CT: what lies under it shows");
                }
                for t in Tissue::ALL {
                    ui.selectable_value(m, Material::Tissue(t), tissue_text(t));
                }
                let fixed = matches!(m, Material::FixedHu(_));
                if ui.selectable_label(fixed, "Fixed HU").clicked() && !fixed {
                    let hu = match *m {
                        Material::Tissue(t) => tissues.get(t).mean,
                        _ => 0.0,
                    };
                    *m = Material::FixedHu(hu);
                }
            });
        if let Material::FixedHu(hu) = m {
            ui.push_id(&id, |ui| {
                ui.add(egui::DragValue::new(hu).range(HU_RANGE).speed(1.0).suffix(" HU"));
            });
        }
    });
}

fn swatch(ui: &mut egui::Ui, [r, g, b]: [u8; 3]) {
    ui.label(RichText::new("■").color(egui::Color32::from_rgb(r, g, b)));
}

fn name_edit(ui: &mut egui::Ui, i: usize, name: &mut String) {
    ui.add(
        egui::TextEdit::singleline(name)
            .id_salt(("phantom_roi_name", i))
            .desired_width(140.0),
    )
    .on_hover_text("Written to the exported ROI; the source keeps its own");
}
