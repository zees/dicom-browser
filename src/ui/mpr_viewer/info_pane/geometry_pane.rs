use egui::{Color32, RichText, Sense, Ui};

use super::super::MprViewer;
use super::super::geometry::{dot3, normalize3, patient_to_voxel_unclamped};
use super::super::types::{
    AnglePhase, DistancePhase, GeometryItem, GeometryTool, MarkerKind, PaneDirtyFlags,
};
use super::{TAB_ACTIVE_FILL, TAB_IDLE_FILL, TAB_STROKE, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY};

/// Renders the [Point] / [Distance] / [Angle] tool-selector buttons and an
/// optional in-progress hint line. Shared between compact and full geometry panels.
pub(super) fn render_geometry_tool_buttons(viewer: &mut MprViewer, ui: &mut Ui) {
    let is_distance = matches!(viewer.active_geometry_tool, GeometryTool::Distance(_));
    let is_angle = matches!(viewer.active_geometry_tool, GeometryTool::Angle(_));
    let is_none = matches!(viewer.active_geometry_tool, GeometryTool::None);

    ui.horizontal(|ui| {
        let make_btn = |label: &str, active: bool| {
            egui::Button::new(RichText::new(label).size(11.0).color(TEXT_PRIMARY))
                .fill(if active {
                    TAB_ACTIVE_FILL
                } else {
                    TAB_IDLE_FILL
                })
                .stroke(egui::Stroke::new(1.0, TAB_STROKE))
        };

        if ui
            .add(make_btn("Point", is_none))
            .on_hover_text("Double-click in a viewport to place a point marker")
            .clicked()
        {
            viewer.active_geometry_tool = GeometryTool::None;
        }

        if ui
            .add(make_btn("Distance", is_distance))
            .on_hover_text("Click two points in a viewport to measure distance")
            .clicked()
        {
            viewer.active_geometry_tool = if is_distance {
                GeometryTool::None
            } else {
                GeometryTool::Distance(DistancePhase::WaitingFirst)
            };
        }

        if ui
            .add(make_btn("Angle", is_angle))
            .on_hover_text("Click three points in a viewport to measure an angle")
            .clicked()
        {
            viewer.active_geometry_tool = if is_angle {
                GeometryTool::None
            } else {
                GeometryTool::Angle(AnglePhase::WaitingFirst)
            };
        }
    });

    let hint = match &viewer.active_geometry_tool {
        GeometryTool::Distance(DistancePhase::WaitingFirst) => Some("Click first point"),
        GeometryTool::Distance(DistancePhase::WaitingSecond(_)) => Some("Click second point"),
        GeometryTool::Angle(AnglePhase::WaitingFirst) => Some("Click first arm point"),
        GeometryTool::Angle(AnglePhase::WaitingSecond(_)) => Some("Click vertex"),
        GeometryTool::Angle(AnglePhase::WaitingThird(_, _)) => Some("Click second arm point"),
        _ => None,
    };
    if let Some(hint) = hint {
        ui.label(RichText::new(hint).small().italics().color(TEXT_MUTED));
    }
}

/// Writes an edited label back to a user-placed marker (no-op for plan markers).
fn set_user_label(viewer: &mut MprViewer, i: usize, text: String) {
    if let Some(label) = viewer
        .markers
        .get_mut(i)
        .and_then(|m| m.kind.user_label_mut())
    {
        *label = text;
    }
}

