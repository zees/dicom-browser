use crate::dicomhelper::dicom_file::{AttrNode, NodeValue};
use super::AttributeEditorDialog;

pub(super) const PRIMITIVE_VRS: &[&str] = &[
    "AE", "AS", "AT", "CS", "DA", "DS", "DT", "FL", "FD", "IS", "LO", "LT", "OB", "OD", "OF",
    "OL", "OW", "PN", "SH", "SL", "SS", "ST", "SV", "TM", "UC", "UI", "UL", "UN", "UR", "US",
    "UT", "UV",
];

fn validate_vr(vr: &str, value: &str) -> Option<String> {
    if value.is_empty() {
        return None;
    }
    match vr {
        "US" | "UL" | "UV" | "SL" | "SS" | "SV" => {
            if value.parse::<i64>().is_err() {
                Some(format!("VR {vr} requires an integer"))
            } else {
                None
            }
        }
        "FL" | "FD" => {
            if value.parse::<f64>().is_err() {
                Some(format!("VR {vr} requires a decimal number"))
            } else {
                None
            }
        }
        "DS" => {
            if value.parse::<f64>().is_err() {
                Some("VR DS requires a decimal string".to_string())
            } else {
                None
            }
        }
        "IS" => {
            if value.parse::<i64>().is_err() {
                Some("VR IS requires an integer string".to_string())
            } else {
                None
            }
        }
        "DA" => {
            if value.len() != 8 || value.chars().any(|c| !c.is_ascii_digit()) {
                Some("VR DA requires YYYYMMDD (8 digits)".to_owned())
            } else {
                None
            }
        }
        "TM" => {
            if value.chars().any(|c| !c.is_ascii_digit() && c != '.') {
                Some("VR TM requires digits and optional '.' (HHMMSS.FFFFFF)".to_owned())
            } else {
                None
            }
        }
        "UI" => {
            if value.chars().any(|c| c != '.' && !c.is_ascii_digit()) {
                Some("VR UI requires digits and '.' only".to_owned())
            } else {
                None
            }
        }
        _ => None,
    }
}

#[derive(Default)]
pub(super) struct EditState {
    pub(super) tag_str: String,
    pub(super) vr_idx: usize,
    pub(super) value_str: String,
    pub(super) error: Option<String>,
}

impl EditState {
    pub(super) fn from_node(node: &AttrNode) -> Self {
        let (vr, value) = match &node.value {
            NodeValue::Primitive { vr, display, .. } => (vr.as_str(), display.as_str()),
            _ => ("LO", ""),
        };
        let vr_idx = PRIMITIVE_VRS.iter().position(|&v| v == vr).unwrap_or(0);
        Self {
            tag_str: format!("({:04X},{:04X})", node.tag.group(), node.tag.element()),
            vr_idx,
            value_str: value.to_owned(),
            error: None,
        }
    }
}

pub(super) enum PendingOp {
    Delete(dicom_core::Tag),
    Save,
    SaveAs,
}

/// Parse "(GGGG,EEEE)" hex tag string.
pub(super) fn parse_tag(s: &str) -> Result<dicom_core::Tag, String> {
    let s = s.trim().trim_start_matches('(').trim_end_matches(')');
    let parts: Vec<&str> = s.split(',').collect();
    if parts.len() != 2 {
        return Err("Tag must be (GGGG,EEEE)".to_owned());
    }
    let group =
        u16::from_str_radix(parts[0].trim(), 16).map_err(|_| "Invalid group hex".to_owned())?;
    let element =
        u16::from_str_radix(parts[1].trim(), 16).map_err(|_| "Invalid element hex".to_owned())?;
    Ok(dicom_core::Tag(group, element))
}

impl AttributeEditorDialog {
    pub(super) fn show_edit_panel(&mut self, ui: &mut egui::Ui) -> Option<PendingOp> {
        let Some(edit) = &mut self.editing else {
            return None;
        };
        let result: Option<PendingOp> = None;

        let heading = if self.adding { "Add Attribute" } else { "Edit Attribute" };
        ui.heading(heading);
        ui.separator();

        ui.label("Tag (gggg,eeee):");
        if self.adding {
            ui.text_edit_singleline(&mut edit.tag_str);
        } else {
            ui.label(egui::RichText::new(&edit.tag_str).monospace());
        }
        ui.add_space(4.0);

        ui.label("VR:");
        egui::ComboBox::from_id_salt("edit_vr_combo")
            .selected_text(PRIMITIVE_VRS[edit.vr_idx])
            .show_ui(ui, |ui| {
                for (i, &vr) in PRIMITIVE_VRS.iter().enumerate() {
                    ui.selectable_value(&mut edit.vr_idx, i, vr);
                }
            });
        ui.add_space(4.0);

        ui.label("Value:");
        let vr = PRIMITIVE_VRS[edit.vr_idx];
        let resp = ui.add(
            egui::TextEdit::multiline(&mut edit.value_str)
                .desired_width(f32::INFINITY)
                .desired_rows(6),
        );
        if resp.changed() {
            edit.error = validate_vr(vr, &edit.value_str);
        }

        if let Some(err) = &edit.error {
            ui.label(
                egui::RichText::new(err)
                    .color(egui::Color32::from_rgb(200, 60, 60))
                    .small(),
            );
        }

        ui.add_space(8.0);

        let has_error = edit.error.is_some();
        let tag_str = edit.tag_str.clone();
        let vr_str = vr.to_owned();
        let value_str = edit.value_str.clone();
        let adding = self.adding;

        let mut apply_clicked = false;
        let mut cancel_clicked = false;
        let mut parse_error: Option<String> = None;

        ui.horizontal(|ui| {
            let apply_label = if adding { "Add" } else { "Apply" };
            if ui.add_enabled(!has_error, egui::Button::new(apply_label)).clicked() {
                apply_clicked = true;
            }
            if ui.button("Cancel").clicked() {
                cancel_clicked = true;
            }
        });

        if apply_clicked {
            match parse_tag(&tag_str) {
                Err(e) => {
                    parse_error = Some(e);
                }
                Ok(tag) => {
                    let vr_val = vr_str.parse::<dicom_core::VR>().unwrap_or(dicom_core::VR::UN);
                    if let Some(f) = &mut self.file {
                        match f.set_attribute(tag, vr_val, &value_str) {
                            Ok(()) => {
                                self.selected_tag = Some(tag);
                                self.editing = None;
                                self.adding = false;
                                self.set_status("Attribute saved.", false);
                            }
                            Err(e) => self.set_status(format!("Error: {e}"), true),
                        }
                    }
                }
            }
            if let Some(e) = parse_error {
                if let Some(edit) = &mut self.editing {
                    edit.error = Some(e);
                }
            }
        }

        if cancel_clicked {
            self.editing = None;
            self.adding = false;
        }

        result
    }
}
