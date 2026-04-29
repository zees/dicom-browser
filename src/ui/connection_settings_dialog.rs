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
    CertPrompt {
        connection: Connection,
        error: String,
        diagnostics: crate::backend::tls::CertDiagnostics,
    },
}

#[derive(Debug, Clone)]
struct PendingCertDecision {
    idx: usize,
    connection: Connection,
    error: String,
    diagnostics: crate::backend::tls::CertDiagnostics,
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
    // DIMSE - TLS
    use_tls: bool,
    tls_server_name: String,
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
            use_tls: defaults.use_tls,
            tls_server_name: defaults.tls_server_name.unwrap_or_default(),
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
            buf.use_tls = d.use_tls;
            buf.tls_server_name = d.tls_server_name.clone().unwrap_or_default();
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
        let mut address = self.address.trim().trim_end_matches('/').to_owned();
        let mut use_tls = self.use_tls;
        if let Some(stripped) = address.strip_prefix("dimses://") {
            address = stripped.to_owned();
            use_tls = true;
        } else if let Some(stripped) = address.strip_prefix("dimse://") {
            address = stripped.to_owned();
            use_tls = false;
        }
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
                use_tls,
                tls_server_name: {
                    let s = self.tls_server_name.trim().to_owned();
                    if s.is_empty() { None } else { Some(s) }
                },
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
    cert_prompt: Option<PendingCertDecision>,
    tls_message: Option<String>,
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
            cert_prompt: None,
            tls_message: None,
            echo_tx,
            echo_rx,
        }
    }
}

