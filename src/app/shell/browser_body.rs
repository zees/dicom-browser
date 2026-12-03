use egui::{Color32, RichText};

use crate::ui::structure_view::{self, QueryAttributesSearch};
use crate::ui::tree_view;

use crate::config::{PaneSide, SplitOrientation};

use super::super::DicomBrowserApp;
use super::super::navigation::TreeNav;
use super::super::search::search_match_targets;
use super::super::tabs::{
    BrowserTabAction, StructureTabAction, show_browser_tab_strip, show_loading_spinner,
    show_structure_tab_strip,
};
use super::super::tree_split::{self, split_rects};
use super::super::types::TabContent;

/// The user's answer to the "still querying — keep waiting?" check-in.
enum CheckinAnswer {
    KeepWaiting,
    DontAskAgain,
    Stop,
}

/// Absolute floor so the Structure View drawer stays usable on a narrow Tree
/// View (its attribute table scrolls horizontally when it can't fit — see
/// `structure_view.rs`). The drawer may occupy at most half the Tree View.
const STRUCTURE_VIEW_MIN: f32 = 190.0;
/// The drawer width is user-controlled via its drag handle and persisted
/// across sessions in egui's data store under this id.
const STRUCTURE_VIEW_WIDTH_KEY: &str = "structure_view_overlay_width";

/// A pane's clip rect: the pane itself, widened to the Tree View's own clip
/// on the sides where the pane meets the Tree View's edge. The Tree View's clip
/// reaches past its content margin, out to the panel edge, so the outer tab
/// strips' baselines still run edge to edge; between the panes they stop at
/// the divider instead of painting across the other pane.
fn pane_clip(rect: egui::Rect, area: egui::Rect, outer: egui::Rect) -> egui::Rect {
    const EPS: f32 = 0.5;
    let left = if rect.left() <= area.left() + EPS {
        outer.left()
    } else {
        rect.left()
    };
    let right = if rect.right() >= area.right() - EPS {
        outer.right()
    } else {
        rect.right()
    };
    let top = if rect.top() <= area.top() + EPS {
        outer.top()
    } else {
        rect.top()
    };
    let bottom = if rect.bottom() >= area.bottom() - EPS {
        outer.bottom()
    } else {
        rect.bottom()
    };
    egui::Rect::from_min_max(egui::pos2(left, top), egui::pos2(right, bottom)).intersect(outer)
}

fn structure_view_max_width(area_rect: egui::Rect) -> f32 {
    (area_rect.width() / 2.0).max(STRUCTURE_VIEW_MIN)
}

/// The drawer's current width, clamped to the current half-width cap each
/// frame, so moving the Tree↔Viewer splitter re-clamps it.
fn structure_view_overlay_width(ctx: &egui::Context, area_rect: egui::Rect) -> f32 {
    ctx.data_mut(|d| d.get_persisted::<f32>(egui::Id::unique(STRUCTURE_VIEW_WIDTH_KEY)))
        .unwrap_or(360.0)
        .clamp(STRUCTURE_VIEW_MIN, structure_view_max_width(area_rect))
}

impl DicomBrowserApp {
    /// The loaded attribute-viewer tabs that an instance can be diffed against,
    /// as `(SOP Instance UID, menu label)`. Feeds the "Diff against open file"
    /// submenu, which is reachable from the tree row's right-click menu, its ⋮
    /// button and the menu bar's "Actions" entry alike.
    pub(super) fn open_attribute_files(&self) -> Vec<(String, String)> {
        self.instance_tabs
            .iter()
            .filter_map(|tab| {
                if let TabContent::Attribute {
                    sop_uid,
                    path,
                    loading,
                    ..
                } = &tab.content
                {
                    if *loading || path.as_os_str().is_empty() {
                        return None;
                    }
                    let file_name = path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned();
                    let label = if file_name.is_empty() {
                        tab.label.clone()
                    } else {
                        format!("{}: {}", tab.label, file_name)
                    };
                    Some((sop_uid.clone(), label))
                } else {
                    None
                }
            })
            .collect()
    }

    /// The menu bar's "Actions" entry — the same menu the selected tree row
    /// offers on right-click and behind its ⋮ button, sourced from the very same
    /// builders in [`tree_view`].
    ///
    /// A context menu should never be the *only* route to a command: this is the
    /// durable one, and it advertises the action vocabulary to users who never
    /// think to right-click. It is disabled, with the reason on hover, while the
    /// tree has nothing selected.
    pub(super) fn show_actions_menu(
        &self,
        ui: &mut egui::Ui,
        actions: &mut Vec<tree_view::TreeAction>,
    ) {
        let open_attribute_files = self.open_attribute_files();
        let has_fhir_backend = self.active_fhir_config().is_some();
        let tab = self.browser();
        let has_ref_backend = tab.reference_backend.is_some();
        let has_delete_backend = tab.delete_backend.is_some();
        let enabled = tab.selection.level() != tree_view::SelectionLevel::None;

        let resp = ui
            .add_enabled_ui(enabled, |ui| {
                ui.menu_button("Actions", |ui| {
                    // Name the scope: these entries act on the tree selection,
                    // which may be scrolled out of sight.
                    ui.label(
                        RichText::new(tree_view::selection_scope_label(&tab.selection))
                            .small()
                            .weak(),
                    );
                    ui.separator();
                    let drawn = tree_view::selection_menu(
                        ui,
                        &tab.patients,
                        &tab.selection,
                        &tab.multi_selection,
                        &open_attribute_files,
                        tree_view::ReloadState {
                            loading_patients: tab.loading_patients,
                            reloading: &tab.reloading_patients,
                        },
                        has_ref_backend,
                        has_delete_backend,
                        has_fhir_backend,
                        actions,
                    );
                    if !drawn {
                        ui.label(RichText::new("Selection is no longer available").weak());
                    }
                });
            })
            .response;
        if !enabled {
            resp.on_hover_text("Select a patient, study, series or instance in the tree first");
        }
    }

