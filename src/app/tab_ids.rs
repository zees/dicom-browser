//! Stable viewer-tab identity (plan-54).
//!
//! `instance_tabs` positions shift whenever a tab is closed, so nothing that
//! outlives a frame — a worker's task results, the per-tab state the app
//! buffers between frames — may hold one. They hold a [`TabId`] instead and
//! resolve it to the current position at the moment they need it; a tab that
//! has been closed resolves to `None` and its results are dropped.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::DicomBrowserApp;
use super::types::{TabId, ViewerTab, ViewerTabInit};
use super::workspace_restore::PendingMpr;
use crate::model::RawFrame;

/// One buffered streamed frame: tab, instance order, frame within the
/// instance, the frame, and its SOP Instance UID.
pub(super) type InboxFrame = (TabId, usize, usize, RawFrame, String);

/// Per-tab state the app keeps across frames, keyed by [`TabId`].
#[derive(Default)]
pub(super) struct PendingTabState {
    /// Frames buffered from the worker until `release_pending_frames` hands
    /// them all to their viewer, later in the same
    /// `process_background_results` pass.
    pub frame_inbox: VecDeque<InboxFrame>,
    /// Tabs for which `SeriesViewerDone` arrived but `frame_inbox` still holds
    /// frames; finalized once the inbox drains.
    pub done: HashSet<TabId>,
    /// MPR viewer settings from a workspace restore, applied once the tab's
    /// volume (and structures, for RT tabs) have loaded.
    pub workspace_mpr: HashMap<TabId, PendingMpr>,
    /// Cancellable workers filling a tab. Dropping an entry, which every
    /// path below does once its tab is gone, cancels the worker.
    pub workers: HashMap<TabId, CancelOnDrop>,
}

