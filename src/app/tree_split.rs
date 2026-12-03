//! The split Tree View (plan-81 phase 1): two browser panes side by side (or
//! stacked), each with its own tab strip.
//!
//! **`active_browser` stays the single source of truth.** The focused pane is
//! the pane of `browser_tabs[active_browser]`; the split itself only remembers
//! which tab the *other* pane shows, by [`BrowserTab::id`]. `active_browser` is
//! written directly in many places (workspace restore, overview reloads,
//! temporary swaps), so nothing here mirrors it: [`normalize_split`] runs once
//! per frame and repairs whatever those writers left behind.

use crate::config::{Config, PaneSide, SplitOrientation, TreeSplitLayout};

use super::DicomBrowserApp;
use super::browser_tab::BrowserTab;

/// Gap between the two panes, which is also the divider's drag handle.
pub(super) const DIVIDER: f32 = 6.0;

/// A split Tree View is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TreeSplit {
    /// `BrowserTab::id` of the tab the non-focused pane shows.
    pub other_active: u64,
}

/// Bring the split in step with `active_browser`:
///
/// - not split ⇒ every tab is `Left`;
/// - `other_active` naming no tab, or a tab in the focused pane, is replaced by
///   the first tab of the other pane;
/// - a pane left without tabs closes the split.
pub(super) fn normalize_split(
    tabs: &mut [BrowserTab],
    active: usize,
    split: &mut Option<TreeSplit>,
) {
    let Some(s) = split.as_mut() else {
        all_left(tabs);
        return;
    };
    let Some(focused) = tabs.get(active).map(|t| t.pane) else {
        return;
    };
    let other = focused.other();
    if tabs
        .iter()
        .any(|t| t.id == s.other_active && t.pane == other)
    {
        return;
    }
    match tabs.iter().find(|t| t.pane == other) {
        Some(t) => s.other_active = t.id,
        None => {
            *split = None;
            all_left(tabs);
        }
    }
}

fn all_left(tabs: &mut [BrowserTab]) {
    for t in tabs {
        t.pane = PaneSide::Left;
    }
}

/// Global indices of the tabs in `pane`, in strip order.
pub(super) fn pane_tabs(tabs: &[BrowserTab], pane: PaneSide) -> Vec<usize> {
    tabs.iter()
        .enumerate()
        .filter(|(_, t)| t.pane == pane)
        .map(|(i, _)| i)
        .collect()
}

/// The tab of the same pane that takes over when tab `idx` leaves it (closed,
/// or moved to the other pane): the next one in the strip, else the previous
/// one. `None` when `idx` is its pane's only tab.
pub(super) fn pane_successor(tabs: &[BrowserTab], idx: usize) -> Option<usize> {
    let pane = tabs.get(idx)?.pane;
    let in_pane = pane_tabs(tabs, pane);
    let pos = in_pane.iter().position(|&i| i == idx)?;
    in_pane
        .get(pos + 1)
        .or_else(|| pos.checked_sub(1).and_then(|p| in_pane.get(p)))
        .copied()
}

/// The two pane rects and the divider between them, for a Tree View `area`.
pub(super) fn split_rects(
    area: egui::Rect,
    layout: TreeSplitLayout,
) -> (egui::Rect, egui::Rect, egui::Rect) {
    let f = layout.clamped_fraction();
    match layout.orientation {
        SplitOrientation::SideBySide => {
            let first_w = ((area.width() - DIVIDER) * f).max(0.0);
            let x0 = area.left() + first_w;
            let x1 = (x0 + DIVIDER).min(area.right());
            (
                egui::Rect::from_min_max(area.min, egui::pos2(x0, area.bottom())),
                egui::Rect::from_min_max(egui::pos2(x1, area.top()), area.max),
                egui::Rect::from_min_max(egui::pos2(x0, area.top()), egui::pos2(x1, area.bottom())),
            )
        }
        SplitOrientation::Stacked => {
            let first_h = ((area.height() - DIVIDER) * f).max(0.0);
            let y0 = area.top() + first_h;
            let y1 = (y0 + DIVIDER).min(area.bottom());
            (
                egui::Rect::from_min_max(area.min, egui::pos2(area.right(), y0)),
                egui::Rect::from_min_max(egui::pos2(area.left(), y1), area.max),
                egui::Rect::from_min_max(egui::pos2(area.left(), y0), egui::pos2(area.right(), y1)),
            )
        }
    }
}

