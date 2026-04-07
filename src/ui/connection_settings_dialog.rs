use std::collections::HashMap;
use std::sync::mpsc;

use egui::{Button, CollapsingHeader, ComboBox, Grid, ScrollArea, Ui};

use crate::config::{Connection, DicomWebConfig, DimseConfig, FileSystemConfig, RetrieveMethod, RetrieveMode};

// ---------------------------------------------------------------------------
// Echo state
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum EchoState {
    Running,
    Ok(String),
    Err(String),
}

// ---------------------------------------------------------------------------
// Connection kind selector
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum ConnectionKind {
    Dimse,
    DicomWeb,
    FileSystem,
}

impl ConnectionKind {
    fn label(&self) -> &'static str {
        match self {
            ConnectionKind::Dimse => "DIMSE",
            ConnectionKind::DicomWeb => "DICOMWeb",
            ConnectionKind::FileSystem => "File System",
        }
    }

    fn from_connection(c: &Connection) -> Self {
        match c {
            Connection::Dimse(_) => ConnectionKind::Dimse,
            Connection::DicomWeb(_) => ConnectionKind::DicomWeb,
            Connection::FileSystem(_) => ConnectionKind::FileSystem,
        }
    }
}

// ---------------------------------------------------------------------------
// Edit buffer
// ---------------------------------------------------------------------------

struct EntryEditBuffer {
    kind: ConnectionKind,
    name: String,
    address: String,
    // DIMSE — retrieval method
    retrieve_method: RetrieveMethod,
    retrieve_mode: RetrieveMode,
    move_aet: String,
    move_port: String,
    // DIMSE — expert
    calling_ae_title: String,
    connection_timeout_secs: String,
    response_timeout_secs: String,
    max_pdu_length: String,
    transfer_pdu_length: String,
    max_associations: String,
}

impl Default for EntryEditBuffer {
    fn default() -> Self {
        let defaults = DimseConfig::default();
        Self {
            kind: ConnectionKind::Dimse,
            name: String::new(),
            address: String::new(),
            retrieve_method: RetrieveMethod::default(),
            retrieve_mode: RetrieveMode::default(),
            move_aet: String::new(),
            move_port: String::new(),
            calling_ae_title: defaults.calling_ae_title,
            connection_timeout_secs: defaults.connection_timeout_secs.to_string(),
            response_timeout_secs: defaults.response_timeout_secs.to_string(),
            max_pdu_length: defaults.max_pdu_length.to_string(),
            transfer_pdu_length: defaults.transfer_pdu_length.to_string(),
            max_associations: defaults.max_associations.to_string(),
        }
    }
}

impl EntryEditBuffer {
    fn from_connection(c: &Connection) -> Self {
        let mut buf = Self::default();
        buf.kind = ConnectionKind::from_connection(c);
        buf.name = c.name().unwrap_or("").to_owned();
        buf.address = c.address().to_owned();
        if let Connection::Dimse(d) = c {
            buf.retrieve_method = d.retrieve_method.clone();
            buf.retrieve_mode = d.retrieve_mode.clone();
            buf.move_aet = d.move_aet.clone().unwrap_or_default();
            buf.move_port = d.move_port.map(|p| p.to_string()).unwrap_or_default();
            buf.calling_ae_title = d.calling_ae_title.clone();
            buf.connection_timeout_secs = d.connection_timeout_secs.to_string();
            buf.response_timeout_secs = d.response_timeout_secs.to_string();
            buf.max_pdu_length = d.max_pdu_length.to_string();
            buf.transfer_pdu_length = d.transfer_pdu_length.to_string();
            buf.max_associations = d.max_associations.to_string();
        }
        buf
    }

    fn to_connection(&self) -> Connection {
        let name = {
            let n = self.name.trim().to_owned();
            if n.is_empty() { None } else { Some(n) }
        };
        let address = self.address.trim().to_owned();
        match self.kind {
            ConnectionKind::DicomWeb => Connection::DicomWeb(DicomWebConfig { name, address }),
            ConnectionKind::FileSystem => Connection::FileSystem(FileSystemConfig { name, address }),
            ConnectionKind::Dimse => Connection::Dimse(DimseConfig {
                name,
                address,
                retrieve_method: self.retrieve_method.clone(),
                retrieve_mode: self.retrieve_mode.clone(),
                move_aet: {
                    let s = self.move_aet.trim().to_owned();
                    if s.is_empty() { None } else { Some(s) }
                },
                move_port: self.move_port.trim().parse().ok(),
                calling_ae_title: self.calling_ae_title.trim().to_owned(),
                connection_timeout_secs: self.connection_timeout_secs.trim().parse().unwrap_or(10),
                response_timeout_secs: self.response_timeout_secs.trim().parse().unwrap_or(0),
                max_pdu_length: self.max_pdu_length.trim().parse().unwrap_or(65_536),
                transfer_pdu_length: self.transfer_pdu_length.trim().parse().unwrap_or(0),
                max_associations: self.max_associations.trim().parse().unwrap_or(10),
            }),
        }
    }