pub(super) fn render_geometry_compact(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    vol_dims: Option<(usize, usize, usize)>,
    spacing: (f32, f32, f32),
    dirty: &mut PaneDirtyFlags,
) {
    render_geometry_tool_buttons(viewer, ui);
    ui.add_space(4.0);

    if viewer.markers.is_empty() && viewer.geometry_items.is_empty() {
        ui.label(
            RichText::new("No measurements placed.")
                .small()
                .italics()
                .color(TEXT_SECONDARY),
        );
        return;
    }

    // ── Point markers ─────────────────────────────────────────────────────────
    struct MarkerSnap {
        x: f32,
        y: f32,
        z: f32,
        hu: f32,
        dose_gy: Option<f32>,
        /// Plan-calculated dose at a dose reference point (`None` for every
        /// other marker kind) — shown next to the sampled `dose_gy`.
        calc_dose_gy: Option<f32>,
        desc: String,
        /// Editable label — `Some` only for user-placed points.
        label: Option<String>,
        deletable: bool,
    }
    let snaps: Vec<MarkerSnap> = viewer
        .markers
        .iter()
        .map(|m| MarkerSnap {
            x: m.x_mm,
            y: m.y_mm,
            z: m.z_mm,
            hu: m.hu,
            dose_gy: m.dose_gy,
            calc_dose_gy: m.kind.calculated_dose_gy(),
            desc: m.kind.description(),
            label: match &m.kind {
                MarkerKind::UserDefined { label } => Some(label.clone()),
                _ => None,
            },
            deletable: m.kind.is_deletable(),
        })
        .collect();

    let mut to_jump: Option<usize> = None;
    let mut to_delete_marker: Option<usize> = None;
    let mut label_edit: Option<(usize, String)> = None;

    for (i, snap) in snaps.iter().enumerate() {
        let id = ui.make_persistent_id(("marker_compact", i));
        egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false)
            .show_header(ui, |ui| {
                // Only the description here: plan-derived ones ("Dose ref 3:
                // Metastases2") are long enough to push the button out of a
                // narrow sidebar if the coordinates share the line. The button
                // is placed right-to-left first so it keeps its room; the
                // description then fills the rest left-aligned and truncates,
                // so it never widens the sidebar region.
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("View").clicked() {
                        to_jump = Some(i);
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.add(
                            egui::Label::new(RichText::new(&snap.desc).small().color(TEXT_PRIMARY))
                                .truncate(),
                        )
                        .on_hover_text(&snap.desc);
                    });
                });
            })
            .body(|ui| {
                if let Some(label) = &snap.label {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Label:").small().color(TEXT_MUTED));
                        let mut text = label.clone();
                        if ui
                            .add(
                                egui::TextEdit::singleline(&mut text)
                                    .id_salt(("marker_label_compact", i))
                                    .font(egui::TextStyle::Small)
                                    .desired_width(f32::INFINITY),
                            )
                            .changed()
                        {
                            label_edit = Some((i, text));
                        }
                    });
                }
                ui.label(
                    RichText::new(format!("({:.1}, {:.1}, {:.1})", snap.x, snap.y, snap.z))
                        .small()
                        .color(TEXT_PRIMARY),
                );
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("HU: {:.0}", snap.hu))
                            .small()
                            .color(TEXT_MUTED),
                    );
                    if let Some(dose) = snap.dose_gy {
                        ui.label(
                            RichText::new(format!("{:.3} Gy", dose))
                                .small()
                                .color(TEXT_MUTED),
                        )
                        .on_hover_text("Measured");
                    }
                    if let Some(dose) = snap.calc_dose_gy {
                        ui.label(
                            RichText::new(format!("{:.3} Gy", dose))
                                .small()
                                .color(TEXT_MUTED),
                        )
                        .on_hover_text("Calculated");
                    }
                });
                if snap.deletable && ui.small_button("×").clicked() {
                    to_delete_marker = Some(i);
                }
            });
    }

    // Apply the label edit before a delete so the index still addresses the
    // same marker (only one of the two can happen in a frame anyway).
    if let Some((i, text)) = label_edit {
        set_user_label(viewer, i, text);
    }
    if let Some(i) = to_delete_marker {
        viewer.markers.remove(i);
        dirty.mark_all();
    }
    if let Some(i) = to_jump
        && let Some((nz, ny, nx)) = vol_dims
    {
        let snap = &snaps[i];
        let iop = viewer.iop_or_identity();
        let origin = viewer.volume.as_ref().map(|v| v.origin).unwrap_or([0.0; 3]);
        if let Some((vx, vy, vz)) =
            patient_to_voxel_unclamped(iop, origin, spacing, [snap.x, snap.y, snap.z])
        {
            viewer.cursor.x = vx.clamp(0.0, nx.saturating_sub(1) as f32);
            viewer.cursor.y = vy.clamp(0.0, ny.saturating_sub(1) as f32);
            viewer.cursor.z = vz.clamp(0.0, nz.saturating_sub(1) as f32);
            dirty.mark_all();
        }
    }

    // ── Distance / Angle items ────────────────────────────────────────────────
    let mut to_delete_geom: Option<usize> = None;
    for (i, item) in viewer.geometry_items.iter().enumerate() {
        ui.horizontal(|ui| {
            match item {
                GeometryItem::Distance { p1, p2 } => {
                    let d = [p2[0] - p1[0], p2[1] - p1[1], p2[2] - p1[2]];
                    let dist = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
                    ui.label(
                        RichText::new(format!("Distance: {dist:.1} mm"))
                            .small()
                            .color(Color32::from_rgb(0, 210, 255)),
                    );
                }
                GeometryItem::Angle { arm1, apex, arm2 } => {
                    let v1 = [arm1[0] - apex[0], arm1[1] - apex[1], arm1[2] - apex[2]];
                    let v2 = [arm2[0] - apex[0], arm2[1] - apex[1], arm2[2] - apex[2]];
                    let n1 = normalize3(v1);
                    let n2 = normalize3(v2);
                    let angle = dot3(n1, n2).clamp(-1.0, 1.0).acos().to_degrees();
                    ui.label(
                        RichText::new(format!("Angle: {angle:.1}°"))
                            .small()
                            .color(Color32::from_rgb(0, 210, 255)),
                    );
                }
            }
            if ui.small_button("×").clicked() {
                to_delete_geom = Some(i);
            }
        });
    }
    if let Some(i) = to_delete_geom {
        viewer.geometry_items.remove(i);
        dirty.mark_all();
    }
}

