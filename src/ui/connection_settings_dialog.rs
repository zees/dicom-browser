use egui::{Button, ComboBox, Grid, ScrollArea, Ui};

use crate::config::{ConnectionEntry, RetrieveMethod};

// ---------------------------------------------------------------------------
// Edit buffer (string-based so text fields work without fighting the type system)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct EntryEditBuffer {
    name: String,
    address: String,
    retrieve_method: RetrieveMethod,
    move_aet: String,
    move_port: String,
}

impl EntryEditBuffer {
    fn from_entry(e: &ConnectionEntry) -> Self {
        Self {
            name: e.name.clone().unwrap_or_default(),
            address: e.address.clone(),
            retrieve_method: e.retrieve_method.clone(),
            move_aet: e.move_aet.clone().unwrap_or_default(),
            move_port: e.move_port.map(|p| p.to_string()).unwrap_or_default(),
        }
    }

    fn to_entry(&self) -> ConnectionEntry {
        ConnectionEntry {
            address: self.address.trim().to_owned(),
            name: {
                let n = self.name.trim().to_owned();
                if n.is_empty() { None } else { Some(n) }
            },
            retrieve_method: self.retrieve_method.clone(),
            move_aet: {
                let s = self.move_aet.trim().to_owned();
                if s.is_empty() { None } else { Some(s) }
            },
            move_port: self.move_port.trim().parse().ok(),
        }
    }

    /// True when the Move AET (from the address field) is in RET<n> format,
    /// which means the backend can derive the port automatically.
    fn aet_is_ret_format(&self) -> bool {
        let aet = self.move_aet.trim();
        aet.starts_with("RET")
            && aet[3..].parse::<u32>().is_ok()
    }

    fn is_valid(&self) -> bool {
        !self.address.trim().is_empty()
            && match self.retrieve_method {
                RetrieveMethod::CGet => true,
                RetrieveMethod::CMove => {
                    let port = self.move_port.trim();
                    // Port is optional when the AET is RET<n> format.
                    if port.is_empty() {
                        self.aet_is_ret_format()
                    } else {
                        port.parse::<u16>().is_ok()
                    }
                }
            }
    }

    fn port_error(&self) -> bool {
        self.retrieve_method == RetrieveMethod::CMove
            && !self.move_port.trim().is_empty()
            && self.move_port.trim().parse::<u16>().is_err()
    }
}

// ---------------------------------------------------------------------------
// Dialog
// ---------------------------------------------------------------------------

/// Modal-ish window for managing saved connections.
pub struct ConnectionSettingsDialog {
    pub open: bool,
    /// Index of the entry being edited, or `None` when adding a new one.
    edit_idx: Option<usize>,
    buffer: EntryEditBuffer,
    show_form: bool,
}

impl Default for ConnectionSettingsDialog {
    fn default() -> Self {
        Self {
            open: false,
            edit_idx: None,
            buffer: EntryEditBuffer::default(),
            show_form: false,
        }
    }
}

impl ConnectionSettingsDialog {
    /// Render the dialog window.
    /// Returns `true` when the caller should persist the connection list.
    pub fn show(&mut self, ctx: &egui::Context, entries: &mut Vec<ConnectionEntry>) -> bool {
        let mut changed = false;
        if !self.open {
            return false;
        }

        let mut open = self.open;
        egui::Window::new("Connection Settings")
            .open(&mut open)
            .resizable(true)
            .min_width(520.0)
            .show(ctx, |ui| {
                changed = self.show_contents(ui, entries);
            });
        self.open = open;
        changed
    }