    fn aet_is_ret_format(&self) -> bool {
        let aet = self.move_aet.trim();
        aet.starts_with("RET") && aet[3..].parse::<u32>().is_ok()
    }

    fn move_port_error(&self) -> bool {
        self.retrieve_method == RetrieveMethod::CMove
            && !self.move_port.trim().is_empty()
            && self.move_port.trim().parse::<u16>().is_err()
    }

    fn is_valid(&self) -> bool {
        if self.address.trim().is_empty() {
            return false;
        }
        if self.kind == ConnectionKind::Dimse
            && self.retrieve_method == RetrieveMethod::CMove
        {
            let port = self.move_port.trim();
            if port.is_empty() {
                return self.aet_is_ret_format();
            } else if port.parse::<u16>().is_err() {
                return false;
            }
        }
        true
    }
}

// ---------------------------------------------------------------------------
// Dialog
// ---------------------------------------------------------------------------

pub struct ConnectionSettingsDialog {
    pub open: bool,
    edit_idx: Option<usize>,
    buffer: EntryEditBuffer,
    show_form: bool,
    /// Echo result per connection index.
    echo_states: HashMap<usize, EchoState>,
    echo_tx: mpsc::Sender<(usize, EchoState)>,
    echo_rx: mpsc::Receiver<(usize, EchoState)>,
}

impl Default for ConnectionSettingsDialog {
    fn default() -> Self {
        let (echo_tx, echo_rx) = mpsc::channel();
        Self {
            open: false,
            edit_idx: None,
            buffer: EntryEditBuffer::default(),
            show_form: false,
            echo_states: HashMap::new(),
            echo_tx,
            echo_rx,
        }
    }
}

