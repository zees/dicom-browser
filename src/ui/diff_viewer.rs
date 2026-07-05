use std::path::Path;

use dicom_object::DefaultDicomObject;
use egui::{Color32, RichText};
use egui_extras::{Column, TableBuilder};

use crate::dicomhelper::dicom_file::DicomFileState;
use crate::dicomhelper::diff::{DiffRow, FieldStatus, merge_nodes};

const VALUE_PREVIEW_MAX_CHARS: usize = 50;

pub struct DicomDiffViewer {
    left_path: String,
    right_path: String,
    rows: Vec<DiffRow>,
}

impl DicomDiffViewer {
    pub fn from_files(left: impl AsRef<Path>, right: impl AsRef<Path>) -> Result<Self, String> {
        let left_state = DicomFileState::load(left.as_ref())?;
        let right_state = DicomFileState::load(right.as_ref())?;

        let rows = merge_nodes(&left_state.tree, &right_state.tree);

        Ok(Self {
            left_path: left_state.path.to_string_lossy().into_owned(),
            right_path: right_state.path.to_string_lossy().into_owned(),
            rows,
        })
    }

    pub fn from_objects(
        left_label: String,
        left: DefaultDicomObject,
        right_label: String,
        right: DefaultDicomObject,
    ) -> Result<Self, String> {
        let left_state = DicomFileState::from_object(std::path::PathBuf::new(), left);
        let right_state = DicomFileState::from_object(std::path::PathBuf::new(), right);
        let rows = merge_nodes(&left_state.tree, &right_state.tree);
        Ok(Self {
            left_path: left_label,
            right_path: right_label,
            rows,
        })
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("DICOM Diff Viewer");
            ui.label(
                RichText::new("Differences")
                    .color(Color32::from_rgb(190, 70, 70))
                    .small(),
            );
            ui.label(
                RichText::new("Expected differences")
                    .color(Color32::from_rgb(80, 160, 80))
                    .small(),
            );
            ui.label(
                RichText::new("Missing")
                    .color(Color32::from_gray(160))
                    .small(),
            );
        });
        ui.label(
            RichText::new(format!("A: {}", self.left_path))
                .small()
                .monospace(),
        );
        ui.label(
            RichText::new(format!("B: {}", self.right_path))
                .small()
                .monospace(),
        );
        ui.separator();

        TableBuilder::new(ui)
            .id_salt("dicom_diff_table")
            .striped(true)
            .resizable(true)
            .column(Column::initial(110.0).at_least(95.0))
            .column(Column::initial(150.0).at_least(120.0))
            .column(Column::initial(52.0).at_least(40.0))
            .column(Column::initial(4.0).at_least(4.0).at_most(4.0))
            .column(Column::initial(42.0).at_least(36.0))
            .column(Column::remainder().at_least(160.0))
            .column(Column::initial(4.0).at_least(4.0).at_most(4.0))
            .column(Column::initial(42.0).at_least(36.0))
            .column(Column::remainder().at_least(160.0))
            .header(22.0, |mut header| {
                header.col(|ui| {
                    ui.strong("Tag");
                });
                header.col(|ui| {
                    ui.strong("Name");
                });
                header.col(|ui| {
                    ui.strong("VR");
                });
                header.col(|ui| {
                    separator_cell(ui);
                });
                header.col(|ui| {
                    ui.strong("VM A");
                });
                header.col(|ui| {
                    ui.strong("Value A");
                });
                header.col(|ui| {
                    separator_cell(ui);
                });
                header.col(|ui| {
                    ui.strong("VM B");
                });
                header.col(|ui| {
                    ui.strong("Value B");
                });
            })
            .body(|mut body| {
                for row in &mut self.rows {
                    show_row(&mut body, row, 0);
                }
            });
    }
}

