//! "Open Recent" dialog — pure rendering.
//!
//! The store query and the act of reopening an item are orchestration and stay
//! in `app`. This module only renders the window over a borrowed view model and
//! reports which entry the user activated, so `ui` never needs to name the
//! app-private `RecentItem`/`RecentItemsStore` types.

use egui::{Color32, RichText};

/// One recent entry, flattened to the strings/flags the list needs.
pub struct RecentEntryView<'a> {
    pub display_name: &'a str,
    pub details: String,
    pub subtitle: String,
    pub locator: &'a str,
    pub opened_at_label: String,
    pub exists: bool,
}

/// What the caller resolved before rendering: either a usable list, a query
/// error, or the store being unavailable.
pub enum RecentDialogState<'a> {
    Unavailable(&'a str),
    Error(&'a str),
    Items(Vec<RecentEntryView<'a>>),
}

/// Render the "Open Recent" window.
///
/// Returns `Some(index)` (into the `Items` slice) when the user activates an
/// entry via double-click or the "Open Selected" button. `open` and `search`
/// are edited in place; `selected_locator` tracks the highlighted row.
pub fn show_recent_items_window(
    ctx: &egui::Context,
    open: &mut bool,
    search: &mut String,
    selected_locator: &mut Option<String>,
    state: RecentDialogState,
) -> Option<usize> {
    let mut activated: Option<usize> = None;
    egui::Window::new("Open Recent")
        .open(open)
        .default_size([720.0, 420.0])
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label("Search:");
                ui.add(
                    egui::TextEdit::singleline(search)
                        .desired_width(f32::INFINITY)
                        .hint_text("File name, path, patient, ID, modality, UID"),
                );
            });
            ui.add_space(8.0);

            let items = match state {
                RecentDialogState::Unavailable(message) => {
                    ui.label(RichText::new(message).color(Color32::from_rgb(200, 80, 80)));
                    return;
                }
                RecentDialogState::Error(error) => {
                    ui.label(RichText::new(error).color(Color32::from_rgb(200, 80, 80)));
                    return;
                }
                RecentDialogState::Items(items) => items,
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
                    for (idx, item) in items.iter().enumerate() {
                        let selected = selected_locator.as_deref() == Some(item.locator);
                        ui.group(|ui| {
                            ui.horizontal(|ui| {
                                let response = ui
                                    .selectable_label(selected, item.display_name)
                                    .on_hover_text(&item.details);
                                if response.clicked() {
                                    *selected_locator = Some(item.locator.to_owned());
                                }
                                if response.double_clicked() && item.exists {
                                    activated = Some(idx);
                                }
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            RichText::new(&item.opened_at_label)
                                                .small()
                                                .color(Color32::from_gray(160)),
                                        );
                                    },
                                );
                            });
                            if !item.subtitle.is_empty() {
                                ui.label(
                                    RichText::new(&item.subtitle)
                                        .small()
                                        .color(Color32::from_gray(180)),
                                );
                            }
                            ui.label(
                                RichText::new(item.locator)
                                    .small()
                                    .monospace()
                                    .color(Color32::from_gray(140)),
                            );
                            if !item.exists {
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

            if let Some(locator) = selected_locator.as_deref()
                && let Some((idx, item)) = items
                    .iter()
                    .enumerate()
                    .find(|(_, item)| item.locator == locator)
            {
                ui.separator();
                let can_open = item.exists;
                if ui
                    .add_enabled(can_open, egui::Button::new("Open Selected"))
                    .clicked()
                {
                    activated = Some(idx);
                }
            }
        });

    activated
}
