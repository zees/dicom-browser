use std::collections::BTreeMap;
use std::path::Path;

use dicom_core::Tag;
use egui::{Color32, RichText};
use egui_extras::{Column, TableBuilder};

use crate::dicom_file::{AttrNode, DicomFileState, NodeValue};

const VALUE_PREVIEW_MAX_CHARS: usize = 50;

#[derive(Clone)]
struct AttrValue {
    name: String,
    vr: String,
    vm: String,
    value: String,
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum FieldStatus {
    Same,
    Different,
    ExpectedDifferent,
    Missing,
}

struct DiffRow {
    tag: Tag,
    left: Option<AttrValue>,
    right: Option<AttrValue>,
    name_status: FieldStatus,
    vr_status: FieldStatus,
    vm_status: FieldStatus,
    value_status: FieldStatus,
}

pub struct DicomDiffViewer {
    left_path: String,
    right_path: String,
    rows: Vec<DiffRow>,
}

impl DicomDiffViewer {
    pub fn from_files(left: impl AsRef<Path>, right: impl AsRef<Path>) -> Result<Self, String> {
        let left_state = DicomFileState::load(left.as_ref())?;
        let right_state = DicomFileState::load(right.as_ref())?;

        let left_map = flatten_root_attributes(&left_state.tree);
        let right_map = flatten_root_attributes(&right_state.tree);

        let mut tags: Vec<Tag> = left_map
            .keys()
            .chain(right_map.keys())
            .copied()
            .collect();
        tags.sort();
        tags.dedup();

        let mut rows = Vec::with_capacity(tags.len());
        for tag in tags {
            let left = left_map.get(&tag).cloned();
            let right = right_map.get(&tag).cloned();
            let expected = is_expected_difference(tag);

            let (name_status, vr_status, vm_status, value_status) =
                match (left.as_ref(), right.as_ref()) {
                    (Some(l), Some(r)) => {
                        let diff_kind = if expected {
                            FieldStatus::ExpectedDifferent
                        } else {
                            FieldStatus::Different
                        };
                        (
                            if l.name == r.name { FieldStatus::Same } else { diff_kind },
                            if l.vr == r.vr { FieldStatus::Same } else { diff_kind },
                            if l.vm == r.vm { FieldStatus::Same } else { diff_kind },
                            if l.value == r.value { FieldStatus::Same } else { diff_kind },
                        )
                    }
                    _ => (
                        FieldStatus::Missing,
                        FieldStatus::Missing,
                        FieldStatus::Missing,
                        FieldStatus::Missing,
                    ),
                };

            rows.push(DiffRow {
                tag,
                left,
                right,
                name_status,
                vr_status,
                vm_status,
                value_status,
            });
        }

        Ok(Self {
            left_path: left_state.path.to_string_lossy().into_owned(),
            right_path: right_state.path.to_string_lossy().into_owned(),
            rows,
        })
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("DICOM Diff Viewer");
            ui.label(RichText::new("Differences").color(Color32::from_rgb(190, 70, 70)).small());
            ui.label(RichText::new("Expected differences").color(Color32::from_rgb(80, 160, 80)).small());
            ui.label(RichText::new("Missing").color(Color32::from_gray(160)).small());
        });
        ui.label(RichText::new(format!("A: {}", self.left_path)).small().monospace());
        ui.label(RichText::new(format!("B: {}", self.right_path)).small().monospace());
        ui.separator();

