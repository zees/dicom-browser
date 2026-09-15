//! The chrome the two overview panels share — the Series Overview and the RT
//! Bundles panel.
//!
//! Both answer "what does this patient have?" over different objects, so they
//! wear the same clothes: a header row, one control row (filter, sort key,
//! sort direction, grid-or-list), and the same card geometry in grid view.
//! Anything drawn in both panels belongs here, so a change to one cannot leave
//! the other behind. The patient's own name and ID are drawn once by the
//! combined tab above both panels, not here.
//!
//! What is *not* shared is the inside of a card and the shape of a list row: a
//! series card holds a thumbnail and a bundle card a completeness box, and the
//! bundle list keeps its collapsing detail rows. Those live with their panels.

use egui::{Color32, FontId, Rect, Sense, Ui, Vec2};

use crate::model::{OverviewSort, OverviewViewMode, OverviewViewOptions};

// ---------------------------------------------------------------------------
// Card geometry — identical in both grids so the two panels line up
// ---------------------------------------------------------------------------

/// Edge of the image / status box inside a card.
pub const THUMB_BOX: f32 = 128.0;
/// Card width — the box plus a little breathing room each side.
pub const CARD_W: f32 = THUMB_BOX + 16.0;
/// Card height: the box plus four text lines.
pub const CARD_H: f32 = THUMB_BOX + 74.0;
pub const CARD_GAP: f32 = 8.0;
/// Hit area of the ⋮ button in a card's lower-right corner.
pub const CARD_MENU_SIZE: f32 = 16.0;

/// Edge of the small preview box in a detailed list row.
pub const LIST_BOX: f32 = 48.0;
/// Height of a detailed list row: the preview box plus padding.
pub const LIST_ROW_H: f32 = LIST_BOX + 12.0;

/// How many card columns fit the available width.
pub fn grid_columns(ui: &Ui) -> usize {
    let avail = ui.available_width().max(CARD_W);
    (((avail + CARD_GAP) / (CARD_W + CARD_GAP)).floor() as usize).max(1)
}

/// The colours a card needs, copied out of the visuals so the caller can keep
/// `ui` mutably borrowed while painting text.
#[derive(Clone, Copy)]
pub struct CardColors {
    pub bg: Color32,
    pub hover_stroke: egui::Stroke,
    pub box_bg: Color32,
    pub weak: Color32,
    pub strong: Color32,
    pub normal: Color32,
    pub warn: Color32,
}

pub fn card_colors(ui: &Ui, hovered: bool) -> CardColors {
    let v = ui.visuals();
    CardColors {
        bg: if hovered {
            v.widgets.hovered.bg_fill
        } else {
            v.faint_bg_color
        },
        hover_stroke: v.widgets.hovered.bg_stroke,
        box_bg: v.extreme_bg_color,
        weak: v.weak_text_color(),
        strong: v.strong_text_color(),
        normal: v.text_color(),
        warn: v.warn_fg_color,
    }
}

/// Paint a card's (or list row's) background and hover outline.
pub fn paint_card_bg(ui: &Ui, rect: Rect, hovered: bool, c: &CardColors) {
    ui.painter().rect_filled(rect, 4.0, c.bg);
    if hovered {
        ui.painter()
            .rect_stroke(rect, 4.0, c.hover_stroke, egui::StrokeKind::Inside);
    }
}

/// The image / status box of a grid card: centred horizontally, near the top.
pub fn card_box_rect(rect: Rect) -> Rect {
    Rect::from_min_size(
        rect.min + Vec2::new((CARD_W - THUMB_BOX) / 2.0, 6.0),
        Vec2::splat(THUMB_BOX),
    )
}

/// A cursor that lays out truncated text lines down a card or row.
pub struct TextCursor {
    pub y: f32,
    pub left: f32,
    pub width: f32,
}

impl TextCursor {
    pub fn new(left: f32, top: f32, width: f32) -> Self {
        Self {
            y: top,
            left,
            width,
        }
    }

    /// One line, truncated with an ellipsis at `width` — never wrapped, so a
    /// long description cannot push a card's later lines out of its frame.
    pub fn line(&mut self, ui: &Ui, text: impl Into<String>, font: FontId, color: Color32) {
        let mut job = egui::text::LayoutJob::single_section(
            text.into(),
            egui::text::TextFormat::simple(font, color),
        );
        job.wrap = egui::text::TextWrapping::truncate_at_width(self.width);
        let galley = ui.painter().layout_job(job);
        let h = galley.size().y;
        ui.painter()
            .galley(egui::pos2(self.left, self.y), galley, color);
        self.y += h + 1.0;
    }
}

/// Paint the ⋮ affordance in a card's lower-right corner and return its
/// interaction rect. Kept here so both panels put it in the same place.
pub fn card_menu_rect(rect: Rect) -> Rect {
    Rect::from_min_size(
        egui::pos2(
            rect.right() - CARD_MENU_SIZE - 3.0,
            rect.bottom() - CARD_MENU_SIZE - 3.0,
        ),
        Vec2::splat(CARD_MENU_SIZE),
    )
}