impl ConnectionSettingsDialog {
    pub fn show(&mut self, ctx: &egui::Context, entries: &mut Vec<Connection>) -> bool {
        // Drain completed echo results.
        while let Ok((idx, state)) = self.echo_rx.try_recv() {
            match state {
                EchoState::CertPrompt {
                    connection,
                    error,
                    diagnostics,
                } => {
                    self.echo_states.insert(idx, EchoState::Err(error.clone()));
                    self.cert_prompt = Some(PendingCertDecision {
                        idx,
                        connection,
                        error,
                        diagnostics,
                    });
                }
                other => {
                    self.echo_states.insert(idx, other);
                }
            }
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
        let cert_changed = self.show_cert_prompt(ctx, entries);
        changed || cert_changed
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
                                    Some(EchoState::CertPrompt { error, .. }) => {
                                        ui.label(
                                            egui::RichText::new("⚠ Cert")
                                                .color(egui::Color32::DARK_RED),
                                        )
                                        .on_hover_text(error);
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

        if ui.button("+ Add new connection").clicked() {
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

                        ui.label("Use TLS:");
                        ui.checkbox(&mut self.buffer.use_tls, "DIMSE over TLS");
                        ui.end_row();

                        if self.buffer.use_tls {
                            ui.label("TLS server name\n(optional):");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.buffer.tls_server_name)
                                    .hint_text("Hostname for certificate validation"),
                            );
                            ui.end_row();
                        }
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

        ui.separator();
        ui.label(egui::RichText::new("TLS trusted certificates (global)").strong());
        let trust_path = crate::backend::tls::trusted_certs_path();
        let trust_count = crate::backend::tls::count_trusted_certs().unwrap_or(0);
        ui.label(format!("Bundle: {}", trust_path.display()));
        ui.label(format!("Loaded certificates: {trust_count}"));
        if let Some(msg) = &self.tls_message {
            ui.label(msg);
        }
        ui.horizontal(|ui| {
            if ui.button("Import PEM/CRT").clicked() {
                let picked = rfd::FileDialog::new()
                    .add_filter("Certificates", &["pem", "crt", "cer"])
                    .pick_file();
                if let Some(path) = picked {
                    self.tls_message = match crate::backend::tls::import_pem_file(&path) {
                        Ok(count) => Some(format!("Imported {count} certificate(s) from {}", path.display())),
                        Err(e) => Some(format!("Import failed: {e}")),
                    };
                }
            }
            if ui.button("Clear local trust store").clicked() {
                self.tls_message = match crate::backend::tls::clear_trusted_certs() {
                    Ok(()) => Some("Cleared local trusted certificate bundle".to_owned()),
                    Err(e) => Some(format!("Clear failed: {e}")),
                };
            }
        });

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
                Err(msg) => {
                    if let Some(diagnostics) = diagnose_certificate(&conn, &msg) {
                        EchoState::CertPrompt {
                            connection: conn.clone(),
                            error: msg,
                            diagnostics,
                        }
                    } else {
                        EchoState::Err(msg)
                    }
                }
            };
            let _ = tx.send((idx, state));
        });
    }

    fn show_cert_prompt(&mut self, ctx: &egui::Context, entries: &mut [Connection]) -> bool {
        let Some(prompt) = self.cert_prompt.clone() else {
            return false;
        };

        let mut open = true;
        let action = crate::ui::tls_cert_dialog::show_tls_cert_dialog(
            ctx,
            &mut open,
            &prompt.diagnostics,
            &prompt.error,
            crate::ui::tls_cert_dialog::TlsCertDialogTexts {
                title: "Untrusted TLS Certificate",
                warning: "Connection attempted without trust. The certificate below was collected in unverified diagnostics mode.",
                warning_color: egui::Color32::DARK_RED,
                trust_label: "Trust & retry",
                cancel_label: "Cancel",
                min_width: 620.0,
                id_prefix: "settings",
            },
        );

        if matches!(action, crate::ui::tls_cert_dialog::TlsCertDialogAction::Trust) {
            let mut imported = 0usize;
            let mut last_error: Option<String> = None;
            let mut changed = false;

            for cert in &prompt.diagnostics.cert_chain_der {
                match crate::backend::tls::import_der_cert(cert) {
                    Ok(was_imported) => {
                        if was_imported {
                            imported += 1;
                        }
                    }
                    Err(e) => last_error = Some(e),
                }
            }

            let mut retry_conn = prompt.connection.clone();
            if let Connection::Dimse(cfg) = &mut retry_conn {
                let tls_name_empty = cfg
                    .tls_server_name
                    .as_deref()
                    .map(str::trim)
                    .map(|s| s.is_empty())
                    .unwrap_or(true);
                let host_is_ip = prompt.diagnostics.host.parse::<std::net::IpAddr>().is_ok();
                if tls_name_empty && host_is_ip {
                    if let Some(dns) = crate::backend::tls::first_dns_san(&prompt.diagnostics.info.sans) {
                        cfg.tls_server_name = Some(dns.to_owned());
                    }
                }
            } else if let Connection::DicomWeb(cfg) = &mut retry_conn {
                if let Ok(Some(rewritten)) = crate::backend::tls::apply_dicomweb_dns_san_fallback(
                    &cfg.address,
                    &prompt.diagnostics.host,
                    &prompt.diagnostics.info.sans,
                ) {
                    cfg.address = rewritten;
                }
            }
            let retry_due_to_cfg_change = retry_conn != prompt.connection;
            let can_retry = imported > 0 || retry_due_to_cfg_change || last_error.is_none();

            if prompt.idx < entries.len() {
                entries[prompt.idx] = retry_conn.clone();
                changed = true;
            }

            self.tls_message = if can_retry {
                self.spawn_echo(prompt.idx, retry_conn);
                if imported > 0 {
                    Some(format!(
                        "Trusted {imported} certificate(s) locally. Retrying connection test..."
                    ))
                } else if retry_due_to_cfg_change {
                    Some("Applied certificate hostname fallback. Retrying connection test...".to_owned())
                } else {
                    Some("Certificate already trusted. Retrying connection test...".to_owned())
                }
            } else {
                Some(format!(
                    "Could not trust certificate chain{}",
                    last_error
                        .as_deref()
                        .map(|e| format!(": {e}"))
                        .unwrap_or_default()
                ))
            };
            self.cert_prompt = None;
            changed
        } else if matches!(action, crate::ui::tls_cert_dialog::TlsCertDialogAction::Cancel) {
            self.cert_prompt = None;
            self.tls_message = Some("Certificate trust was cancelled".to_owned());
            false
        } else {
            false
        }
    }
}

fn diagnose_certificate(conn: &Connection, error: &str) -> Option<crate::backend::tls::CertDiagnostics> {
    match conn {
        Connection::DicomWeb(cfg) => {
            let is_https = cfg.address.trim_start().to_ascii_lowercase().starts_with("https://");
            if is_https
                || crate::backend::tls::looks_like_certificate_error(error)
                || crate::backend::tls::looks_like_tls_handshake_error(error)
            {
                crate::backend::tls::diagnose_https_certificate(&cfg.address).ok()
            } else {
                None
            }
        }
        Connection::Dimse(cfg) => {
            let dimse_tls_enabled = cfg.use_tls || cfg.address.starts_with("dimses://");
            if dimse_tls_enabled {
                crate::backend::tls::diagnose_dimse_certificate(
                    &cfg.address,
                    cfg.tls_server_name.as_deref(),
                )
                .ok()
            } else {
                None
            }
        }
        Connection::FileSystem(_) => None,
    }
}