    /// The whole Tree View area: one browser pane, or two while the Tree View
    /// is split (plan-81), with the Structure View floating on top of the
    /// focused pane's right side as an opaque drawer.
    ///
    /// Each tree is drawn first (its header across the pane, its scroll area
    /// ending at the drawer's left edge so the scrollbar stays visible); the
    /// Structure View is then painted *on top* of it in a separate overlay
    /// layer, so the tree is simply hidden where the two overlap — instead of
    /// the two sets of text rendering over each other. The overlay is capped at
    /// half the pane's width; that cap depends only on the current pane width,
    /// so there is no cross-panel feedback loop.
    ///
    /// Nothing a pane produces is applied while the panes are drawn: tab-strip
    /// actions run first, then each pane's tree actions with that pane's tab
    /// active ([`with_browser`](DicomBrowserApp::with_browser)) — never by
    /// moving focus, because `show_tree` raises some actions (lazy loads) with
    /// no input at all (plan-81 §3.2).
    pub(super) fn show_tree_view_area(&mut self, ui: &mut egui::Ui) {
        // Snapshot the full Tree View content rect before any content advances
        // the cursor; panes and the overlay are positioned against it.
        let area_rect = ui.max_rect();
        let outer_clip = ui.clip_rect();

        // The tab each pane shows, its rect and its side.
        let panes: Vec<(usize, egui::Rect, PaneSide)> = match self.other_pane_tab() {
            None => vec![(self.active_browser, area_rect, PaneSide::Left)],
            Some(other) => {
                let (first, second, divider) = split_rects(area_rect, self.tree_split_layout);
                let (left, right) = if self.focused_pane() == PaneSide::Left {
                    (self.active_browser, other)
                } else {
                    (other, self.active_browser)
                };
                self.show_split_divider(ui, area_rect, divider);
                // Before drawing, so the press that focuses a pane is already
                // acted on by the focused pane (its row menus, its header).
                self.focus_pane_on_press(ui, &[(first, left), (second, right)]);
                vec![
                    (left, first, PaneSide::Left),
                    (right, second, PaneSide::Right),
                ]
            }
        };
        let split = panes.len() == 2;
        // A drop waiting for confirmation, first: its Enter / Esc must not
        // reach the tree's shortcuts below.
        self.show_pending_drop(ui.ctx());
        let dragging = egui::DragAndDrop::has_payload_of_type::<
            super::super::tree_drop::TreeDragPayload,
        >(ui.ctx());

        // 1) The trees, painted first (underneath).
        let mut tree_actions: Vec<(u64, Vec<tree_view::TreeAction>)> = Vec::new();
        let mut tab_actions: Vec<(PaneSide, BrowserTabAction)> = Vec::new();
        for &(bi, rect, pane) in &panes {
            let mut pane_ui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(rect)
                    .layout(egui::Layout::top_down(egui::Align::Min))
                    .id_salt(("tree_pane", pane)),
            );
            pane_ui.set_clip_rect(pane_clip(rect, area_rect, outer_clip));
            let (actions, strip) = self.show_browser_pane(&mut pane_ui, bi, rect, pane, split);
            tree_actions.push((self.browser_tabs[bi].id, actions));
            tab_actions.extend(strip.into_iter().map(|a| (pane, a)));
        }
        let focused_rect = panes
            .iter()
            .find(|(bi, ..)| *bi == self.active_browser)
            .map_or(area_rect, |p| p.1);
        if split {
            ui.painter().rect_stroke(
                focused_rect.shrink(0.5),
                2.0,
                egui::Stroke::new(1.5, ui.visuals().selection.bg_fill),
                egui::StrokeKind::Inside,
            );
        }

        // Drop zones (plan-81 §5.2): only a split has a pane to drop on.
        if split {
            let zones: Vec<(usize, egui::Rect)> =
                panes.iter().map(|&(bi, rect, _)| (bi, rect)).collect();
            self.show_tree_drop_zones(ui, &zones);
        }

        // 2) The Structure View drawer, on top of the focused pane. Its
        // baseline reaches the panel edge only when the pane does. Hidden
        // during a drag: being an Area, it would swallow the drop.
        if self.show_structure_view && !dragging {
            let clip_right = if focused_rect.right() >= area_rect.right() - 0.5 {
                outer_clip.right()
            } else {
                focused_rect.right()
            };
            self.show_structure_view_overlay(ui, focused_rect, clip_right);
        }

