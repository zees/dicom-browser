use egui::{Color32, RichText};

use super::DicomBrowserApp;
use super::recent_items::{RecentItem, RecentItemKind};

impl DicomBrowserApp {
    pub(super) fn show_recent_items_window(&mut self, ctx: &egui::Context) {
        let mut open = self.show_recent_items_dialog;
        let mut selected_item: Option<RecentItem> = None;
        egui::Window::new("Open Recent")
            .open(&mut open)
            .default_size([720.0, 420.0])
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Search:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.recent_items_search)
                            .desired_width(f32::INFINITY)
                            .hint_text("File name, path, patient, ID, modality, UID"),
                    );
                });
                ui.add_space(8.0);

                let Some(store) = self.recent_items.as_ref() else {
                    let message = self
                        .recent_items_error
                        .as_deref()
                        .unwrap_or("Recent items are currently unavailable.");
                    ui.label(RichText::new(message).color(Color32::from_rgb(200, 80, 80)));
                    return;
                };

                let items = match store.query(&self.recent_items_search, 100) {
                    Ok(items) => items,
                    Err(error) => {
                        ui.label(RichText::new(error).color(Color32::from_rgb(200, 80, 80)));
                        return;
                    }
                };

                if items.is_empty() {
                    ui.centered_and_justified(|ui| {
                        ui.label(
                            RichText::new("No recent items found")
                                .italics()
                                .color(Color32::GRAY),
                        );
                    });
                    return;
                }

                egui::ScrollArea::vertical()
                    .id_salt("recent_items_scroll")
                    .show(ui, |ui| {
                        for item in &items {
                            let selected = self.recent_items_selected.as_deref() == Some(item.locator.as_str());
                            ui.group(|ui| {
                                ui.horizontal(|ui| {
                                    let response = ui
                                        .selectable_label(selected, &item.display_name)
                                        .on_hover_text(item.details());
                                    if response.clicked() {
                                        self.recent_items_selected = Some(item.locator.clone());
                                    }
                                    if response.double_clicked() && item.exists() {
                                        selected_item = Some(item.clone());
                                    }
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        ui.label(
                                            RichText::new(item.opened_at_label())
                                                .small()
                                                .color(Color32::from_gray(160)),
                                        );
                                    });
                                });
                                if !item.subtitle().is_empty() {
                                    ui.label(RichText::new(item.subtitle()).small().color(Color32::from_gray(180)));
                                }
                                ui.label(
                                    RichText::new(&item.locator)
                                        .small()
                                        .monospace()
                                        .color(Color32::from_gray(140)),
                                );
                                if !item.exists() {
                                    ui.label(
                                        RichText::new("Missing")
                                            .small()
                                            .color(Color32::from_rgb(220, 140, 80)),
                                    );
                                }
                            });
                            ui.add_space(4.0);
                        }
                    });

                if let Some(locator) = self.recent_items_selected.as_deref() {
                    if let Some(item) = items.iter().find(|item| item.locator == locator) {
                        ui.separator();
                        let can_open = item.exists();
                        if ui
                            .add_enabled(can_open, egui::Button::new("Open Selected"))
                            .clicked()
                        {
                            selected_item = Some(item.clone());
                        }
                    }
                }
            });
        self.show_recent_items_dialog = open;

        if let Some(item) = selected_item {
            self.open_recent_item(item);
            self.show_recent_items_dialog = false;
        }
    }

    fn open_recent_item(&mut self, item: RecentItem) {
        match item.kind {
            RecentItemKind::LocalFile | RecentItemKind::LocalFolder => {
                if let Some(path) = item.local_path() {
                    self.process_local_paths(vec![path]);
                }
            }
            RecentItemKind::ServerAddress => {
                self.address_bar.current = item.locator.clone();
                self.address_bar.editing = item.locator.clone();
                self.connect_to_address();
            }
            RecentItemKind::DicomwebUrl => {
                self.status = "Reopening DICOMWeb recent items is not implemented yet.".to_owned();
            }
        }
    }
}