pub(super) fn render_geometry(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    vol_dims: Option<(usize, usize, usize)>,
    spacing: (f32, f32, f32),
    dirty: &mut PaneDirtyFlags,
) {
    render_geometry_tool_buttons(viewer, ui);
    ui.add_space(4.0);

    if viewer.markers.is_empty() && viewer.geometry_items.is_empty() {
        ui.label(
            RichText::new("No measurements placed.")
                .small()
                .italics()
                .color(TEXT_SECONDARY),
        );
        return;
    }

    // ── Point markers table ───────────────────────────────────────────────────
    if !viewer.markers.is_empty() {
        let show_dose_col = viewer.markers.iter().any(|m| m.dose_gy.is_some());
        let ncols = if show_dose_col { 8 } else { 7 };

        egui::Grid::new("marker_header")
            .num_columns(ncols)
            .spacing([4.0, 2.0])
            .show(ui, |ui| {
                for header in ["X mm", "Y mm", "Z mm", "HU"] {
                    ui.label(RichText::new(header).color(TEXT_SECONDARY).small());
                }
                if show_dose_col {
                    ui.label(RichText::new("Gy").color(TEXT_SECONDARY).small());
                }
                ui.label(RichText::new("Label").color(TEXT_SECONDARY).small());
                ui.label(RichText::new("").small());
                ui.label(RichText::new("").small());
                ui.end_row();
            });

        /// `label` is `Some` (editable) only for user-placed points.
        type MarkerRow = (
            f32,
            f32,
            f32,
            f32,
            Option<f32>,
            String,
            Option<String>,
            bool,
        );
        let marker_data: Vec<MarkerRow> = viewer
            .markers
            .iter()
            .map(|m| {
                let desc = m.kind.description();
                let label = match &m.kind {
                    MarkerKind::UserDefined { label } => Some(label.clone()),
                    _ => None,
                };
                let deletable = m.kind.is_deletable();
                (
                    m.x_mm, m.y_mm, m.z_mm, m.hu, m.dose_gy, desc, label, deletable,
                )
            })
            .collect();

        let mut to_delete: Option<usize> = None;
        let mut to_jump: Option<usize> = None;
        let mut label_edit: Option<(usize, String)> = None;
        egui::Grid::new("marker_rows")
            .num_columns(ncols)
            .spacing([4.0, 2.0])
            .striped(true)
            .show(ui, |ui| {
                for (i, (x, y, z, hu, dose, desc, label, deletable)) in
                    marker_data.iter().enumerate()
                {
                    let responses = [
                        ui.add(
                            egui::Label::new(RichText::new(format!("{x:.1}")).small())
                                .sense(Sense::click()),
                        ),
                        ui.add(
                            egui::Label::new(RichText::new(format!("{y:.1}")).small())
                                .sense(Sense::click()),
                        ),
                        ui.add(
                            egui::Label::new(RichText::new(format!("{z:.1}")).small())
                                .sense(Sense::click()),
                        ),
                        ui.add(
                            egui::Label::new(RichText::new(format!("{hu:.0}")).small())
                                .sense(Sense::click()),
                        ),
                    ];
                    if show_dose_col {
                        let dose_text = match dose {
                            Some(v) => format!("{v:.3}"),
                            None => "—".to_owned(),
                        };
                        ui.label(RichText::new(dose_text).small());
                    }
                    if let Some(label) = label {
                        let mut text = label.clone();
                        if ui
                            .add(
                                egui::TextEdit::singleline(&mut text)
                                    .id_salt(("marker_label_full", i))
                                    .font(egui::TextStyle::Small)
                                    .hint_text("user-defined")
                                    .desired_width(120.0),
                            )
                            .changed()
                        {
                            label_edit = Some((i, text));
                        }
                    } else {
                        ui.label(RichText::new(desc.as_str()).small().color(TEXT_MUTED));
                    }
                    if ui.small_button("View").clicked() {
                        to_jump = Some(i);
                    }
                    if *deletable {
                        if ui.small_button("×").clicked() {
                            to_delete = Some(i);
                        }
                    } else {
                        ui.label(RichText::new("").small());
                    }
                    if responses.iter().any(|r| r.double_clicked()) {
                        to_jump = Some(i);
                    }
                    ui.end_row();
                }
            });

        if let Some((i, text)) = label_edit {
            set_user_label(viewer, i, text);
        }
        if let Some(i) = to_delete {
            viewer.markers.remove(i);
            dirty.mark_all();
        }
        if let Some(i) = to_jump
            && let Some((nz, ny, nx)) = vol_dims
        {
            let (x, y, z, ..) = marker_data[i];
            let iop = viewer.iop_or_identity();
            let origin = viewer.volume.as_ref().map(|v| v.origin).unwrap_or([0.0; 3]);
            if let Some((vx, vy, vz)) = patient_to_voxel_unclamped(iop, origin, spacing, [x, y, z])
            {
                viewer.cursor.x = vx.clamp(0.0, nx.saturating_sub(1) as f32);
                viewer.cursor.y = vy.clamp(0.0, ny.saturating_sub(1) as f32);
                viewer.cursor.z = vz.clamp(0.0, nz.saturating_sub(1) as f32);
                dirty.mark_all();
            }
        }
    }

    // ── Distance / Angle items ────────────────────────────────────────────────
    if !viewer.geometry_items.is_empty() {
        if !viewer.markers.is_empty() {
            ui.add_space(4.0);
            ui.separator();
        }

        let geom_color = Color32::from_rgb(0, 210, 255);
        let mut to_delete_geom: Option<usize> = None;

        egui::Grid::new("geom_rows")
            .num_columns(3)
            .spacing([4.0, 2.0])
            .striped(true)
            .show(ui, |ui| {
                for (i, item) in viewer.geometry_items.iter().enumerate() {
                    match item {
                        GeometryItem::Distance { p1, p2 } => {
                            let d = [p2[0] - p1[0], p2[1] - p1[1], p2[2] - p1[2]];
                            let dist = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
                            ui.label(RichText::new("Distance").small().color(TEXT_MUTED));
                            ui.label(
                                RichText::new(format!("{dist:.1} mm"))
                                    .small()
                                    .color(geom_color),
                            );
                        }
                        GeometryItem::Angle { arm1, apex, arm2 } => {
                            let v1 = [arm1[0] - apex[0], arm1[1] - apex[1], arm1[2] - apex[2]];
                            let v2 = [arm2[0] - apex[0], arm2[1] - apex[1], arm2[2] - apex[2]];
                            let n1 = normalize3(v1);
                            let n2 = normalize3(v2);
                            let angle = dot3(n1, n2).clamp(-1.0, 1.0).acos().to_degrees();
                            ui.label(RichText::new("Angle").small().color(TEXT_MUTED));
                            ui.label(
                                RichText::new(format!("{angle:.1}°"))
                                    .small()
                                    .color(geom_color),
                            );
                        }
                    }
                    if ui.small_button("×").clicked() {
                        to_delete_geom = Some(i);
                    }
                    ui.end_row();
                }
            });

        if let Some(i) = to_delete_geom {
            viewer.geometry_items.remove(i);
            dirty.mark_all();
        }
    }
}