/// Draw the ⋮ glyph when the card or the button itself is hovered (or its menu
/// is open) — an always-on kebab on every card is noise.
pub fn paint_card_menu(
    ui: &Ui,
    menu_rect: Rect,
    card_hovered: bool,
    menu_resp: &egui::Response,
    c: &CardColors,
) {
    let menu_open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(menu_resp));
    if card_hovered || menu_resp.hovered() || menu_open {
        let hot = menu_resp.hovered() || menu_open;
        let color = if hot { c.strong } else { c.weak };
        let hover_bg = menu_resp
            .hovered()
            .then(|| ui.visuals().widgets.hovered.weak_bg_fill);
        crate::ui::tab_strip::paint_kebab(ui, menu_rect, color, hover_bg);
    }
}

// ---------------------------------------------------------------------------
// Header
// ---------------------------------------------------------------------------

/// Each panel's own header row: right-aligned controls only (the RT panel's
/// Rescan button, the Series panel's thumbnail progress). Both panels open with
/// exactly this.
///
/// It used to carry the patient name/ID and a study-scope line as well. The
/// combined Patient Overview tab prints those once above both halves, and its
/// single patient-level trigger means the scope is always the whole patient —
/// so neither belongs in a per-panel header any more.
pub fn show_panel_header(ui: &mut Ui, trailing: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), trailing);
    });
}

/// Accent colour of the two overview panels.
pub const ACCENT: Color32 = Color32::from_rgb(0x18, 0x5f, 0xa5);

/// The control row both panels carry: filter, sort key, sort direction and the
/// grid/list switch, followed by whatever else the panel wants on the line.
///
/// Everything it touches is display-only — see `model::overview_view`.
///
/// `show_sort` is `false` in the combined Patient Overview tab, where one sort
/// control above the split drives both panels' `opts.sort`/`opts.descending`
/// directly — a second one here would let the two disagree.
///
/// `show_registrations` adds the registration view's button, which only the
/// Series Overview has (plan-44).
pub fn show_view_controls(
    ui: &mut Ui,
    opts: &mut OverviewViewOptions,
    id_salt: &str,
    show_sort: bool,
    show_registrations: bool,
    extras: impl FnOnce(&mut Ui),
) {
    ui.horizontal_wrapped(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut opts.filter)
                .hint_text("Filter…")
                .desired_width(110.0),
        );

        if show_sort {
            sort_controls(ui, opts, id_salt);
        }

        ui.separator();
        view_mode_button(ui, opts, OverviewViewMode::Grid, "▦", "Grid of cards");
        view_mode_button(ui, opts, OverviewViewMode::List, "☰", "Detailed list");
        if show_registrations {
            view_mode_button(
                ui,
                opts,
                OverviewViewMode::Registrations,
                "🔗",
                "Registrations — series linked by Spatial Registration, one tree per group with \
                 the newest series at the root",
            );
        }

        extras(ui);
    });
}

/// The sort key combo box plus the direction-flip button — factored out so the
/// combined Patient Overview tab can draw one shared copy above the split.
pub fn sort_controls(ui: &mut Ui, opts: &mut OverviewViewOptions, id_salt: &str) {
    egui::ComboBox::from_id_salt((id_salt, "sort"))
        .selected_text(opts.sort.label())
        .width(64.0)
        .show_ui(ui, |ui| {
            for key in OverviewSort::ALL {
                ui.selectable_value(&mut opts.sort, key, key.label());
            }
        })
        .response
        .on_hover_text("Sort by");

    // One button, not two radio buttons: the arrow shows the direction in
    // force and clicking it flips. Its meaning depends on the key, so the
    // tooltip spells the current order out.
    let (glyph, tip) = match (opts.sort, opts.descending) {
        (OverviewSort::Date, true) => ("↓", "Newest first — click for oldest first"),
        (OverviewSort::Date, false) => ("↑", "Oldest first — click for newest first"),
        (OverviewSort::Name, true) => ("↓", "Z → A — click for A → Z"),
        (OverviewSort::Name, false) => ("↑", "A → Z — click for Z → A"),
    };
    if ui.button(glyph).on_hover_text(tip).clicked() {
        opts.descending = !opts.descending;
    }
}

fn view_mode_button(
    ui: &mut Ui,
    opts: &mut OverviewViewOptions,
    mode: OverviewViewMode,
    glyph: &str,
    tip: &str,
) {
    if ui
        .selectable_label(opts.view == mode, glyph)
        .on_hover_text(tip)
        .clicked()
    {
        opts.view = mode;
    }
}

/// Allocate a full-width detailed-list row and paint its background.
///
/// Returns the row's rect and its click response; `None` when the row is
/// scrolled out of view, which is the caller's cue to draw nothing at all.
pub fn allocate_list_row(ui: &mut Ui) -> (Rect, egui::Response) {
    let w = ui.available_width().max(120.0);
    ui.allocate_exact_size(Vec2::new(w, LIST_ROW_H), Sense::click())
}
