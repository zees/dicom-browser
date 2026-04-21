use egui::{Color32, RichText, Sense, Ui, Vec2};

use super::{format_dicom_date, format_patient_name, MprViewer};
use super::types::{InfoPaneKind, PaneDirtyFlags};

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
        kind: InfoPaneKind::Bev,
        label: "BEV",
        is_visible: |_viewer| true,
        render: render_bev_dummy,
    },
];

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
    if viewer.markers.is_empty() {
        ui.label(RichText::new("No markers placed.").small().italics().color(TEXT_SECONDARY));
        return;
    }

    let show_dose_col = viewer.markers.iter().any(|marker| marker.dose_gy.is_some());
    let ncols = if show_dose_col { 6 } else { 5 };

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
            ui.label(RichText::new("").small());
            ui.end_row();
        });

    let marker_data: Vec<(f32, f32, f32, f32, Option<f32>)> = viewer
        .markers
        .iter()
        .map(|marker| (marker.x_mm, marker.y_mm, marker.z_mm, marker.hu, marker.dose_gy))
        .collect();

    let mut to_delete: Option<usize> = None;
    let mut to_jump: Option<usize> = None;
    egui::Grid::new("marker_rows")
        .num_columns(ncols)
        .spacing([4.0, 2.0])
        .striped(true)
        .show(ui, |ui| {
            for (i, (x, y, z, hu, dose)) in marker_data.iter().enumerate() {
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
                if ui.small_button("×").clicked() {
                    to_delete = Some(i);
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
            let (x, y, z, _, _) = marker_data[i];
            if dx > 0.0 && dy > 0.0 && dz > 0.0 {
                viewer.cursor.x = (x / dx).clamp(0.0, nx.saturating_sub(1) as f32);
                viewer.cursor.y = (y / dy).clamp(0.0, ny.saturating_sub(1) as f32);
                viewer.cursor.z = (z / dz).clamp(0.0, nz.saturating_sub(1) as f32);
                dirty.mark_all();
            }
        }
    }
}

fn render_bev_dummy(
    _viewer: &mut MprViewer,
    ui: &mut Ui,
    _vol_dims: Option<(usize, usize, usize)>,
    _spacing: (f32, f32, f32),
    _dirty: &mut PaneDirtyFlags,
) {
    let mut animate_control_points = false;

    ui.add_space(8.0);
    ui.label(RichText::new("BEV placeholder").strong());
    ui.label(
        RichText::new("This panel is reserved for the future beams-eye view. The current refactor only establishes the layout and plugin/tab structure.")
            .small()
            .color(TEXT_SECONDARY),
    );
    ui.add_space(12.0);
    ui.add_enabled_ui(false, |ui| {
        egui::ComboBox::from_label("Beam")
            .selected_text("Not available yet")
            .show_ui(ui, |_ui| {});
        ui.checkbox(&mut animate_control_points, "Animate control points");
    });
}