        // 3) Apply: tab strips first, then the tree actions, by tab id — a tab
        // closed by its strip takes its actions with it.
        for (pane, action) in tab_actions {
            match action {
                BrowserTabAction::Select(i) => self.activate_browser_tab(i),
                BrowserTabAction::Close(i) => self.close_browser_tab(i),
                BrowserTabAction::NewTab => self.new_browser_tab_in(pane),
                BrowserTabAction::MoveToOtherPane(i) => self.move_browser_tab_to_other_pane(i),
            }
        }
        for (id, actions) in tree_actions {
            if actions.is_empty() {
                continue;
            }
            if let Some(bi) = self.browser_idx_by_id(id) {
                self.with_browser(bi, |app| app.handle_tree_actions(actions, ui));
            }
        }
    }

    /// The View menu's split entries (plan-81 §2): the durable route to the
    /// split, besides the ◫ button and the tab context menu.
    pub(super) fn show_split_view_menu(&mut self, ui: &mut egui::Ui) {
        let mut split = self.tree_split.is_some();
        if ui
            .checkbox(&mut split, "Split Tree View")
            .on_hover_text("Two trees, each on its own connection (Ctrl+Shift+D)")
            .changed()
        {
            self.set_tree_split(split);
        }
        ui.add_enabled_ui(split, |ui| {
            ui.menu_button("Split orientation", |ui| {
                let mut orientation = self.tree_split_layout.orientation;
                ui.radio_value(
                    &mut orientation,
                    SplitOrientation::SideBySide,
                    "Side by side",
                );
                ui.radio_value(&mut orientation, SplitOrientation::Stacked, "Stacked");
                if orientation != self.tree_split_layout.orientation {
                    self.tree_split_layout.orientation = orientation;
                    self.persist_address_history();
                    ui.close();
                }
            });
        });
    }

    /// Focus the pane a pointer press lands in (plan-81 §3.2) — only when the
    /// press is on the pane itself: a press on a popup, a context menu or the
    /// Structure View drawer (all egui Areas, which the panel is not) that
    /// overlaps a pane does not focus it.
    fn focus_pane_on_press(&mut self, ui: &egui::Ui, panes: &[(egui::Rect, usize)]) {
        let pressed_at = ui.input(|i| {
            if i.pointer.any_pressed() {
                i.pointer.press_origin()
            } else {
                None
            }
        });
        let Some(pos) = pressed_at else {
            return;
        };
        let layer = ui.ctx().layer_id_at(pos);
        if layer.is_some_and(|l| l != ui.layer_id()) {
            return;
        }
        if let Some(&(_, bi)) = panes.iter().find(|(rect, _)| rect.contains(pos)) {
            self.focus_browser_tab(bi);
        }
    }

    /// The draggable divider between the two panes. The position is persisted
    /// when the drag ends, not on every frame of it.
    fn show_split_divider(
        &mut self,
        ui: &mut egui::Ui,
        area_rect: egui::Rect,
        divider: egui::Rect,
    ) {
        let resp = ui.interact(
            divider,
            ui.scope_id().with("tree_split_divider"),
            egui::Sense::drag(),
        );
        let side_by_side = self.tree_split_layout.orientation == SplitOrientation::SideBySide;
        if resp.hovered() || resp.dragged() {
            ui.ctx().set_cursor_icon(if side_by_side {
                egui::CursorIcon::ResizeHorizontal
            } else {
                egui::CursorIcon::ResizeVertical
            });
        }
        if resp.dragged()
            && let Some(pos) = resp.interact_pointer_pos()
        {
            let fraction = if side_by_side {
                (pos.x - area_rect.left() - tree_split::DIVIDER / 2.0)
                    / (area_rect.width() - tree_split::DIVIDER)
            } else {
                (pos.y - area_rect.top() - tree_split::DIVIDER / 2.0)
                    / (area_rect.height() - tree_split::DIVIDER)
            };
            self.tree_split_layout.fraction = fraction;
            self.tree_split_layout.fraction = self.tree_split_layout.clamped_fraction();
        }
        if resp.drag_stopped() {
            self.persist_address_history();
        }
        let stroke = if resp.dragged() {
            ui.style().visuals.widgets.active.fg_stroke
        } else if resp.hovered() {
            ui.style().visuals.widgets.hovered.fg_stroke
        } else {
            ui.style().visuals.widgets.noninteractive.bg_stroke
        };
        let c = divider.center();
        if side_by_side {
            ui.painter().vline(c.x, divider.y_range(), stroke);
        } else {
            ui.painter().hline(divider.x_range(), c.y, stroke);
        }
    }

    /// One browser pane: its tab strip, then the connection picker or the
    /// tree of tab `bi`, plus the tree's keyboard shortcuts while the pointer
    /// is over the pane. Returns the tree actions and tab-strip actions for
    /// the caller to apply (see [`show_tree_view_area`](Self::show_tree_view_area)).
    fn show_browser_pane(
        &mut self,
        ui: &mut egui::Ui,
        bi: usize,
        area_rect: egui::Rect,
        pane: PaneSide,
        split: bool,
    ) -> (Vec<tree_view::TreeAction>, Vec<BrowserTabAction>) {
        let mut actions = Vec::new();
        let tab_actions = show_browser_tab_strip(
            ui,
            &self.browser_tabs,
            bi,
            pane,
            split,
            self.tree_split_layout.orientation,
        );
        if self.browser_tabs[bi].connection.is_none() {
            self.show_browser_tab_picker(ui, bi);
        } else {
            // The tree's scrollbar belongs at the visible right edge of the
            // tree: the drawer's left edge while the Structure View is open
            // over this pane, the pane's edge otherwise.
            let dragging = egui::DragAndDrop::has_payload_of_type::<
                super::super::tree_drop::TreeDragPayload,
            >(ui.ctx());
            let tree_right = if self.show_structure_view && !dragging && bi == self.active_browser {
                area_rect.right() - structure_view_overlay_width(ui.ctx(), area_rect)
            } else {
                area_rect.right()
            };
            actions = self.show_browser_body(ui, bi, tree_right);

            // Ctrl+F opens the Search panel for the currently selected tree
            // node (patient / study / series / instance scope). Scoped to when
            // the pointer is over the pane so it doesn't collide with the
            // attribute editor's own Ctrl+F in the viewer panel.
            if ui.rect_contains_pointer(area_rect)
                && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::F))
            {
                let sel = self.browser_tabs[bi].selection.clone();
                if let Some(pi) = sel.patient_idx {
                    actions.push(tree_view::TreeAction::OpenSearch {
                        pi,
                        si: sel.study_idx,
                        ri: sel.series_idx,
                        ii: sel.instance_idx,
                    });
                }
            }

            // F5 reloads the smallest scope enclosing the selection; Ctrl+F5 is
            // the whole-tab refresh the toolbar button runs (plan-47 §4.7).
            // Scoped to the hovered Tree View area, like the other tree
            // shortcuts, and suppressed while a text field has the keyboard.
            if ui.rect_contains_pointer(area_rect) && !ui.ctx().egui_wants_keyboard_input() {
                let (scoped, full) = ui.input_mut(|i| {
                    (
                        i.consume_key(egui::Modifiers::NONE, egui::Key::F5),
                        i.consume_key(egui::Modifiers::COMMAND, egui::Key::F5),
                    )
                });
                if full {
                    self.refresh_tab_from_backend(bi);
                } else if scoped {
                    let sel = self.browser_tabs[bi].selection.clone();
                    match (sel.patient_idx, sel.study_idx) {
                        // A series or instance selection reloads its study:
                        // that is the smallest scope the archive can be asked
                        // about as a whole.
                        (Some(pi), Some(si)) => {
                            self.start_study_reload(bi, pi, si);
                        }
                        (Some(pi), None) => {
                            self.start_patient_reload(bi, pi);
                        }
                        _ => {
                            self.status = "Select a patient or study in the tree to reload it, \
                                           or press Ctrl+F5 to reload the whole tab."
                                .to_owned();
                        }
                    }
                }
            }

            // F3 / Shift+F3 step the selection through the search matches once a
            // search has run. Scoped to the hovered Tree View area, like Ctrl+F,
            // so it doesn't collide with the attribute editor's own F3.
            if self.browser_tabs[bi].search_marks.active && ui.rect_contains_pointer(area_rect) {
                let (next, prev) = ui.input_mut(|i| {
                    (
                        i.consume_key(egui::Modifiers::NONE, egui::Key::F3),
                        i.consume_key(egui::Modifiers::SHIFT, egui::Key::F3),
                    )
                });
                if next || prev {
                    self.goto_search_match(bi, prev);
                }
            }

            // Arrow keys navigate the tree: Up/Down move between visible rows,
            // Right unfolds / descends, Left folds / ascends. Scoped to the
            // hovered Tree View area, and suppressed while a text field (search
            // box, address bar) is capturing the keyboard so typing still works.
            if ui.rect_contains_pointer(area_rect) && !ui.ctx().egui_wants_keyboard_input() {
                let (nav, enter) = ui.input_mut(|i| {
                    let nav = if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown) {
                        Some(TreeNav::Down)
                    } else if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp) {
                        Some(TreeNav::Up)
                    } else if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowRight) {
                        Some(TreeNav::Right)
                    } else if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowLeft) {
                        Some(TreeNav::Left)
                    } else {
                        None
                    };
                    let enter = i.consume_key(egui::Modifiers::NONE, egui::Key::Enter);
                    (nav, enter)
                });
                if let Some(nav) = nav {
                    self.navigate_tree(bi, nav);
                }
                if enter {
                    // Enter behaves like a double-click on the selected node:
                    // activate an instance, or fold/unfold a patient/study/series.
                    let sel = self.browser_tabs[bi].selection.clone();
                    if let (Some(pi), Some(si), Some(ri), Some(ii)) = (
                        sel.patient_idx,
                        sel.study_idx,
                        sel.series_idx,
                        sel.instance_idx,
                    ) {
                        actions.push(tree_view::TreeAction::InstanceActivated(pi, si, ri, ii));
                    } else if sel.patient_idx.is_some() {
                        self.toggle_tree_selection(bi);
                    }
                }
            }
        }
        (actions, tab_actions)
    }

    /// Draw the Structure View as an opaque overlay covering the right side of
    /// `area_rect` (the focused pane of the Tree View), with a draggable left
    /// edge to resize it.
    ///
    /// Its content starts flush with the top of `area_rect`, so its tab strip
    /// draws at the same height as the browser strip it covers and as the
    /// Viewer's patient strip next door — the three baselines then read as one
    /// horizontal line across the window. `parent_right` is how far right that
    /// baseline may run: the panel edge for the rightmost pane, the pane's own
    /// edge otherwise.
    fn show_structure_view_overlay(
        &mut self,
        ui: &mut egui::Ui,
        area_rect: egui::Rect,
        parent_right: f32,
    ) {
        const MARGIN_X: i8 = 8;
        // No top margin: the drawer's tab strip has to start at the very top of
        // the Tree View content rect, which is where the browser strip (and, in
        // the panel next door, the patient strip) starts — that is what puts all
        // three tab baselines on one continuous line.
        const MARGIN_BOTTOM: i8 = 4;

        // The Tree View's own clip rect reaches past its content margin, out to
        // the panel edge, so the browser strip's baseline runs edge to edge. The
        // drawer's baseline is extended to the same right edge below, otherwise
        // the shared line would break a margin's width short of the Viewer.

        let max_width = structure_view_max_width(area_rect);
        let mut width = structure_view_overlay_width(ui.ctx(), area_rect);

        let overlay_rect = egui::Rect::from_min_max(
            egui::pos2(area_rect.right() - width, area_rect.top()),
            area_rect.max,
        );
        let content_size = egui::vec2(
            (width - 2.0 * MARGIN_X as f32).max(0.0),
            (overlay_rect.height() - MARGIN_BOTTOM as f32).max(0.0),
        );

        // A `Middle`-order Area paints above the (background-layer) tree and,
        // being interactable, swallows clicks so they don't fall through to the
        // tree hidden behind it.
        egui::Area::new(egui::Id::unique("structure_view_overlay"))
            .order(egui::Order::Middle)
            .movable(false)
            .fixed_pos(overlay_rect.min)
            .constrain_to(area_rect)
            .show(ui.ctx(), |ui| {
                // Bound the drawer to the Tree View rect so a long attribute list
                // scrolls inside it instead of growing the overlay past the tree.
                ui.set_max_size(overlay_rect.size());
                // Clip to the drawer (plus the sliver its left separator sits on,
                // and the Tree View's right margin the baseline reaches into).
                // Without this the tab strip's baseline — drawn across the clip
                // rect, which an `Area` sets to the whole Tree View — would paint
                // over the browser strip's line, filling in the gap under the
                // active browser tab.
                ui.set_clip_rect(egui::Rect::from_min_max(
                    egui::pos2(overlay_rect.left() - 1.0, overlay_rect.top()),
                    egui::pos2(
                        parent_right.max(overlay_rect.right()),
                        overlay_rect.bottom(),
                    ),
                ));
                egui::Frame::new()
                    .fill(ui.style().visuals.panel_fill)
                    .inner_margin(egui::Margin {
                        left: MARGIN_X,
                        right: MARGIN_X,
                        top: 0,
                        bottom: MARGIN_BOTTOM,
                    })
                    .show(ui, |ui| {
                        ui.set_min_size(content_size);
                        ui.set_max_width(content_size.x);
                        self.show_structure_view_body(ui);
                    });

                // Draggable left edge: a resize handle plus the separator line.
                let handle_rect = egui::Rect::from_min_max(
                    overlay_rect.left_top(),
                    egui::pos2(overlay_rect.left() + 6.0, overlay_rect.bottom()),
                );
                let resp = ui.interact(
                    handle_rect,
                    egui::Id::unique("structure_view_overlay_resize"),
                    egui::Sense::drag(),
                );
                if resp.hovered() || resp.dragged() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                }
                if resp.dragged() {
                    width = (width - resp.drag_delta().x).clamp(STRUCTURE_VIEW_MIN, max_width);
                }
                let stroke = if resp.dragged() {
                    ui.style().visuals.widgets.active.fg_stroke
                } else if resp.hovered() {
                    ui.style().visuals.widgets.hovered.fg_stroke
                } else {
                    ui.style().visuals.widgets.noninteractive.bg_stroke
                };
                ui.painter()
                    .vline(overlay_rect.left(), overlay_rect.y_range(), stroke);
            });

        ui.ctx()
            .data_mut(|d| d.insert_persisted(egui::Id::unique(STRUCTURE_VIEW_WIDTH_KEY), width));
    }

    /// Render the Structure View pane: its tab strip, then the Attributes tab's
    /// content plus its search actions. RT Bundles and Series Overview moved to
    /// the Viewer as the combined `PatientOverview` tab (plan-39).
    fn show_structure_view_body(&mut self, ui: &mut egui::Ui) {
        // The panel has no title tab of its own: "Structure View" named the
        // container and nothing else, so the content tab is the top level
        // here, level with the browser and patient strips. The strip's trailing
        // ✕ carries what the title tab's did — hide the panel.
        for action in show_structure_tab_strip(ui) {
            match action {
                StructureTabAction::HidePanel => self.show_structure_view = false,
            }
        }

        // ── Active tab body ─────────────────────────────────────────────────
        let mut close_request = false;
        let mut show_results = false;
        let tab = self.browser_mut();
        let result_count = if tab.search.running {
            0
        } else {
            search_match_targets(&tab.patients, &tab.search_marks).len()
        };
        let mut search_ctx = QueryAttributesSearch {
            active: tab.search.active,
            focus_request: &mut tab.search.focus_request,
            close_request: &mut close_request,
            text: &mut tab.search.text,
            running: tab.search.running,
            pending: tab.search.pending,
            total: tab.search.total,
            result_count,
            show_results: &mut show_results,
        };
        let search_triggered = structure_view::show_structure_view(
            ui,
            &tab.structure_view_content,
            &tab.patients,
            &tab.selection,
            &mut search_ctx,
        );
        if close_request {
            // Esc in an empty search field: close the panel and drop highlights.
            self.browser_mut().search.active = false;
            self.browser_mut().search_marks.clear();
        }
        if show_results {
            self.open_search_results(self.active_browser);
        }
        if search_triggered {
            if self.browser().search.running {
                // Queue for after current search finishes
                self.browser_mut().search.queued = Some(self.browser().search.text.clone());
            } else if self.browser().search.text.is_empty() {
                // "Clear" pressed
                self.browser_mut().search_marks.clear();
            } else {
                self.start_search_queries(self.active_browser);
            }
        }
    }

    /// Browser panel body for connected tab `bi` — any pane's, focused or not:
    /// header, load progress, empty-state hints and the patient/study tree.
    /// Reads nothing of the focused tab (plan-81 §3.2). Returns the tree's
    /// actions for the caller to dispatch against `bi`.
    ///
    /// `tree_right` is the x the tree's scroll area ends at (its scrollbar's
    /// position).
    pub(super) fn show_browser_body(
        &mut self,
        ui: &mut egui::Ui,
        bi: usize,
        tree_right: f32,
    ) -> Vec<tree_view::TreeAction> {
        ui.horizontal(|ui| {
            ui.heading("Patients");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .small_button(" ⟳ ")
                    .on_hover_text(
                        "Refresh.\n\nAsks the archive for its whole patient and study list \
                         again — it does not use, and is not shortened by, anything stored \
                         from an earlier session.",
                    )
                    .clicked()
                {
                    self.refresh_tab_from_backend(bi);
                }
                let split = self.tree_split.is_some();
                let orientation = self.tree_split_layout.orientation;
                if ui
                    .selectable_label(split, " ◫ ")
                    .on_hover_text(if split {
                        format!(
                            "Close the split view (Ctrl+Shift+D).\n\nThe {} pane's tabs move \
                             back into the {} one; nothing is disconnected.",
                            PaneSide::Right.name(orientation),
                            PaneSide::Left.name(orientation),
                        )
                    } else {
                        "Split the Tree View (Ctrl+Shift+D): a second tree, on its own \
                         connection, beside this one."
                            .to_owned()
                    })
                    .clicked()
                {
                    self.set_tree_split(!split);
                }
                // The folder changed underneath us and the index has already
                // been reconciled; only the tree is behind (plan-35 4.4).
                if self.browser_tabs[bi].folder_changed {
                    ui.label(
                        egui::RichText::new("●").color(egui::Color32::from_rgb(0xE8, 0xA3, 0x3D)),
                    )
                    .on_hover_text(
                        "There is data this tree does not show — a folder changed on \
                         disk, or the server reported a change that cannot be pointed \
                         at here. Press ⟳ to reload.",
                    );
                }
                if ui.small_button(" + ").on_hover_text("Unfold all").clicked() {
                    for v in &mut self.browser_tabs[bi].tree_state.patients_open {
                        *v = true;
                    }
                    for row in &mut self.browser_tabs[bi].tree_state.studies_open {
                        for v in row {
                            *v = true;
                        }
                    }
                }
                if ui
                    .small_button(" - ")
                    .on_hover_text("Collapse all")
                    .clicked()
                {
                    for v in &mut self.browser_tabs[bi].tree_state.patients_open {
                        *v = false;
                    }
                }
            });
        });
        ui.separator();

        if self.browser_tabs[bi].loading_patients {
            match self.browser_tabs[bi].patients_load_progress {
                Some((processed, total, parsed)) if total > 0 => {
                    let progress = processed as f32 / total as f32;
                    ui.add(
                        egui::ProgressBar::new(progress)
                            .text(format!(
                                "Scanning files: {processed} / {total} (parsed: {parsed})"
                            ))
                            .animate(true),
                    );
                }
                // Enumeration phase of a filesystem scan (`total` not known yet):
                // show the running file count, which on a network share is the
                // only sign of life for minutes at a time.
                Some((processed, _, _)) if processed > 0 => {
                    show_loading_spinner(ui, &format!("Listing files… {processed} found"));
                }
                _ => show_loading_spinner(ui, "Querying patients…"),
            }
            self.show_query_checkin_banner(ui, bi);
            ui.ctx().request_repaint();
        }

        // A tree painted from the stored snapshot says so, and says what is
        // being done about it (plan-46 §5). While the update runs this sits
        // under the spinner; after *Show last known view* it stands alone,
        // because nothing is updating it.
        if let crate::app::types::BrowseHint::Cached {
            fetched_at,
            complete,
            failure,
        } = &self.browser_tabs[bi].browse_hint
        {
            let updating = self.browser_tabs[bi].loading_patients;
            let line = cached_view_line(*fetched_at, *complete, updating, failure.is_some());
            if let Some(err) = failure {
                ui.label(
                    RichText::new(format!("⚠ {line}"))
                        .color(Color32::from_rgb(0xb0, 0x60, 0x00))
                        .strong(),
                )
                .on_hover_text(
                    "The list below was stored on this computer the last time the archive \
                     answered. It could not be brought up to date, and opening anything \
                     in it needs the archive too.",
                );
                ui.label(RichText::new(err).weak());
            } else {
                ui.label(RichText::new(line).color(Color32::from_rgb(0x80, 0x80, 0x90)))
                    .on_hover_text(
                        "This list was stored on this computer the last time the archive was \
                         queried. Series and images are never stored — opening anything here \
                         fetches it from the archive as usual.",
                    );
            }
        }

        // A stopped query keeps the patients it had found (plan-45), so say
        // the list is partial above them.
        if !self.browser_tabs[bi].loading_patients
            && !self.browser_tabs[bi].patients.is_empty()
            && let crate::app::types::BrowseHint::Stopped(secs) = &self.browser_tabs[bi].browse_hint
        {
            ui.label(
                RichText::new(format!(
                    "⚠ You stopped the query after {secs} s — this list may be incomplete. \
                     Press Connect to run it again."
                ))
                .color(Color32::from_rgb(0xb0, 0x60, 0x00)),
            );
        }

        // Empty-state hint: connected without querying, or the last
        // query timed out. Both ask the user to search.
        let mut show_last_known = false;
        if !self.browser_tabs[bi].loading_patients && self.browser_tabs[bi].patients.is_empty() {
            match &self.browser_tabs[bi].browse_hint {
                crate::app::types::BrowseHint::Available(msg) => {
                    ui.add_space(8.0);
                    ui.label(RichText::new(format!("✓ Archive is available ({msg}).")).strong());
                    ui.label(
                        RichText::new(
                            "Enter a Patient Name or Patient ID above, then press \
                                     Connect to search.",
                        )
                        .weak(),
                    );
                    // The user asked not to query, so nothing is queried — but
                    // a tree stored from an earlier session costs nothing to
                    // show (plan-46 §5).
                    show_last_known = ui
                        .button("Show last known view")
                        .on_hover_text(
                            "Show this archive's patient and study list as it was the last \
                             time it was queried, without querying it now. Nothing is \
                             refreshed until you press ⟳.",
                        )
                        .clicked();
                }
                crate::app::types::BrowseHint::Stopped(secs) => {
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(format!("⚠ You stopped the query after {secs} s."))
                            .color(Color32::from_rgb(0xb0, 0x60, 0x00))
                            .strong(),
                    );
                    ui.label(
                        RichText::new(
                            "Press Connect to run it again, or search for a specific Patient \
                             Name or Patient ID to narrow it down.",
                        )
                        .weak(),
                    );
                }
                crate::app::types::BrowseHint::None
                | crate::app::types::BrowseHint::Cached { .. } => {}
            }
        }
        if show_last_known {
            self.show_last_known_view(bi);
        }

        let open_attribute_files = self.open_attribute_files();
        let has_fhir_backend = self.fhir_config_of(bi).is_some();
        // Rows are drag sources only while there is another pane to drop on
        // (plan-81 §4): a single pane keeps drag-to-scroll on its rows.
        let draggable = self.tree_split.is_some();
        let tab = &mut self.browser_tabs[bi];
        let has_ref_backend = tab.reference_backend.is_some();
        let has_delete_backend = tab.delete_backend.is_some();
        // Salt the tree's egui state (scroll position, collapsing
        // headers) per browser tab so tabs don't share it.
        let tab_id = tab.id;
        ui.push_id(("browser_tab", tab_id), |ui| {
            ui.set_max_width((tree_right - ui.max_rect().left()).max(0.0));
            tree_view::show_tree(
                ui,
                &tab.patients,
                &mut tab.tree_state,
                &mut tab.selection,
                &mut tab.multi_selection,
                &open_attribute_files,
                &tab.search_marks,
                &tree_view::ChangeMarks {
                    patients: &tab.changed_patients,
                    studies: &tab.changed_studies,
                    series: &tab.changed_series,
                    reloading: &tab.reloading_patients,
                },
                tab.loading_patients,
                &tab.instance_refs,
                has_ref_backend,
                has_delete_backend,
                has_fhir_backend,
                draggable,
            )
        })
        .inner
    }

    /// "Still running — keep waiting?" prompt for tab `bi`'s query.
    ///
    /// Raised by the check-in watchdog in `task_handler` once the configured
    /// interval passes. The worker thread is *not* touched while this is up, so
    /// every answer but "Stop" costs nothing: the query has been making progress
    /// (or not) the whole time and simply carries on.
    fn show_query_checkin_banner(&mut self, ui: &mut egui::Ui, bi: usize) {
        let Some(checkin) = self.browser_tabs[bi].query_checkin.as_ref() else {
            return;
        };
        if !checkin.prompting {
            return;
        }
        let elapsed = checkin.elapsed_secs();
        let next_ask = (checkin.interval.as_secs() * 2).min(300);
        let label = self.browser_tabs[bi].label();
        // What the query has achieved so far decides whether the user is looking
        // at a stall or at healthy-but-slow work — that is the whole question
        // being asked, so lead with it.
        let detail = match self.browser_tabs[bi].patients_load_progress {
            Some((processed, total, parsed)) if total > 0 => {
                format!("{processed} of {total} files scanned, {parsed} DICOM")
            }
            Some((processed, _, _)) if processed > 0 => format!("{processed} files listed"),
            _ => "no results yet".to_owned(),
        };

        // Snapshot the click, mutate after the closures return (egui borrow rules).
        let mut action: Option<CheckinAnswer> = None;
        ui.add_space(6.0);
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.label(
                RichText::new(format!(
                    "⏳ {label} is still querying — {elapsed} s, {detail}."
                ))
                .color(Color32::from_rgb(0xb0, 0x60, 0x00))
                .strong(),
            );
            ui.label(
                RichText::new(
                    "Nothing has been cancelled. Large folders on a network share can take \
                     minutes to index.",
                )
                .weak(),
            );
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui
                    .button("Keep waiting")
                    .on_hover_text(format!("Ask again in {next_ask} s"))
                    .clicked()
                {
                    action = Some(CheckinAnswer::KeepWaiting);
                }
                if ui
                    .button("Keep waiting, don't ask again")
                    .on_hover_text("Let this query run to completion without further prompts")
                    .clicked()
                {
                    action = Some(CheckinAnswer::DontAskAgain);
                }
                if ui
                    .button("Stop")
                    .on_hover_text(
                        "Abandon the query. Indexing work already done is kept, so running it \
                         again resumes rather than restarts.",
                    )
                    .clicked()
                {
                    action = Some(CheckinAnswer::Stop);
                }
            });
        });

        match action {
            Some(CheckinAnswer::KeepWaiting) => self.keep_waiting_for_query(bi, true),
            Some(CheckinAnswer::DontAskAgain) => self.keep_waiting_for_query(bi, false),
            Some(CheckinAnswer::Stop) => self.stop_patient_query(bi),
            None => {}
        }
    }

    /// Body of blank browser tab `bi` (no connection yet): pick one of the
    /// saved connections, or type an address into the global address bar.
    ///
    /// A pick connects *this* tab — not whichever is focused: in a split Tree
    /// View the picker's popup can lie over the other pane (plan-81 §3.2).
    pub(super) fn show_browser_tab_picker(&mut self, ui: &mut egui::Ui, bi: usize) {
        ui.add_space(24.0);
        ui.vertical_centered(|ui| {
            ui.label(RichText::new("Select a connection for this tab:").strong());
            ui.add_space(8.0);
            let mut picked: Option<String> = None;
            egui::ComboBox::from_id_salt(("browser_tab_picker", self.browser_tabs[bi].id))
                .width(320.0)
                .selected_text("Choose a connection…")
                .show_ui(ui, |ui| {
                    for conn in self.address_bar.history.iter().filter(|c| !c.send_only()) {
                        if ui.selectable_label(false, conn.display_label()).clicked() {
                            picked = Some(conn.address().to_owned());
                        }
                    }
                });
            ui.add_space(8.0);
            ui.label(RichText::new("…or type an address in the address bar above.").weak());
            if let Some(addr) = picked {
                self.focus_browser_tab(bi);
                self.address_bar.current = addr.clone();
                self.address_bar.editing = addr.clone();
                self.browser_tabs[bi].address = addr;
                self.connect_tab(bi, true);
            }
        });
    }
}

