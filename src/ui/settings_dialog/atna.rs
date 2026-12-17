//! The *ATNA / Audit* settings page (plan-70 §2): repository or OTLP
//! collector, identity, audit source, a Test button and the live status of
//! the audit trail.

use std::sync::mpsc::{Receiver, TryRecvError, channel};

use egui::{Color32, ComboBox, Grid, RichText, TextEdit};

use crate::audit::LinkState;
use crate::config::{AtnaSettings, AuditTransport};

/// The page's state; `settings` is what Apply saves.
#[derive(Default)]
pub(super) struct AtnaPage {
    pub settings: AtnaSettings,
    port_text: String,
    cap_text: String,
    test: Option<Receiver<Result<String, String>>>,
    test_result: Option<Result<String, String>>,
}

impl AtnaPage {
    pub fn load(&mut self, s: &AtnaSettings) {
        self.settings = s.clone();
        self.port_text = s.arr_port.to_string();
        self.cap_text = s.queue_cap.to_string();
        self.test = None;
        self.test_result = None;
    }

    /// Draw the page; `true` when a setting changed.
    pub fn show(&mut self, ui: &mut egui::Ui) -> bool {
        let mut changed = false;
        let s = &mut self.settings;

        changed |= ui
            .checkbox(&mut s.enabled, "ATNA mode: record an audit trail")
            .changed();
        ui.label(
            RichText::new(
                "Sends DICOM audit messages (PS3.15 A.5) to an Audit Record Repository over \
                 syslog, or to an OpenTelemetry collector over OTLP. Messages are kept in audit_queue.db in the configuration folder \
                 until the repository has them; the file names patients.",
            )
            .small()
            .color(Color32::from_gray(160)),
        );
        ui.add_space(6.0);

        Grid::new("atna_settings_grid")
            .num_columns(2)
            .spacing([8.0, 6.0])
            .show(ui, |ui| {
                ui.label("Transport:");
                let before = s.transport;
                ComboBox::from_id_salt("atna_transport_combo")
                    .selected_text(s.transport.label())
                    .show_ui(ui, |ui| {
                        for t in [
                            AuditTransport::Tls,
                            AuditTransport::Udp,
                            AuditTransport::Otlp,
                        ] {
                            ui.selectable_value(&mut s.transport, t, t.label());
                        }
                    });
                if s.transport != before {
                    // Follow the transport's well-known port unless the user
                    // chose another one.
                    let well_known = [AuditTransport::Tls, AuditTransport::Udp]
                        .iter()
                        .any(|t| t.default_port() == Some(s.arr_port));
                    if well_known && let Some(port) = s.transport.default_port() {
                        s.arr_port = port;
                        self.port_text = port.to_string();
                    }
                    changed = true;
                }
                ui.end_row();

                if s.transport.is_syslog() {
                    ui.label("Repository host:");
                    changed |= ui
                        .add(TextEdit::singleline(&mut s.arr_host).desired_width(260.0))
                        .changed();
                    ui.end_row();

                    ui.label("Port:");
                    if ui
                        .add(TextEdit::singleline(&mut self.port_text).desired_width(80.0))
                        .changed()
                        && let Ok(p) = self.port_text.trim().parse::<u16>()
                        && p != 0
                    {
                        s.arr_port = p;
                        changed = true;
                    }
                    ui.end_row();
                } else {
                    ui.label("Collector endpoint:");
                    changed |= optional_text(ui, &mut s.otlp_endpoint, "https://collector:4318");
                    ui.end_row();
                }

                ui.label("Client certificate:");
                changed |= path_row(ui, "atna_cert", &mut s.tls_client_cert);
                ui.end_row();

                ui.label("Client key\n(optional):");
                changed |= path_row(ui, "atna_key", &mut s.tls_client_key);
                ui.end_row();

                ui.label("Audit source ID:");
                changed |= optional_text(
                    ui,
                    &mut s.audit_source_id,
                    &crate::os_identity::workstation_name(),
                );
                ui.end_row();

                ui.label("Enterprise site ID:");
                changed |= optional_text(ui, &mut s.enterprise_site_id, "");
                ui.end_row();

                ui.label("Syslog MSGID:");
                changed |= ui
                    .add(TextEdit::singleline(&mut s.msgid).desired_width(160.0))
                    .on_hover_text("ITI TF-2 §3.20.4.1.2 prescribes IHE+RFC-3881.")
                    .changed();
                ui.end_row();

                ui.label("Queue limit:");
                if ui
                    .add(TextEdit::singleline(&mut self.cap_text).desired_width(80.0))
                    .on_hover_text(
                        "Messages kept while the repository is unreachable. Beyond it the \
                         oldest are dropped, and the drop is reported once it is reachable.",
                    )
                    .changed()
                    && let Ok(n) = self.cap_text.trim().parse::<u64>()
                    && n > 0
                {
                    s.queue_cap = n;
                    changed = true;
                }
                ui.end_row();
            });

        if s.enabled {
            for p in s.problems() {
                ui.colored_label(Color32::from_rgb(230, 120, 80), p);
            }
        }
        if s.transport == AuditTransport::Otlp {
            ui.label(
                RichText::new(
                    "Records go to {endpoint}/v1/logs over https with the client certificate \
                     above; the collector forwards them (for example to an ARR over syslog). \
                     OTLP is not an ITI-20 transport: a site-specific alternative.",
                )
                .small()
                .color(Color32::from_gray(160)),
            );
        }
        if s.transport == AuditTransport::Udp {
            ui.label(
                RichText::new(
                    "UDP is unprotected and unauthenticated, and messages longer than about \
                     1 KB may be truncated by the repository.",
                )
                .small()
                .color(Color32::from_rgb(230, 170, 80)),
            );
        }

        ui.add_space(6.0);
        self.show_test(ui);
        ui.add_space(6.0);
        show_status(ui);
        changed
    }

