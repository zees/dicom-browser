mod browser_body;
mod frame;
mod settings_apply;
mod tab_actions;
mod viewer_area;
mod workspace_dialogs;

use super::DicomBrowserApp;

impl eframe::App for DicomBrowserApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // ── Splash screen ─────────────────────────────────────────────────────
        if let Some(start) = self.splash_start {
            let elapsed = start.elapsed();
            const SPLASH_DURATION: f32 = 3.0;
            if elapsed.as_secs_f32() < SPLASH_DURATION {
                crate::ui::splash::show_splash(
                    ui,
                    elapsed.as_secs_f32() / SPLASH_DURATION,
                    self.logo_texture.as_ref(),
                );
                ui.ctx().request_repaint();
                return;
            } else {
                self.splash_start = None;
            }
        }

        self.frame_housekeeping(ui);
        self.menu_bar(ui);
        self.dialogs(ui);
        self.side_panels(ui);
        self.central_area(ui);
        self.trans_move_window(ui);
    }
}