/// Write the session's browser tabs into `cfg`: `open_tabs` (skipping blank
/// tabs and addresses `persistable` rejects), and — filled in the same loop, so
/// they stay parallel to it (plan-81 §3.3) — their panes, the focused tab
/// (`active_tab`) and the other pane's tab (`other_active_tab`).
///
/// The split is written only if both panes keep a saved tab: one whose tabs
/// were all skipped would come back as an empty pane.
pub(super) fn write_session_tabs(
    cfg: &mut Config,
    tabs: &[BrowserTab],
    active: usize,
    split: Option<TreeSplit>,
    layout: TreeSplitLayout,
    persistable: impl Fn(&str) -> bool,
) {
    cfg.open_tabs = Vec::new();
    cfg.open_tab_panes = Vec::new();
    cfg.active_tab = None;
    cfg.other_active_tab = None;
    cfg.tree_split = None;
    let other_active = split.map(|s| s.other_active);
    for (i, tab) in tabs.iter().enumerate() {
        let addr = tab.address.trim();
        if addr.is_empty() || !persistable(addr) {
            continue;
        }
        if i == active {
            cfg.active_tab = Some(cfg.open_tabs.len());
        }
        if other_active == Some(tab.id) {
            cfg.other_active_tab = Some(cfg.open_tabs.len());
        }
        cfg.open_tab_panes.push(tab.pane);
        cfg.open_tabs.push(addr.to_owned());
    }
    let both = cfg.open_tab_panes.contains(&PaneSide::Left)
        && cfg.open_tab_panes.contains(&PaneSide::Right);
    if split.is_some() && both {
        cfg.tree_split = Some(layout);
    } else {
        cfg.open_tab_panes.clear();
        cfg.other_active_tab = None;
    }
}

/// The browser tabs saved by [`write_session_tabs`], as restored on startup:
/// the tabs (not connected yet), the focused one and the split.
///
/// A tab's id is its `open_tabs` index, so the saved index of the other
/// pane's tab is its id; [`normalize_split`] repairs whatever the config got
/// wrong (or closes a split that came back with an empty pane).
pub(super) fn restore_session_tabs(cfg: &Config) -> (Vec<BrowserTab>, usize, Option<TreeSplit>) {
    let mut tabs: Vec<BrowserTab> = cfg
        .open_tabs
        .iter()
        .enumerate()
        .map(|(i, addr)| {
            let mut tab = BrowserTab::new(i as u64);
            tab.address = addr.clone();
            tab.pane = cfg.open_tab_panes.get(i).copied().unwrap_or_default();
            tab
        })
        .collect();
    if tabs.is_empty() {
        tabs.push(BrowserTab::new(0));
    }
    let active = cfg
        .active_tab
        .unwrap_or(0)
        .min(tabs.len().saturating_sub(1));
    let mut split = cfg.tree_split.map(|_| TreeSplit {
        other_active: cfg.other_active_tab.unwrap_or(0) as u64,
    });
    normalize_split(&mut tabs, active, &mut split);
    (tabs, active, split)
}

impl DicomBrowserApp {
    /// Once per frame, before anything reads the split (see the module docs).
    pub(super) fn normalize_tree_split(&mut self) {
        if self.active_browser >= self.browser_tabs.len() {
            self.active_browser = 0;
        }
        normalize_split(
            &mut self.browser_tabs,
            self.active_browser,
            &mut self.tree_split,
        );
    }

    /// The focused pane: the pane of the active browser tab.
    pub(super) fn focused_pane(&self) -> PaneSide {
        self.browser_tabs
            .get(self.active_browser)
            .map_or(PaneSide::Left, |t| t.pane)
    }

    /// Index of the tab the non-focused pane shows, while split.
    pub(super) fn other_pane_tab(&self) -> Option<usize> {
        let split = self.tree_split?;
        self.browser_idx_by_id(split.other_active)
    }

    /// Add a browser tab to `pane` — the one way a tab enters `browser_tabs`
    /// (plan-81 §3.1). Returns its index. Does not activate it.
    pub(super) fn push_browser_tab_in(&mut self, mut tab: BrowserTab, pane: PaneSide) -> usize {
        tab.pane = if self.tree_split.is_some() {
            pane
        } else {
            PaneSide::Left
        };
        self.browser_tabs.push(tab);
        self.browser_tabs.len() - 1
    }

    /// [`push_browser_tab_in`](Self::push_browser_tab_in) the focused pane.
    pub(super) fn push_browser_tab(&mut self, tab: BrowserTab) -> usize {
        let pane = self.focused_pane();
        self.push_browser_tab_in(tab, pane)
    }

    /// A fresh, never-reused browser tab id.
    pub(super) fn take_browser_id(&mut self) -> u64 {
        let id = self.next_browser_id;
        self.next_browser_id += 1;
        id
    }

