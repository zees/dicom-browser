use std::sync::Arc;

use egui::{Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2};

use super::{format_dicom_date, format_patient_name, MprViewer};
use super::types::{InfoPaneKind, PaneDirtyFlags};
use super::structure_cache;

const TEXT_PRIMARY: Color32 = Color32::from_rgb(240, 240, 240);
const TEXT_SECONDARY: Color32 = Color32::from_rgb(205, 205, 205);
const TEXT_MUTED: Color32 = Color32::from_rgb(170, 170, 170);
const TAB_ACTIVE_FILL: Color32 = Color32::from_rgb(54, 92, 138);
const TAB_IDLE_FILL: Color32 = Color32::from_rgb(36, 36, 36);
const TAB_STROKE: Color32 = Color32::from_rgb(96, 96, 96);

type RenderFn = fn(
    &mut MprViewer,
    &mut Ui,
    Option<(usize, usize, usize)>,
    (f32, f32, f32),
    &mut PaneDirtyFlags,
);

struct InfoPanePlugin {
    kind: InfoPaneKind,
    label: &'static str,
    is_visible: fn(&MprViewer) -> bool,
    render: RenderFn,
}

const INFO_PANES: &[InfoPanePlugin] = &[
    InfoPanePlugin {
        kind: InfoPaneKind::RoiTable,
        label: "ROIs",
        is_visible: |viewer| !viewer.structures.is_empty(),
        render: render_roi_table,
    },
    InfoPanePlugin {
        kind: InfoPaneKind::DoseWash,
        label: "Dose",
        is_visible: |viewer| !viewer.overlays.is_empty(),
        render: render_dose_wash,
    },
    InfoPanePlugin {
        kind: InfoPaneKind::Dvh,
        label: "DVH",
        is_visible: |viewer| !viewer.structures.is_empty() && !viewer.overlays.is_empty(),
        render: render_dvh_placeholder,
    },
    InfoPanePlugin {
        kind: InfoPaneKind::Markers,
        label: "Markers",
        is_visible: |viewer| !viewer.markers.is_empty(),
        render: render_markers,
    },
    InfoPanePlugin {
        kind: InfoPaneKind::Registration,
        label: "Overlay",
        is_visible: |viewer| viewer.reg_secondary.is_some(),
        render: render_registration_overlay,
    },
    InfoPanePlugin {
        kind: InfoPaneKind::MlcView,
        label: "MLC",
        is_visible: |viewer| viewer.rt_plan.is_some(),
        render: render_mlc_view,
    },
    InfoPanePlugin {
        kind: InfoPaneKind::Bev,
        label: "BEV",
        is_visible: |_viewer| true,
        render: render_bev_dummy,
    },
];

fn render_dvh_placeholder(
    _viewer: &mut MprViewer,
    ui: &mut Ui,
    _vol_dims: Option<(usize, usize, usize)>,
    _spacing: (f32, f32, f32),
    _dirty: &mut PaneDirtyFlags,
) {
    ui.label(
        RichText::new("DVH content will be added later.")
            .small()
            .italics()
            .color(TEXT_SECONDARY),
    );
}
pub(super) fn ensure_active_info_pane(viewer: &mut MprViewer) {
    if (plugin_for(viewer.active_info_pane).is_visible)(viewer) {
        return;
    }

    if let Some(plugin) = INFO_PANES.iter().find(|plugin| (plugin.is_visible)(viewer)) {
        viewer.active_info_pane = plugin.kind;
    }
}

pub(super) fn show_info_sidebar(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    vol_dims: Option<(usize, usize, usize)>,
    spacing: (f32, f32, f32),
    dirty: &mut PaneDirtyFlags,
) {
    ensure_active_info_pane(viewer);

    let visible_plugins: Vec<&'static InfoPanePlugin> = INFO_PANES
        .iter()
        .filter(|plugin| (plugin.is_visible)(viewer))
        .collect();

    ui.vertical(|ui| {
        ui.style_mut().visuals.override_text_color = Some(TEXT_PRIMARY);

        ui.label(RichText::new("Patient").strong().color(TEXT_PRIMARY));
        ui.add_space(4.0);
        show_patient_summary(viewer, ui);

        ui.separator();
        ui.label(RichText::new("Center").strong().color(TEXT_PRIMARY));
        ui.add_space(4.0);
        show_cursor_coordinates(viewer, ui, vol_dims, spacing, dirty);

        ui.separator();
        ui.label(RichText::new("Info Field").strong().color(TEXT_PRIMARY));
        ui.add_space(4.0);
        for plugin in visible_plugins {
            let selected = viewer.active_info_pane == plugin.kind;
            let label = RichText::new(pane_button_label(plugin, viewer))
                .size(14.0)
                .strong()
                .color(TEXT_PRIMARY);
            let button = egui::Button::new(label)
                .min_size(Vec2::new(ui.available_width(), 30.0))
                .fill(if selected { TAB_ACTIVE_FILL } else { TAB_IDLE_FILL })
                .stroke(egui::Stroke::new(1.0, TAB_STROKE));
            let response = ui.add_sized([ui.available_width(), 30.0], button);
            if response.clicked() {
                viewer.active_info_pane = plugin.kind;
            }
            ui.add_space(4.0);
        }

        ui.style_mut().visuals.override_text_color = None;
    });
}

pub(super) fn show_info_content(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    vol_dims: Option<(usize, usize, usize)>,
    spacing: (f32, f32, f32),
    dirty: &mut PaneDirtyFlags,
) {
    ensure_active_info_pane(viewer);

    let plugin = plugin_for(viewer.active_info_pane);

    // MLC view fills the entire content area — skip the header and scroll wrapper.
    if viewer.active_info_pane == InfoPaneKind::MlcView {
        (plugin.render)(viewer, ui, vol_dims, spacing, dirty);
        return;
    }

    ui.vertical(|ui| {
        ui.style_mut().visuals.override_text_color = Some(TEXT_PRIMARY);
        ui.horizontal(|ui| {
            ui.label(RichText::new(plugin.label).strong().color(TEXT_PRIMARY));
        });
        ui.separator();

        egui::ScrollArea::vertical()
            .id_salt(("mpr_info_content", plugin.label))
            .show(ui, |ui| {
                (plugin.render)(viewer, ui, vol_dims, spacing, dirty);
            });
        ui.style_mut().visuals.override_text_color = None;
    });
}

