use egui::{Color32, RichText, Ui};

use super::super::types::PaneDirtyFlags;
use super::super::{MprViewer, format_dicom_date};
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
    for (i, (label, ..)) in instances.iter().enumerate() {
        // Right-to-left so the View button keeps its room in the narrow sidebar
        // and the variable-length label truncates into whatever is left instead
        // of running past the pane edge. A truncated label already shows its
        // full text on hover, so no extra hover text here (it would stack a
        // second, identical tooltip).
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("View").clicked() {
                    open_idx = Some(i);
                }
                // Nested left-to-right over the remaining width so the label
                // sits flush left rather than hugging the button.
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(
                        egui::Label::new(RichText::new(label).small().color(TEXT_PRIMARY))
                            .truncate(),
                    );
                });
            });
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

/// Value cell of the patient grid, with the full text on hover.
///
/// Truncates rather than extends: `egui::Grid` leaves the wrap mode at
/// `Extend` unless a max column width is set, so a long series description or
/// plan label does not merely spill past the sidebar — egui grows the region to
/// include it, which inflates `Ui::available_width()` for *every* section below
/// (Base Image, View Panes, …) and pushes those out of the pane as well.
fn value_cell(ui: &mut Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).small().color(TEXT_PRIMARY)).truncate())
        .on_hover_text(text);
}

/// The `image / plan` patient-position line, plus the hover text that spells
/// out where each half came from.
///
/// Two sources, shown side by side rather than merged, because they are two
/// different statements and the geometry only uses one of them: the plan's
/// patient setup is what the beam angles were authored against, and the image
/// series' (0018,5100) is the fallback the viewer resolves to when the plan is
/// silent. Seeing them disagree is the point — that is a plan being viewed on a
/// series it was not planned on.
fn patient_position_row(viewer: &MprViewer) -> Option<(String, bool, String)> {
    let image = viewer.image_patient_position;
    let plan_positions = viewer
        .rt_plan
        .as_ref()
        .map(|plan| plan.patient_positions())
        .unwrap_or_default();
    if image.is_none() && plan_positions.is_empty() {
        return None;
    }

    let image_txt = image.map_or("—".to_owned(), |p| p.as_str().to_owned());
    // A plan may name more than one — Patient Position sits on the patient
    // setup and each beam references its own, so a machine that writes one
    // setup per beam can disagree with itself. Rare, but real, and silently
    // showing the first would be a lie about the rest.
    let plan_txt = match plan_positions.as_slice() {
        [] => "—".to_owned(),
        [single] => single.as_str().to_owned(),
        many => many
            .iter()
            .map(|p| p.as_str())
            .collect::<Vec<_>>()
            .join(", "),
    };
    let mixed = plan_positions.len() > 1;

    let mut hover = String::from("Patient Position (0018,5100)\n");
    hover.push_str(&format!("Image series: {image_txt}\n"));
    hover.push_str(&format!("RT Plan: {plan_txt}"));
    if mixed {
        hover.push_str(
            "\n\nThe plan's beams reference patient setups that disagree. \
             Each beam is drawn in its own.",
        );
    } else if plan_positions.is_empty() {
        hover.push_str("\n\nThe plan states no patient setup; beam geometry uses the image's.");
    }
    Some((format!("{image_txt} / {plan_txt}"), mixed, hover))
}