    /// Make `bi` the active tab — focusing its pane — without persisting the
    /// session: focus changes on every click into the other pane, which must
    /// not rewrite `connections.toml` each time.
    pub(super) fn focus_browser_tab(&mut self, bi: usize) {
        if bi >= self.browser_tabs.len() || bi == self.active_browser {
            return;
        }
        let leaving = &self.browser_tabs[self.active_browser];
        if let Some(split) = self.tree_split.as_mut()
            && self.browser_tabs[bi].pane != leaving.pane
        {
            // The pane losing focus keeps showing the tab it had.
            split.other_active = leaving.id;
        }
        self.active_browser = bi;
        self.sync_address_bar_to_active_tab();
    }

    /// Run `f` with browser tab `bi` temporarily active, so every handler that
    /// addresses "the" browser tab (`self.browser()`) addresses `bi` — how a
    /// pane's tree actions are dispatched without moving focus (plan-81 §3.2).
    /// A handler that itself made another tab active keeps that change.
    pub(super) fn with_browser<R>(&mut self, bi: usize, f: impl FnOnce(&mut Self) -> R) -> R {
        if bi == self.active_browser || bi >= self.browser_tabs.len() {
            return f(self);
        }
        let previous = self.browser_tabs[self.active_browser].id;
        let swapped = self.browser_tabs[bi].id;
        self.active_browser = bi;
        let result = f(self);
        let still_swapped =
            self.browser_tabs.get(self.active_browser).map(|t| t.id) == Some(swapped);
        if still_swapped && let Some(i) = self.browser_idx_by_id(previous) {
            self.active_browser = i;
        }
        if self.active_browser >= self.browser_tabs.len() {
            self.active_browser = self.browser_idx_by_id(previous).unwrap_or(0);
        }
        result
    }

    /// Open or close the split (View → Split Tree View, ◫, Ctrl+Shift+D).
    ///
    /// Opening moves the tab after the focused one to the right pane, or opens
    /// a blank tab there when there is only one. Closing merges the right
    /// pane's tabs into the left; nothing is disconnected.
    pub(super) fn set_tree_split(&mut self, on: bool) {
        match (on, self.tree_split.is_some()) {
            (true, false) => {
                let n = self.browser_tabs.len();
                let active = self.active_browser;
                for t in &mut self.browser_tabs {
                    t.pane = PaneSide::Left;
                }
                let other_id = match (n > 1).then(|| (active + 1) % n) {
                    Some(i) => {
                        self.browser_tabs[i].pane = PaneSide::Right;
                        self.browser_tabs[i].id
                    }
                    None => {
                        let id = self.take_browser_id();
                        let mut tab = BrowserTab::new(id);
                        tab.pane = PaneSide::Right;
                        self.browser_tabs.push(tab);
                        id
                    }
                };
                self.tree_split = Some(TreeSplit {
                    other_active: other_id,
                });
            }
            (false, true) => {
                self.tree_split = None;
                all_left(&mut self.browser_tabs);
            }
            _ => return,
        }
        self.persist_address_history();
    }

    /// Move tab `bi` to the other pane (opening the split if needed) and focus
    /// it there. A pane's last tab stays (plan-81 Q4).
    pub(super) fn move_browser_tab_to_other_pane(&mut self, bi: usize) {
        if bi >= self.browser_tabs.len() {
            return;
        }
        let from = self.browser_tabs[bi].pane;
        if pane_tabs(&self.browser_tabs, from).len() <= 1 {
            return;
        }
        let moved = self.browser_tabs[bi].id;
        let successor = pane_successor(&self.browser_tabs, bi).map(|i| self.browser_tabs[i].id);
        let split = self.tree_split.get_or_insert(TreeSplit { other_active: 0 });
        // What the pane `bi` leaves shows afterwards: the tab it already
        // showed, unless that was `bi` itself.
        let shown_in_from = if from == self.browser_tabs[self.active_browser].pane {
            self.browser_tabs[self.active_browser].id
        } else {
            split.other_active
        };
        let left_behind = if shown_in_from == moved {
            successor
        } else {
            Some(shown_in_from)
        };
        if let Some(id) = left_behind {
            split.other_active = id;
        }
        self.browser_tabs[bi].pane = from.other();
        self.active_browser = bi;
        self.sync_address_bar_to_active_tab();
        self.persist_address_history();
    }

