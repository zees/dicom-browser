use egui::{RichText, Sense, Ui, Vec2};

use super::super::MprViewer;
use super::super::types::PaneDirtyFlags;
use super::{TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY};
use crate::model::Structure3D;

/// Structures bucketed by their source of origin, in first-seen order.
/// `indices` are the *stored* indices into `viewer.structures` and all
/// index-parallel side-arrays — grouping is display-only and must never
/// renumber rows.
struct SourceGroup {
    key: String,
    modality: String,
    label: String,
    indices: Vec<usize>,
}

fn group_by_source(structures: &[Structure3D]) -> Vec<SourceGroup> {
    let mut groups: Vec<SourceGroup> = Vec::new();
    for (i, s) in structures.iter().enumerate() {
        if let Some(g) = groups.iter_mut().find(|g| g.key == s.source.key) {
            g.indices.push(i);
        } else {
            groups.push(SourceGroup {
                key: s.source.key.clone(),
                modality: s.source.modality.clone(),
                label: s.source.label.clone(),
                indices: vec![i],
            });
        }
    }
    groups
}

fn group_header_text(group: &SourceGroup) -> &str {
    if group.modality.is_empty() {
        "(unknown source)"
    } else {
        &group.modality
    }
}

/// Header row of a source group: a tri-state visibility checkbox toggling all
/// ROIs of the source at once, followed by the modality label (source name as
/// hover tooltip). Shared by the compact and grid renderers.
fn group_header_contents(
    ui: &mut Ui,
    group: &SourceGroup,
    snapshots: &[RowSnapshot],
    vis_changes: &mut [Option<bool>],
) {
    let all_visible = group.indices.iter().all(|&i| snapshots[i].visible);
    let any_visible = group.indices.iter().any(|&i| snapshots[i].visible);
    let mut v = all_visible;
    if ui
        .add(egui::Checkbox::new(&mut v, "").indeterminate(any_visible && !all_visible))
        .on_hover_text("Show or hide all ROIs of this source")
        .changed()
    {
        for &i in &group.indices {
            vis_changes[i] = Some(v);
        }
    }
    let resp = ui.label(
        RichText::new(group_header_text(group))
            .small()
            .strong()
            .color(TEXT_PRIMARY),
    );
    if !group.label.is_empty() {
        resp.on_hover_text(&group.label);
    }
}

/// Display data extracted up-front so the egui closures below don't need to
/// borrow `viewer` while it is also borrowed by mutation vecs.
struct RowSnapshot {
    color: egui::Color32,
    name: String,
    interpreted_type: String,
    visible: bool,
    dvh_sel: bool,
    deferred: bool,
    volume_mm3: Option<f32>,
}

fn snapshot_rows(viewer: &MprViewer) -> Vec<RowSnapshot> {
    viewer
        .structures
        .iter()
        .enumerate()
        .map(|(i, roi)| RowSnapshot {
            color: roi.color,
            name: roi.name.clone(),
            interpreted_type: roi.interpreted_type.clone(),
            visible: roi.visible,
            dvh_sel: viewer
                .structure_dvh_selected
                .get(i)
                .copied()
                .unwrap_or(false),
            deferred: viewer
                .structure_deferred_large
                .get(i)
                .copied()
                .unwrap_or(false),
            volume_mm3: viewer.structure_volume_mm3.get(i).and_then(|v| *v),
        })
        .collect()
}