impl ConnectionSettingsDialog {
    pub fn show(&mut self, ctx: &egui::Context, entries: &mut Vec<Connection>) -> bool {
        // Drain completed echo results.
        while let Ok((idx, state)) = self.echo_rx.try_recv() {
            self.echo_states.insert(idx, state);
            ctx.request_repaint();
        }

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

    fn show_contents(&mut self, ui: &mut Ui, entries: &mut Vec<Connection>) -> bool {
        let mut changed = false;
        let mut to_delete: Option<usize> = None;
        let mut to_edit: Option<usize> = None;
        let mut to_echo: Option<usize> = None;

        // ---- Saved connection list ------------------------------------------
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
                        .num_columns(5)
                        .striped(true)
                        .spacing([8.0, 4.0])
                        .show(ui, |ui| {
                            for (i, conn) in entries.iter().enumerate() {
                                ui.label(conn.display_label());
                                ui.label(match conn {
                                    Connection::Dimse(d) => match d.retrieve_method {
                                        RetrieveMethod::CGet => "DIMSE C-GET",
                                        RetrieveMethod::CMove => "DIMSE C-MOVE",
                                    },
                                    Connection::DicomWeb(_) => "DICOMWeb",
                                    Connection::FileSystem(_) => "File System",
                                });

                                // Echo result indicator
                                match self.echo_states.get(&i) {
                                    None => { ui.label(""); }
                                    Some(EchoState::Running) => {
                                        ui.label(egui::RichText::new("⟳ …").weak());
                                    }
                                    Some(EchoState::Ok(msg)) => {
                                        ui.label(
                                            egui::RichText::new(format!("✓ {msg}"))
                                                .color(egui::Color32::from_rgb(0x2e, 0x8b, 0x57)),
                                        )
                                        .on_hover_text(msg);
                                    }
                                    Some(EchoState::Err(msg)) => {
                                        ui.label(
                                            egui::RichText::new("✗ Failed")
                                                .color(egui::Color32::RED),
                                        )
                                        .on_hover_text(msg);
                                    }
                                }

                                if ui.small_button("🔔 Echo").clicked() { to_echo = Some(i); }
                                if ui.small_button("✏ Edit").clicked() { to_edit = Some(i); }
                                if ui.small_button("🗑 Delete").clicked() { to_delete = Some(i); }
                                ui.end_row();
                            }
                        });
                }
            });

        if let Some(i) = to_echo {
            if let Some(conn) = entries.get(i).cloned() {
                self.spawn_echo(i, conn);
            }
        }
        if let Some(i) = to_delete {
            entries.remove(i);
            self.echo_states.remove(&i);
            if self.edit_idx == Some(i) {
                self.show_form = false;
                self.edit_idx = None;
            }
            changed = true;
        }
        if let Some(i) = to_edit {
            self.buffer = EntryEditBuffer::from_connection(&entries[i]);
            self.edit_idx = Some(i);
            self.show_form = true;
        }

        ui.separator();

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
                    ui.label("Type:");
                    ComboBox::from_id_salt("conn_kind_combo")
                        .selected_text(self.buffer.kind.label())
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.buffer.kind, ConnectionKind::Dimse, "DIMSE");
                            ui.selectable_value(&mut self.buffer.kind, ConnectionKind::DicomWeb, "DICOMWeb");
                            ui.selectable_value(&mut self.buffer.kind, ConnectionKind::FileSystem, "File System");
                        });
                    ui.end_row();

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
                });

            if self.buffer.kind == ConnectionKind::Dimse {
                Grid::new("dimse_form")
                    .num_columns(2)
                    .spacing([8.0, 6.0])
                    .show(ui, |ui| {
                        ui.label("Retrieve method:");
                        ComboBox::from_id_salt("retrieve_method_combo")
                            .selected_text(match self.buffer.retrieve_method {
                                RetrieveMethod::CGet => "C-GET (default)",
                                RetrieveMethod::CMove => "C-MOVE",
                            })
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut self.buffer.retrieve_method,
                                    RetrieveMethod::CGet, "C-GET (default)",
                                );
                                ui.selectable_value(
                                    &mut self.buffer.retrieve_method,
                                    RetrieveMethod::CMove, "C-MOVE",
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
                                            "AET is RET<n> format — port derived automatically if blank.",
                                        )
                                        .small()
                                        .weak(),
                                    );
                                }
                            });
                            ui.end_row();

                            if self.buffer.move_port_error() {
                                ui.label("");
                                ui.label(
                                    egui::RichText::new("⚠ Invalid port number (1–65535)")
                                        .color(egui::Color32::RED)
                                        .small(),
                                );
                                ui.end_row();
                            }
                        }

                        ui.label("Retrieve mode:");
                        ComboBox::from_id_salt("retrieve_mode_combo")
                            .selected_text(match self.buffer.retrieve_mode {
                                RetrieveMode::SeriesGet => "Series C-GET (default)",
                                RetrieveMode::ParallelInstanceGet => "Parallel instance C-GET",
                            })
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut self.buffer.retrieve_mode,
                                    RetrieveMode::SeriesGet, "Series C-GET (default)",
                                );
                                ui.selectable_value(
                                    &mut self.buffer.retrieve_mode,
                                    RetrieveMode::ParallelInstanceGet, "Parallel instance C-GET",
                                );
                            });
                        ui.end_row();
                    });

                ui.add_space(4.0);
                CollapsingHeader::new("Expert settings")
                    .id_salt("dimse_expert")
                    .show(ui, |ui| {
                        Grid::new("expert_form")
                            .num_columns(2)
                            .spacing([8.0, 6.0])
                            .show(ui, |ui| {
                                ui.label("Calling AE title:");
                                ui.text_edit_singleline(&mut self.buffer.calling_ae_title);
                                ui.end_row();

                                ui.label("Connect timeout (s):");
                                ui.text_edit_singleline(&mut self.buffer.connection_timeout_secs);
                                ui.end_row();

                                ui.label("Response timeout (s)\n(0 = no timeout):");
                                ui.text_edit_singleline(&mut self.buffer.response_timeout_secs);
                                ui.end_row();

                                ui.label("Max PDU length:");
                                ui.text_edit_singleline(&mut self.buffer.max_pdu_length);
                                ui.end_row();

                                ui.label("Transfer PDU length\n(0 = same as max):");
                                ui.text_edit_singleline(&mut self.buffer.transfer_pdu_length);
                                ui.end_row();

                                ui.label("Max associations:");
                                ui.text_edit_singleline(&mut self.buffer.max_associations);
                                ui.end_row();
                            });
                    });
            }

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(self.buffer.is_valid(), Button::new("💾  Save"))
                    .clicked()
                {
                    let conn = self.buffer.to_connection();
                    match self.edit_idx {
                        Some(i) => entries[i] = conn,
                        None => entries.push(conn),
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

    fn spawn_echo(&mut self, idx: usize, conn: Connection) {
        self.echo_states.insert(idx, EchoState::Running);
        let tx = self.echo_tx.clone();
        std::thread::spawn(move || {
            let result = match &conn {
                Connection::Dimse(cfg) => {
                    crate::backend::dimse::echo(cfg)
                        .map(|_| "C-ECHO OK".to_owned())
                }
                Connection::DicomWeb(cfg) => {
                    crate::backend::dicomweb::echo(cfg)
                }
                Connection::FileSystem(cfg) => {
                    crate::backend::filesystem::echo(cfg)
                }
            };
            let state = match result {
                Ok(msg) => EchoState::Ok(msg),
                Err(msg) => EchoState::Err(msg),
            };
            let _ = tx.send((idx, state));
        });
    }
}
