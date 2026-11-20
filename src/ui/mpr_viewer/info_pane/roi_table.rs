use egui::{RichText, Sense, Ui, Vec2};

use super::super::MprViewer;
use super::super::types::PaneDirtyFlags;
use super::{TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY};
use crate::model::{RoiKind, Structure3D, StructureGeometry};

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

/// Display rank of an ROI: PTVs, GTVs, CTVs, then everything else, then
/// EXTERNAL and finally SUPPORT. See [`RoiKind::classify`].
fn type_rank(name: &str, interpreted_type: &str) -> u8 {
    match RoiKind::classify(name, interpreted_type) {
        Some(RoiKind::Ptv) => 0,
        Some(RoiKind::Gtv) => 1,
        Some(RoiKind::Ctv) => 2,
        None => 3,
        Some(RoiKind::External) => 4,
        Some(RoiKind::Support) => 5,
    }
}

/// A name folded for case-insensitive ordering. Full Unicode uppercasing, not
/// `to_ascii_uppercase`, so accented ROI names sort with their plain spelling.
fn sort_key(name: &str) -> String {
    name.chars().flat_map(char::to_uppercase).collect()
}

/// Order a set of *stored* structure indices for display by [`type_rank`],
/// each rank alphabetically. Purely a display order — the values
/// stay the stored indices, so every index-parallel side-array is still
/// addressed correctly.
fn sort_for_display(indices: &mut [usize], snapshots: &[RowSnapshot]) {
    indices.sort_by(|&a, &b| {
        let (sa, sb) = (&snapshots[a], &snapshots[b]);
        sa.rank
            .cmp(&sb.rank)
            .then_with(|| sa.sort_key.cmp(&sb.sort_key))
            .then(a.cmp(&b))
    });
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
    let resp = ui.add(
        egui::Label::new(
            RichText::new(group_header_text(group))
                .small()
                .strong()
                .color(TEXT_PRIMARY),
        )
        .truncate(),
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
    /// Display-order rank (see [`type_rank`]) and case-folded name, computed
    /// once here rather than inside the sort comparator.
    rank: u8,
    sort_key: String,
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
            rank: type_rank(&roi.name, &roi.interpreted_type),
            sort_key: sort_key(&roi.name),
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

/// Bounding-box centre of a structure's geometry, in MPR-local mm.
fn structure_center_mm(s: &Structure3D) -> Option<[f32; 3]> {
    match &s.geometry {
        StructureGeometry::Contours(cg) => {
            let mut min = [f32::INFINITY; 3];
            let mut max = [f32::NEG_INFINITY; 3];
            for contour in &cg.contours {
                for p in contour {
                    for a in 0..3 {
                        min[a] = min[a].min(p[a]);
                        max[a] = max[a].max(p[a]);
                    }
                }
            }
            (min.iter().all(|v| v.is_finite()) && max.iter().all(|v| v.is_finite())).then(|| {
                [
                    (min[0] + max[0]) * 0.5,
                    (min[1] + max[1]) * 0.5,
                    (min[2] + max[2]) * 0.5,
                ]
            })
        }
        StructureGeometry::VoxelMask(mask) => {
            let (nz, ny, nx) = mask.dims;
            let (dz, dy, dx) = mask.spacing;
            let mut min = [usize::MAX; 3];
            let mut max = [0usize; 3];
            let mut any = false;
            for z in 0..nz {
                for y in 0..ny {
                    for x in 0..nx {
                        if mask.at(z, y, x) {
                            any = true;
                            for (a, idx) in [x, y, z].into_iter().enumerate() {
                                min[a] = min[a].min(idx);
                                max[a] = max[a].max(idx);
                            }
                        }
                    }
                }
            }
            any.then(|| {
                [
                    mask.origin_mm[0] + (min[0] + max[0]) as f32 * 0.5 * dx,
                    mask.origin_mm[1] + (min[1] + max[1]) as f32 * 0.5 * dy,
                    mask.origin_mm[2] + (min[2] + max[2]) as f32 * 0.5 * dz,
                ]
            })
        }
    }
}

/// Move the 3-D cursor to the centre of structure `i` so every viewport shows
/// it — the double-click action on an ROI name in the table.
fn center_cursor_on_structure(
    viewer: &mut MprViewer,
    i: usize,
    vol_dims: Option<(usize, usize, usize)>,
    geom: &crate::model::VolumeGeometry,
    dirty: &mut PaneDirtyFlags,
) {
    let Some((nz, ny, nx)) = vol_dims else {
        return;
    };
    let Some(center) = viewer.structures.get(i).and_then(structure_center_mm) else {
        return;
    };
    // Structure geometry is already MPR-local, so map with a zero origin.
    if let Some([vx, vy, vz]) = geom.patient_to_voxel(viewer.iop_or_identity(), [0.0; 3], center) {
        viewer.cursor.x = vx.clamp(0.0, nx.saturating_sub(1) as f32);
        viewer.cursor.y = vy.clamp(0.0, ny.saturating_sub(1) as f32);
        viewer.cursor.z = vz.clamp(0.0, nz.saturating_sub(1) as f32);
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
    jump: &mut Option<usize>,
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
            // Truncate rather than extend: the compact row lives in the fixed-
            // width sidebar, and a horizontal layout would otherwise push long
            // ROI names past the pane edge, where they are clipped away.
            if ui
                .add(
                    egui::Label::new(RichText::new(&snap.name).small().color(TEXT_PRIMARY))
                        .truncate()
                        .sense(Sense::click()),
                )
                .on_hover_text("Double-click to center this ROI in the viewports")
                .double_clicked()
            {
                *jump = Some(i);
            }
            if !snap.interpreted_type.is_empty() {
                ui.add(
                    egui::Label::new(
                        RichText::new(&snap.interpreted_type)
                            .small()
                            .color(TEXT_MUTED),
                    )
                    .truncate(),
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
    vol_dims: Option<(usize, usize, usize)>,
    geom: &crate::model::VolumeGeometry,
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
    let mut groups = group_by_source(&viewer.structures);
    for group in &mut groups {
        sort_for_display(&mut group.indices, &snapshots);
    }

    let n = snapshots.len();
    let mut vis_changes: Vec<Option<bool>> = vec![None; n];
    let mut dvh_changes: Vec<Option<bool>> = vec![None; n];
    let mut jump: Option<usize> = None;

    if groups.len() <= 1 {
        // Single source: flat list, unchanged from the ungrouped behaviour.
        let mut indices: Vec<usize> = (0..n).collect();
        sort_for_display(&mut indices, &snapshots);
        for i in indices {
            compact_roi_row(
                ui,
                i,
                &snapshots[i],
                &mut vis_changes,
                &mut dvh_changes,
                &mut jump,
            );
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
                        compact_roi_row(
                            ui,
                            i,
                            &snapshots[i],
                            &mut vis_changes,
                            &mut dvh_changes,
                            &mut jump,
                        );
                    }
                });
        }
    }

    apply_row_changes(viewer, vis_changes, dvh_changes, dirty);
    if let Some(i) = jump {
        center_cursor_on_structure(viewer, i, vol_dims, geom, dirty);
    }
    show_reference_check(viewer, ui, dirty);
}

/// The BRTO reference check (plan-76 §3.4) under the ROI table: every contour
/// that does not lie on the image it references (more than 0.01 mm off its
/// plane), or references an image not in this series, per ROI. A row jumps to
/// the contour's slice. Contours without a reference are listed only when the
/// user asks for that conformance check.
fn show_reference_check(viewer: &mut MprViewer, ui: &mut Ui, dirty: &mut PaneDirtyFlags) {
    use super::super::reference_check::{BRTO_TOLERANCE_MM, ContourPlacement};
    let Some(check) = viewer.reference_check.as_ref() else {
        return;
    };
    let flag_unreferenced = viewer.brto_flag_unreferenced;
    let referenced = check
        .per_roi
        .iter()
        .flatten()
        .flatten()
        .filter(|p| !matches!(p, ContourPlacement::Unreferenced))
        .count();
    let flagged: Vec<(usize, Vec<(usize, ContourPlacement)>)> = (0..viewer.structures.len())
        .map(|i| (i, check.flagged(i, flag_unreferenced)))
        .filter(|(_, f)| !f.is_empty())
        .collect();

    let mut toggle = flag_unreferenced;
    let mut jump: Option<usize> = None;
    ui.add_space(6.0);
    ui.separator();
    ui.label(
        RichText::new("Image references (BRTO)")
            .small()
            .strong()
            .color(TEXT_PRIMARY),
    );
    ui.checkbox(
        &mut toggle,
        RichText::new("Also flag contours without an image reference")
            .small()
            .color(TEXT_SECONDARY),
    )
    .on_hover_text(
        "A conformance check for BRTO structure sets. Off by default: HDSS (Source Pixel \
         Planes) and older exports reference no images, which is not an error.",
    );
    if flagged.is_empty() {
        let text = if referenced == 0 {
            "No contour references an image.".to_owned()
        } else {
            format!(
                "All {referenced} referenced contours lie on their images (≤ {BRTO_TOLERANCE_MM} mm)."
            )
        };
        ui.label(RichText::new(text).small().color(TEXT_MUTED));
    }
    for (i, contours) in &flagged {
        let Some(structure) = viewer.structures.get(*i) else {
            continue;
        };
        let title = format!("⚠ {} — {} contour(s)", structure.name, contours.len());
        egui::CollapsingHeader::new(
            RichText::new(title)
                .small()
                .color(egui::Color32::from_rgb(255, 150, 0)),
        )
        .id_salt(("brto_check", *i))
        .default_open(false)
        .show(ui, |ui| {
            for (k, placement) in contours {
                let text = format!("contour {}: {}", k + 1, placement.describe());
                let label = RichText::new(text).small().color(TEXT_SECONDARY);
                match placement {
                    ContourPlacement::OnSlot { z, .. } => {
                        if ui
                            .add(egui::Label::new(label).sense(Sense::click()))
                            .on_hover_text("Click to show this slice")
                            .clicked()
                        {
                            jump = Some(*z);
                        }
                    }
                    _ => {
                        ui.label(label);
                    }
                }
            }
        });
    }

    if toggle != flag_unreferenced {
        viewer.brto_flag_unreferenced = toggle;
        dirty.axial = true;
    }
    if let Some(z) = jump {
        viewer.cursor.z = z as f32;
        dirty.mark_all();
    }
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
    jump: &mut Option<usize>,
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

                if ui
                    .add(
                        egui::Label::new(RichText::new(&snap.name).small().color(TEXT_PRIMARY))
                            .sense(Sense::click()),
                    )
                    .on_hover_text("Double-click to center this ROI in the viewports")
                    .double_clicked()
                {
                    *jump = Some(i);
                }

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
    vol_dims: Option<(usize, usize, usize)>,
    geom: &crate::model::VolumeGeometry,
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
    let mut groups = group_by_source(&viewer.structures);
    for group in &mut groups {
        sort_for_display(&mut group.indices, &snapshots);
    }

    let n = snapshots.len();
    let mut vis_changes: Vec<Option<bool>> = vec![None; n];
    let mut dvh_changes: Vec<Option<bool>> = vec![None; n];
    let mut jump: Option<usize> = None;

    if groups.len() <= 1 {
        // Single source: flat table, unchanged from the ungrouped behaviour.
        let mut indices: Vec<usize> = (0..n).collect();
        sort_for_display(&mut indices, &snapshots);
        grid_roi_rows(
            ui,
            "roi_rows",
            &indices,
            &snapshots,
            &mut vis_changes,
            &mut dvh_changes,
            &mut jump,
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
                        &mut jump,
                    );
                });
        }
    }

    apply_row_changes(viewer, vis_changes, dvh_changes, dirty);
    if let Some(i) = jump {
        center_cursor_on_structure(viewer, i, vol_dims, geom, dirty);
    }
    show_reference_check(viewer, ui, dirty);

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

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(name: &str, interpreted_type: &str) -> RowSnapshot {
        RowSnapshot {
            color: egui::Color32::WHITE,
            name: name.to_owned(),
            interpreted_type: interpreted_type.to_owned(),
            visible: true,
            dvh_sel: false,
            deferred: false,
            volume_mm3: None,
            rank: type_rank(name, interpreted_type),
            sort_key: sort_key(name),
        }
    }

    #[test]
    fn interpreted_type_beats_the_name() {
        assert_eq!(type_rank("Boost", "PTV"), 0);
        assert_eq!(type_rank("Boost", "gtv"), 1);
        assert_eq!(type_rank("Boost", "CTV"), 2);
        assert_eq!(type_rank("Parotid_L", "ORGAN"), 3);
        assert_eq!(type_rank("Body", "EXTERNAL"), 4);
        assert_eq!(type_rank("CouchSurface", "SUPPORT"), 5);
        // A filled-in type wins over a misleading name.
        assert_eq!(type_rank("PTV_ring", "ORGAN"), 3);
        assert_eq!(type_rank("Support_mask", "ORGAN"), 3);
    }

    #[test]
    fn empty_type_falls_back_to_the_first_name_word() {
        assert_eq!(type_rank("PTV_60", ""), 0);
        assert_eq!(type_rank("gtv 2", "  "), 1);
        assert_eq!(type_rank("CTV-high", ""), 2);
        assert_eq!(type_rank("Bladder", ""), 3);
        assert_eq!(type_rank("External", ""), 4);
        assert_eq!(type_rank("support_1", ""), 5);
        // Only the *first* word counts — this is a margin around a PTV.
        assert_eq!(type_rank("Ring_PTV", ""), 3);
    }

    #[test]
    fn display_order_is_targets_then_rest_then_external_then_support() {
        let snapshots = [
            snap("Couch", "SUPPORT"),
            snap("bladder", ""),
            snap("PTV_60", ""),
            snap("External", ""),
            snap("GTV_node", ""),
            snap("CTV_60", ""),
            snap("Aorta", "ORGAN"),
            snap("PTV_54", ""),
            snap("Boost", "GTV"),
        ];
        let mut indices: Vec<usize> = (0..snapshots.len()).collect();
        sort_for_display(&mut indices, &snapshots);
        let names: Vec<&str> = indices
            .iter()
            .map(|&i| snapshots[i].name.as_str())
            .collect();
        assert_eq!(
            names,
            [
                "PTV_54", "PTV_60", "Boost", "GTV_node", "CTV_60", "Aorta", "bladder", "External",
                "Couch"
            ]
        );
    }
}
