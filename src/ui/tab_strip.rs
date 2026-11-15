//! Reusable tab-strip visual toolkit — the app-agnostic drawing primitives for
//! the tabbed viewer area and the per-area title tabs.
//!
//! Nothing here knows about `ViewerTab`/`TabContent`/`TabAction`; those live in
//! `app::tabs`, which drives this toolkit. Keeping the pure rendering here lets
//! the layering stay one-directional (`app` → `ui`).

use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{
    Align2, Color32, CornerRadius, FontId, Pos2, Rangef, Rect, Sense, Stroke, StrokeKind, Vec2,
};

// ---------------------------------------------------------------------------
// Tab-bar geometry / appearance
// ---------------------------------------------------------------------------

pub const TAB_HEIGHT: f32 = 26.0;
pub const TAB_RADIUS: u8 = 6;
/// Horizontal (top) layout only: clamp per-tab width so long labels elide
/// rather than pushing everything off-screen.
pub const TAB_MAX_WIDTH: f32 = 220.0;
pub const TAB_MIN_WIDTH: f32 = 96.0;
pub const PAD_LEFT: f32 = 9.0;
pub const PAD_RIGHT: f32 = 7.0;
pub const CLOSE_SIZE: f32 = 16.0;
pub const TEXT_CLOSE_GAP: f32 = 5.0;
/// Width of the "more actions" (⋮) hit area sitting left of the ✕. Narrower than
/// `CLOSE_SIZE` because the glyph is only three dots — the slot is reserved in
/// every tab's width so the label never re-elides when the ⋮ fades in on hover.
pub const MENU_SIZE: f32 = 14.0;

#[derive(Clone, Copy, PartialEq)]
pub enum Orientation {
    /// Tabs stacked vertically along the left edge; content is to the right.
    Vertical,
    /// Tabs laid out horizontally across the top; content is below.
    Horizontal,
}

/// Frame for the tab-bar panel. The background matches the view so the strip
/// blends edge-to-edge with the surrounding panel (no contrasting "shelf" patch
/// that would leave a darker gutter where the parent panel's padding shows
/// through); tabs read as tabs via their border and the baseline line instead.
pub fn strip_frame(ui: &egui::Ui) -> egui::Frame {
    egui::Frame::new()
        .fill(ui.visuals().panel_fill)
        .inner_margin(egui::Margin {
            left: 4,
            right: 0,
            top: 4,
            bottom: 0,
        })
}

pub struct TabPalette {
    pub active_fill: Color32,
    pub inactive_fill: Color32,
    pub hover_fill: Color32,
    pub border: Color32,
    pub text_active: Color32,
    pub text_inactive: Color32,
    pub close_idle: Color32,
    pub close_hover_bg: Color32,
    pub close_hover_fg: Color32,
}

pub fn tab_palette(ui: &egui::Ui) -> TabPalette {
    let v = ui.visuals();
    let dark = v.dark_mode;
    TabPalette {
        // Active tab matches the view background so it reads as "attached".
        active_fill: v.panel_fill,
        // Inactive tabs contrast away from the view (lighter in dark mode,
        // darker in light mode) so they clearly sit behind the active one.
        inactive_fill: if dark {
            Color32::from_gray(46)
        } else {
            Color32::from_gray(223)
        },
        hover_fill: if dark {
            Color32::from_gray(58)
        } else {
            Color32::from_gray(212)
        },
        border: if dark {
            Color32::from_gray(72)
        } else {
            Color32::from_gray(174)
        },
        text_active: v.strong_text_color(),
        text_inactive: v.weak_text_color(),
        close_idle: v.weak_text_color(),
        close_hover_bg: if dark {
            Color32::from_gray(90)
        } else {
            Color32::from_gray(198)
        },
        close_hover_fg: Color32::from_rgb(230, 90, 90),
    }
}

/// Paint the "more actions" affordance — a vertical kebab (⋮) centred in `rect`.
///
/// The three dots are drawn directly rather than rendered as U+22EE so the
/// affordance does not depend on the bundled font carrying that glyph. A kebab
/// (vertical dots) is the conventional marker for "more actions **on this
/// item**"; three lines (☰) would read as an app-level navigation menu instead.
///
/// `hover_bg` paints a rounded backdrop behind the dots (pass the ✕'s hover fill
/// on a tab, the widget hover fill on a tree row) so the affordance reacts to the
/// pointer like every other button; `None` leaves it flat.
///
/// Shared by the viewer tab strip and the browser tree so both draw an identical
/// mark — the affordance has to be recognisably the same thing in both places.
pub fn paint_kebab(ui: &egui::Ui, rect: Rect, color: Color32, hover_bg: Option<Color32>) {
    let painter = ui.painter();
    if let Some(bg) = hover_bg {
        painter.rect_filled(rect.shrink(1.0), 3.0, bg);
    }
    let c = rect.center();
    const DOT_R: f32 = 1.3;
    const DOT_GAP: f32 = 3.8;
    for k in [-1.0f32, 0.0, 1.0] {
        painter.circle_filled(Pos2::new(c.x, c.y + k * DOT_GAP), DOT_R, color);
    }
}