/// The one-line header over a tree painted from the stored snapshot
/// (plan-46 §5).
///
/// It names the clock time the list was fetched, because "2 hours ago" is the
/// thing the user would have to compute anyway to decide whether to press ⟳.
/// `updating` is what separates the two states this hint covers: a refresh
/// running behind the tree, and *Show last known view*, where nothing is.
fn cached_view_line(
    fetched_at: std::time::SystemTime,
    complete: bool,
    updating: bool,
    failed: bool,
) -> String {
    let when: chrono::DateTime<chrono::Local> = fetched_at.into();
    let when = when.format("%H:%M").to_string();
    let what = if complete {
        format!("Cached view from {when}")
    } else {
        // The query that produced it was stopped or failed partway, so the list
        // itself may be short — saying only "cached" would overstate it.
        format!("Partial cached view from {when}")
    };
    if failed {
        format!("{what} — the archive could not be reached; press ⟳ to retry")
    } else if updating {
        format!("{what} — updating…")
    } else {
        format!("{what} — press ⟳ to update")
    }
}

#[cfg(test)]
mod tests {
    use super::cached_view_line;
    use std::time::{Duration, SystemTime};

    fn line(complete: bool, updating: bool) -> String {
        cached_view_line(
            SystemTime::now() - Duration::from_secs(3600),
            complete,
            updating,
            false,
        )
    }