/// Sets its flag when dropped: a worker checks the flag and stops once the
/// tab it fills has closed.
pub(super) struct CancelOnDrop(pub Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

impl PendingTabState {
    /// Drop everything held for `id`.
    pub fn forget(&mut self, id: TabId) {
        self.frame_inbox.retain(|f| f.0 != id);
        self.done.remove(&id);
        self.workspace_mpr.remove(&id);
        self.workers.remove(&id);
    }

    /// Drop everything held for tabs that are no longer in `tabs`.
    pub fn retain_live(&mut self, tabs: &[ViewerTab]) {
        let live = |id: &TabId| tabs.iter().any(|t| t.id == *id);
        self.frame_inbox.retain(|f| live(&f.0));
        self.done.retain(live);
        self.workspace_mpr.retain(|id, _| live(id));
        self.workers.retain(|id, _| live(id));
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

/// Current position of tab `id` in `tabs`, or `None` once it has been closed.
pub(super) fn tab_idx_by_id(tabs: &[ViewerTab], id: TabId) -> Option<usize> {
    tabs.iter().position(|t| t.id == id)
}

/// Tab `id` in `tabs`, or `None` once it has been closed — a background
/// result arrived for a tab the user closed, and the caller drops it.
///
/// Borrows only `tabs`, like the `instance_tabs.get_mut(idx)` it replaces, so
/// a handler can keep the tab while it sets `self.status` and the like.
pub(super) fn tab_mut(tabs: &mut [ViewerTab], id: TabId) -> Option<&mut ViewerTab> {
    let tab = tabs.iter_mut().find(|t| t.id == id);
    if tab.is_none() {
        log::debug!("[TABS] result for closed viewer tab {id} dropped");
    }
    tab
}

impl DicomBrowserApp {
    /// Append a new viewer tab with a fresh id. Returns its position (valid
    /// for this frame only) and its id (valid for as long as the tab lives).
    pub(super) fn push_tab(&mut self, init: ViewerTabInit) -> (usize, TabId) {
        let id = self.next_tab_id;
        self.next_tab_id = id.next();
        self.instance_tabs.push(init.into_tab(id));
        (self.instance_tabs.len() - 1, id)
    }

    /// Resolve a tab id (as carried by task results) to its current index, or
    /// `None` if the tab has been closed.
    pub(super) fn tab_idx_by_id(&self, id: TabId) -> Option<usize> {
        tab_idx_by_id(&self.instance_tabs, id)
    }

    /// The tab with id `id`, or `None` if it has been closed.
    pub(super) fn tab_by_id(&self, id: TabId) -> Option<&ViewerTab> {
        self.instance_tabs.iter().find(|t| t.id == id)
    }

    /// The tab with id `id`, or `None` if it has been closed; see [`tab_mut`].
    pub(super) fn tab_by_id_mut(&mut self, id: TabId) -> Option<&mut ViewerTab> {
        tab_mut(&mut self.instance_tabs, id)
    }

    /// Remove the tab at `idx` together with the per-tab state held for it.
    /// Does not touch `active_tab`; callers pick the successor.
    pub(super) fn remove_tab(&mut self, idx: usize) {
        if idx < self.instance_tabs.len() {
            let id = self.instance_tabs.remove(idx).id;
            self.tab_pending.forget(id);
        }
    }

    /// Drop the per-tab state of tabs closed by code that removes from
    /// `instance_tabs` directly (the instance tab strip works on the vector,
    /// not the app).
    pub(super) fn forget_closed_tabs(&mut self) {
        self.tab_pending.retain_live(&self.instance_tabs);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::types::{TabContent, TabGroup};

    fn tab(id: u64) -> ViewerTab {
        ViewerTabInit {
            label: format!("tab {id}"),
            detail: None,
            content: TabContent::FhirNotifications {
                viewer: Box::new(
                    crate::ui::fhir_notifications_view::FhirNotificationsView::default(),
                ),
            },
            origin_address: String::new(),
            group: TabGroup::Misc,
        }
        .into_tab(TabId::for_test(id))
    }

    fn frame(id: u64) -> InboxFrame {
        let frame = RawFrame::Rgb {
            rgba: Vec::new(),
            rows: 0,
            cols: 0,
        };
        (TabId::for_test(id), 0, 0, frame, String::new())
    }

    fn pending(ids: &[u64]) -> PendingTabState {
        let mut p = PendingTabState::default();
        for &id in ids {
            let id_ = TabId::for_test(id);
            p.frame_inbox.push_back(frame(id));
            p.done.insert(id_);
            p.workspace_mpr.insert(
                id_,
                PendingMpr {
                    state: Box::default(),
                    wait_for_structures: false,
                },
            );
        }
        p
    }

    fn held(p: &PendingTabState, id: u64) -> (bool, bool, bool) {
        let id = TabId::for_test(id);
        (
            p.frame_inbox.iter().any(|f| f.0 == id),
            p.done.contains(&id),
            p.workspace_mpr.contains_key(&id),
        )
    }

    #[test]
    fn forget_purges_only_the_removed_tab() {
        let mut p = pending(&[1, 2, 3]);
        p.forget(TabId::for_test(2));
        assert_eq!(held(&p, 1), (true, true, true));
        assert_eq!(held(&p, 2), (false, false, false));
        assert_eq!(held(&p, 3), (true, true, true));
    }

    #[test]
    fn retain_live_purges_closed_tabs_only() {
        let mut p = pending(&[1, 2, 3]);
        let tabs = vec![tab(1), tab(3)];
        p.retain_live(&tabs);
        assert_eq!(held(&p, 1), (true, true, true));
        assert_eq!(held(&p, 2), (false, false, false));
        assert_eq!(held(&p, 3), (true, true, true));
    }

    #[test]
    fn ids_are_never_reused() {
        let mut next = TabId::FIRST;
        let mut seen = HashSet::new();
        for _ in 0..100 {
            assert!(seen.insert(next));
            next = next.next();
        }
    }

    /// A result addressed to tab B still finds B after an earlier tab A was
    /// closed; a result addressed to A finds nothing.
    #[test]
    fn id_survives_closing_an_earlier_tab() {
        let mut tabs = vec![tab(10), tab(11), tab(12)];
        let (a, b) = (TabId::for_test(10), TabId::for_test(11));
        assert_eq!(tab_idx_by_id(&tabs, b), Some(1));
        tabs.remove(0);
        assert_eq!(tab_idx_by_id(&tabs, b), Some(0));
        assert_eq!(tabs[0].label, "tab 11");
        assert_eq!(tab_idx_by_id(&tabs, a), None);
    }
}
