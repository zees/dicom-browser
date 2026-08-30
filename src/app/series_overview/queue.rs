//! The shared thumbnail work queue.
//!
//! Ordinary FIFO over rows already sorted newest-first, with one twist: the UI
//! publishes the series it is currently showing, and those jump the queue.
//!
//! That ordering is the whole reason a patient with hundreds of series feels
//! instant. No single fetch is expensive — one instance, one decode — but
//! hundreds of round trips in a row are, and the user only ever looks at about
//! a dozen cards at a time.
//!
//! Deliberately lock-only, no condvars: "Stop" closes the queue and lets the
//! workers drain out, and "Resume" spawns a fresh pool over what is left. That
//! is simpler to reason about than parking threads, and pausing is rare.

use std::collections::{HashSet, VecDeque};
use std::sync::Mutex;

/// Denormalised metadata for one series, carried from the series query through
/// to the cache write.
///
/// The cache stores these next to the thumbnail so a card can be painted from
/// the cache alone, before any query has come back. Written at thumbnail-build
/// time and not refreshed afterwards: they describe the series as it was when
/// its preview was made, and the live query overwrites the display copy within
/// moments of the panel opening anyway.
#[derive(Debug, Clone, Default)]
pub(in crate::app) struct SeriesMeta {
    pub series_number: String,
    pub series_description: String,
    pub series_date: String,
    pub series_time: String,
    pub study_date: String,
    pub study_description: String,
}

/// One series awaiting a thumbnail.
#[derive(Debug, Clone)]
pub(in crate::app) struct QueueItem {
    pub series_uid: String,
    pub study_uid: String,
    pub modality: String,
    /// Instance count from the series query, when the archive reported one.
    /// Recorded with the thumbnail so a series that later grows is refetched.
    pub reported_count: Option<usize>,
    pub meta: SeriesMeta,
}

#[derive(Default)]
struct Inner {
    pending: VecDeque<QueueItem>,
    /// Series UIDs the panel is currently showing.
    visible: HashSet<String>,
    closed: bool,
}

/// Work queue shared between the UI thread and the thumbnail pool.
#[derive(Default)]
pub(in crate::app) struct ThumbQueue {
    inner: Mutex<Inner>,
}

impl ThumbQueue {
    pub fn new() -> Self {
        Self::default()
    }

    /// Load the queue. Items are consumed in order except where the viewport
    /// overrides it, so callers push in display order (newest first).
    pub fn extend(&self, items: impl IntoIterator<Item = QueueItem>) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.pending.extend(items);
        }
    }

    /// Tell the queue which series are on screen. Cheap enough to call whenever
    /// the visible range changes; callers should skip it when it has not.
    pub fn set_visible(&self, uids: HashSet<String>) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.visible = uids;
        }
    }

    /// Next item to work on: a visible one if any is still outstanding,
    /// otherwise the oldest queued. `None` once drained or closed.
    pub fn take_next(&self) -> Option<QueueItem> {
        let mut inner = self.inner.lock().ok()?;
        if inner.closed {
            return None;
        }
        if !inner.visible.is_empty()
            && let Some(pos) = inner
                .pending
                .iter()
                .position(|it| inner.visible.contains(&it.series_uid))
        {
            return inner.pending.remove(pos);
        }
        inner.pending.pop_front()
    }

    /// Stop handing out work. Workers already inside a fetch finish it and exit.
    pub fn close(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.closed = true;
        }
    }

    pub fn len(&self) -> usize {
        self.inner.lock().map(|i| i.pending.len()).unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(uid: &str) -> QueueItem {
        QueueItem {
            series_uid: uid.to_owned(),
            study_uid: "ST".to_owned(),
            modality: "CT".to_owned(),
            reported_count: None,
            meta: SeriesMeta::default(),
        }
    }

    #[test]
    fn drains_in_insertion_order_when_nothing_is_visible() {
        let q = ThumbQueue::new();
        q.extend([item("a"), item("b"), item("c")]);
        assert_eq!(q.take_next().unwrap().series_uid, "a");
        assert_eq!(q.take_next().unwrap().series_uid, "b");
        assert_eq!(q.take_next().unwrap().series_uid, "c");
        assert!(q.take_next().is_none());
    }

    #[test]
    fn visible_series_jump_the_queue() {
        let q = ThumbQueue::new();
        q.extend((0..10).map(|i| item(&format!("s{i}"))));
        q.set_visible(["s7".to_owned(), "s8".to_owned()].into_iter().collect());
        // The two visible ones come first, in queue order among themselves.
        assert_eq!(q.take_next().unwrap().series_uid, "s7");
        assert_eq!(q.take_next().unwrap().series_uid, "s8");
        // Then the queue resumes from the front.
        assert_eq!(q.take_next().unwrap().series_uid, "s0");
    }

    #[test]
    fn scrolling_away_re_prioritises_without_losing_work() {
        let q = ThumbQueue::new();
        q.extend((0..5).map(|i| item(&format!("s{i}"))));
        q.set_visible(["s4".to_owned()].into_iter().collect());
        assert_eq!(q.take_next().unwrap().series_uid, "s4");
        q.set_visible(["s1".to_owned()].into_iter().collect());
        assert_eq!(q.take_next().unwrap().series_uid, "s1");
        // Nothing was dropped: s0, s2, s3 are still queued.
        assert_eq!(q.len(), 3);
    }

    #[test]
    fn a_visible_series_that_is_no_longer_queued_is_ignored() {
        let q = ThumbQueue::new();
        q.extend([item("a")]);
        q.set_visible(["gone".to_owned()].into_iter().collect());
        assert_eq!(q.take_next().unwrap().series_uid, "a");
    }

    #[test]
    fn closing_stops_handing_out_work_without_discarding_it() {
        let q = ThumbQueue::new();
        q.extend([item("a"), item("b")]);
        q.close();
        assert!(q.take_next().is_none());
        assert_eq!(q.len(), 2, "a closed queue drops nothing on the floor");
    }
}
