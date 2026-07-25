//! Save-Workspace dialog and the Replace-vs-Merge prompt shown on load.

use super::DicomBrowserApp;
use crate::app::workspace_restore::RestoreMode;

impl DicomBrowserApp {
    pub(super) fn render_workspace_dialogs(&mut self, ui: &egui::Ui) {
        self.render_workspace_save_dialog(ui);
        self.render_workspace_load_prompt(ui);
    }

    fn render_workspace_save_dialog(&mut self, ui: &egui::Ui) {
        if !self.show_workspace_save {
            return;
        }
        let mut open = self.show_workspace_save;
        let mut save_clicked = false;
        egui::Window::new("Save Workspace")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ui.ctx(), |ui| {
                egui::Grid::new("workspace_save_grid")
                    .num_columns(2)
                    .spacing([8.0, 6.0])
                    .show(ui, |ui| {
                        ui.label("Name");
                        ui.text_edit_singleline(&mut self.workspace_save_name);
                        ui.end_row();
                        ui.label("Description");
                        ui.add(
                            egui::TextEdit::multiline(&mut self.workspace_save_description)
                                .desired_rows(3)
                                .desired_width(260.0),
                        );
                        ui.end_row();
                    });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let can_save = !self.workspace_save_name.trim().is_empty();
                    if ui
                        .add_enabled(can_save, egui::Button::new("Save"))
                        .clicked()
                    {
                        save_clicked = true;
                    }
                    if ui.button("Cancel").clicked() {
                        self.show_workspace_save = false;
                    }
                });
            });
        // `open` is cleared when the window's [x] is used.
        if !open {
            self.show_workspace_save = false;
        }
        if save_clicked {
            self.commit_save_workspace();
        }
    }

    fn render_workspace_load_prompt(&mut self, ui: &egui::Ui) {
        if self.workspace_load_pending.is_none() {
            return;
        }
        let (name, description, tab_count, saved) = self
            .workspace_load_pending
            .as_ref()
            .map(|(_, ws)| {
                (
                    ws.name.clone(),
                    ws.description.clone().unwrap_or_default(),
                    ws.tabs.len(),
                    ws.saved.clone(),
                )
            })
            .unwrap();

        let mut choice: Option<Option<RestoreMode>> = None; // Some(None) = cancel
        egui::Window::new("Load Workspace")
            .collapsible(false)
            .resizable(false)
            .show(ui.ctx(), |ui| {
                ui.heading(&name);
                if !saved.is_empty() {
                    ui.label(egui::RichText::new(format!("Saved {saved}")).weak());
                }
                if !description.is_empty() {
                    ui.add_space(4.0);
                    ui.label(&description);
                }
                ui.add_space(4.0);
                ui.label(format!("{tab_count} viewer tab(s)"));
                ui.separator();
                ui.label("Replace the current session, or merge these tabs into it?");
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("Replace").clicked() {
                        choice = Some(Some(RestoreMode::Replace));
                    }
                    if ui.button("Merge").clicked() {
                        choice = Some(Some(RestoreMode::Merge));
                    }
                    if ui.button("Cancel").clicked() {
                        choice = Some(None);
                    }
                });
            });

        match choice {
            Some(Some(mode)) => {
                let ctx = ui.ctx().clone();
                self.finish_load_workspace(mode, &ctx);
            }
            Some(None) => {
                self.workspace_load_pending = None;
            }
            None => {}
        }
    }
}