/// Apply the per-row changes collected while rendering, after all egui
/// closures have returned. Changes are keyed by the stored structure index.
fn apply_row_changes(
    viewer: &mut MprViewer,
    vis_changes: Vec<Option<bool>>,
    dvh_changes: Vec<Option<bool>>,
    dirty: &mut PaneDirtyFlags,
) {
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

/// One collapsible per-ROI row of the compact (sidebar) table. `i` is the
/// stored structure index — also the collapse-state salt, kept
/// group-independent so the state survives regrouping.
fn compact_roi_row(
    ui: &mut Ui,
    i: usize,
    snap: &RowSnapshot,
    vis_changes: &mut [Option<bool>],
    dvh_changes: &mut [Option<bool>],
) {
    let vol_text = match snap.volume_mm3 {
        Some(v) => format!("{:.1} cm³", v / 1000.0),
        None if snap.deferred && !snap.visible => "(deferred)".to_owned(),
        None => String::new(),
    };
    let id = ui.make_persistent_id(("roi_compact", i));
    egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false)
        .show_header(ui, |ui| {
            let mut v = snap.visible;
            if ui
                .checkbox(&mut v, "")
                .on_hover_text("Show this ROI in the viewports")
                .changed()
            {
                vis_changes[i] = Some(v);
            }
            let (rect, _) = ui.allocate_exact_size(Vec2::new(10.0, 10.0), Sense::hover());
            ui.painter().rect_filled(rect, 2.0, snap.color);
            ui.label(RichText::new(&snap.name).small().color(TEXT_PRIMARY));
            if !snap.interpreted_type.is_empty() {
                ui.label(
                    RichText::new(&snap.interpreted_type)
                        .small()
                        .color(TEXT_MUTED),
                );
            }
        })
        .body(|ui| {
            let mut d = snap.dvh_sel;
            if ui.checkbox(&mut d, RichText::new("DVH").small()).changed() {
                dvh_changes[i] = Some(d);
            }
            if !vol_text.is_empty() {
                ui.label(RichText::new(&vol_text).small().color(TEXT_MUTED));
            }
        });
}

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

    let snapshots = snapshot_rows(viewer);
    let groups = group_by_source(&viewer.structures);

    let n = snapshots.len();
    let mut vis_changes: Vec<Option<bool>> = vec![None; n];
    let mut dvh_changes: Vec<Option<bool>> = vec![None; n];

    if groups.len() <= 1 {
        // Single source: flat list, unchanged from the ungrouped behaviour.
        for (i, snap) in snapshots.iter().enumerate() {
            compact_roi_row(ui, i, snap, &mut vis_changes, &mut dvh_changes);
        }
    } else {
        // Multiple sources: one collapsed top-level entry per source, headed by
        // its modality, with the source's own name as a hover tooltip.
        for group in &groups {
            let id = ui.make_persistent_id(("roi_group_compact", group.key.as_str()));
            egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false)
                .show_header(ui, |ui| {
                    group_header_contents(ui, group, &snapshots, &mut vis_changes);
                })
                .body(|ui| {
                    for &i in &group.indices {
                        compact_roi_row(ui, i, &snapshots[i], &mut vis_changes, &mut dvh_changes);
                    }
                });
        }
    }

    apply_row_changes(viewer, vis_changes, dvh_changes, dirty);
}

/// The grid rows of the full ROI table for the given stored indices, including
/// the column header row.
fn grid_roi_rows(
    ui: &mut Ui,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    indices: &[usize],
    snapshots: &[RowSnapshot],
    vis_changes: &mut [Option<bool>],
    dvh_changes: &mut [Option<bool>],
) {
    egui::Grid::new(id_salt)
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

            for &i in indices {
                let snap = &snapshots[i];
                let (rect, _) = ui.allocate_exact_size(Vec2::new(10.0, 10.0), Sense::hover());
                ui.painter().rect_filled(rect, 1.0, snap.color);

                let mut vis = snap.visible;
                if ui.checkbox(&mut vis, "").changed() {
                    vis_changes[i] = Some(vis);
                }

                let mut dvh = snap.dvh_sel;
                if ui
                    .checkbox(&mut dvh, "")
                    .on_hover_text("Include this ROI in the DVH plot")
                    .changed()
                {
                    dvh_changes[i] = Some(dvh);
                }

                ui.label(RichText::new(&snap.name).small().color(TEXT_PRIMARY));

                let mut type_text = if snap.interpreted_type.is_empty() {
                    "(n/a)".to_owned()
                } else {
                    snap.interpreted_type.clone()
                };
                if snap.deferred && !snap.visible {
                    type_text.push_str(" [deferred]");
                }
                ui.label(RichText::new(type_text).small().color(TEXT_MUTED));

                let vol_text = match snap.volume_mm3 {
                    Some(v) => format!("{:.2}", v / 1000.0),
                    None if snap.deferred && !snap.visible => "deferred".to_owned(),
                    None => "-".to_owned(),
                };
                ui.label(RichText::new(vol_text).small().color(TEXT_MUTED));
                ui.end_row();
            }
        });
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

    let snapshots = snapshot_rows(viewer);
    let groups = group_by_source(&viewer.structures);

    let n = snapshots.len();
    let mut vis_changes: Vec<Option<bool>> = vec![None; n];
    let mut dvh_changes: Vec<Option<bool>> = vec![None; n];

    if groups.len() <= 1 {
        // Single source: flat table, unchanged from the ungrouped behaviour.
        let indices: Vec<usize> = (0..n).collect();
        grid_roi_rows(
            ui,
            "roi_rows",
            &indices,
            &snapshots,
            &mut vis_changes,
            &mut dvh_changes,
        );
    } else {
        // Multiple sources: one collapsed top-level entry per source, headed by
        // its modality, with the source's own name as a hover tooltip.
        for group in &groups {
            let id = ui.make_persistent_id(("roi_group", group.key.as_str()));
            egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false)
                .show_header(ui, |ui| {
                    group_header_contents(ui, group, &snapshots, &mut vis_changes);
                })
                .body(|ui| {
                    grid_roi_rows(
                        ui,
                        ("roi_rows", group.key.as_str()),
                        &group.indices,
                        &snapshots,
                        &mut vis_changes,
                        &mut dvh_changes,
                    );
                });
        }
    }

    apply_row_changes(viewer, vis_changes, dvh_changes, dirty);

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