pub(super) fn show_patient_summary(viewer: &MprViewer, ui: &mut Ui) {
    let dim = TEXT_MUTED;
    let position_row = patient_position_row(viewer);
    // Status line for a non-uniform slice axis (plan-76): every image is at
    // its own position, and reformats show bands of the slices' thickness.
    let slices_row = viewer.volume.as_ref().and_then(|v| {
        let summary = v.geometry.non_uniform_summary()?;
        Some((summary, v.spacing_notice.clone().unwrap_or_default()))
    });

    if position_row.is_none() && viewer.rt_bundle_info.is_none() && slices_row.is_none() {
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
            if let Some((text, mixed, hover)) = &position_row {
                ui.label(RichText::new("Orientation").color(dim).small());
                let color = if *mixed {
                    egui::Color32::from_rgb(230, 160, 30)
                } else {
                    TEXT_PRIMARY
                };
                ui.add(egui::Label::new(RichText::new(text).small().color(color)).truncate())
                    .on_hover_text(hover);
                ui.end_row();
            }

            if let Some((summary, notice)) = &slices_row {
                ui.label(RichText::new("Slices").color(dim).small());
                let label = ui.add(
                    egui::Label::new(
                        RichText::new(summary)
                            .small()
                            .color(egui::Color32::from_rgb(230, 160, 30)),
                    )
                    .truncate(),
                );
                if !notice.is_empty() {
                    label.on_hover_text(notice);
                }
                ui.end_row();
            }

            if let Some(info) = &viewer.rt_bundle_info {
                if !info.label.is_empty() {
                    ui.label(RichText::new("Label").color(dim).small());
                    value_cell(ui, &info.label);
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
                value_cell(ui, desc);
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
                let resp = ui.add(
                    egui::Label::new(RichText::new(sel.shown_summary()).small().color(color))
                        .truncate(),
                );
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
    geom: &crate::model::VolumeGeometry,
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

    let iop = viewer.iop_or_identity();
    let origin = viewer.volume.as_ref().map(|v| v.origin).unwrap_or([0.0; 3]);
    let c = viewer.cursor;
    let lps = geom.voxel_to_patient(iop, origin, [c.x, c.y, c.z]);
    let mut x_mm = lps[0];
    let mut y_mm = lps[1];
    let mut z_mm = lps[2];

    // A drag step, not a position: the finest step on any axis.
    let step = geom
        .col_mm()
        .min(geom.row_mm())
        .min(geom.finest_step_mm())
        .max(0.1);

    let mut apply = |viewer: &mut MprViewer, x_mm: f32, y_mm: f32, z_mm: f32| {
        if let Some([vx, vy, vz]) = geom.patient_to_voxel(iop, origin, [x_mm, y_mm, z_mm]) {
            viewer.cursor.x = vx.clamp(0.0, nx.saturating_sub(1) as f32);
            viewer.cursor.y = vy.clamp(0.0, ny.saturating_sub(1) as f32);
            viewer.cursor.z = vz.clamp(0.0, nz.saturating_sub(1) as f32);
            dirty.mark_all();
        }
    };

    // Fitting three label+DragValue pairs on one line at the sidebar's minimum
    // width (144 px of content) needs every lever, because a `DragValue` grows
    // to fit its own text and ignores any width handed to it by `add_sized`:
    //   - `interact_size.x` sets its *minimum* (40 px by default → 120 px for
    //     three boxes alone). It also feeds `desired_width` of the click-to-edit
    //     `TextEdit`, so it must stay comfortably positive — 24 px keeps the
    //     edit box usable, and it still grows as you type.
    //   - the small text style matches the X/Y/Z labels and buys ~23 px.
    //   - one decimal is plenty for a crosshair readout, and is dropped
    //     entirely once a coordinate needs four integer digits (long whole-body
    //     scans), which is the only case that would otherwise still not fit.
    // `horizontal_wrapped` stays as the backstop: if some font or DPI defeats
    // the budget anyway, wrapping is far better than spilling out of the pane
    // and inflating `available_width()` for every section below.
    const XYZ_INTERACT_W: f32 = 24.0;
    const XYZ_SPACING: f32 = 3.0;
    let widest = x_mm.abs().max(y_mm.abs()).max(z_mm.abs());
    let decimals = if widest >= 1000.0 { 0 } else { 1 };

    ui.scope(|ui| {
        ui.style_mut().visuals.override_text_color = Some(Color32::WHITE);
        ui.style_mut().drag_value_text_style = egui::TextStyle::Small;
        ui.spacing_mut().interact_size.x = XYZ_INTERACT_W;
        ui.spacing_mut().item_spacing.x = XYZ_SPACING;
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("X").color(TEXT_SECONDARY).small());
            if ui
                .add(
                    egui::DragValue::new(&mut x_mm)
                        .speed(step)
                        .max_decimals(decimals),
                )
                .changed()
            {
                apply(viewer, x_mm, y_mm, z_mm);
            }
            ui.label(RichText::new("Y").color(TEXT_SECONDARY).small());
            if ui
                .add(
                    egui::DragValue::new(&mut y_mm)
                        .speed(step)
                        .max_decimals(decimals),
                )
                .changed()
            {
                apply(viewer, x_mm, y_mm, z_mm);
            }
            ui.label(RichText::new("Z").color(TEXT_SECONDARY).small());
            if ui
                .add(
                    egui::DragValue::new(&mut z_mm)
                        .speed(step)
                        .max_decimals(decimals),
                )
                .changed()
            {
                apply(viewer, x_mm, y_mm, z_mm);
            }
        });
    });
}
