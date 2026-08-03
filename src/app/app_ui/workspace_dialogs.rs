//! The Workspaces menu and its dialogs: Save, self-contained Export (`.dwz`)
//! with its progress window, and the Replace-vs-Merge prompt shown on load.

use rfd::FileDialog;

use super::DicomBrowserApp;
use crate::app::workspace_export::DWZ_EXT;
use crate::app::workspace_restore::RestoreMode;

impl DicomBrowserApp {
    /// The top-level "Workspaces" menu: everything that saves, exports or
    /// re-opens a session lives here rather than under File.
    pub(super) fn show_workspaces_menu(&mut self, ui: &mut egui::Ui) {
        ui.menu_button("Workspaces", |ui| {
            if ui
                .button("Save Workspace...")
                .on_hover_text("Save a recipe (JSON). Loading it re-fetches from the archives.")
                .clicked()
            {
                self.open_save_workspace_dialog();
                ui.close();
            }
            if ui.button("Load Workspace...").clicked() {
                let dir = crate::workspace::workspaces_dir();
                let _ = std::fs::create_dir_all(&dir);
                if let Some(path) = FileDialog::new()
                    .add_filter("Workspace", &["json", DWZ_EXT])
                    .set_directory(&dir)
                    .pick_file()
                {
                    self.begin_load_workspace(path);
                }
                ui.close();
            }
            ui.menu_button("Recent Workspaces", |ui| {
                if self.recent_workspaces.is_empty() {
                    ui.add_enabled(false, egui::Button::new("(none)"));
                } else {
                    let recents = self.recent_workspaces.clone();
                    for rw in &recents {
                        if ui.button(&rw.name).on_hover_text(&rw.path).clicked() {
                            self.begin_load_workspace(rw.path.clone().into());
                            ui.close();
                        }
                    }
                }
            });
            ui.separator();
            if ui
                .button("Export Self-contained Workspace (.dwz)...")
                .on_hover_text(
                    "Bundle the recipe together with every DICOM file it needs, so it \
                     re-opens without the original archives.",
                )
                .clicked()
            {
                self.open_export_workspace_dialog(None);
                ui.close();
            }
            // Exporting a single patient is scoped to a patient tab, so it lives
            // on that tab's context menu (`tabs/patient_tab_strip.rs`) rather
            // than here, where there would be nothing to scope it to.
        });
    }

    pub(super) fn render_workspace_dialogs(&mut self, ui: &egui::Ui) {
        self.render_workspace_save_dialog(ui);
        self.render_workspace_export_dialog(ui);
        self.render_workspace_export_progress(ui);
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

    /// Name/description for a `.dwz` export, plus the scope it will cover and
    /// the plain statement that nothing is de-identified.
    fn render_workspace_export_dialog(&mut self, ui: &egui::Ui) {
        let Some(dialog) = self.workspace_export.as_mut() else {
            return;
        };
        let scope_line = match &dialog.scope {
            Some(tag) => {
                let name = crate::ui::tree_view::format_person_name(&tag.name);
                let who = if name.is_empty() {
                    tag.id.trim().to_owned()
                } else {
                    name
                };
                format!("Scope: the Viewer tabs of {who}")
            }
            None => "Scope: the whole session — every open Viewer tab".to_owned(),
        };

        let mut open = true;
        let mut export_clicked = false;
        let mut cancel_clicked = false;
        egui::Window::new("Export Self-contained Workspace")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ui.ctx(), |ui| {
                ui.label(scope_line);
                ui.add_space(6.0);
                egui::Grid::new("workspace_export_grid")
                    .num_columns(2)
                    .spacing([8.0, 6.0])
                    .show(ui, |ui| {
                        ui.label("Name");
                        ui.text_edit_singleline(&mut dialog.name);
                        ui.end_row();
                        ui.label("Description");
                        ui.add(
                            egui::TextEdit::multiline(&mut dialog.description)
                                .desired_rows(3)
                                .desired_width(280.0),
                        );
                        ui.end_row();
                    });
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new(
                        "The archive bundles every DICOM instance this session loaded, copied \
                         verbatim — there is no de-identification, and the recipe itself stores \
                         patient name, ID, birth date and sex.",
                    )
                    .weak(),
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let can_export = !dialog.name.trim().is_empty();
                    if ui
                        .add_enabled(can_export, egui::Button::new("Export..."))
                        .clicked()
                    {
                        export_clicked = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel_clicked = true;
                    }
                });
            });

        if export_clicked {
            let ctx = ui.ctx().clone();
            self.commit_export_workspace(&ctx);
        } else if cancel_clicked || !open {
            self.workspace_export = None;
        }
    }

    /// Progress of the running export; stays up with a Close button once the
    /// archive is written (or the export failed), so the result is readable.
    fn render_workspace_export_progress(&mut self, ui: &egui::Ui) {
        self.poll_workspace_export(ui.ctx());
        let Some(progress) = self.workspace_export_progress.as_ref() else {
            return;
        };
        let mut close = false;
        egui::Window::new("Exporting Workspace")
            .collapsible(false)
            .resizable(false)
            .show(ui.ctx(), |ui| {
                match progress.outcome() {
                    None => {
                        ui.label(progress.label());
                        let (done, total) = progress.counts();
                        let bar = match progress.fraction() {
                            Some(f) => egui::ProgressBar::new(f).text(format!("{done} / {total}")),
                            None => egui::ProgressBar::new(0.0).animate(true),
                        };
                        ui.add(bar);
                    }
                    Some(Ok(path)) => {
                        ui.label(format!("Wrote {}", path.display()));
                    }
                    Some(Err(e)) => {
                        ui.colored_label(egui::Color32::LIGHT_RED, e);
                    }
                }
                if !progress.skipped().is_empty() {
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(format!(
                            "Outside this patient, not exported: {}",
                            progress.skipped().join("; ")
                        ))
                        .weak(),
                    );
                }
                if progress.outcome().is_some() {
                    ui.add_space(6.0);
                    if ui.button("Close").clicked() {
                        close = true;
                    }
                }
            });
        if close {
            self.workspace_export_progress = None;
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
        let is_bundle = self.workspace_load_bundle.is_some();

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
                if is_bundle {
                    ui.label(
                        egui::RichText::new(
                            "Self-contained archive — restored from its own bundled DICOM, \
                             without contacting any archive.",
                        )
                        .weak(),
                    );
                }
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
            Some(None) => self.cancel_load_workspace(),
            None => {}
        }
    }
}
