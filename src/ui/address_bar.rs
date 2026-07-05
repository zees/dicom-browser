use std::path::Path;

use egui::{ComboBox, RichText, Ui};

use crate::backend::{AddressKind, classify_address, default_connection_for_address};
use crate::config::{Connection, SendDestination};
use crate::ui::connection_settings_dialog::ConnectionSettingsDialog;

#[derive(Default)]
pub struct AddressBar {
    pub current: String,
    pub history: Vec<Connection>,
    pub editing: String,
    pub search: String,
    /// Set to `true` during `show()` whenever the dialog mutates the list.
    pub settings_changed: bool,
    settings_dialog: ConnectionSettingsDialog,
}

impl AddressBar {
    pub fn from_history(history: Vec<Connection>, last_address: String) -> Self {
        let mut history: Vec<Connection> = history
            .into_iter()
            .filter(|conn| should_persist_in_server_history(conn.address()))
            .collect();

        let current = if last_address.is_empty() {
            history
                .first()
                .map(|c| c.address().to_owned())
                .unwrap_or_default()
        } else {
            if should_persist_in_server_history(&last_address) {
                last_address
            } else {
                history
                    .first()
                    .map(|c| c.address().to_owned())
                    .unwrap_or_default()
            }
        };

        if !current.is_empty() && !history.iter().any(|c| c.address() == current) {
            history.insert(0, default_connection_for_address(&current));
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
    pub fn show(&mut self, ui: &mut Ui, send_destinations: &mut Vec<SendDestination>) -> bool {
        self.settings_changed = false;
        let mut confirmed = false;
        let tls_state = self.current_tls_state();
        let jwt_active = self.current_jwt_state();

        ui.horizontal(|ui| {
            // Kind badge
            /*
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
            */

            ui.label("Server / Path:");

            if let Some((use_tls, label)) = tls_state {
                let (icon, state_text) = if use_tls {
                    ("🔒", "enabled")
                } else {
                    ("🔓", "disabled")
                };
                let hover = format!("{} TLS is {}", label, state_text);
                ui.label(RichText::new(icon)).on_hover_text(hover);
            }

            if jwt_active {
                ui.label(RichText::new("🪪"))
                    .on_hover_text("JWT authentication enabled");
            }

            // History dropdown
            let selected_label = {
                let label = self
                    .history
                    .iter()
                    .find(|c| c.address() == self.editing)
                    .map(|c| c.display_label())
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
                    for conn in self.history.clone() {
                        let sel = conn.address() == self.editing;
                        if ui.selectable_label(sel, conn.display_label()).clicked() {
                            self.editing = conn.address().to_owned();
                        }
                    }
                });

            // Cogwheel button — opens the connection settings dialog
            if ui
                .button(RichText::new("⚙").small())
                .on_hover_text("Connection settings")
                .clicked()
            {
                self.settings_dialog.open = true;
            }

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
                    .hint_text("Search for Patient Name or ID..."),
            );

            if ui.button("🔍 Connect").clicked() {
                confirmed = true;
            }
        });

        if confirmed && !self.editing.is_empty() {
            self.current = self.editing.clone();
        }

        if self
            .settings_dialog
            .show(ui.ctx(), &mut self.history, send_destinations)
        {
            self.settings_changed = true;
        }

        confirmed
    }

    fn current_jwt_state(&self) -> bool {
        self.history
            .iter()
            .find_map(|conn| {
                if conn.address() != self.editing {
                    return None;
                }
                match conn {
                    Connection::Dimse(cfg) => cfg
                        .jwt_token
                        .as_deref()
                        .filter(|t| !t.is_empty())
                        .map(|_| true),
                    Connection::DicomWeb(cfg) => cfg
                        .jwt_token
                        .as_deref()
                        .filter(|t| !t.is_empty())
                        .map(|_| true),
                    Connection::Fhir(cfg) => cfg
                        .jwt_token
                        .as_deref()
                        .filter(|t| !t.is_empty())
                        .map(|_| true),
                    _ => None,
                }
            })
            .unwrap_or(false)
    }

    fn current_tls_state(&self) -> Option<(bool, &'static str)> {
        if self.editing.starts_with("dimses://") {
            return Some((true, "DIMSE"));
        }
        if self.editing.starts_with("dimse://") {
            return Some((false, "DIMSE"));
        }
        if self.editing.starts_with("https://") {
            return Some((true, "DICOMweb"));
        }
        if self.editing.starts_with("http://") {
            return Some((false, "DICOMweb"));
        }

        self.history.iter().find_map(|conn| {
            if conn.address() != self.editing {
                return None;
            }
            match conn {
                Connection::Dimse(cfg) => Some((cfg.use_tls, "DIMSE")),
                Connection::DicomWeb(cfg) => {
                    if cfg.address.starts_with("https://") {
                        Some((true, "DICOMweb"))
                    } else if cfg.address.starts_with("http://") {
                        Some((false, "DICOMweb"))
                    } else {
                        None
                    }
                }
                Connection::Fhir(cfg) => {
                    if cfg.address.starts_with("https://") {
                        Some((true, "FHIR"))
                    } else if cfg.address.starts_with("http://") {
                        Some((false, "FHIR"))
                    } else {
                        None
                    }
                }
                _ => None,
            }
        })
    }
}

fn should_persist_in_server_history(address: &str) -> bool {
    if classify_address(address) != AddressKind::FileSystem {
        return true;
    }

    let path = Path::new(address);
    if path.is_file() {
        return false;
    }

    // Skip ephemeral temp dirs created by zip extraction.
    if path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.starts_with("dicom-browser-zip-"))
        .unwrap_or(false)
    {
        return false;
    }

    true
}