fn plugin_for(kind: InfoPaneKind) -> &'static InfoPanePlugin {
    INFO_PANES
        .iter()
        .find(|plugin| plugin.kind == kind)
        .unwrap_or(&INFO_PANES[0])
}

fn pane_button_label(plugin: &InfoPanePlugin, viewer: &MprViewer) -> String {
    match plugin.kind {
        InfoPaneKind::RoiTable => format!("{} ({})", plugin.label, viewer.structures.len()),
        InfoPaneKind::Markers => format!("{} ({})", plugin.label, viewer.markers.len()),
        _ => plugin.label.to_owned(),
    }
}

fn show_patient_summary(viewer: &MprViewer, ui: &mut Ui) {
    let dim = TEXT_MUTED;
    let has_patient_info = !viewer.patient_name.is_empty()
        || !viewer.patient_id.is_empty()
        || !viewer.birth_date.is_empty()
        || !viewer.sex.is_empty();

    if !has_patient_info {
        ui.label(RichText::new("No patient metadata loaded.").small().italics().color(TEXT_SECONDARY));
        return;
    }

    egui::Grid::new("mpr_patient_grid")
        .num_columns(2)
        .spacing([6.0, 3.0])
        .show(ui, |ui| {
            if !viewer.patient_name.is_empty() {
                ui.label(RichText::new("Name").color(dim).small());
                ui.label(RichText::new(format_patient_name(&viewer.patient_name)).small().color(TEXT_PRIMARY));
                ui.end_row();
            }
            if !viewer.patient_id.is_empty() {
                ui.label(RichText::new("ID").color(dim).small());
                ui.label(RichText::new(&viewer.patient_id).small().color(TEXT_PRIMARY));
                ui.end_row();
            }
            if !viewer.birth_date.is_empty() {
                ui.label(RichText::new("DOB").color(dim).small());
                ui.label(RichText::new(format_dicom_date(&viewer.birth_date)).small().color(TEXT_PRIMARY));
                ui.end_row();
            }
            if !viewer.sex.is_empty() {
                ui.label(RichText::new("Sex").color(dim).small());
                ui.label(RichText::new(&viewer.sex).small().color(TEXT_PRIMARY));
                ui.end_row();
            }
        });
}

fn show_cursor_coordinates(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    vol_dims: Option<(usize, usize, usize)>,
    spacing: (f32, f32, f32),
    dirty: &mut PaneDirtyFlags,
) {
    let Some((nz, ny, nx)) = vol_dims else {
        ui.label(RichText::new("No volume loaded.").small().italics().color(TEXT_SECONDARY));
        return;
    };

    let (dz, dy, dx) = spacing;
    let mut x_mm = viewer.cursor.x * dx;
    let mut y_mm = viewer.cursor.y * dy;
    let mut z_mm = viewer.cursor.z * dz;
    let label_color = TEXT_SECONDARY;

    egui::Grid::new("mpr_cursor_grid")
        .num_columns(2)
        .spacing([6.0, 4.0])
        .show(ui, |ui| {
            ui.label(RichText::new("X").color(label_color));
            ui.scope(|ui| {
                ui.style_mut().visuals.override_text_color = Some(Color32::BLACK);
                if ui.add(egui::DragValue::new(&mut x_mm).suffix(" mm").speed(dx.max(0.1))).changed()
                    && dx > 0.0
                {
                    viewer.cursor.x = (x_mm / dx).clamp(0.0, nx.saturating_sub(1) as f32);
                    dirty.mark_all();
                }
            });
            ui.end_row();

            ui.label(RichText::new("Y").color(label_color));
            ui.scope(|ui| {
                ui.style_mut().visuals.override_text_color = Some(Color32::BLACK);
                if ui.add(egui::DragValue::new(&mut y_mm).suffix(" mm").speed(dy.max(0.1))).changed()
                    && dy > 0.0
                {
                    viewer.cursor.y = (y_mm / dy).clamp(0.0, ny.saturating_sub(1) as f32);
                    dirty.mark_all();
                }
            });
            ui.end_row();

            ui.label(RichText::new("Z").color(label_color));
            ui.scope(|ui| {
                ui.style_mut().visuals.override_text_color = Some(Color32::BLACK);
                if ui.add(egui::DragValue::new(&mut z_mm).suffix(" mm").speed(dz.max(0.1))).changed()
                    && dz > 0.0
                {
                    viewer.cursor.z = (z_mm / dz).clamp(0.0, nz.saturating_sub(1) as f32);
                    dirty.mark_all();
                }
            });
            ui.end_row();
        });
}

fn render_dose_wash(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    _vol_dims: Option<(usize, usize, usize)>,
    _spacing: (f32, f32, f32),
    dirty: &mut PaneDirtyFlags,
) {
    let Some(ov) = viewer.overlays.iter_mut().find(|overlay| overlay.visible) else {
        ui.label(RichText::new("No visible dose overlay.").small().italics().color(TEXT_SECONDARY));
        return;
    };

    let mut changed = false;
    let max_gy = ov.display_range.1;

    egui::Grid::new("dose_stops_grid")
        .num_columns(2)
        .spacing([6.0, 2.0])
        .striped(true)
        .show(ui, |ui| {
            ui.label(RichText::new("Dose (Gy)").small().color(TEXT_SECONDARY));
            ui.label(RichText::new("Colour").small().color(TEXT_SECONDARY));
            ui.end_row();

            for stop in ov.dose_stops.iter_mut().rev() {
                ui.scope(|ui| {
                    ui.style_mut().visuals.override_text_color = Some(Color32::BLACK);
                    if ui.add(
                        egui::DragValue::new(&mut stop.dose_gy)
                            .speed(0.1)
                            .suffix(" Gy")
                            .range(0.0..=max_gy),
                    ).changed() {
                        changed = true;
                    }
                });
                if egui::color_picker::color_edit_button_srgba(
                    ui,
                    &mut stop.color,
                    egui::color_picker::Alpha::Opaque,
                ).changed() {
                    changed = true;
                }
                ui.end_row();
            }
        });

    if changed {
        dirty.mark_all();
        viewer.invalidate_bev();
    }
}