    /// Focus the other pane (F6).
    pub(super) fn focus_other_pane(&mut self) {
        if let Some(bi) = self.other_pane_tab() {
            self.focus_browser_tab(bi);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tabs(panes: &[PaneSide]) -> Vec<BrowserTab> {
        panes
            .iter()
            .enumerate()
            .map(|(i, &p)| {
                let mut t = BrowserTab::new(i as u64 * 10);
                t.pane = p;
                t
            })
            .collect()
    }

    use PaneSide::{Left as L, Right as R};

    #[test]
    fn not_split_means_every_tab_is_left() {
        let mut t = tabs(&[L, R, R]);
        let mut split = None;
        normalize_split(&mut t, 0, &mut split);
        assert!(t.iter().all(|t| t.pane == L));
    }

    #[test]
    fn a_valid_other_tab_is_kept() {
        let mut t = tabs(&[L, R, R]);
        let mut split = Some(TreeSplit { other_active: 20 });
        normalize_split(&mut t, 0, &mut split);
        assert_eq!(split, Some(TreeSplit { other_active: 20 }));
    }

    #[test]
    fn a_dangling_other_tab_falls_back_to_the_first_of_that_pane() {
        let mut t = tabs(&[L, R, R]);
        let mut split = Some(TreeSplit { other_active: 99 });
        normalize_split(&mut t, 0, &mut split);
        assert_eq!(split, Some(TreeSplit { other_active: 10 }));
    }

    /// `active_browser` was moved across panes by a direct writer: the other
    /// pane may not point into the now-focused one.
    #[test]
    fn an_other_tab_in_the_focused_pane_is_repaired() {
        let mut t = tabs(&[L, L, R]);
        let mut split = Some(TreeSplit { other_active: 20 });
        // Focus is now on the right pane (tab 2); 20 is that very tab.
        normalize_split(&mut t, 2, &mut split);
        assert_eq!(split, Some(TreeSplit { other_active: 0 }));
    }

    #[test]
    fn an_empty_pane_closes_the_split() {
        let mut t = tabs(&[R, R]);
        let mut split = Some(TreeSplit { other_active: 0 });
        normalize_split(&mut t, 0, &mut split);
        assert_eq!(split, None);
        assert!(t.iter().all(|t| t.pane == L));
    }

    #[test]
    fn pane_tabs_keep_strip_order_and_global_indices() {
        let t = tabs(&[L, R, L, R]);
        assert_eq!(pane_tabs(&t, L), vec![0, 2]);
        assert_eq!(pane_tabs(&t, R), vec![1, 3]);
    }

    #[test]
    fn the_successor_stays_in_the_pane() {
        let t = tabs(&[L, R, L, R, L]);
        // Next in the pane, skipping the other pane's tabs.
        assert_eq!(pane_successor(&t, 0), Some(2));
        // The pane's last: the previous one.
        assert_eq!(pane_successor(&t, 4), Some(2));
        assert_eq!(pane_successor(&t, 3), Some(1));
        // A pane's only tab has none.
        let t = tabs(&[L, R]);
        assert_eq!(pane_successor(&t, 1), None);
    }

    fn session(spec: &[(&str, PaneSide)]) -> Vec<BrowserTab> {
        spec.iter()
            .enumerate()
            .map(|(i, &(addr, pane))| {
                let mut t = BrowserTab::new(100 + i as u64);
                t.address = addr.to_owned();
                t.pane = pane;
                t
            })
            .collect()
    }

    /// A persisted address: everything but blanks and the "tmp" test marker.
    fn persistable(addr: &str) -> bool {
        !addr.starts_with("tmp")
    }

    #[test]
    fn panes_stay_aligned_with_open_tabs_when_tabs_are_skipped() {
        // Skipped: a blank tab and an ephemeral one, on both sides.
        let tabs = session(&[
            ("", L),
            ("/a", L),
            ("tmp/zip", R),
            ("pacs", R),
            ("/b", L),
            ("web", R),
        ]);
        let mut cfg = Config::default();
        let split = Some(TreeSplit { other_active: 104 }); // "/b", in the left pane
        let layout = TreeSplitLayout {
            orientation: SplitOrientation::Stacked,
            fraction: 0.3,
        };
        write_session_tabs(&mut cfg, &tabs, 3, split, layout, persistable); // focus "pacs"
        assert_eq!(cfg.open_tabs, ["/a", "pacs", "/b", "web"]);
        assert_eq!(cfg.open_tab_panes, [L, R, L, R]);
        assert_eq!(cfg.active_tab, Some(1));
        assert_eq!(cfg.other_active_tab, Some(2));
        assert_eq!(cfg.tree_split, Some(layout));

        // And back: same panes, focus and other-pane tab.
        let (restored, active, split) = restore_session_tabs(&cfg);
        let addrs: Vec<_> = restored.iter().map(|t| t.address.as_str()).collect();
        assert_eq!(addrs, ["/a", "pacs", "/b", "web"]);
        assert_eq!(
            restored.iter().map(|t| t.pane).collect::<Vec<_>>(),
            [L, R, L, R]
        );
        assert_eq!(restored[active].address, "pacs");
        let other = split.expect("split restored").other_active;
        assert_eq!(
            restored.iter().find(|t| t.id == other).unwrap().address,
            "/b"
        );
    }

    #[test]
    fn a_split_whose_pane_has_no_saved_tab_is_not_written() {
        let tabs = session(&[("/a", L), ("/b", L), ("", R)]);
        let mut cfg = Config::default();
        let split = Some(TreeSplit { other_active: 102 });
        write_session_tabs(
            &mut cfg,
            &tabs,
            0,
            split,
            TreeSplitLayout::default(),
            persistable,
        );
        assert_eq!(cfg.open_tabs, ["/a", "/b"]);
        assert!(cfg.open_tab_panes.is_empty());
        assert_eq!(cfg.other_active_tab, None);
        assert_eq!(cfg.tree_split, None);
    }

    #[test]
    fn without_a_split_nothing_pane_related_is_written() {
        let tabs = session(&[("/a", L), ("/b", L)]);
        let mut cfg = Config::default();
        write_session_tabs(
            &mut cfg,
            &tabs,
            1,
            None,
            TreeSplitLayout::default(),
            persistable,
        );
        assert_eq!(cfg.active_tab, Some(1));
        assert!(cfg.open_tab_panes.is_empty());
        assert_eq!(cfg.tree_split, None);
    }

    /// A config from before the split: every tab Left, no split.
    #[test]
    fn an_old_config_restores_a_single_pane() {
        let cfg: Config = toml::from_str("open_tabs = [\"/a\", \"/b\"]\nactive_tab = 1\n").unwrap();
        let (tabs, active, split) = restore_session_tabs(&cfg);
        assert_eq!(active, 1);
        assert_eq!(split, None);
        assert!(tabs.iter().all(|t| t.pane == L));
    }

    #[test]
    fn the_split_survives_a_toml_roundtrip() {
        let tabs = session(&[("/a", L), ("pacs", R)]);
        let mut cfg = Config::default();
        let layout = TreeSplitLayout {
            orientation: SplitOrientation::SideBySide,
            fraction: 0.6,
        };
        write_session_tabs(
            &mut cfg,
            &tabs,
            0,
            Some(TreeSplit { other_active: 101 }),
            layout,
            persistable,
        );
        let text = toml::to_string_pretty(&cfg).unwrap();
        let parsed: Config = toml::from_str(&text).unwrap();
        assert_eq!(parsed.open_tab_panes, [L, R]);
        assert_eq!(parsed.other_active_tab, Some(1));
        assert_eq!(parsed.tree_split, Some(layout));
    }

    #[test]
    fn split_rects_tile_the_area_with_the_divider_between() {
        let area = egui::Rect::from_min_size(egui::pos2(10.0, 20.0), egui::vec2(406.0, 300.0));
        for orientation in [SplitOrientation::SideBySide, SplitOrientation::Stacked] {
            let layout = TreeSplitLayout {
                orientation,
                fraction: 0.5,
            };
            let (a, b, d) = split_rects(area, layout);
            assert_eq!(a.min, area.min);
            assert_eq!(b.max, area.max);
            match orientation {
                SplitOrientation::SideBySide => {
                    assert_eq!(a.right(), d.left());
                    assert_eq!(d.right(), b.left());
                    assert_eq!(d.width(), DIVIDER);
                    assert_eq!(a.width(), b.width());
                }
                SplitOrientation::Stacked => {
                    assert_eq!(a.bottom(), d.top());
                    assert_eq!(d.bottom(), b.top());
                    assert_eq!(d.height(), DIVIDER);
                    assert_eq!(a.height(), b.height());
                }
            }
        }
    }

    #[test]
    fn a_wild_fraction_never_collapses_a_pane() {
        let area = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1006.0, 100.0));
        for fraction in [0.0, 1.0, -3.0, f32::NAN, f32::INFINITY] {
            let (a, b, _) = split_rects(
                area,
                TreeSplitLayout {
                    orientation: SplitOrientation::SideBySide,
                    fraction,
                },
            );
            assert!(a.width() >= 200.0 && b.width() >= 200.0, "{fraction}");
        }
    }
}
