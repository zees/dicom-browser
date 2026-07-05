use super::DicomBrowserApp;
use super::TlsCertPromptState;

impl DicomBrowserApp {
    pub(super) fn try_open_tls_prompt_for_current_error(&mut self, error: &str) -> bool {
        if self.tls_cert_prompt.is_some() {
            return true;
        }

        let resolved =
            crate::backend::resolve_address(&self.address_bar.current, &self.address_bar.history);
        let likely_cert_problem = crate::backend::tls::looks_like_certificate_error(error);
        let likely_tls_problem = crate::backend::tls::looks_like_tls_handshake_error(error);

        let should_probe = match &resolved.connection {
            crate::config::Connection::DicomWeb(cfg) => {
                let is_https = cfg
                    .address
                    .trim_start()
                    .to_ascii_lowercase()
                    .starts_with("https://");
                is_https || likely_cert_problem || likely_tls_problem
            }
            crate::config::Connection::Fhir(cfg) => {
                let is_https = cfg
                    .address
                    .trim_start()
                    .to_ascii_lowercase()
                    .starts_with("https://");
                is_https || likely_cert_problem || likely_tls_problem
            }
            crate::config::Connection::Dimse(cfg) => {
                let dimse_tls_enabled = cfg.use_tls || cfg.address.starts_with("dimses://");
                if dimse_tls_enabled {
                    true
                } else {
                    likely_cert_problem || likely_tls_problem
                }
            }
            crate::config::Connection::FileSystem(_) => false,
        };
        if !should_probe {
            return false;
        }

        let diagnostics = match resolved.connection {
            crate::config::Connection::DicomWeb(cfg) => {
                crate::backend::tls::diagnose_https_certificate(&cfg.address).ok()
            }
            crate::config::Connection::Fhir(cfg) => {
                crate::backend::tls::diagnose_https_certificate(&cfg.address).ok()
            }
            crate::config::Connection::Dimse(cfg) => {
                crate::backend::tls::diagnose_dimse_certificate(
                    &cfg.address,
                    cfg.tls_server_name.as_deref(),
                )
                .ok()
            }
            crate::config::Connection::FileSystem(_) => None,
        };

        if let Some(diag) = diagnostics {
            self.tls_cert_prompt = Some(TlsCertPromptState {
                diagnostics: diag,
                error: error.to_owned(),
            });
            self.status =
                "TLS certificate validation failed. Review certificate details before trusting."
                    .to_owned();
            true
        } else {
            false
        }
    }

    pub(super) fn show_tls_cert_prompt(&mut self, ctx: &egui::Context) {
        let Some(prompt) = self.tls_cert_prompt.clone() else {
            return;
        };

        let mut open = true;
        let action = crate::ui::tls_cert_dialog::show_tls_cert_dialog(
            ctx,
            &mut open,
            &prompt.diagnostics,
            &prompt.error,
            crate::ui::tls_cert_dialog::TlsCertDialogTexts {
                title: "Untrusted TLS Certificate",
                warning: "Certificate was collected using unverified diagnostics mode.",
                warning_color: egui::Color32::DARK_RED,
                trust_label: "Trust & reconnect",
                cancel_label: "Cancel",
                min_width: 640.0,
                id_prefix: "app",
            },
        );

        if matches!(
            action,
            crate::ui::tls_cert_dialog::TlsCertDialogAction::Trust
        ) {
            let current_conn = self
                .address_bar
                .history
                .iter()
                .find(|c| c.address() == self.address_bar.current)
                .cloned()
                .unwrap_or_else(|| {
                    crate::backend::default_connection_for_address(&self.address_bar.current)
                });

            let result = crate::backend::tls::apply_cert_trust(current_conn, &prompt.diagnostics);

            if let Some(entry) = self
                .address_bar
                .history
                .iter_mut()
                .find(|c| c.address() == self.address_bar.current)
            {
                *entry = result.connection.clone();
            }
            if result.address_rewritten
                && let crate::config::Connection::DicomWeb(cfg) = &result.connection
                && self.address_bar.current.starts_with("https://")
            {
                self.address_bar.current = cfg.address.clone();
                self.address_bar.editing = cfg.address.clone();
            }

            self.persist_address_history();
            self.status = result.status_message("Reconnecting...");
            self.tls_cert_prompt = None;
            if result.can_proceed() {
                self.connect_to_address();
            }
        } else if matches!(
            action,
            crate::ui::tls_cert_dialog::TlsCertDialogAction::Cancel
        ) {
            self.tls_cert_prompt = None;
            self.status = "Certificate trust was cancelled".to_owned();
        }
    }
}
