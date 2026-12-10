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
    /// The ⋯ next to Search was clicked: open the query editor (plan-83 D1).
    pub query_requested: bool,
    settings_dialog: ConnectionSettingsDialog,
}

impl AddressBar {
    pub fn from_history(history: Vec<Connection>, last_address: String) -> Self {
        let mut history: Vec<Connection> = history
            .into_iter()
            .filter(|conn| should_persist_in_server_history(conn.address()))
            .collect();

        // The fallback is the first browsable connection, never a send-only
        // target (#163).
        let first_browsable = || {
            history
                .iter()
                .find(|c| !c.send_only())
                .map(|c| c.address().to_owned())
                .unwrap_or_default()
        };
        let current = if last_address.is_empty() {
            first_browsable()
        } else {
            if should_persist_in_server_history(&last_address) {
                last_address
            } else {
                first_browsable()
            }
        };

        if !current.is_empty() && !history.iter().any(|c| c.address() == current) {
            history.insert(0, default_connection_for_address(&current));
        }
        // No cap: this list is the user's saved connections (the settings
        // dialog appends new ones at the end), not an MRU. Truncating it here
        // silently deleted every connection past the limit on the next save.

        Self {
            editing: current.clone(),
            current,
            history,
            search: String::new(),
            settings_changed: false,
            query_requested: false,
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

            // The TLS indicator lives on the browser tab (next to the
            // connection name) — not here.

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
                    // Send-only targets (#163) are not archives to browse.
                    for conn in self
                        .history
                        .iter()
                        .filter(|c| !c.send_only())
                        .cloned()
                        .collect::<Vec<_>>()
                    {
                        let sel = conn.address() == self.editing;
                        // Picking a different connection connects to it immediately.
                        if ui.selectable_label(sel, conn.display_label()).clicked() && !sel {
                            self.editing = conn.address().to_owned();
                            confirmed = true;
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

            let search_resp = ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .desired_width(220.0)
                    .hint_text("Search for Patient Name or ID..."),
            );
            if search_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                confirmed = true;
            }

            if ui.button("🔍 Search").clicked() {
                confirmed = true;
            }
            if ui
                .button("⋯")
                .on_hover_text("Open the query editor with this search")
                .clicked()
            {
                self.query_requested = true;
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

    /// Connections that stopped existing at their old address since this was
    /// last called — deleted, or edited to a different address. The app evicts
    /// their cached data.
    pub fn take_dropped_connections(&mut self) -> Vec<Connection> {
        std::mem::take(&mut self.settings_dialog.dropped)
    }

    /// Connections whose "Remember this archive" setting changed since this was
    /// last called. The app applies the new mode to what is already stored
    /// (plan-46 §6.1).
    pub fn take_cache_mode_changes(&mut self) -> Vec<Connection> {
        std::mem::take(&mut self.settings_dialog.cache_mode_changed)
    }

    /// Connections whose "Cache retrieved images" switch changed since this
    /// was last called (plan-50 §5.3).
    pub fn take_instance_cache_changes(&mut self) -> Vec<Connection> {
        std::mem::take(&mut self.settings_dialog.instance_cache_changed)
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
}

pub(crate) fn should_persist_in_server_history(address: &str) -> bool {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DimseConfig;

    /// The saved-connection list is not an MRU and must never be capped:
    /// the settings dialog appends new connections at the end, so dropping
    /// the tail deletes exactly the connection the user just created.
    #[test]
    fn from_history_keeps_every_saved_connection() {
        let saved: Vec<Connection> = (0..25)
            .map(|i| Connection::Dimse(DimseConfig::new(format!("AE{i}@host{i}:104"))))
            .collect();
        let last = saved[0].address().to_owned();

        let bar = AddressBar::from_history(saved.clone(), last);

        assert_eq!(bar.history.len(), saved.len());
        let newest = saved.last().unwrap().address();
        assert!(bar.history.iter().any(|c| c.address() == newest));
    }

    /// A send-only target (#163) is never picked as the connection to show
    /// when there is no last address.
    #[test]
    fn from_history_falls_back_to_the_first_browsable_connection() {
        let mut target = Connection::Dimse(DimseConfig::new("TPS@tps:11112"));
        target.set_send_only(true);
        let archive = Connection::Dimse(DimseConfig::new("PACS@pacs:104"));

        let bar = AddressBar::from_history(vec![target, archive], String::new());

        assert_eq!(bar.current, "PACS@pacs:104");
    }
}
