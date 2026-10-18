//! The preview's Ctrl+F bar: the query, the match cursor and the highlight
//! colours. The search itself runs on the render thread ([`super::render`]),
//! which owns the document; this side only sends `Find` and takes `Found`.

use std::sync::mpsc;

use egui::{Color32, RichText};

use super::render::{Match, Request};

/// Fill of every match on the page.
pub(super) const MATCH_FILL: Color32 = Color32::from_rgba_unmultiplied_const(255, 210, 0, 90);
/// Fill and outline of the current match.
pub(super) const CURRENT_FILL: Color32 = Color32::from_rgba_unmultiplied_const(255, 120, 0, 110);
pub(super) const CURRENT_STROKE: Color32 = Color32::from_rgb(230, 110, 0);

#[derive(Default)]
pub(super) struct Search {
    pub open: bool,
    query: String,
    /// Number of the last `Find` sent; an answer to an older one is dropped.
    seq: u64,
    /// A `Find` is out and not yet answered.
    pending: bool,
    /// In reading order, so sorted by page.
    matches: Vec<Match>,
    has_text: bool,
    current: Option<usize>,
    /// Scroll the current match into view at the next layout.
    pub reveal: bool,
    /// Give the field keyboard focus (and select its text) this frame.
    focus: bool,
    /// Search the kept query again: the bar was reopened.
    rerun: bool,
}

impl Search {
    /// Ctrl+F: show the bar, or return focus to it.
    pub fn open(&mut self) {
        if !self.open {
            self.open = true;
            self.rerun = !self.query.trim().is_empty();
        }
        self.focus = true;
    }

    fn close(&mut self) {
        let query = std::mem::take(&mut self.query);
        *self = Self {
            seq: self.seq + 1,
            ..Self::default()
        };
        // Keep the text for the next Ctrl+F, like a browser's find bar.
        self.query = query;
    }

    /// Take the render thread's answer. The cursor starts at the first match
    /// on or after `from_page`, so the view stays where the reader is.
    pub fn found(&mut self, seq: u64, matches: Vec<Match>, has_text: bool, from_page: usize) {
        if seq != self.seq || !self.open {
            return;
        }
        self.pending = false;
        self.has_text = has_text;
        self.current = (!matches.is_empty())
            .then(|| matches.partition_point(|m| m.page < from_page) % matches.len());
        self.reveal = self.current.is_some();
        self.matches = matches;
    }

    fn step(&mut self, forward: bool) {
        let n = self.matches.len();
        if n == 0 {
            return;
        }
        self.current = Some(match (self.current, forward) {
            (None, _) => 0,
            (Some(i), true) => (i + 1) % n,
            (Some(i), false) => (i + n - 1) % n,
        });
        self.reveal = true;
    }

    pub fn current(&self) -> Option<&Match> {
        self.matches.get(self.current?)
    }

    /// The matches on `page` and the index of the first, to tell which of
    /// them is current.
    pub fn on_page(&self, page: usize) -> (usize, &[Match]) {
        let start = self.matches.partition_point(|m| m.page < page);
        let end = self.matches.partition_point(|m| m.page <= page);
        (start, &self.matches[start..end])
    }

    pub fn is_current(&self, index: usize) -> bool {
        self.current == Some(index)
    }

    fn send(&mut self, requests: &mpsc::Sender<Request>) {
        self.seq += 1;
        self.matches.clear();
        self.current = None;
        if self.query.trim().is_empty() {
            self.pending = false;
            return;
        }
        self.pending = requests
            .send(Request::Find {
                seq: self.seq,
                query: self.query.clone(),
            })
            .is_ok();
    }

    /// The bar under the header, while open. `id` keeps the field's state
    /// apart per tab.
    pub fn bar(&mut self, ui: &mut egui::Ui, id: egui::Id, requests: &mpsc::Sender<Request>) {
        if std::mem::take(&mut self.rerun) {
            self.send(requests);
        }
        let (f3, shift, enter, escape) = ui.input(|i| {
            (
                i.key_pressed(egui::Key::F3),
                i.modifiers.shift,
                i.key_pressed(egui::Key::Enter),
                i.key_pressed(egui::Key::Escape),
            )
        });
        let has_matches = !self.matches.is_empty();
        let mut changed = false;
        let mut next = None;
        let mut close = false;
        ui.horizontal(|ui| {
            let resp = ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .id(id)
                    .hint_text("🔍 Find in document…")
                    .desired_width(220.0),
            );
            if self.focus {
                self.focus = false;
                resp.request_focus();
                if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), id) {
                    let all = egui::text::CCursorRange::two(
                        egui::text::CCursor::new(0),
                        egui::text::CCursor::new(self.query.chars().count()),
                    );
                    state.cursor.set_char_range(Some(all));
                    state.store(ui.ctx(), id);
                }
            }
            changed = resp.changed();
            // A single-line field gives up focus on Enter and Escape.
            let typing = resp.has_focus() || resp.lost_focus();
            if typing && escape {
                close = true;
            } else if resp.lost_focus() && enter {
                next = Some(!shift);
                resp.request_focus();
            }
            if f3 {
                next = Some(!shift);
            }
            if ui
                .add_enabled(has_matches, egui::Button::new("◀"))
                .on_hover_text("Previous match (Shift+Enter / Shift+F3)")
                .clicked()
            {
                next = Some(false);
            }
            if ui
                .add_enabled(has_matches, egui::Button::new("▶"))
                .on_hover_text("Next match (Enter / F3)")
                .clicked()
            {
                next = Some(true);
            }
            if !self.query.trim().is_empty() {
                let red = Color32::from_rgb(200, 60, 60);
                let status = if self.pending {
                    RichText::new("Searching…").weak()
                } else if let Some(i) = self.current {
                    RichText::new(format!("{} / {}", i + 1, self.matches.len()))
                } else if !self.has_text {
                    RichText::new("No searchable text (scanned document?)").color(red)
                } else {
                    RichText::new("No matches").color(red)
                };
                ui.label(status.small());
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("✕").on_hover_text("Close (Esc)").clicked() {
                    close = true;
                }
            });
        });
        if close {
            self.close();
        } else if changed {
            self.send(requests);
        } else if let Some(forward) = next {
            self.step(forward);
        }
    }
}