fn render_registration_overlay(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    _vol_dims: Option<(usize, usize, usize)>,
    _spacing: (f32, f32, f32),
    dirty: &mut PaneDirtyFlags,
) {
    if viewer.reg_secondary.is_none() {
        ui.label(RichText::new("No registration overlay loaded.").small().italics().color(TEXT_SECONDARY));
        return;
    }

    let mut changed = false;
    const BLUE_COL: Color32 = Color32::from_rgb(0, 90, 255);
    const AMBER_COL: Color32 = Color32::from_rgb(255, 191, 0);

    ui.horizontal(|ui| {
        ui.label(RichText::new("■").color(BLUE_COL).small());
        ui.label(RichText::new("WC").small());
        if ui.add(egui::DragValue::new(&mut viewer.window_center).speed(1.0)).changed() {
            changed = true;
        }
        ui.label(RichText::new("WW").small());
        if ui.add(
            egui::DragValue::new(&mut viewer.window_width)
                .speed(1.0)
                .range(1.0..=f64::MAX),
        ).changed() {
            changed = true;
        }
    });

    ui.horizontal(|ui| {
        ui.label(RichText::new("■").color(AMBER_COL).small());
        ui.label(RichText::new("WC").small());
        if ui.add(egui::DragValue::new(&mut viewer.reg_secondary_wc).speed(1.0)).changed() {
            changed = true;
        }
        ui.label(RichText::new("WW").small());
        if ui.add(
            egui::DragValue::new(&mut viewer.reg_secondary_ww)
                .speed(1.0)
                .range(1.0..=f64::MAX),
        ).changed() {
            changed = true;
        }
    });

    ui.horizontal(|ui| {
        if ui.checkbox(&mut viewer.reg_show_primary, "").changed() {
            changed = true;
        }
        ui.label(RichText::new("■").color(BLUE_COL).small());
        if ui.add(
            egui::Slider::new(&mut viewer.reg_blend, 0.0..=1.0)
                .show_value(false)
                .clamping(egui::SliderClamping::Always),
        ).changed() {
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

fn render_roi_table(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    _vol_dims: Option<(usize, usize, usize)>,
    _spacing: (f32, f32, f32),
    dirty: &mut PaneDirtyFlags,
) {
    if viewer.structures.is_empty() {
        ui.label(RichText::new("No ROIs loaded.").small().italics().color(TEXT_SECONDARY));
        return;
    }

    let mut any_changed = false;
    egui::Grid::new("roi_rows")
        .num_columns(5)
        .spacing([6.0, 2.0])
        .striped(true)
        .show(ui, |ui| {
            ui.label(RichText::new(" ").small().color(TEXT_SECONDARY));
            ui.label(RichText::new(" ").small().color(TEXT_SECONDARY));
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

                ui.label(RichText::new(&roi.name).small().color(TEXT_PRIMARY));

                let mut type_text = if roi.interpreted_type.is_empty() {
                    "(n/a)".to_owned()
                } else {
                    roi.interpreted_type.clone()
                };
                if viewer.structure_deferred_large.get(i).copied().unwrap_or(false) && !roi.visible {
                    type_text.push_str(" [deferred]");
                }
                ui.label(RichText::new(type_text).small().color(TEXT_MUTED));

                let vol_text = match viewer.structure_volume_mm3.get(i).and_then(|v| *v) {
                    Some(v) => format!("{:.2}", v / 1000.0),
                    None if viewer.structure_deferred_large.get(i).copied().unwrap_or(false) && !roi.visible => {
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
                ui.label(RichText::new("Preparing contour cache…").small().color(TEXT_SECONDARY));
            });
        }
    }
}

fn render_markers(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    vol_dims: Option<(usize, usize, usize)>,
    spacing: (f32, f32, f32),
    dirty: &mut PaneDirtyFlags,
) {
    use super::MarkerKind;

    if viewer.markers.is_empty() {
        ui.label(RichText::new("No markers placed.").small().italics().color(TEXT_SECONDARY));
        return;
    }

    let show_dose_col = viewer.markers.iter().any(|marker| marker.dose_gy.is_some());
    // cols: X mm | Y mm | Z mm | HU | [Gy] | Description | View | ×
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
            ui.label(RichText::new("Description").color(TEXT_SECONDARY).small());
            ui.label(RichText::new("").small()); // View
            ui.label(RichText::new("").small()); // ×
            ui.end_row();
        });

    let marker_data: Vec<(f32, f32, f32, f32, Option<f32>, String, bool)> = viewer
        .markers
        .iter()
        .map(|m| {
            let desc = match &m.kind {
                MarkerKind::Isocenter(n) => format!("Isocenter {n}"),
                MarkerKind::UserDefined  => "user-defined".to_owned(),
            };
            let deletable = matches!(m.kind, MarkerKind::UserDefined);
            (m.x_mm, m.y_mm, m.z_mm, m.hu, m.dose_gy, desc, deletable)
        })
        .collect();

    let mut to_delete: Option<usize> = None;
    let mut to_jump: Option<usize> = None;
    egui::Grid::new("marker_rows")
        .num_columns(ncols)
        .spacing([4.0, 2.0])
        .striped(true)
        .show(ui, |ui| {
            for (i, (x, y, z, hu, dose, desc, deletable)) in marker_data.iter().enumerate() {
                let responses = [
                    ui.add(egui::Label::new(RichText::new(format!("{x:.1}")).small()).sense(Sense::click())),
                    ui.add(egui::Label::new(RichText::new(format!("{y:.1}")).small()).sense(Sense::click())),
                    ui.add(egui::Label::new(RichText::new(format!("{z:.1}")).small()).sense(Sense::click())),
                    ui.add(egui::Label::new(RichText::new(format!("{hu:.0}")).small()).sense(Sense::click())),
                ];
                if show_dose_col {
                    let dose_text = match dose {
                        Some(value) => format!("{value:.3}"),
                        None => "—".to_owned(),
                    };
                    ui.label(RichText::new(dose_text).small());
                }
                ui.label(RichText::new(desc.as_str()).small().color(TEXT_MUTED));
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
                if responses.iter().any(|response| response.double_clicked()) {
                    to_jump = Some(i);
                }
                ui.end_row();
            }
        });

    if let Some(i) = to_delete {
        viewer.markers.remove(i);
        dirty.mark_all();
    }
    if let Some(i) = to_jump {
        if let Some((nz, ny, nx)) = vol_dims {
            let (dz, dy, dx) = spacing;
            let (x, y, z, _, _, _, _) = marker_data[i];
            if dx > 0.0 && dy > 0.0 && dz > 0.0 {
                viewer.cursor.x = (x / dx).clamp(0.0, nx.saturating_sub(1) as f32);
                viewer.cursor.y = (y / dy).clamp(0.0, ny.saturating_sub(1) as f32);
                viewer.cursor.z = (z / dz).clamp(0.0, nz.saturating_sub(1) as f32);
                dirty.mark_all();
            }
        }
    }
}

fn render_mlc_view(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    _vol_dims: Option<(usize, usize, usize)>,
    _spacing: (f32, f32, f32),
    _dirty: &mut PaneDirtyFlags,
) {
    use super::bev;

    let Some(vol) = viewer.volume.as_ref().map(Arc::clone) else {
        ui.label(RichText::new("No image volume.").small().italics().color(TEXT_SECONDARY));
        return;
    };
    let Some(rt_plan) = viewer.rt_plan.as_ref() else {
        ui.label(RichText::new("No RT Plan.").small().italics().color(TEXT_SECONDARY));
        return;
    };

    // ── Beam selector ─────────────────────────────────────────────────────────
    let beam_choices: Vec<(usize, String)> = rt_plan.beams.iter().enumerate()
        .map(|(i, b)| {
            let label = if b.name.is_empty() {
                format!("Beam {}", b.number)
            } else {
                format!("{} ({})", b.name, b.number)
            };
            (i, label)
        })
        .collect();
    if !beam_choices.is_empty() {
        let selected = viewer.bev_state.active_beam.min(beam_choices.len().saturating_sub(1));
        let sel_label = beam_choices.get(selected).map(|(_, l)| l.clone()).unwrap_or_default();
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("mlc_beam_sel")
                .selected_text(sel_label)
                .show_ui(ui, |ui| {
                    for (idx, label) in &beam_choices {
                        if ui.selectable_label(viewer.bev_state.active_beam == *idx, label).clicked() {
                            viewer.set_active_beam(*idx);
                        }
                    }
                });
        });
        ui.add_space(2.0);
    }

    let Some(beam) = viewer.active_beam().cloned() else {
        ui.label(RichText::new("No beam selected.").small().italics().color(TEXT_SECONDARY));
        return;
    };

    let iop = viewer.iop.unwrap_or([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
    let cp_idx = viewer.bev_state.active_control_point
        .min(beam.control_points.len().saturating_sub(1));
    let cp = beam.control_points[cp_idx].clone();
    let iso_center = bev::beam_reference_isocenter(&beam, &vol, iop);
    let projection = bev::compute_bev_projection(&vol, iop, &cp, Some(iso_center), None);

    // Jaws: use current CP, fall back to first CP that has the data.
    let jaws_x = cp.jaws_x_mm
        .or_else(|| beam.control_points.iter().find_map(|c| c.jaws_x_mm));
    let jaws_y = cp.jaws_y_mm
        .or_else(|| beam.control_points.iter().find_map(|c| c.jaws_y_mm));

    // View extent driven by MLC boundaries and jaws.
    let mlc_max = beam.mlc.as_ref()
        .map(|m| m.leaf_boundaries_mm.iter().cloned().fold(0.0f32, |a, b| a.max(b.abs())))
        .unwrap_or(100.0);
    let jaw_max = [
        jaws_x.map(|j| j[0].abs().max(j[1].abs())),
        jaws_y.map(|j| j[0].abs().max(j[1].abs())),
    ]
    .iter()
    .flatten()
    .cloned()
    .fold(0.0f32, f32::max);
    let base_extent = mlc_max.max(jaw_max).max(50.0) * 1.15;
    let mlc_zoom = viewer.bev_state.mlc_view_zoom;
    let view_extent = (base_extent / mlc_zoom.max(0.01)).max(5.0);

    // iso_center_mm is in absolute patient LPS space.  Structure masks store
    // coordinates shifted by vol.origin (origin-relative), so we must subtract
    // vol.origin before sampling the occupancy lattice.
    let vol_origin = vol.origin;
    let iso = {
        let a = projection.iso_center_mm;
        [a[0] - vol_origin[0], a[1] - vol_origin[1], a[2] - vol_origin[2]]
    };
    // Pre-collimation beam-frame axes: anatomy is sampled in this frame so
    // structures appear in their natural orientation.  The BLD field aperture
    // (leaves / jaws) is then drawn rotated by the collimator angle so the
    // 45° BLD rotation is visually obvious.
    let right_beam = projection.right_beam;
    let up_beam    = projection.up_beam;
    let coll_deg   = projection.collimator_angle_deg;
    let coll_rad   = coll_deg.to_radians();
    let cos_c      = coll_rad.cos();
    let sin_c      = coll_rad.sin();

    // Snapshot beam/CP info for the overlay label.
    let cp_count    = beam.control_points.len();
    let gantry_deg  = cp.gantry_angle_deg;
    let support_deg = cp.patient_support_angle_deg;
    let mlc_def     = beam.mlc.clone();
    let mlc_positions = cp.mlc_leaf_positions_mm.clone();

    // Allocate the full available content rect.
    let rect = ui.available_rect_before_wrap();
    let response = ui.allocate_rect(rect, Sense::click_and_drag());
    let painter = ui.painter_at(rect);

    if rect.width() < 4.0 || rect.height() < 4.0 {
        return;
    }

    // ── Beam-plane oblique MPR texture (background) ──────────────────────────
    // Render at max(w,h) with a proportionally larger extent so the image fills
    // the full rect rather than leaving dark strips beside a min-side square.
    // The painter is already clipped to rect, so the oversize square is trimmed.
    let min_side = rect.width().min(rect.height());
    let max_side = rect.width().max(rect.height());
    let tex_view_extent = view_extent * max_side / min_side;
    let side_px = max_side as usize;
    viewer.ensure_beam_plane_texture(ui.ctx(), side_px, tex_view_extent);

    painter.rect_filled(rect, 0.0, Color32::from_gray(8));
    if let Some(tex) = viewer.bev_state.beam_plane_tex.as_ref().map(|t| t.id()) {
        let tex_rect = egui::Rect::from_center_size(rect.center(), Vec2::splat(max_side));
        let uv = egui::Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        painter.image(tex, tex_rect, uv, Color32::WHITE);
    }

    let scale = rect.width().min(rect.height()) / (2.0 * view_extent);
    if scale <= 0.0 {
        return;
    }
    let cx = rect.center().x;
    let cy = rect.center().y;

    // Coordinate transforms: beam (u_mm, v_mm) ↔ screen pixels.
    let to_screen = move |u_mm: f32, v_mm: f32| -> Pos2 {
        Pos2::new(cx + u_mm * scale, cy - v_mm * scale)
    };
    let from_screen = move |pos: Pos2| -> (f32, f32) {
        ((pos.x - cx) / scale, -(pos.y - cy) / scale)
    };
    // BLD → beam-frame transform: un-rotate the collimator angle so that the
    // MLC leaves and jaws appear tilted by the BLD angle against the anatomy.
    //   u_beam = u_bld * cos(c) - v_bld * sin(c)
    //   v_beam = u_bld * sin(c) + v_bld * cos(c)
    let to_screen_bld = move |u_bld: f32, v_bld: f32| -> Pos2 {
        to_screen(u_bld * cos_c - v_bld * sin_c, u_bld * sin_c + v_bld * cos_c)
    };
    // Beam → BLD transform for hover hit-testing against leaf BLD positions.
    let hover_pos = ui.input(|i| i.pointer.hover_pos()).filter(|p| rect.contains(*p));
    let hover_uv  = hover_pos.map(from_screen);
    let hover_uv_bld = hover_uv.map(|(hu, hv)| (
        hu * cos_c + hv * sin_c,
        -hu * sin_c + hv * cos_c,
    ));

    // ── Structure contours: beam-plane cross-section from voxel volume ───────
    // Sample the 3-D occupancy mask on a 2-D grid in the beam's isocenter
    // plane.  The masks are built in the background while the user works in
    // the MPR view, so they are ready by the time the MLC tab is opened.
    // Nothing is drawn for structures whose mask isn't ready yet.
    for (si, structure) in viewer.structures.iter().enumerate() {
        if !structure.visible {
            continue;
        }
        let Some(occupancy) = viewer.structure_masks
            .as_ref()
            .and_then(|m| m.per_structure.get(si))
            .and_then(|o| o.as_ref())
        else {
            continue;
        };
        for (a, b) in structure_cache::beam_plane_boundary_segments(
            occupancy, iso, right_beam, up_beam, 3.0, view_extent,
        ) {
            painter.line_segment(
                [to_screen(a[0], a[1]), to_screen(b[0], b[1])],
                Stroke::new(1.5, structure.color),
            );
        }
    }

    // ── Jaws ─────────────────────────────────────────────────────────────────
    if let (Some(jx), Some(jy)) = (jaws_x, jaws_y) {
        painter.add(egui::epaint::PathShape::closed_line(
            vec![
                to_screen_bld(jx[0], jy[0]),
                to_screen_bld(jx[1], jy[0]),
                to_screen_bld(jx[1], jy[1]),
                to_screen_bld(jx[0], jy[1]),
            ],
            Stroke::new(2.0, Color32::from_rgb(255, 200, 80)),
        ));
    }

    // ── MLC leaves ────────────────────────────────────────────────────────────
    let mut hovered_tooltip: Option<(Pos2, String)> = None;

    if let (Some(mlc), Some(positions)) = (mlc_def.as_ref(), mlc_positions.as_ref()) {
        let pairs   = (positions.len() / 2).min(mlc.leaf_boundaries_mm.len().saturating_sub(1));
        let is_mlcy = mlc.device_type == "MLCY";

        let leaf_fill         = Color32::from_rgba_unmultiplied(20, 90, 20, 200);
        let leaf_fill_hovered = Color32::from_rgba_unmultiplied(35, 135, 35, 230);
        let leaf_stroke_hovered = Stroke::new(1.5, Color32::from_rgb(120, 230, 120));
        // Leaves are drawn as short gradient meshes near the aperture tip only.
        // Beyond grad_len from the tip there is no mesh, so the background shows through.
        let grad_len = 25.0_f32;

        for leaf_idx in 0..pairs {
            let bank_b_idx = leaf_idx + pairs;
            if bank_b_idx >= positions.len()
                || leaf_idx + 1 >= mlc.leaf_boundaries_mm.len()
            {
                break;
            }

            let b0    = mlc.leaf_boundaries_mm[leaf_idx];
            let b1    = mlc.leaf_boundaries_mm[leaf_idx + 1];
            let pos_a = positions[leaf_idx];
            let pos_b = positions[bank_b_idx];

            // Hover detection in BLD (u, v) space (hover_uv is beam-frame,
            // so convert to BLD frame for hit-testing against leaf positions).
            let hovered_a = hover_uv_bld
                .map(|(hu, hv)| {
                    if is_mlcy { hu >= b0 && hu <= b1 && hv <= pos_a }
                    else        { hv >= b0 && hv <= b1 && hu <= pos_a }
                })
                .unwrap_or(false);
            let hovered_b = hover_uv_bld
                .map(|(hu, hv)| {
                    if is_mlcy { hu >= b0 && hu <= b1 && hv >= pos_b }
                    else        { hv >= b0 && hv <= b1 && hu >= pos_b }
                })
                .unwrap_or(false);

            // Bank A: gradient mesh — transparent at far end, opaque at aperture tip.
            {
                let fill = if hovered_a { leaf_fill_hovered } else { leaf_fill };
                let (ax0, ay0, ax1, ay1) = if is_mlcy { (b0, pos_a - grad_len, b1, pos_a) }
                                            else        { (pos_a - grad_len, b0, pos_a, b1) };
                let (c00, c10, c01, c11) = if is_mlcy {
                    (Color32::TRANSPARENT, Color32::TRANSPARENT, fill, fill)
                } else {
                    (Color32::TRANSPARENT, fill, Color32::TRANSPARENT, fill)
                };
                let mut m = egui::Mesh::default();
                m.colored_vertex(to_screen_bld(ax0, ay0), c00);
                m.colored_vertex(to_screen_bld(ax1, ay0), c10);
                m.colored_vertex(to_screen_bld(ax0, ay1), c01);
                m.colored_vertex(to_screen_bld(ax1, ay1), c11);
                m.indices.extend_from_slice(&[0, 1, 2, 1, 3, 2]);
                painter.add(egui::Shape::Mesh(Arc::new(m)));
                if hovered_a {
                    let (e0, e1) = if is_mlcy { ((b0, pos_a), (b1, pos_a)) }
                                   else        { ((pos_a, b0), (pos_a, b1)) };
                    painter.line_segment(
                        [to_screen_bld(e0.0, e0.1), to_screen_bld(e1.0, e1.1)],
                        leaf_stroke_hovered,
                    );
                }
            }

            // Bank B: gradient mesh — opaque at aperture tip, transparent at far end.
            {
                let fill = if hovered_b { leaf_fill_hovered } else { leaf_fill };
                let (bx0, by0, bx1, by1) = if is_mlcy { (b0, pos_b, b1, pos_b + grad_len) }
                                             else        { (pos_b, b0, pos_b + grad_len, b1) };
                let (c00, c10, c01, c11) = if is_mlcy {
                    (fill, fill, Color32::TRANSPARENT, Color32::TRANSPARENT)
                } else {
                    (fill, Color32::TRANSPARENT, fill, Color32::TRANSPARENT)
                };
                let mut m = egui::Mesh::default();
                m.colored_vertex(to_screen_bld(bx0, by0), c00);
                m.colored_vertex(to_screen_bld(bx1, by0), c10);
                m.colored_vertex(to_screen_bld(bx0, by1), c01);
                m.colored_vertex(to_screen_bld(bx1, by1), c11);
                m.indices.extend_from_slice(&[0, 1, 2, 1, 3, 2]);
                painter.add(egui::Shape::Mesh(Arc::new(m)));
                if hovered_b {
                    let (e0, e1) = if is_mlcy { ((b0, pos_b), (b1, pos_b)) }
                                   else        { ((pos_b, b0), (pos_b, b1)) };
                    painter.line_segment(
                        [to_screen_bld(e0.0, e0.1), to_screen_bld(e1.0, e1.1)],
                        leaf_stroke_hovered,
                    );
                }
            }

            if hovered_a && hovered_tooltip.is_none() {
                if let Some(pos) = hover_pos {
                    hovered_tooltip = Some((
                        pos,
                        format!("Leaf {} Bank A: {:.1} mm", leaf_idx + 1, pos_a),
                    ));
                }
            } else if hovered_b && hovered_tooltip.is_none() {
                if let Some(pos) = hover_pos {
                    hovered_tooltip = Some((
                        pos,
                        format!("Leaf {} Bank B: {:.1} mm", leaf_idx + 1, pos_b),
                    ));
                }
            }
        }

    }

    // ── Isocenter crosshair ──────────────────────────────────────────────────
    {
        let iso_s  = to_screen(0.0, 0.0);
        let arm_px = rect.width().min(rect.height()) * 0.06;
        let gap_px = 7.0_f32;
        let ch     = Stroke::new(1.5, Color32::from_rgb(255, 220, 0));
        painter.line_segment(
            [Pos2::new(iso_s.x - arm_px, iso_s.y), Pos2::new(iso_s.x - gap_px, iso_s.y)],
            ch,
        );
        painter.line_segment(
            [Pos2::new(iso_s.x + gap_px, iso_s.y), Pos2::new(iso_s.x + arm_px, iso_s.y)],
            ch,
        );
        painter.line_segment(
            [Pos2::new(iso_s.x, iso_s.y - arm_px), Pos2::new(iso_s.x, iso_s.y - gap_px)],
            ch,
        );
        painter.line_segment(
            [Pos2::new(iso_s.x, iso_s.y + gap_px), Pos2::new(iso_s.x, iso_s.y + arm_px)],
            ch,
        );
    }

    // ── Info overlay (top-left) ───────────────────────────────────────────────
    painter.text(
        rect.min + Vec2::new(6.0, 4.0),
        Align2::LEFT_TOP,
        format!(
            "CP {}/{} | G:{:.1}° C:{:.1}° T:{:.1}°",
            cp_idx + 1, cp_count, gantry_deg, coll_deg, support_deg
        ),
        FontId::monospace(10.0),
        Color32::from_gray(170),
    );

    // ── Hover tooltip ─────────────────────────────────────────────────────────
    if let Some((pos, text)) = hovered_tooltip {
        let galley = painter.layout_no_wrap(
            text,
            FontId::proportional(11.0),
            Color32::WHITE,
        );
        let tl = Pos2::new(
            (pos.x + 14.0).min(rect.max.x - galley.size().x - 10.0),
            (pos.y - galley.size().y - 8.0).max(rect.min.y + 4.0),
        );
        let bg = Rect::from_min_size(tl, galley.size() + Vec2::splat(6.0));
        painter.rect_filled(bg, 3.0, Color32::from_rgba_unmultiplied(20, 20, 20, 220));
        painter.rect_stroke(
            bg,
            3.0,
            Stroke::new(0.5, Color32::from_gray(90)),
            egui::StrokeKind::Outside,
        );
        painter.galley(bg.min + Vec2::splat(3.0), galley, Color32::WHITE);
    }

    // ── Border ────────────────────────────────────────────────────────────────
    painter.rect_stroke(
        rect,
        0.0,
        Stroke::new(1.0, TAB_STROKE),
        egui::StrokeKind::Outside,
    );

    // ── Input: plain scroll = step control point, Ctrl+scroll = zoom ─────────
    let (ctrl_delta, plain_delta) = ui.input(|i| {
        if !response.hovered() {
            return (0.0f32, 0.0f32);
        }
        i.events.iter().fold((0.0, 0.0), |(c, p), e| match e {
            egui::Event::MouseWheel { delta, modifiers, .. } if modifiers.ctrl => {
                (c + delta.y, p)
            }
            egui::Event::MouseWheel { delta, modifiers, .. } if !modifiers.ctrl => {
                (c, p + delta.y)
            }
            _ => (c, p),
        })
    });
    if plain_delta != 0.0 && cp_count > 1 {
        let step = if plain_delta > 0.0 { -1 } else { 1 };
        viewer.step_bev_control_point(step);
        ui.ctx().request_repaint();
    }
    if ctrl_delta != 0.0 {
        viewer.bev_state.mlc_view_zoom =
            (mlc_zoom * (1.0 + ctrl_delta.signum() * 0.1)).clamp(0.1, 20.0);
        viewer.bev_state.beam_plane_dirty = true;
        ui.ctx().request_repaint();
    }
}

fn render_bev_dummy(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    _vol_dims: Option<(usize, usize, usize)>,
    _spacing: (f32, f32, f32),
    _dirty: &mut PaneDirtyFlags,
) {
    if viewer.volume.is_none() {
        ui.label(RichText::new("No image volume available for BEV rendering.").small().italics().color(TEXT_SECONDARY));
        return;
    }
    let Some((plan_label, beam_choices)) = viewer.rt_plan.as_ref().map(|plan| {
        (
            plan.label.clone(),
            plan.beams
                .iter()
                .enumerate()
                .map(|(idx, beam)| {
                    let label = if beam.name.is_empty() {
                        format!("Beam {}", beam.number)
                    } else {
                        format!("{} ({})", beam.name, beam.number)
                    };
                    (idx, label)
                })
                .collect::<Vec<_>>(),
        )
    }) else {
        ui.label(RichText::new("No RT Plan is attached to this viewer.").small().italics().color(TEXT_SECONDARY));
        return;
    };
    if beam_choices.is_empty() {
        ui.label(RichText::new("The RT Plan does not contain any beam definitions.").small().italics().color(TEXT_SECONDARY));
        return;
    }

    let selected_beam = viewer.bev_state.active_beam.min(beam_choices.len().saturating_sub(1));
    let selected_label = beam_choices
        .get(selected_beam)
        .map(|(_, label)| label.clone())
        .unwrap_or_else(|| "Beam".to_owned());

    ui.horizontal(|ui| {
        ui.label(RichText::new("Plan").color(TEXT_SECONDARY));
        ui.label(RichText::new(&plan_label).color(TEXT_PRIMARY));
    });
    ui.add_space(4.0);
    egui::ComboBox::from_label("Beam")
        .selected_text(selected_label)
        .show_ui(ui, |ui| {
            for (idx, label) in &beam_choices {
                if ui.selectable_label(viewer.bev_state.active_beam == *idx, label).clicked() {
                    viewer.set_active_beam(*idx);
                }
            }
        });

    let Some(beam) = viewer.active_beam().cloned() else { return; };
    let cp_index = viewer
        .bev_state
        .active_control_point
        .min(beam.control_points.len().saturating_sub(1));
    let cp = beam.control_points[cp_index].clone();

    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(format!("Control point {}/{}", cp_index + 1, beam.control_points.len())).color(TEXT_PRIMARY));
        ui.label(RichText::new(format!("Gantry {:.1}°", cp.gantry_angle_deg)).color(TEXT_SECONDARY));
        ui.label(RichText::new(format!("Collimator {:.1}°", cp.collimator_angle_deg)).color(TEXT_SECONDARY));
        ui.label(RichText::new(format!("Table {:.1}°", cp.patient_support_angle_deg)).color(TEXT_SECONDARY));
        ui.label(RichText::new(format!("Zoom {:.2}x", viewer.bev_state.zoom)).color(TEXT_SECONDARY));
    });
    ui.add_space(8.0);

    let bev_side = ui.available_width().clamp(180.0, 420.0);
    viewer.ensure_bev_texture(ui.ctx(), bev_side.round() as usize);
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(bev_side), Sense::click_and_drag());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0.0, Color32::BLACK);
    painter.rect_stroke(rect, 0.0, Stroke::new(1.0, TAB_STROKE), egui::StrokeKind::Outside);

    if let Some(tex) = &viewer.bev_state.tex {
        painter.image(
            tex.id(),
            rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
    } else {
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "Rendering BEV…",
            egui::FontId::proportional(14.0),
            TEXT_SECONDARY,
        );
    }

    draw_bev_overlay(&painter, rect, &beam, &cp, viewer.bev_state.extent_mm.max(1.0));

    if response.dragged_by(egui::PointerButton::Secondary) {
        let delta = ui.input(|i| i.pointer.delta());
        viewer.adjust_bev_windowing(delta.x, delta.y);
        ui.ctx().request_repaint();
    }

    let (ctrl_scroll_delta, plain_scroll_delta) = ui.input(|i| {
        if !response.hovered() {
            return (0.0, 0.0);
        }
        i.events.iter().fold((0.0, 0.0), |(ctrl_sum, plain_sum), event| match event {
            egui::Event::MouseWheel { delta, modifiers, .. } if modifiers.ctrl => {
                (ctrl_sum + delta.y, plain_sum)
            }
            egui::Event::MouseWheel { delta, modifiers, .. } if !modifiers.ctrl => {
                (ctrl_sum, plain_sum + delta.y)
            }
            _ => (ctrl_sum, plain_sum),
        })
    });
    if ctrl_scroll_delta != 0.0 {
        viewer.zoom_bev(ctrl_scroll_delta.signum());
        ui.ctx().request_repaint();
    } else if plain_scroll_delta != 0.0 && beam.control_points.len() > 1 {
        let step = if plain_scroll_delta > 0.0 { -1 } else { 1 };
        viewer.step_bev_control_point(step);
        ui.ctx().request_repaint();
    }
}