    fn show_contents(&mut self, ui: &mut Ui, entries: &mut Vec<ConnectionEntry>) -> bool {
        let mut changed = false;
        let mut to_delete: Option<usize> = None;
        let mut to_edit: Option<usize> = None;

        // ---- Connection list ------------------------------------------------
        ui.label(egui::RichText::new("Saved connections").strong());
        ui.add_space(4.0);

        ScrollArea::vertical()
            .max_height(180.0)
            .id_salt("conn_scroll")
            .show(ui, |ui| {
                if entries.is_empty() {
                    ui.label(egui::RichText::new("No saved connections.").weak());
                } else {
                    Grid::new("conn_list")
                        .num_columns(4)
                        .striped(true)
                        .spacing([8.0, 4.0])
                        .show(ui, |ui| {
                            for (i, entry) in entries.iter().enumerate() {
                                let display = match &entry.name {
                                    Some(n) if !n.is_empty() => {
                                        format!("{} ({})", n, entry.address)
                                    }
                                    _ => entry.address.clone(),
                                };
                                ui.label(&display);
                                ui.label(match entry.retrieve_method {
                                    RetrieveMethod::CGet => "C-GET",
                                    RetrieveMethod::CMove => "C-MOVE",
                                });
                                if ui.small_button("✏ Edit").clicked() {
                                    to_edit = Some(i);
                                }
                                if ui.small_button("🗑 Delete").clicked() {
                                    to_delete = Some(i);
                                }
                                ui.end_row();
                            }
                        });
                }
            });

        if let Some(i) = to_delete {
            entries.remove(i);
            if self.edit_idx == Some(i) {
                self.show_form = false;
                self.edit_idx = None;
            }
            changed = true;
        }
        if let Some(i) = to_edit {
            self.buffer = EntryEditBuffer::from_entry(&entries[i]);
            self.edit_idx = Some(i);
            self.show_form = true;
        }

        ui.separator();

        // ---- Add new button -------------------------------------------------
        if ui.button("＋  Add new connection").clicked() {
            self.buffer = EntryEditBuffer::default();
            self.edit_idx = None;
            self.show_form = true;
        }

        // ---- Edit / add form ------------------------------------------------
        if self.show_form {
            ui.add_space(8.0);
            ui.label(
                egui::RichText::new(if self.edit_idx.is_some() {
                    "Edit connection"
                } else {
                    "New connection"
                })
                .strong(),
            );
            ui.add_space(4.0);

            Grid::new("edit_form")
                .num_columns(2)
                .spacing([8.0, 6.0])
                .show(ui, |ui| {
                    ui.label("Name (optional):");
                    ui.text_edit_singleline(&mut self.buffer.name);
                    ui.end_row();

                    ui.label("Address:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.buffer.address)
                            .hint_text("AET@host:port  |  http://…  |  /path")
                            .desired_width(280.0),
                    );
                    ui.end_row();

                    ui.label("Retrieve method:");
                    ComboBox::from_id_salt("retrieve_method_combo")
                        .selected_text(match self.buffer.retrieve_method {
                            RetrieveMethod::CGet => "C-GET (default)",
                            RetrieveMethod::CMove => "C-MOVE",
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.buffer.retrieve_method,
                                RetrieveMethod::CGet,
                                "C-GET (default)",
                            );
                            ui.selectable_value(
                                &mut self.buffer.retrieve_method,
                                RetrieveMethod::CMove,
                                "C-MOVE",
                            );
                        });
                    ui.end_row();

                    if self.buffer.retrieve_method == RetrieveMethod::CMove {
                        ui.label("Local Move AET:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.buffer.move_aet)
                                .hint_text("e.g. MY_SCU"),
                        );
                        ui.end_row();

                        ui.label("Local Move port\n(optional):");
                        ui.vertical(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.buffer.move_port)
                                    .hint_text("e.g. 11112"),
                            );
                            if self.buffer.aet_is_ret_format() {
                                ui.label(
                                    egui::RichText::new(
                                        "AET is RET<n> format — port is derived \
                                         automatically if left blank.",
                                    )
                                    .small()
                                    .weak(),
                                );
                            }
                        });
                        ui.end_row();

                        if self.buffer.port_error() {
                            ui.label("");
                            ui.label(
                                egui::RichText::new("⚠ Invalid port number (1–65535)")
                                    .color(egui::Color32::RED)
                                    .small(),
                            );
                            ui.end_row();
                        }
                    }
                });

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(self.buffer.is_valid(), Button::new("💾  Save"))
                    .clicked()
                {
                    let entry = self.buffer.to_entry();
                    match self.edit_idx {
                        Some(i) => entries[i] = entry,
                        None => entries.push(entry),
                    }
                    self.show_form = false;
                    self.edit_idx = None;
                    changed = true;
                }
                if ui.button("Cancel").clicked() {
                    self.show_form = false;
                    self.edit_idx = None;
                }
            });
        }

        changed
    }
}
