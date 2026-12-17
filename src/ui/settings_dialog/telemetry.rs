//! The *Telemetry* settings page (plan-86 §3.3): optional OTLP export of
//! logs and spans to an OpenTelemetry collector. Read at startup, like the
//! log level.

use std::collections::BTreeMap;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use egui::{Color32, ComboBox, Grid, RichText, TextEdit};

use super::atna::{optional_text, path_row};
use crate::config::{LogLevel, TelemetrySettings};

/// The page's state; `settings` is what Apply saves.
#[derive(Default)]
pub(super) struct TelemetryPage {
    pub settings: TelemetrySettings,
    /// One `Name: value` per line; parsed into `settings.headers` on edit.
    headers_text: String,
    /// Changed since the dialog opened: shows the "next startup" hint.
    pub changed: bool,
    test: Option<Receiver<Result<String, String>>>,
    test_result: Option<Result<String, String>>,
}

impl TelemetryPage {
    pub fn load(&mut self, s: &TelemetrySettings) {
        self.settings = s.clone();
        self.headers_text = s
            .headers
            .iter()
            .map(|(k, v)| format!("{k}: {v}"))
            .collect::<Vec<_>>()
            .join("\n");
        self.changed = false;
        self.test = None;
        self.test_result = None;
    }

    /// Draw the page; `true` when a setting changed.
    pub fn show(&mut self, ui: &mut egui::Ui) -> bool {
        let mut changed = false;
        ui.label(
            RichText::new(
                "Sends this application's log records and spans to an OpenTelemetry \
                 collector over OTLP/HTTP, in addition to the log file. Log messages go \
                 out as written, so the collector must be one the site trusts with them. \
                 Audit messages never go this way (see ATNA / Audit).",
            )
            .small()
            .color(Color32::from_gray(160)),
        );
        if !cfg!(feature = "otlp") {
            ui.colored_label(
                Color32::from_rgb(230, 170, 80),
                "This build has no OTLP export: these settings are kept but ignored.",
            );
        }
        ui.add_space(6.0);

        let s = &mut self.settings;
        Grid::new("telemetry_settings_grid")
            .num_columns(2)
            .spacing([8.0, 6.0])
            .show(ui, |ui| {
                ui.label("Collector:");
                changed |= optional_text(ui, &mut s.otlp_endpoint, "https://otel.example:4318");
                ui.end_row();

                if let Some(endpoint) = s.endpoint() {
                    ui.label("");
                    match crate::logging::otlp::otlp_endpoint_policy(endpoint, true) {
                        Ok(_) => ui.label(
                            RichText::new("Sends to /v1/logs and /v1/traces under this URL.")
                                .small()
                                .weak(),
                        ),
                        Err(e) => ui.colored_label(Color32::from_rgb(230, 100, 90), e),
                    };
                    ui.end_row();
                }

                ui.label("Export:");
                ui.horizontal(|ui| {
                    changed |= ui.checkbox(&mut s.export_logs, "Log records").changed();
                    changed |= ui.checkbox(&mut s.export_traces, "Spans").changed();
                });
                ui.end_row();

                ui.label("Level:");
                let before = s.level;
                ComboBox::from_id_salt("telemetry_level_combo")
                    .selected_text(s.level.label())
                    .show_ui(ui, |ui| {
                        for lvl in [
                            LogLevel::Error,
                            LogLevel::Warn,
                            LogLevel::Info,
                            LogLevel::Debug,
                            LogLevel::Trace,
                        ] {
                            ui.selectable_value(&mut s.level, lvl, lvl.label());
                        }
                    })
                    .response
                    .on_hover_text(
                        "For this application's own records. dicom-rs is exported at Warn \
                         and other libraries at Error, as in the log file.",
                    );
                changed |= s.level != before;
                ui.end_row();

                ui.label("Client certificate\n(optional):");
                changed |= path_row(ui, "telemetry_cert", &mut s.tls_client_cert);
                ui.end_row();

                ui.label("Client key\n(optional):");
                changed |= path_row(ui, "telemetry_key", &mut s.tls_client_key);
                ui.end_row();

                ui.label("HTTP headers\n(optional):");
                let resp = ui
                    .add(
                        TextEdit::multiline(&mut self.headers_text)
                            .hint_text("X-Tenant: site-a")
                            .desired_rows(2)
                            .desired_width(260.0),
                    )
                    .on_hover_text(
                        "One \"Name: value\" per line, sent with every export request \
                         (a tenant or API-key header some collectors need). Stored in \
                         settings.toml.",
                    );
                if resp.changed() {
                    s.headers = parse_headers(&self.headers_text);
                    changed = true;
                }
                ui.end_row();
            });

        let bad = bad_header_lines(&self.headers_text);
        if !bad.is_empty() {
            ui.colored_label(
                Color32::from_rgb(230, 120, 80),
                format!("Ignored (no \"Name: value\"): {}", bad.join(", ")),
            );
        }

        ui.add_space(6.0);
        self.show_test(ui);
        if changed {
            self.changed = true;
        }
        if self.changed {
            ui.label(
                RichText::new("Telemetry changes take effect on next startup.")
                    .small()
                    .italics(),
            );
        }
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
                    !running && self.settings.endpoint().is_some(),
                    egui::Button::new("Test"),
                )
                .on_hover_text(
                    "Send an empty export request to the collector with the settings above \
                     (applied or not). It checks the URL, TLS, the certificate and the \
                     headers, and adds no records.",
                )
                .clicked()
            {
                let settings = self.settings.clone();
                let (tx, rx) = channel();
                let ctx = ui.ctx().clone();
                std::thread::Builder::new()
                    .name("otlp-test".to_owned())
                    .spawn(move || {
                        let _ = tx.send(crate::logging::otlp::probe(&settings));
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

/// `Name: value` lines (or `Name=value`) into headers; blank and malformed
/// lines are skipped ([`bad_header_lines`] names the malformed ones).
fn parse_headers(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(split_header)
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

fn bad_header_lines(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && split_header(l).is_none())
        .map(str::to_owned)
        .collect()
}

fn split_header(line: &str) -> Option<(&str, &str)> {
    let (name, value) = line.split_once(':').or_else(|| line.split_once('='))?;
    let (name, value) = (name.trim(), value.trim());
    let valid_name = !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b));
    (valid_name && !value.is_empty()).then_some((name, value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_lines_parse_and_bad_ones_are_named() {
        let text = "X-Tenant: site-a\n\nAuthorization = Bearer abc\nno separator\n: empty\n";
        let h = parse_headers(text);
        assert_eq!(h.len(), 2);
        assert_eq!(h["X-Tenant"], "site-a");
        assert_eq!(h["Authorization"], "Bearer abc");
        assert_eq!(bad_header_lines(text), ["no separator", ": empty"]);
    }
}
