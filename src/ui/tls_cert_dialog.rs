use egui::{Color32, Context};

pub enum TlsCertDialogAction {
    None,
    Trust,
    Cancel,
}

pub struct TlsCertDialogTexts<'a> {
    pub title: &'a str,
    pub warning: &'a str,
    pub warning_color: Color32,
    pub trust_label: &'a str,
    pub cancel_label: &'a str,
    pub min_width: f32,
    pub id_prefix: &'a str,
}

pub fn show_tls_cert_dialog(
    ctx: &Context,
    open: &mut bool,
    diagnostics: &crate::backend::tls::CertDiagnostics,
    error: &str,
    texts: TlsCertDialogTexts<'_>,
) -> TlsCertDialogAction {
    let mut action = TlsCertDialogAction::None;

    egui::Window::new(texts.title)
        .open(open)
        .resizable(true)
        .min_width(texts.min_width)
        .show(ctx, |ui| {
            ui.colored_label(texts.warning_color, texts.warning);
            ui.label("Verify the fingerprint out-of-band before trusting this certificate.");
            ui.separator();

            ui.label(format!(
                "Endpoint: {}:{}",
                diagnostics.host, diagnostics.port
            ));

            if diagnostics.info.is_self_signed {
                ui.colored_label(
                    texts.warning_color,
                    "Self-signed certificate detected (Subject == Issuer)",
                );
            }

            egui::Grid::new(format!("{}_tls_cert_details", texts.id_prefix))
                .num_columns(2)
                .spacing([10.0, 4.0])
                .show(ui, |ui| {
                    ui.label("Subject:");
                    ui.label(&diagnostics.info.subject);
                    ui.end_row();

                    ui.label("Issuer:");
                    ui.label(&diagnostics.info.issuer);
                    ui.end_row();

                    ui.label("Valid from:");
                    ui.label(&diagnostics.info.not_before);
                    ui.end_row();

                    ui.label("Valid until:");
                    ui.label(&diagnostics.info.not_after);
                    ui.end_row();

                    ui.label("SHA-256 fingerprint:");
                    ui.add(egui::Label::new(
                        egui::RichText::new(&diagnostics.info.fingerprint_sha256)
                            .monospace()
                            .small(),
                    ));
                    ui.end_row();
                });

            if !diagnostics.info.sans.is_empty() {
                ui.separator();
                ui.label("Subject Alternative Names:");
                for san in &diagnostics.info.sans {
                    ui.label(format!("- {san}"));
                }
            }

            ui.separator();
            ui.label(format!("Original error: {error}"));

            ui.horizontal(|ui| {
                if ui.button(texts.trust_label).clicked() {
                    action = TlsCertDialogAction::Trust;
                }
                if ui.button(texts.cancel_label).clicked() {
                    action = TlsCertDialogAction::Cancel;
                }
            });
        });

    if !*open && matches!(action, TlsCertDialogAction::None) {
        TlsCertDialogAction::Cancel
    } else {
        action
    }
}