pub fn paint_tab_shape(
    ui: &egui::Ui,
    rect: Rect,
    orientation: Orientation,
    is_active: bool,
    hovered: bool,
    pal: &TabPalette,
) {
    let painter = ui.painter();
    // Round the outer corners; keep the content-facing edge square.
    let cr = match orientation {
        Orientation::Vertical => CornerRadius {
            nw: TAB_RADIUS,
            sw: TAB_RADIUS,
            ne: 0,
            se: 0,
        },
        Orientation::Horizontal => CornerRadius {
            nw: TAB_RADIUS,
            ne: TAB_RADIUS,
            sw: 0,
            se: 0,
        },
    };
    let fill = if is_active {
        pal.active_fill
    } else if hovered {
        pal.hover_fill
    } else {
        pal.inactive_fill
    };
    painter.rect(
        rect,
        cr,
        fill,
        Stroke::new(1.0, pal.border),
        StrokeKind::Inside,
    );

    if is_active {
        // Erase the border on the content-facing edge so the active tab
        // merges into the view it belongs to.
        let e = 1.5;
        let erase = match orientation {
            Orientation::Vertical => Rect::from_min_max(
                Pos2::new(rect.right() - e, rect.top()),
                Pos2::new(rect.right() + e, rect.bottom()),
            ),
            Orientation::Horizontal => Rect::from_min_max(
                Pos2::new(rect.left(), rect.bottom() - e),
                Pos2::new(rect.right(), rect.bottom() + e),
            ),
        };
        painter.rect_filled(erase, 0.0, pal.active_fill);
    }
}