    #[test]
    fn a_refreshing_cached_view_says_both_that_it_is_cached_and_that_it_is_moving() {
        let text = line(true, true);
        assert!(text.starts_with("Cached view from "), "{text}");
        assert!(text.ends_with(" — updating…"), "{text}");
    }

    /// After *Show last known view* nothing is updating it, and saying
    /// "updating…" would be a claim about work that is not happening.
    #[test]
    fn a_view_nothing_is_updating_points_at_the_refresh_button_instead() {
        let text = line(true, false);
        assert!(text.ends_with(" — press ⟳ to update"), "{text}");
    }

    /// A snapshot from a stopped or failed query may be short, so the header
    /// must not present it as the whole list.
    #[test]
    fn an_incomplete_snapshot_says_partial() {
        assert!(line(false, true).starts_with("Partial cached view from "));
        assert!(!line(true, true).starts_with("Partial"));
    }

    /// A refresh that failed must not leave the header looking like an ordinary
    /// cached view the user merely has not refreshed yet.
    #[test]
    fn a_failed_refresh_says_the_archive_could_not_be_reached() {
        let text = cached_view_line(SystemTime::now(), true, false, true);
        assert!(text.starts_with("Cached view from "), "{text}");
        assert!(text.contains("could not be reached"), "{text}");
    }

    #[test]
    fn the_line_names_a_clock_time_the_user_can_act_on() {
        let text = line(true, true);
        let when = text
            .trim_start_matches("Cached view from ")
            .split(' ')
            .next()
            .unwrap();
        let (h, m) = when.split_once(':').expect("HH:MM");
        assert!(h.len() == 2 && m.len() == 2, "{text}");
        assert!(h.parse::<u32>().unwrap() < 24 && m.parse::<u32>().unwrap() < 60);
    }
}
