use egui::{ComboBox, RichText, Ui};

use crate::backend::{classify_address, AddressKind};
use crate::config::ConnectionEntry;
use crate::ui::connection_settings_dialog::ConnectionSettingsDialog;

pub struct AddressBar {
    pub current: String,
    pub history: Vec<ConnectionEntry>,
    pub editing: String,
    pub search: String,
    /// Set to `true` during `show()` whenever the dialog mutates the list.
    /// The caller should persist config when this is `true`.
    pub settings_changed: bool,
    settings_dialog: ConnectionSettingsDialog,
}

impl Default for AddressBar {
    fn default() -> Self {
        Self {
            current: String::new(),
            history: Vec::new(),
            editing: String::new(),
            search: String::new(),
            settings_changed: false,
            settings_dialog: ConnectionSettingsDialog::default(),
        }
    }
}

impl AddressBar {
    pub fn from_history(history: Vec<ConnectionEntry>, current: String) -> Self {
        let current = if current.is_empty() {
            history.first().map(|e| e.address.clone()).unwrap_or_default()
        } else {
            current
        };

        let mut history = history;
        if !current.is_empty() && !history.iter().any(|e| e.address == current) {
            history.insert(0, ConnectionEntry::new(current.clone()));
        }
        history.truncate(20);

        Self {
            editing: current.clone(),
            current,
            history,
            search: String::new(),
            settings_changed: false,
            settings_dialog: ConnectionSettingsDialog::default(),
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

    /// Returns `true` when the user confirms a connection.
    pub fn show(&mut self, ui: &mut Ui) -> bool {
        self.settings_changed = false;
        let mut confirmed = false;

        ui.horizontal(|ui| {
            ui.label("Server / Path:");

            // Kind badge
            let (badge_label, badge_color) = match classify_address(&self.editing) {
                AddressKind::Dimse => ("DIMSE", egui::Color32::from_rgb(0x18, 0x5f, 0xa5)),
                AddressKind::DICOMweb => ("DICOMweb", egui::Color32::from_rgb(0x0f, 0x6e, 0x56)),
                AddressKind::FileSystem => ("FS", egui::Color32::from_rgb(0x85, 0x4f, 0x0b)),
            };
            ui.label(
                RichText::new(badge_label)
                    .small()
                    .monospace()
                    .color(egui::Color32::WHITE)
                    .background_color(badge_color),
            );

            // Cogwheel button — opens the connection settings dialog
            if ui
                .button(RichText::new("⚙").small())
                .on_hover_text("Connection settings")
                .clicked()
            {
                self.settings_dialog.open = true;
            }

            // History dropdown — shows "Name (address)" or plain address
            let selected_label = {
                let label = self
                    .history
                    .iter()
                    .find(|e| e.address == self.editing)
                    .map(|e| e.display_label())
                    .unwrap_or_else(|| self.editing.clone());
                if label.len() > 40 {
                    format!("…{}", &label[label.len() - 39..])
                } else {
                    label
                }
            };

            ComboBox::from_id_salt("address_combo")
                .selected_text(&selected_label)
                .width(250.0)
                .show_ui(ui, |ui| {
                    for entry in self.history.clone() {
                        let sel = entry.address == self.editing;
                        if ui
                            .selectable_label(sel, entry.display_label())
                            .clicked()
                        {
                            self.editing = entry.address.clone();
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
            if !self.history.iter().any(|e| e.address == self.current) {
                self.history.insert(0, ConnectionEntry::new(self.current.clone()));
                self.history.truncate(20);
            }
        }

        // Show the settings dialog (renders as a floating window)
        if self.settings_dialog.show(ui.ctx(), &mut self.history) {
            self.settings_changed = true;
        }

        confirmed
    }
}
