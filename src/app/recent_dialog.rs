use crate::ui::recent_dialog::{RecentDialogState, RecentEntryView};

use super::DicomBrowserApp;
use super::recent_items::{RecentItem, RecentItemKind};

impl DicomBrowserApp {
    pub(super) fn show_recent_items_window(&mut self, ctx: &egui::Context) {
        let mut open = self.show_recent_items_dialog;

        // Resolve the current list (or an error/unavailable message) up front so
        // the store borrow is released before we render. `resolved` owns the
        // queried items; the view we hand to the UI only borrows from it.
        let resolved = match self.recent_items.as_ref() {
            None => Resolved::Unavailable(
                self.recent_items_error
                    .clone()
                    .unwrap_or_else(|| "Recent items are currently unavailable.".to_owned()),
            ),
            Some(store) => match store.query(&self.recent_items_search, 100) {
                Ok(items) => Resolved::Items(items),
                Err(error) => Resolved::Error(error),
            },
        };

        let state = match &resolved {
            Resolved::Unavailable(message) => RecentDialogState::Unavailable(message),
            Resolved::Error(error) => RecentDialogState::Error(error),
            Resolved::Items(items) => RecentDialogState::Items(
                items
                    .iter()
                    .map(|item| RecentEntryView {
                        display_name: &item.display_name,
                        details: item.details(),
                        subtitle: item.subtitle(),
                        locator: &item.locator,
                        opened_at_label: item.opened_at_label(),
                        exists: item.exists(),
                    })
                    .collect(),
            ),
        };

        let activated = crate::ui::recent_dialog::show_recent_items_window(
            ctx,
            &mut open,
            &mut self.recent_items_search,
            &mut self.recent_items_selected,
            state,
        );

        self.show_recent_items_dialog = open;

        if let Some(idx) = activated
            && let Resolved::Items(items) = &resolved
            && let Some(item) = items.get(idx).cloned()
        {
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

/// Owns the resolved recent-items list (or message) for one frame so the store
/// borrow is dropped before rendering; the UI view borrows from `Items`.
enum Resolved {
    Unavailable(String),
    Error(String),
    Items(Vec<RecentItem>),
}