fn draw_bev_overlay(
    painter: &egui::Painter,
    rect: Rect,
    beam: &crate::model::RtPlanBeam,
    cp: &crate::model::RtControlPoint,
    extent_mm: f32,
) {
    let to_screen = |u_mm: f32, v_mm: f32| -> Pos2 {
        let x = rect.left() + ((u_mm / extent_mm) + 1.0) * 0.5 * rect.width();
        let y = rect.top() + (1.0 - ((v_mm / extent_mm) + 1.0) * 0.5) * rect.height();
        Pos2::new(x, y)
    };

    let center = to_screen(0.0, 0.0);
    painter.line_segment(
        [Pos2::new(center.x - 6.0, center.y), Pos2::new(center.x + 6.0, center.y)],
        Stroke::new(1.0, Color32::from_rgb(255, 220, 0)),
    );
    painter.line_segment(
        [Pos2::new(center.x, center.y - 6.0), Pos2::new(center.x, center.y + 6.0)],
        Stroke::new(1.0, Color32::from_rgb(255, 220, 0)),
    );

    if let (Some(jx), Some(jy)) = (cp.jaws_x_mm, cp.jaws_y_mm) {
        let jaw_rect = Rect::from_min_max(to_screen(jx[0], jy[1]), to_screen(jx[1], jy[0]));
        painter.rect_stroke(
            jaw_rect,
            0.0,
            Stroke::new(1.5, Color32::from_rgb(255, 200, 80)),
            egui::StrokeKind::Outside,
        );
    }

    let Some(mlc) = &beam.mlc else { return; };
    let Some(positions) = &cp.mlc_leaf_positions_mm else { return; };

    let pairs = (positions.len() / 2).min(mlc.leaf_boundaries_mm.len().saturating_sub(1));
    if pairs == 0 {
        return;
    }

    let jaw_x = cp.jaws_x_mm.unwrap_or([-extent_mm, extent_mm]);
    let jaw_y = cp.jaws_y_mm.unwrap_or([-extent_mm, extent_mm]);
    let fill = Color32::from_rgba_unmultiplied(180, 140, 0, 32);
    let stroke = Stroke::new(1.0, Color32::from_rgb(180, 140, 0));

    for leaf_idx in 0..pairs {
        let bank_b = leaf_idx + pairs;
        if bank_b >= positions.len() || leaf_idx + 1 >= mlc.leaf_boundaries_mm.len() {
            break;
        }

        let boundary0 = mlc.leaf_boundaries_mm[leaf_idx];
        let boundary1 = mlc.leaf_boundaries_mm[leaf_idx + 1];
        let pos0 = positions[leaf_idx];
        let pos1 = positions[bank_b];
        let low = pos0.min(pos1);
        let high = pos0.max(pos1);

        if mlc.device_type == "MLCY" {
            let x0 = boundary0.max(jaw_x[0]);
            let x1 = boundary1.min(jaw_x[1]);
            let y0 = low.max(jaw_y[0]);
            let y1 = high.min(jaw_y[1]);
            if x0 >= x1 || y0 >= y1 {
                continue;
            }
            let open_rect = Rect::from_min_max(to_screen(x0, y1), to_screen(x1, y0));
            painter.rect_filled(open_rect, 0.0, fill);
            painter.rect_stroke(open_rect, 0.0, stroke, egui::StrokeKind::Outside);
        } else {
            let x0 = low.max(jaw_x[0]);
            let x1 = high.min(jaw_x[1]);
            let y0 = boundary0.max(jaw_y[0]);
            let y1 = boundary1.min(jaw_y[1]);
            if x0 >= x1 || y0 >= y1 {
                continue;
            }
            let open_rect = Rect::from_min_max(to_screen(x0, y1), to_screen(x1, y0));
            painter.rect_filled(open_rect, 0.0, fill);
            painter.rect_stroke(open_rect, 0.0, stroke, egui::StrokeKind::Outside);
        }
    }
}