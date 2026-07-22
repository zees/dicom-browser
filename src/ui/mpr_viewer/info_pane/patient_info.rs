use egui::{Color32, RichText, Ui};

use super::super::geometry::{patient_to_voxel_unclamped, voxel_to_patient};
use super::super::types::PaneDirtyFlags;
use super::super::{MprViewer, format_dicom_date, format_patient_name};
use super::{TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY};

pub(super) fn show_loaded_instances(viewer: &mut MprViewer, ui: &mut Ui) {
    // Snapshot to avoid borrow conflicts when setting pending_open_instance.
    let instances: Vec<(String, String, String, String, String, String)> = viewer
        .loaded_instances
        .iter()
        .map(|r| {
            (
                r.label.clone(),
                r.modality.clone(),
                r.study_uid.clone(),
                r.series_uid.clone(),
                r.sop_uid.clone(),
                r.sop_class_uid.clone(),
            )
        })
        .collect();

    let mut open_idx: Option<usize> = None;
    for (i, (label, _modality, _study, _series, sop_uid, _cls)) in instances.iter().enumerate() {
        let tail = &sop_uid[sop_uid.len().saturating_sub(8)..];
        ui.horizontal(|ui| {
            ui.label(RichText::new(label).small().color(TEXT_PRIMARY));
            ui.label(
                RichText::new(format!("…{tail}"))
                    .small()
                    .monospace()
                    .color(TEXT_MUTED),
            );
            if ui.small_button("View").clicked() {
                open_idx = Some(i);
            }
        });
    }

    if let Some(i) = open_idx {
        let (label, modality, study_uid, series_uid, sop_uid, sop_class_uid) = instances[i].clone();
        viewer.pending_open_instance = Some(super::super::types::LoadedInstanceRef {
            label,
            modality,
            study_uid,
            series_uid,
            sop_uid,
            sop_class_uid,
        });
    }
}

/// Format the first four characters of a raw DICOM TM string as `HH:MM`.
/// Returns an empty string when the value is too short or non-numeric.
pub(super) fn format_dicom_time_hhmm(raw: &str) -> String {
    let s = raw.trim();
    if s.len() >= 4 && s[..4].chars().all(|c| c.is_ascii_digit()) {
        format!("{}:{}", &s[0..2], &s[2..4])
    } else {
        String::new()
    }
}

pub(super) fn show_patient_summary(viewer: &MprViewer, ui: &mut Ui) {
    let dim = TEXT_MUTED;
    let p = &viewer.patient;
    let has_patient_info =
        !p.name.is_empty() || !p.id.is_empty() || !p.birth_date.is_empty() || !p.sex.is_empty();

    if !has_patient_info && viewer.rt_bundle_info.is_none() {
        ui.label(
            RichText::new("No patient metadata loaded.")
                .small()
                .italics()
                .color(TEXT_SECONDARY),
        );
        return;
    }

    egui::Grid::new("mpr_patient_grid")
        .num_columns(2)
        .spacing([6.0, 3.0])
        .show(ui, |ui| {
            if !p.name.is_empty() {
                ui.label(RichText::new("Name").color(dim).small());
                ui.label(
                    RichText::new(format_patient_name(&p.name))
                        .small()
                        .color(TEXT_PRIMARY),
                );
                ui.end_row();
            }
            if !p.id.is_empty() {
                ui.label(RichText::new("ID").color(dim).small());
                ui.label(RichText::new(&p.id).small().color(TEXT_PRIMARY));
                ui.end_row();
            }
            if !p.birth_date.is_empty() {
                ui.label(RichText::new("DOB").color(dim).small());
                ui.label(
                    RichText::new(format_dicom_date(&p.birth_date))
                        .small()
                        .color(TEXT_PRIMARY),
                );
                ui.end_row();
            }
            if !p.sex.is_empty() {
                ui.label(RichText::new("Sex").color(dim).small());
                ui.label(RichText::new(&p.sex).small().color(TEXT_PRIMARY));
                ui.end_row();
            }

            if let Some(info) = &viewer.rt_bundle_info {
                if !info.label.is_empty() {
                    ui.label(RichText::new("Plan").color(dim).small());
                    ui.label(RichText::new(&info.label).small().color(TEXT_PRIMARY));
                    ui.end_row();
                }
                let date_str = format_dicom_date(&info.date);
                let time_str = format_dicom_time_hhmm(&info.time);
                let datetime = match (date_str.is_empty(), time_str.is_empty()) {
                    (false, false) => format!("{date_str} {time_str}"),
                    (false, true) => date_str,
                    (true, false) => time_str,
                    (true, true) => String::new(),
                };
                if !datetime.is_empty() {
                    ui.label(RichText::new("Date").color(dim).small());
                    ui.label(RichText::new(datetime).small().color(TEXT_PRIMARY));
                    ui.end_row();
                }
            } else if let Some(desc) = &viewer.series_description {
                ui.label(RichText::new("Series").color(dim).small());
                ui.label(RichText::new(desc).small().color(TEXT_PRIMARY));
                ui.end_row();
                let date_str = format_dicom_date(&viewer.series_date);
                let time_str = format_dicom_time_hhmm(&viewer.series_time);
                let datetime = match (date_str.is_empty(), time_str.is_empty()) {
                    (false, false) => format!("{date_str} {time_str}"),
                    (false, true) => date_str,
                    (true, false) => time_str,
                    (true, true) => String::new(),
                };
                if !datetime.is_empty() {
                    ui.label(RichText::new("Date").color(dim).small());
                    ui.label(RichText::new(datetime).small().color(TEXT_PRIMARY));
                    ui.end_row();
                }
            }

            // Which RT Dose(s) are on screen — always visible when the bundle
            // offers a choice, badged when a sum is displayed.
            if let Some(sel) = &viewer.rt_dose_selection {
                ui.label(RichText::new("Dose").color(dim).small());
                let n_shown = sel.shown.iter().filter(|&&s| s).count();
                let color = if n_shown > 1 {
                    egui::Color32::from_rgb(230, 160, 30)
                } else {
                    TEXT_PRIMARY
                };
                let resp = ui.label(RichText::new(sel.shown_summary()).small().color(color));
                if n_shown > 1 {
                    resp.on_hover_text(sel.shown_labels().join("\n"));
                }
                ui.end_row();
            }
        });
}

