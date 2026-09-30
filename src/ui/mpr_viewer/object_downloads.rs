//! Progress lines for the RT objects a tab is still downloading
//! ([`MprViewer::object_downloads`]).

use super::MprViewer;

impl MprViewer {
    /// One line per RT object still arriving; nothing when none is. A filling
    /// bar when the server announced the size, otherwise a spinner beside the
    /// running byte count — an empty bar would read as "stuck". Keeps the
    /// frame repainting while any is shown.
    pub fn show_object_downloads(&self, ui: &mut egui::Ui) {
        if self.object_downloads.is_empty() {
            return;
        }
        for download in self.object_downloads.values() {
            match download.fraction() {
                Some(fraction) => {
                    ui.add(egui::ProgressBar::new(fraction).text(download.text()));
                }
                None => {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new());
                        ui.label(download.text());
                    });
                }
            }
        }
        ui.ctx().request_repaint();
    }
}