fn show_row(body: &mut egui_extras::TableBody<'_>, row: &mut DiffRow, depth: usize) {
    body.row(20.0, |mut table_row| {
        let shared = row.left.as_ref().or(row.right.as_ref());
        let has_children = !row.children.is_empty();

        table_row.col(|ui| {
            ui.horizontal(|ui| {
                ui.add_space(depth as f32 * 12.0);
                if has_children {
                    let symbol = if row.expanded { "▾" } else { "▸" };
                    if ui.small_button(symbol).clicked() {
                        row.expanded = !row.expanded;
                    }
                } else {
                    ui.add_space(16.0);
                }
                let text = format!("({:04X},{:04X})", row.tag.group(), row.tag.element());
                ui.label(RichText::new(text).monospace().small());
            });
        });
        table_row.col(|ui| {
            cell_label(
                ui,
                shared.map(|v| v.name.as_str()),
                shared_status(row.name_status),
                false,
                None,
            );
        });
        table_row.col(|ui| {
            cell_label(
                ui,
                shared.map(|v| v.vr.as_str()),
                shared_status(row.vr_status),
                true,
                None,
            );
        });
        table_row.col(|ui| {
            separator_cell(ui);
        });
        table_row.col(|ui| {
            cell_label(
                ui,
                row.left.as_ref().map(|v| v.vm.as_str()),
                per_side_status(row.vm_status, row.left.is_some()),
                true,
                None,
            );
        });
        table_row.col(|ui| {
            cell_label(
                ui,
                row.left.as_ref().map(|v| v.value.as_str()),
                per_side_status(row.value_status, row.left.is_some()),
                true,
                Some(VALUE_PREVIEW_MAX_CHARS),
            );
        });
        table_row.col(|ui| {
            separator_cell(ui);
        });
        table_row.col(|ui| {
            cell_label(
                ui,
                row.right.as_ref().map(|v| v.vm.as_str()),
                per_side_status(row.vm_status, row.right.is_some()),
                true,
                None,
            );
        });
        table_row.col(|ui| {
            cell_label(
                ui,
                row.right.as_ref().map(|v| v.value.as_str()),
                per_side_status(row.value_status, row.right.is_some()),
                true,
                Some(VALUE_PREVIEW_MAX_CHARS),
            );
        });
    });

    if row.expanded {
        for child in &mut row.children {
            show_row(body, child, depth + 1);
        }
    }
}

fn cell_label(
    ui: &mut egui::Ui,
    value: Option<&str>,
    status: FieldStatus,
    monospace: bool,
    max_chars: Option<usize>,
) {
    let full_text = value.unwrap_or("-");
    let (text, truncated) = if let Some(limit) = max_chars {
        truncate_preview(full_text, limit)
    } else {
        (full_text.to_owned(), false)
    };
    let dark_mode = ui.visuals().dark_mode;
    let (text_color, bg_color) = match status {
        FieldStatus::Same => (ui.visuals().text_color(), Color32::TRANSPARENT),
        FieldStatus::Different => {
            if dark_mode {
                (
                    Color32::from_rgb(245, 150, 150),
                    Color32::from_rgb(78, 36, 36),
                )
            } else {
                (
                    Color32::from_rgb(145, 36, 36),
                    Color32::from_rgb(255, 228, 228),
                )
            }
        }
        FieldStatus::ExpectedDifferent => {
            if dark_mode {
                (
                    Color32::from_rgb(150, 235, 150),
                    Color32::from_rgb(34, 74, 34),
                )
            } else {
                (
                    Color32::from_rgb(24, 120, 24),
                    Color32::from_rgb(228, 248, 228),
                )
            }
        }
        FieldStatus::Missing => {
            if dark_mode {
                (Color32::from_gray(190), Color32::from_gray(58))
            } else {
                (Color32::from_gray(110), Color32::from_gray(232))
            }
        }
    };

    let mut rich = RichText::new(&text)
        .small()
        .color(text_color)
        .background_color(bg_color);
    if monospace {
        rich = rich.monospace();
    }
    let resp = ui.label(rich);
    if truncated {
        resp.on_hover_text(full_text);
    }
}

fn truncate_preview(value: &str, max_chars: usize) -> (String, bool) {
    let mut iter = value.chars();
    let preview: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        (format!("{preview}..."), true)
    } else {
        (preview, false)
    }
}

fn per_side_status(shared: FieldStatus, present: bool) -> FieldStatus {
    if !present {
        FieldStatus::Missing
    } else if shared == FieldStatus::Missing {
        FieldStatus::Same
    } else {
        shared
    }
}

fn shared_status(status: FieldStatus) -> FieldStatus {
    if status == FieldStatus::Missing {
        FieldStatus::Same
    } else {
        status
    }
}

fn separator_cell(ui: &mut egui::Ui) {
    let color = if ui.visuals().dark_mode {
        Color32::from_gray(78)
    } else {
        Color32::from_gray(185)
    };
    let rect = ui.max_rect();
    ui.painter().rect_filled(rect, 0.0, color);
}
