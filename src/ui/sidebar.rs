use egui::{Color32, RichText, Ui};
use egui_extras::{Column, TableBuilder};

use crate::backend::{DicomAttribute, Patient};
use crate::ui::tree_view::{SelectionLevel, TreeSelection};

const TAG_MAX_CHARS: usize = 28;
const NAME_MAX_CHARS: usize = 48;
const VALUE_MAX_CHARS: usize = 80;

fn truncate_with_ellipsis(text: &str, max_chars: usize) -> (String, bool) {
    let mut it = text.chars();
    let preview: String = it.by_ref().take(max_chars).collect();
    if it.next().is_some() {
        (format!("{preview}..."), true)
    } else {
        (preview, false)
    }
}

pub fn show_sidebar(ui: &mut Ui, patients: &[Patient], selection: &TreeSelection) {
    let level = selection.level();

    if level == SelectionLevel::None {
        ui.centered_and_justified(|ui| {
            ui.label(
                RichText::new("Nothing selected")
                    .italics()
                    .color(Color32::GRAY),
            );
        });
        return;
    }

    let pi = selection.patient_idx.unwrap();
    let patient = &patients[pi];

    // Build sections to display (accumulated top-down)
    let mut sections: Vec<(&str, &Vec<DicomAttribute>)> = vec![
        ("Patient Level", &patient.attributes),
    ];
    if let Some(si) = selection.study_idx {
        let study = &patient.studies[si];
        sections.push(("Study Level", &study.attributes));
        if let Some(ri) = selection.series_idx {
            let series = &study.series[ri];
            sections.push(("Series Level", &series.attributes));
            if let Some(ii) = selection.instance_idx {
                sections.push(("Instance Level", &series.instances[ii].attributes));
            }
        }
    }

    // Header row
    let level_str = match level {
        SelectionLevel::Patient  => "Patient",
        SelectionLevel::Study    => "Study",
        SelectionLevel::Series   => "Series",
        SelectionLevel::Instance => "Instance",
        SelectionLevel::None     => "",
    };
    ui.horizontal(|ui| {
        ui.heading("DICOM Query Attributes");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                RichText::new(format!("▸ {}", level_str))
                    .small()
                    .color(Color32::from_rgb(0x18, 0x5f, 0xa5)),
            );
        });
    });
    ui.separator();

    // One ScrollArea wrapping all sections
    egui::ScrollArea::vertical()
        .id_salt("sidebar_scroll")
        .show(ui, |ui| {
            for (section_title, attrs) in &sections {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(*section_title)
                        .strong()
                        .color(Color32::from_rgb(0x18, 0x5f, 0xa5)),
                );
                ui.separator();

                // TableBuilder with scroll disabled so the outer ScrollArea drives scrolling
                TableBuilder::new(ui)
                    .id_salt(format!("tbl_{}", section_title))
                    .striped(true)
                    .resizable(true)
                    .vscroll(false)  // outer ScrollArea handles scrolling
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                    .column(Column::initial(110.0).at_least(80.0))   // Tag
                    .column(Column::initial(180.0).at_least(120.0))  // Name
                    .column(Column::remainder().at_least(80.0))      // Value
                    .header(22.0, |mut h: egui_extras::TableRow<'_, '_>| {
                        h.col(|ui| { ui.strong("Tag"); });
                        h.col(|ui| { ui.strong("Name"); });
                        h.col(|ui| { ui.strong("Value"); });
                    })
                    .body(|mut body: egui_extras::TableBody<'_>| {
                        for attr in *attrs {
                            body.row(20.0, |mut row: egui_extras::TableRow<'_, '_>| {
                                row.col(|ui| {
                                    let (tag_display, tag_truncated) =
                                        truncate_with_ellipsis(&attr.tag, TAG_MAX_CHARS);
                                    let resp = ui.label(
                                        RichText::new(&tag_display)
                                            .monospace()
                                            .small()
                                            .color(Color32::from_rgb(0x88, 0x78, 0x00)),
                                    );
                                    if tag_truncated {
                                        resp.on_hover_text(&attr.tag);
                                    }
                                });
                                row.col(|ui| {
                                    let (name_display, name_truncated) =
                                        truncate_with_ellipsis(&attr.name, NAME_MAX_CHARS);
                                    let resp = ui.label(&name_display);
                                    if name_truncated {
                                        resp.on_hover_text(&attr.name);
                                    }
                                });
                                row.col(|ui| {
                                    let (value_display, value_truncated) =
                                        truncate_with_ellipsis(&attr.value, VALUE_MAX_CHARS);
                                    let resp = ui.label(
                                        RichText::new(&value_display).monospace().small(),
                                    );
                                    if value_truncated {
                                        resp.on_hover_text(&attr.value);
                                    }
                                });
                            });
                        }
                    });

                ui.add_space(8.0);
            }
        });
}
