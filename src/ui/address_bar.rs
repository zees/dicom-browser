use egui::{ComboBox, RichText, Ui};
use crate::backend::{classify_address, AddressKind};

pub struct AddressBar {
    pub current: String,
    pub history: Vec<String>,
    pub editing: String,
    pub search: String,
}

impl Default for AddressBar {
    fn default() -> Self {
        Self {
            current: String::new(),
            history: Vec::new(),
            editing: String::new(),
            search: String::new(),
        }
    }
}

impl AddressBar {
    pub fn from_history(history: Vec<String>, current: String) -> Self {
        let current = if current.is_empty() {
            history.first().cloned().unwrap_or_default()
        } else {
            current
        };

        let mut history = history;
        if !current.is_empty() && !history.contains(&current) {
            history.insert(0, current.clone());
        }
        history.truncate(20);

        Self {
            editing: current.clone(),
            current,
            history,
            search: String::new(),
        }
    }

    pub fn search_value(&self) -> Option<String> {
        let value = self.search.trim();
        if value.is_empty() {
            None
        } else {
            Some(value.to_owned())
        }
    }

    /// Returns true when the user confirms a connection.
    pub fn show(&mut self, ui: &mut Ui) -> bool {
        let mut confirmed = false;

        ui.horizontal(|ui| {
            ui.label("Server / Path:");

            // Kind badge
            let (badge_label, badge_color) = match classify_address(&self.editing) {
                AddressKind::Dimse      => ("DIMSE",    egui::Color32::from_rgb(0x18, 0x5f, 0xa5)),
                AddressKind::DICOMweb   => ("DICOMweb", egui::Color32::from_rgb(0x0f, 0x6e, 0x56)),
                AddressKind::FileSystem => ("FS",       egui::Color32::from_rgb(0x85, 0x4f, 0x0b)),
            };
            ui.label(
                RichText::new(badge_label)
                    .small()
                    .monospace()
                    .color(egui::Color32::WHITE)
                    .background_color(badge_color),
            );

            // History dropdown
            let truncated = if self.editing.len() > 40 {
                format!("…{}", &self.editing[self.editing.len() - 39..])
            } else {
                self.editing.clone()
            };
            ComboBox::from_id_salt("address_combo")
                .selected_text(&truncated)
                .width(250.0)
                .show_ui(ui, |ui| {
                    for entry in self.history.clone() {
                        let sel = entry == self.editing;
                        if ui.selectable_label(sel, &entry).clicked() {
                            self.editing = entry;
                        }
                    }
                });

                // Free-text edit field
                let field_width = ((ui.available_width() - 90.0) / 2.0).max(120.0);

                let resp = ui.add(
                egui::TextEdit::singleline(&mut self.editing)
                    .desired_width(field_width)
                    .hint_text("AET@host:port  |  http://...  |  /path/to/folder"),
            );
            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                confirmed = true;
            }

            ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .desired_width(field_width)
                    .hint_text("Patient Name / ID"),
            );

            if ui.button("🔍 Connect").clicked() {
                confirmed = true;
            }
        });

        if confirmed && !self.editing.is_empty() {
            self.current = self.editing.clone();
            if !self.history.contains(&self.current) {
                self.history.insert(0, self.current.clone());
                self.history.truncate(20);
            }
        }

        confirmed
    }
}
