//! Sidebar section of the defacing tool (plan-57 §5.2): add or remove the
//! plane and the block, preview, fine adjustment in patient terms, and the
//! hand-off to the anonymize tab.

use egui::{Color32, RichText, Ui};

use crate::model::deface::{dot, normalize, short_for_uid};

use super::super::MprViewer;
use super::super::types::PaneDirtyFlags;

/// A deferred change, applied once the closures have returned.
enum Change {
    Active(bool),
    AddPlane,
    RemovePlane,
    AddBlock,
    RemoveBlock,
    Preview(bool),
    /// Move the plane along its normal (mm).
    PlaneShift(f64),
    /// Set the plane's tilt from anterior about L-R and about S-I (degrees).
    PlaneTilt(f64, f64),
    /// Set the block's size along its three axes (mm).
    BlockSize([f64; 3]),
    Send,
    ConfirmNoFace,
}

pub(in crate::ui::mpr_viewer) fn show_deface_section(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    dirty: &mut PaneDirtyFlags,
) {
    let mut changes: Vec<Change> = Vec::new();
    let tool = &viewer.deface;
    let frame = viewer.deface_frame();

    let mut active = tool.active;
    if ui
        .checkbox(&mut active, "Defacing tool")
        .on_hover_text(
            "Position a cut plane that removes the front of the head and a block over \
             the teeth, for the anonymizer.",
        )
        .changed()
    {
        changes.push(Change::Active(active));
    }

    if tool.active {
        ui.horizontal_wrapped(|ui| {
            if tool.plane.is_none() {
                if ui.small_button("Add plane").clicked() {
                    changes.push(Change::AddPlane);
                }
            } else if ui.small_button("Remove plane").clicked() {
                changes.push(Change::RemovePlane);
            }
            if tool.block.is_none() {
                if ui.small_button("Add block").clicked() {
                    changes.push(Change::AddBlock);
                }
            } else if ui.small_button("Remove block").clicked() {
                changes.push(Change::RemoveBlock);
            }
        });

        ui.horizontal(|ui| {
            let mut preview = tool.preview;
            if ui
                .add_enabled(
                    tool.has_shapes(),
                    egui::Checkbox::new(&mut preview, "Preview"),
                )
                .on_hover_text(
                    "Show the views and the 3-D surface with the removed region set to \
                     air. The loaded volume is not changed.",
                )
                .changed()
            {
                changes.push(Change::Preview(preview));
            }
            if tool.preview_building() {
                ui.spinner();
            }
        });

        // Fine adjustment, in patient terms.
        if let (Some(frame), Some(plane)) = (frame, tool.plane) {
            let left = frame.dir_from_patient([1.0, 0.0, 0.0]);
            let anterior = frame.dir_from_patient([0.0, -1.0, 0.0]);
            let superior = frame.dir_from_patient([0.0, 0.0, 1.0]);
            let p = frame.point_to_patient(plane.point);
            ui.label(RichText::new("Cut plane").strong());
            ui.label(
                RichText::new(format!("point {:.1} / {:.1} / {:.1} mm", p[0], p[1], p[2])).small(),
            );
            ui.horizontal(|ui| {
                ui.label("Shift");
                let mut shift = 0.0f64;
                if ui
                    .add(egui::DragValue::new(&mut shift).speed(0.5).suffix(" mm"))
                    .on_hover_text("Drag to move the plane along its normal.")
                    .changed()
                {
                    changes.push(Change::PlaneShift(shift));
                }
            });
            let na = dot(plane.normal, anterior);
            if na > 0.05 {
                let mut tilt_lr = (dot(plane.normal, superior) / na).atan().to_degrees();
                let mut tilt_si = (dot(plane.normal, left) / na).atan().to_degrees();
                let mut changed = false;
                egui::Grid::new("deface_tilts")
                    .num_columns(2)
                    .show(ui, |ui| {
                        ui.label("Tilt about L-R");
                        changed |= ui
                            .add(
                                egui::DragValue::new(&mut tilt_lr)
                                    .speed(0.2)
                                    .range(-80.0..=80.0)
                                    .suffix("°"),
                            )
                            .changed();
                        ui.end_row();
                        ui.label("Tilt about S-I");
                        changed |= ui
                            .add(
                                egui::DragValue::new(&mut tilt_si)
                                    .speed(0.2)
                                    .range(-80.0..=80.0)
                                    .suffix("°"),
                            )
                            .changed();
                        ui.end_row();
                    });
                if changed {
                    changes.push(Change::PlaneTilt(tilt_lr, tilt_si));
                }
            } else {
                ui.label(
                    RichText::new("normal does not point anterior")
                        .small()
                        .weak(),
                );
            }
        }
        if let (Some(frame), Some(block)) = (frame, tool.block) {
            let c = frame.point_to_patient(block.center);
            ui.label(RichText::new("Dental block").strong());
            ui.label(
                RichText::new(format!("centre {:.1} / {:.1} / {:.1} mm", c[0], c[1], c[2])).small(),
            );
            let mut size = block.half.map(|h| 2.0 * h);
            let mut changed = false;
            ui.horizontal(|ui| {
                for (k, v) in size.iter_mut().enumerate() {
                    changed |= ui
                        .add(
                            egui::DragValue::new(v)
                                .speed(0.5)
                                .range(2.0..=400.0)
                                .suffix(" mm"),
                        )
                        .on_hover_text(["first axis", "second axis", "third axis"][k])
                        .changed();
                }
            });
            if changed {
                changes.push(Change::BlockSize(size));
            }
        }

        ui.add_space(4.0);
        let for_label = match &tool.frame_of_reference_uid {
            Some(uid) => format!("Frame of reference {}", short_for_uid(uid)),
            None => "Frame of reference unknown".to_owned(),
        };
        ui.label(RichText::new(for_label).small().weak());
        let ready = tool.has_shapes() && tool.frame_of_reference_uid.is_some();
        let (label, enabled, why) = match tool.target {
            Some(_) if !tool.target_open => (
                "Use for anonymization",
                false,
                "the anonymize tab was closed",
            ),
            Some(_) => (
                "Use for anonymization",
                ready,
                "add a plane or a block; the series' frame of reference must be known",
            ),
            None => (
                "Anonymize study with defacing…",
                ready,
                "add a plane or a block; the series' frame of reference must be known",
            ),
        };
        if ui
            .add_enabled(enabled, egui::Button::new(label))
            .on_disabled_hover_text(why)
            .on_hover_text(
                "Hand this geometry, in patient coordinates, to the anonymize tab. \
                 Sending again replaces it there.",
            )
            .clicked()
        {
            changes.push(Change::Send);
        }
        // Strict, frame without Body Part Examined: instead of defacing, the
        // operator may confirm — here, with the images in front of them —
        // that there is no face to remove.
        if tool.offer_no_face {
            ui.add_space(4.0);
            ui.label(
                RichText::new(
                    "This series has no Body Part Examined, so the Strict preset cannot \
                     tell whether it shows the face.",
                )
                .small(),
            );
            let can_confirm =
                tool.target_open && tool.frame_of_reference_uid.is_some() && frame.is_some();
            if ui
                .add_enabled(
                    can_confirm,
                    egui::Button::new(
                        RichText::new("Confirm: no face").color(Color32::from_rgb(230, 160, 70)),
                    ),
                )
                .on_hover_text(
                    "Check the views and the 3-D surface first. Confirm only if no part of \
                     the face is in these images: the frame of reference is then written \
                     without defacing, and the run report records your confirmation. Undo \
                     it in the anonymize tab's coverage table.",
                )
                .on_disabled_hover_text(
                    "wait until the series is loaded; the anonymize tab must still be open",
                )
                .clicked()
            {
                changes.push(Change::ConfirmNoFace);
            }
        }
        if let Some(status) = &tool.status {
            ui.label(
                RichText::new(status)
                    .small()
                    .color(Color32::from_rgb(230, 160, 70)),
            );
        }
    }

    // ── Apply ───────────────────────────────────────────────────────────────
    let any = !changes.is_empty();
    for change in changes {
        match change {
            Change::Active(on) => viewer.deface.active = on,
            Change::AddPlane => viewer.deface_add_plane(),
            Change::RemovePlane => viewer.deface.plane = None,
            Change::AddBlock => viewer.deface_add_block(),
            Change::RemoveBlock => viewer.deface.block = None,
            Change::Preview(on) => viewer.deface.preview = on,
            Change::PlaneShift(s) => {
                if let Some(p) = viewer.deface.plane.as_mut() {
                    p.point = std::array::from_fn(|i| p.point[i] + s * p.normal[i]);
                }
            }
            Change::PlaneTilt(lr, si) => {
                if let (Some(frame), Some(p)) = (frame, viewer.deface.plane.as_mut()) {
                    let left = frame.dir_from_patient([1.0, 0.0, 0.0]);
                    let anterior = frame.dir_from_patient([0.0, -1.0, 0.0]);
                    let superior = frame.dir_from_patient([0.0, 0.0, 1.0]);
                    let (t1, t2) = (lr.to_radians().tan(), si.to_radians().tan());
                    p.normal = normalize(std::array::from_fn(|i| {
                        anterior[i] + t1 * superior[i] + t2 * left[i]
                    }));
                }
            }
            Change::BlockSize(size) => {
                if let Some(b) = viewer.deface.block.as_mut() {
                    b.half = size.map(|s| s / 2.0);
                }
            }
            Change::Send => viewer.deface_send(),
            Change::ConfirmNoFace => viewer.deface_confirm_no_face(),
        }
    }
    if any {
        viewer.deface.touched();
        dirty.mark_all();
    }
}