        TableBuilder::new(ui)
            .id_salt("dicom_diff_table")
            .striped(true)
            .resizable(true)
            .column(Column::initial(110.0).at_least(95.0))
            .column(Column::initial(150.0).at_least(120.0))
            .column(Column::initial(52.0).at_least(40.0))
            .column(Column::initial(42.0).at_least(36.0))
            .column(Column::remainder().at_least(160.0))
            .column(Column::initial(150.0).at_least(120.0))
            .column(Column::initial(52.0).at_least(40.0))
            .column(Column::initial(42.0).at_least(36.0))
            .column(Column::remainder().at_least(160.0))
            .header(22.0, |mut header| {
                header.col(|ui| {
                    ui.strong("Tag");
                });
                header.col(|ui| {
                    ui.strong("Name A");
                });
                header.col(|ui| {
                    ui.strong("VR A");
                });
                header.col(|ui| {
                    ui.strong("VM A");
                });
                header.col(|ui| {
                    ui.strong("Value A");
                });
                header.col(|ui| {
                    ui.strong("Name B");
                });
                header.col(|ui| {
                    ui.strong("VR B");
                });
                header.col(|ui| {
                    ui.strong("VM B");
                });
                header.col(|ui| {
                    ui.strong("Value B");
                });
            })
            .body(|mut body| {
                for row in &self.rows {
                    body.row(20.0, |mut table_row| {
                        table_row.col(|ui| {
                            let text = format!("({:04X},{:04X})", row.tag.group(), row.tag.element());
                            ui.label(RichText::new(text).monospace().small());
                        });
                        table_row.col(|ui| {
                            cell_label(
                                ui,
                                row.left.as_ref().map(|v| v.name.as_str()),
                                per_side_status(row.name_status, row.left.is_some()),
                                false,
                                None,
                            );
                        });
                        table_row.col(|ui| {
                            cell_label(
                                ui,
                                row.left.as_ref().map(|v| v.vr.as_str()),
                                per_side_status(row.vr_status, row.left.is_some()),
                                true,
                                None,
                            );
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
                            cell_label(
                                ui,
                                row.right.as_ref().map(|v| v.name.as_str()),
                                per_side_status(row.name_status, row.right.is_some()),
                                false,
                                None,
                            );
                        });
                        table_row.col(|ui| {
                            cell_label(
                                ui,
                                row.right.as_ref().map(|v| v.vr.as_str()),
                                per_side_status(row.vr_status, row.right.is_some()),
                                true,
                                None,
                            );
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
                }
            });
    }
}

fn flatten_root_attributes(tree: &[AttrNode]) -> BTreeMap<Tag, AttrValue> {
    tree.iter()
        .map(|node| {
            let (vr, vm, value) = match &node.value {
                NodeValue::Primitive {
                    vr,
                    multiplicity,
                    display,
                } => (vr.clone(), multiplicity.to_string(), display.clone()),
                NodeValue::Sequence { item_count } => (
                    "SQ".to_owned(),
                    "1".to_owned(),
                    format!("<Sequence: {item_count} item(s)>")
                ),
                NodeValue::SequenceItem { .. } => (
                    "SQ".to_owned(),
                    "1".to_owned(),
                    "<Sequence item>".to_owned(),
                ),
                NodeValue::Other { vr } => (vr.clone(), "-".to_owned(), "<Binary value>".to_owned()),
            };

            (
                node.tag,
                AttrValue {
                    name: node.keyword.clone(),
                    vr,
                    vm,
                    value,
                },
            )
        })
        .collect()
}

fn is_expected_difference(tag: Tag) -> bool {
    matches!(
        (tag.group(), tag.element()),
        (0x0008, 0x0018) | (0x0002, 0x0003)
    )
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
                (Color32::from_rgb(245, 150, 150), Color32::from_rgb(78, 36, 36))
            } else {
                (Color32::from_rgb(145, 36, 36), Color32::from_rgb(255, 228, 228))
            }
        }
        FieldStatus::ExpectedDifferent => {
            if dark_mode {
                (Color32::from_rgb(150, 235, 150), Color32::from_rgb(34, 74, 34))
            } else {
                (Color32::from_rgb(24, 120, 24), Color32::from_rgb(228, 248, 228))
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

    let mut rich = RichText::new(&text).small().color(text_color).background_color(bg_color);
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