    fn show_test(&mut self, ui: &mut egui::Ui) {
        if let Some(rx) = &self.test {
            match rx.try_recv() {
                Ok(result) => {
                    self.test_result = Some(result);
                    self.test = None;
                }
                Err(TryRecvError::Disconnected) => {
                    self.test_result = Some(Err("the test stopped unexpectedly".to_owned()));
                    self.test = None;
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        ui.horizontal(|ui| {
            let running = self.test.is_some();
            if ui
                .add_enabled(
                    !running && self.settings.destination_configured(),
                    egui::Button::new("Test"),
                )
                .on_hover_text(
                    "Send one Application Activity message to the repository (or collector) \
                     with the settings above (applied or not). It does not go through the \
                     queue.",
                )
                .clicked()
            {
                let settings = self.settings.clone();
                let (tx, rx) = channel();
                let ctx = ui.ctx().clone();
                std::thread::Builder::new()
                    .name("audit-test".to_owned())
                    .spawn(move || {
                        let _ = tx.send(crate::audit::send_test(&settings));
                        ctx.request_repaint();
                    })
                    .ok();
                self.test = Some(rx);
                self.test_result = None;
            }
            if running {
                ui.spinner();
            }
        });
        match &self.test_result {
            Some(Ok(msg)) => {
                ui.colored_label(Color32::from_rgb(120, 200, 120), msg);
            }
            Some(Err(e)) => {
                ui.colored_label(Color32::from_rgb(230, 100, 90), e);
            }
            None => {}
        }
    }
}

/// The audit trail as it runs now (applied settings, not the page's).
fn show_status(ui: &mut egui::Ui) {
    let Some(st) = crate::audit::status() else {
        return;
    };
    let link = match &st.link {
        LinkState::Idle => "idle".to_owned(),
        LinkState::Connected => "connected".to_owned(),
        LinkState::Failing(e) => format!("failing: {e}"),
        LinkState::NotConfigured => "no repository configured".to_owned(),
    };
    ui.label(
        RichText::new(format!(
            "Now: ATNA mode {}; repository {link}; {} message(s) queued",
            if st.enabled { "on" } else { "off" },
            st.backlog
        ))
        .small(),
    );
    if st.dropped > 0 {
        ui.colored_label(
            Color32::from_rgb(230, 100, 90),
            format!(
                "{} audit message(s) were dropped because the queue was full; this is \
                 reported to the repository once it is reachable.",
                st.dropped
            ),
        );
    }
}

/// A path field with a Browse button; empty means `None`.
pub(super) fn path_row(ui: &mut egui::Ui, id: &str, value: &mut Option<String>) -> bool {
    let mut changed = false;
    ui.push_id(id, |ui| {
        ui.horizontal(|ui| {
            changed |= optional_text(ui, value, "");
            if ui.button("Browse…").clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .add_filter("PEM", &["pem", "crt", "cer", "key"])
                    .pick_file()
            {
                *value = Some(path.display().to_string());
                changed = true;
            }
        });
    });
    changed
}

/// A text field for an optional setting: blank stores `None`.
pub(super) fn optional_text(ui: &mut egui::Ui, value: &mut Option<String>, hint: &str) -> bool {
    let mut text = value.clone().unwrap_or_default();
    let resp = ui.add(
        TextEdit::singleline(&mut text)
            .hint_text(hint)
            .desired_width(260.0),
    );
    if resp.changed() {
        *value = (!text.trim().is_empty()).then_some(text);
        true
    } else {
        false
    }
}