pub(super) fn show_cursor_coordinates(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    vol_dims: Option<(usize, usize, usize)>,
    spacing: (f32, f32, f32),
    dirty: &mut PaneDirtyFlags,
) {
    let Some((nz, ny, nx)) = vol_dims else {
        ui.label(
            RichText::new("No volume loaded.")
                .small()
                .italics()
                .color(TEXT_SECONDARY),
        );
        return;
    };

    let (dz, dy, dx) = spacing;
    let iop = viewer.iop_or_identity();
    let origin = viewer.volume.as_ref().map(|v| v.origin).unwrap_or([0.0; 3]);
    let lps = voxel_to_patient(
        iop,
        origin,
        spacing,
        viewer.cursor.x,
        viewer.cursor.y,
        viewer.cursor.z,
    );
    let mut x_mm = lps[0];
    let mut y_mm = lps[1];
    let mut z_mm = lps[2];

    let step = dx.min(dy).min(dz).max(0.1);
    ui.scope(|ui| {
        ui.style_mut().visuals.override_text_color = Some(Color32::BLACK);
        ui.horizontal(|ui| {
            ui.label(RichText::new("X").color(TEXT_SECONDARY).small());
            if ui
                .add(egui::DragValue::new(&mut x_mm).speed(step))
                .changed()
                && let Some((vx, vy, vz)) =
                    patient_to_voxel_unclamped(iop, origin, spacing, [x_mm, y_mm, z_mm])
            {
                viewer.cursor.x = vx.clamp(0.0, nx.saturating_sub(1) as f32);
                viewer.cursor.y = vy.clamp(0.0, ny.saturating_sub(1) as f32);
                viewer.cursor.z = vz.clamp(0.0, nz.saturating_sub(1) as f32);
                dirty.mark_all();
            }
            ui.label(RichText::new("Y").color(TEXT_SECONDARY).small());
            if ui
                .add(egui::DragValue::new(&mut y_mm).speed(step))
                .changed()
                && let Some((vx, vy, vz)) =
                    patient_to_voxel_unclamped(iop, origin, spacing, [x_mm, y_mm, z_mm])
            {
                viewer.cursor.x = vx.clamp(0.0, nx.saturating_sub(1) as f32);
                viewer.cursor.y = vy.clamp(0.0, ny.saturating_sub(1) as f32);
                viewer.cursor.z = vz.clamp(0.0, nz.saturating_sub(1) as f32);
                dirty.mark_all();
            }
            ui.label(RichText::new("Z").color(TEXT_SECONDARY).small());
            if ui
                .add(egui::DragValue::new(&mut z_mm).speed(step))
                .changed()
                && let Some((vx, vy, vz)) =
                    patient_to_voxel_unclamped(iop, origin, spacing, [x_mm, y_mm, z_mm])
            {
                viewer.cursor.x = vx.clamp(0.0, nx.saturating_sub(1) as f32);
                viewer.cursor.y = vy.clamp(0.0, ny.saturating_sub(1) as f32);
                viewer.cursor.z = vz.clamp(0.0, nz.saturating_sub(1) as f32);
                dirty.mark_all();
            }
        });
    });
}
