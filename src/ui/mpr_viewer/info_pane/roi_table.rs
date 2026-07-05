use egui::{RichText, Sense, Ui, Vec2};

use super::super::MprViewer;
use super::super::types::PaneDirtyFlags;
use super::{TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY};

pub(super) fn render_roi_table_compact(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    dirty: &mut PaneDirtyFlags,
) {
    if viewer.structures.is_empty() {
        ui.label(
            RichText::new("No ROIs loaded.")
                .small()
                .italics()
                .color(TEXT_SECONDARY),
        );
        return;
    }

    if viewer.structure_dvh_selected.len() != viewer.structures.len() {
        viewer
            .structure_dvh_selected
            .resize(viewer.structures.len(), false);
    }

    // Extract display data up-front so the egui closures below don't need to
    // borrow `viewer` while it is also borrowed by mutation vecs.
    struct RowSnapshot {
        color: egui::Color32,
        name: String,
        type_str: String,
        visible: bool,
        dvh_sel: bool,
        vol_text: String,
    }
    let snapshots: Vec<RowSnapshot> = viewer
        .structures
        .iter()
        .enumerate()
        .map(|(i, roi)| {
            let deferred = viewer
                .structure_deferred_large
                .get(i)
                .copied()
                .unwrap_or(false);
            let vol_text = match viewer.structure_volume_mm3.get(i).and_then(|v| *v) {
                Some(v) => format!("{:.1} cm³", v / 1000.0),
                None if deferred && !roi.visible => "(deferred)".to_owned(),
                None => String::new(),
            };
            RowSnapshot {
                color: roi.color,
                name: roi.name.clone(),
                type_str: roi.interpreted_type.clone(),
                visible: roi.visible,
                dvh_sel: viewer
                    .structure_dvh_selected
                    .get(i)
                    .copied()
                    .unwrap_or(false),
                vol_text,
            }
        })
        .collect();

    let n = snapshots.len();
    let mut vis_changes: Vec<Option<bool>> = vec![None; n];
    let mut dvh_changes: Vec<Option<bool>> = vec![None; n];

    for (i, snap) in snapshots.iter().enumerate() {
        let id = ui.make_persistent_id(("roi_compact", i));
        egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false)
            .show_header(ui, |ui| {
                let (rect, _) = ui.allocate_exact_size(Vec2::new(10.0, 10.0), Sense::hover());
                ui.painter().rect_filled(rect, 2.0, snap.color);
                ui.label(RichText::new(&snap.name).small().color(TEXT_PRIMARY));
                if !snap.type_str.is_empty() {
                    ui.label(RichText::new(&snap.type_str).small().color(TEXT_MUTED));
                }
            })
            .body(|ui| {
                ui.horizontal(|ui| {
                    let mut v = snap.visible;
                    if ui
                        .checkbox(&mut v, RichText::new("Visible").small())
                        .changed()
                    {
                        vis_changes[i] = Some(v);
                    }
                    let mut d = snap.dvh_sel;
                    if ui.checkbox(&mut d, RichText::new("DVH").small()).changed() {
                        dvh_changes[i] = Some(d);
                    }
                });
                if !snap.vol_text.is_empty() {
                    ui.label(RichText::new(&snap.vol_text).small().color(TEXT_MUTED));
                }
            });
    }

    // Apply mutations after all closures have returned.
    let mut any_vis = false;
    for (i, change) in vis_changes.into_iter().enumerate() {
        if let Some(v) = change {
            viewer.structures[i].visible = v;
            if let Some(t) = viewer.structure_visibility_touched.get_mut(i) {
                *t = true;
            }
            any_vis = true;
        }
    }
    for (i, change) in dvh_changes.into_iter().enumerate() {
        if let Some(v) = change
            && let Some(sel) = viewer.structure_dvh_selected.get_mut(i)
        {
            *sel = v;
        }
    }
    if any_vis {
        viewer.request_structure_cache_rebuild();
        dirty.mark_all();
    }
}

pub(super) fn render_roi_table(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    _vol_dims: Option<(usize, usize, usize)>,
    _spacing: (f32, f32, f32),
    dirty: &mut PaneDirtyFlags,
) {
    if viewer.structures.is_empty() {
        ui.label(
            RichText::new("No ROIs loaded.")
                .small()
                .italics()
                .color(TEXT_SECONDARY),
        );
        return;
    }

    if viewer.structure_dvh_selected.len() != viewer.structures.len() {
        viewer
            .structure_dvh_selected
            .resize(viewer.structures.len(), false);
    }

    let mut any_changed = false;
    egui::Grid::new("roi_rows")
        .num_columns(6)
        .spacing([6.0, 2.0])
        .striped(true)
        .show(ui, |ui| {
            ui.label(RichText::new(" ").small().color(TEXT_SECONDARY));
            ui.label(RichText::new(" ").small().color(TEXT_SECONDARY));
            ui.label(RichText::new("DVH").small().color(TEXT_SECONDARY));
            ui.label(RichText::new("Name").small().color(TEXT_SECONDARY));
            ui.label(RichText::new("Type").small().color(TEXT_SECONDARY));
            ui.label(RichText::new("Volume (cm^3)").small().color(TEXT_SECONDARY));
            ui.end_row();

            for (i, roi) in viewer.structures.iter_mut().enumerate() {
                let (rect, _) = ui.allocate_exact_size(Vec2::new(10.0, 10.0), Sense::hover());
                ui.painter().rect_filled(rect, 1.0, roi.color);

                let mut vis = roi.visible;
                if ui.checkbox(&mut vis, "").changed() {
                    roi.visible = vis;
                    if let Some(touched) = viewer.structure_visibility_touched.get_mut(i) {
                        *touched = true;
                    }
                    any_changed = true;
                }

                if let Some(sel) = viewer.structure_dvh_selected.get_mut(i) {
                    ui.checkbox(sel, "")
                        .on_hover_text("Include this ROI in the DVH plot");
                } else {
                    ui.label("");
                }

                ui.label(RichText::new(&roi.name).small().color(TEXT_PRIMARY));

                let mut type_text = if roi.interpreted_type.is_empty() {
                    "(n/a)".to_owned()
                } else {
                    roi.interpreted_type.clone()
                };
                if viewer
                    .structure_deferred_large
                    .get(i)
                    .copied()
                    .unwrap_or(false)
                    && !roi.visible
                {
                    type_text.push_str(" [deferred]");
                }
                ui.label(RichText::new(type_text).small().color(TEXT_MUTED));

                let vol_text = match viewer.structure_volume_mm3.get(i).and_then(|v| *v) {
                    Some(v) => format!("{:.2}", v / 1000.0),
                    None if viewer
                        .structure_deferred_large
                        .get(i)
                        .copied()
                        .unwrap_or(false)
                        && !roi.visible =>
                    {
                        "deferred".to_owned()
                    }
                    None => "-".to_owned(),
                };
                ui.label(RichText::new(vol_text).small().color(TEXT_MUTED));
                ui.end_row();
            }
        });

    if any_changed {
        viewer.request_structure_cache_rebuild();
        dirty.mark_all();
    }

    ui.add_space(8.0);
    if let Some((done, total)) = viewer.structure_build_progress {
        if total > 0 {
            let frac = (done as f32 / total as f32).clamp(0.0, 1.0);
            ui.add(
                egui::ProgressBar::new(frac)
                    .text(format!("Preparing contour cache… ROI {done} / {total}"))
                    .animate(done < total),
            );
        } else {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(14.0));
                ui.label(
                    RichText::new("Preparing contour cache…")
                        .small()
                        .color(TEXT_SECONDARY),
                );
            });
        }
    }
}