/// Draw the line at the content-facing edge of the strip, skipping the span
/// occupied by the active tab (which merges into the content instead).
pub fn draw_baseline(
    ui: &egui::Ui,
    orientation: Orientation,
    active_rect: Option<Rect>,
    color: Color32,
) {
    let clip = ui.clip_rect();
    let stroke = Stroke::new(1.0, color);
    let painter = ui.painter();
    match orientation {
        Orientation::Horizontal => {
            let y = active_rect.map_or(clip.bottom(), |r| r.bottom());
            let (l, r) = (clip.left(), clip.right());
            match active_rect {
                Some(a) => {
                    if a.left() > l {
                        painter.hline(Rangef::new(l, a.left().min(r)), y, stroke);
                    }
                    if a.right() < r {
                        painter.hline(Rangef::new(a.right().max(l), r), y, stroke);
                    }
                }
                None => {
                    painter.hline(Rangef::new(l, r), y, stroke);
                }
            }
        }
        Orientation::Vertical => {
            let x = active_rect.map_or(clip.right(), |r| r.right());
            let (t, b) = (clip.top(), clip.bottom());
            match active_rect {
                Some(a) => {
                    if a.top() > t {
                        painter.vline(x, Rangef::new(t, a.top().min(b)), stroke);
                    }
                    if a.bottom() < b {
                        painter.vline(x, Rangef::new(a.bottom().max(t), b), stroke);
                    }
                }
                None => {
                    painter.vline(x, Rangef::new(t, b), stroke);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Per-area title tab
// ---------------------------------------------------------------------------

/// Draws a tab-styled title header attached to the top of a main area. Only the
/// Viewer still uses one, and only while it has no tabs to show — everywhere
/// else the area's own tab strip occupies this level. It reuses the viewer tab's
/// shape: a bordered, rounded-top tab that merges into the content below it via
/// the baseline line, so the area reads as titled by an attached tab. There is
/// no contrasting "shelf" behind it — a title tab is always the active tab, so
/// its fill already matches the panel background. The ✕ hides the area (re-shown
/// via the View menu). Returns `true` when the ✕ is clicked.
pub fn area_title_tab(ui: &mut egui::Ui, label: &str) -> bool {
    let pal = tab_palette(ui);
    let font = FontId::proportional(13.0);
    let mut close_clicked = false;

    // A little breathing room above the tab.
    ui.add_space(4.0);

    let natural = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font.clone(), pal.text_active)
        .size()
        .x;
    let w = PAD_LEFT + natural + TEXT_CLOSE_GAP + CLOSE_SIZE + PAD_RIGHT;
    let size = Vec2::new(w.clamp(TAB_MIN_WIDTH, TAB_MAX_WIDTH), TAB_HEIGHT);
    let (rect, _body) = ui.allocate_exact_size(size, Sense::hover());

    // Close-button hit area, registered so it wins clicks over the body.
    let close_rect = Rect::from_center_size(
        Pos2::new(rect.right() - PAD_RIGHT - CLOSE_SIZE / 2.0, rect.center().y),
        Vec2::splat(CLOSE_SIZE),
    );
    let close_resp = ui.interact(
        close_rect,
        ui.scope_id().with(("area_close", label)),
        Sense::click(),
    );

    // Always the "active" (attached) tab — its area is, by definition, shown.
    paint_tab_shape(ui, rect, Orientation::Horizontal, true, false, &pal);

    // Label, elided if it does not fit.
    let content_left = rect.left() + PAD_LEFT;
    let text_right = close_rect.left() - TEXT_CLOSE_GAP;
    let text_w = (text_right - content_left).max(0.0);
    let mut job = LayoutJob::single_section(
        label.to_owned(),
        TextFormat::simple(font.clone(), pal.text_active),
    );
    job.wrap = TextWrapping::truncate_at_width(text_w);
    let galley = ui.painter().layout_job(job);
    let text_pos = Pos2::new(content_left, rect.center().y - galley.size().y / 2.0);
    ui.painter().galley(text_pos, galley, pal.text_active);

    // Close glyph.
    if close_resp.hovered() {
        ui.painter()
            .rect_filled(close_rect.shrink(1.5), 3.0, pal.close_hover_bg);
    }
    let close_col = if close_resp.hovered() {
        pal.close_hover_fg
    } else {
        pal.close_idle
    };
    ui.painter().text(
        close_rect.center(),
        Align2::CENTER_CENTER,
        "✕",
        FontId::proportional(11.0),
        close_col,
    );
    if close_resp.on_hover_text(format!("Hide {label}")).clicked() {
        close_clicked = true;
    }

    // Border line across the content-facing edge, broken under the tab.
    draw_baseline(ui, Orientation::Horizontal, Some(rect), pal.border);

    close_clicked
}

/// Dialog page selector: a column of left-hand tabs drawn like the viewer's
/// sidebar tabs, with the active one merging into the page to its right, and
/// a border line along the page edge broken where the active tab joins it.
/// Used by the Settings and Connection Settings dialogs so they look alike.
///
/// `active` is the page shown this frame; `page` draws it. Returns the page
/// selected for the next frame (the caller stores it back — passing the value
/// in rather than `&mut` lets `page` borrow the caller's state mutably).
pub fn dialog_pages<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    active: T,
    tabs: &[(T, &str)],
    page: impl FnOnce(&mut egui::Ui, T),
) -> T {
    let mut next = active;
    let row = ui.horizontal_top(|ui| {
        let mut pal = tab_palette(ui);
        // The page sits on the window background, not the panel background.
        pal.active_fill = ui.visuals().window_fill;
        let font = FontId::proportional(13.0);
        let label_w = tabs
            .iter()
            .map(|(_, label)| {
                ui.painter()
                    .layout_no_wrap(label.to_string(), font.clone(), pal.text_active)
                    .size()
                    .x
            })
            .fold(0.0f32, f32::max);
        let tab_w = PAD_LEFT + label_w + PAD_RIGHT + 12.0;

        let column = ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 3.0;
            let mut active_rect = None;
            for &(tab, label) in tabs {
                let is_active = active == tab;
                let (rect, resp) =
                    ui.allocate_exact_size(Vec2::new(tab_w, TAB_HEIGHT), Sense::click());
                paint_tab_shape(
                    ui,
                    rect,
                    Orientation::Vertical,
                    is_active,
                    resp.hovered(),
                    &pal,
                );
                let color = if is_active {
                    pal.text_active
                } else {
                    pal.text_inactive
                };
                ui.painter().text(
                    Pos2::new(rect.left() + PAD_LEFT, rect.center().y),
                    Align2::LEFT_CENTER,
                    label,
                    font.clone(),
                    color,
                );
                if resp.clicked() {
                    next = tab;
                }
                if is_active {
                    active_rect = Some(rect);
                }
            }
            active_rect
        });

        ui.add_space(10.0);
        ui.vertical(|ui| {
            ui.add_space(4.0);
            page(ui, active);
        });
        (column.response.rect, column.inner, pal.border)
    });

    // Line along the page edge, broken where the active tab joins the page;
    // it spans the whole row so it runs alongside tall pages.
    let (column, active_rect, border) = row.inner;
    let (x, top, bottom) = (column.right(), column.top(), row.response.rect.bottom());
    let stroke = Stroke::new(1.0, border);
    match active_rect {
        Some(a) => {
            ui.painter().vline(x, Rangef::new(top, a.top()), stroke);
            ui.painter()
                .vline(x, Rangef::new(a.bottom(), bottom), stroke);
        }
        None => {
            ui.painter().vline(x, Rangef::new(top, bottom), stroke);
        }
    }
    next
}

/// A centered spinner with a caption — used while a tab's content is loading.
pub fn show_loading_spinner(ui: &mut egui::Ui, msg: &str) {
    ui.centered_and_justified(|ui| {
        ui.vertical_centered(|ui| {
            ui.add(egui::Spinner::new().size(32.0));
            ui.add_space(8.0);
            ui.label(
                egui::RichText::new(msg)
                    .italics()
                    .color(egui::Color32::GRAY),
            );
        });
    });
}
