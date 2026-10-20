//! Polling an archive's change feed for outside changes (plan-41).
//!
//! Shaped after [`FolderWatchState`](crate::app::folder_watch::FolderWatchState),
//! the other external-event source that reconciles itself from the tab list:
//! background machinery owned by the app, drained once per frame by
//! [`ChangePollState::pump`], stopped on `Drop`.
//!
//! What arrives here is a *set of patient IDs*, which is all the tree marker
//! needs — the feed is asked at `level=patient` so a thousand-instance send
//! collapses to one name server-side rather than being paginated through here.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use log::{debug, info, warn};

use crate::archive_tree_cache::ArchiveTreeCache;
use crate::backend::watch::{ChangeFeed, ChangedScope, PollOutcome};

use super::DicomBrowserApp;
use super::types::TaskResult;

/// Transport failures tolerated silently before saying something.
///
/// A single failed poll is noise — the server restarting, a laptop's wifi
/// blinking. Three in a row is a fact worth one line in the log.
const QUIET_FAILURES: u32 = 3;

/// Granularity at which the polling thread notices a stop request.
const STOP_CHECK: Duration = Duration::from_millis(250);

/// One tab's request to poll a connection's feed.
pub struct PollRequest {
    pub browser_id: u64,
    /// Keys the poller: two tabs on one archive share a thread and a cursor.
    pub address: String,
    pub feed: Arc<dyn ChangeFeed>,
    pub interval: Duration,
    /// Where to persist this feed's cursor, or `None` when this connection may
    /// remember nothing at all (plan-46 §4.4.1).
    ///
    /// With it, the poller resumes from where the last session stopped instead
    /// of re-establishing from `None`, so a change made while the app was
    /// closed still marks its patient — and the next connect's delta probe has
    /// a cursor to replay from. Without it, the pre-plan-46 behaviour: the
    /// first poll establishes a cursor and reports nothing.
    pub archive_key: Option<String>,
}

/// What one poll reported, addressed to the tabs on that connection.
pub struct ChangeReport {
    pub browser_ids: Vec<u64>,
    pub scopes: Vec<ChangedScope>,
    pub truncated: bool,
}

/// The tabs, feed handle, interval and cursor store collected for one
/// connection in `sync_pollers`.
type PollGroup = (Vec<u64>, Arc<dyn ChangeFeed>, Duration, Option<String>);

/// Sent from the polling thread to `pump`.
struct PollMessage {
    scopes: Vec<ChangedScope>,
    truncated: bool,
}

struct PollEntry {
    rx: mpsc::Receiver<PollMessage>,
    /// Dropping this stops the thread at its next check.
    stop: Arc<AtomicBool>,
    /// Tabs currently open on this connection; the poller lives while any remain.
    browser_ids: Vec<u64>,
}

impl Drop for PollEntry {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub struct ChangePollState {
    /// Keyed by connection address, so one archive is polled once however many
    /// tabs are open on it.
    pollers: HashMap<String, PollEntry>,
}

impl ChangePollState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Start pollers for connections that want one and stop those with no tab
    /// left.
    pub fn sync_pollers(&mut self, wanted: &[PollRequest], ctx: &egui::Context) {
        let mut by_address: HashMap<String, PollGroup> = HashMap::new();
        for req in wanted {
            if req.interval.is_zero() {
                continue; // polling switched off for this connection
            }
            by_address
                .entry(req.address.clone())
                .and_modify(|(ids, _, _, _)| ids.push(req.browser_id))
                .or_insert_with(|| {
                    (
                        vec![req.browser_id],
                        Arc::clone(&req.feed),
                        req.interval,
                        req.archive_key.clone(),
                    )
                });
        }

        self.pollers.retain(|address, _| {
            let keep = by_address.contains_key(address);
            if !keep {
                info!("change feed: stopped polling {address}");
            }
            keep
        });

        for (address, (ids, feed, interval, archive_key)) in by_address {
            if let Some(entry) = self.pollers.get_mut(&address) {
                entry.browser_ids = ids;
                continue;
            }
            let (tx, rx) = mpsc::channel::<PollMessage>();
            let stop = Arc::new(AtomicBool::new(false));
            spawn_poller(
                address.clone(),
                feed,
                interval,
                archive_key,
                tx,
                Arc::clone(&stop),
                ctx.clone(),
            );
            self.pollers.insert(
                address,
                PollEntry {
                    rx,
                    stop,
                    browser_ids: ids,
                },
            );
        }
    }

    /// Drain every poller once per frame, one report per connection.
    #[must_use]
    pub fn pump(&mut self) -> Vec<ChangeReport> {
        let mut out = Vec::new();
        for entry in self.pollers.values_mut() {
            let mut scopes: Vec<ChangedScope> = Vec::new();
            let mut truncated = false;
            // Several polls can land between two frames when catching up on a
            // backlog, so collapse them into one report.
            while let Ok(msg) = entry.rx.try_recv() {
                scopes.extend(msg.scopes);
                truncated |= msg.truncated;
            }
            if scopes.is_empty() && !truncated {
                continue;
            }
            // Two polls can name the same series; marking is idempotent, but
            // de-duplicating here keeps the report honest about how much moved.
            scopes.dedup();
            out.push(ChangeReport {
                browser_ids: entry.browser_ids.clone(),
                scopes,
                truncated,
            });
        }
        out
    }
}

impl Drop for ChangePollState {
    fn drop(&mut self) {
        // Each `PollEntry`'s own `Drop` signals its thread.
        self.pollers.clear();
    }
}

// ---------------------------------------------------------------------------
// Per-frame driver
// ---------------------------------------------------------------------------

impl DicomBrowserApp {
    /// Keep the change-feed pollers in step with the open tabs, then forward
    /// whatever they reported (plan-41).
    ///
    /// Unlike the folder watcher this dispatches no worker: the poller thread
    /// has already done the I/O, and what arrives is a list of patient IDs that
    /// only has to reach the tab state.
    pub(super) fn pump_change_poll(&mut self, ctx: &egui::Context) {
        let signature = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            for tab in &self.browser_tabs {
                if tab.change_backend.is_none() {
                    continue;
                }
                tab.id.hash(&mut h);
                tab.address.hash(&mut h);
                // A tab can have its interval edited without its id changing.
                if let Some(crate::config::Connection::DicomWeb(cfg)) = &tab.connection {
                    cfg.change_poll_secs.hash(&mut h);
                }
            }
            h.finish()
        };
        if self.change_poll_signature != Some(signature) {
            self.change_poll_signature = Some(signature);
            let wanted: Vec<PollRequest> = self
                .browser_tabs
                .iter()
                .filter_map(|tab| {
                    let feed = tab.change_backend.as_ref()?;
                    // Only a DICOMweb connection carries a poll interval, and
                    // only a DICOMweb backend offers a feed at all.
                    let secs = match &tab.connection {
                        Some(crate::config::Connection::DicomWeb(cfg)) => cfg.change_poll_secs,
                        _ => return None,
                    };
                    Some(PollRequest {
                        browser_id: tab.id,
                        address: tab.address.clone(),
                        feed: Arc::clone(feed),
                        interval: Duration::from_secs(secs),
                        // Only the cursor, never the tree: this is what
                        // `ProbeStateOnly` sells, and it is an integer
                        // (plan-46 §6.1).
                        archive_key: crate::app::navigation::archive_cache_policy(
                            tab.connection.as_ref(),
                            self.archive_tree_cache,
                        )
                        .probe_state
                        .then(|| {
                            tab.connection
                                .as_ref()
                                .map(crate::sqlite_cache::archive_key)
                        })
                        .flatten(),
                    })
                })
                .collect();
            self.change_poll.sync_pollers(&wanted, ctx);
        }

        for report in self.change_poll.pump() {
            let _ = self.task_tx.send(TaskResult::ChangesPolled {
                browser_ids: report.browser_ids,
                scopes: report.scopes,
                truncated: report.truncated,
            });
        }
    }
}

/// The polling thread: owns the cursor, never touches the tree.
///
/// It repaints after every report because the UI is otherwise idle — `pump` only
/// runs on a frame, and without a repaint request a marker could sit unshown
/// until the user moved the mouse.
#[allow(clippy::too_many_arguments)]
fn spawn_poller(
    address: String,
    feed: Arc<dyn ChangeFeed>,
    interval: Duration,
    archive_key: Option<String>,
    tx: mpsc::Sender<PollMessage>,
    stop: Arc<AtomicBool>,
    ctx: egui::Context,
) {
    std::thread::spawn(move || {
        // Resume where the last session stopped when this connection is allowed
        // to remember that (plan-46 §4.4.1). Otherwise `None`, which establishes
        // a cursor *without replaying history*, so connecting never lights up
        // the whole tree.
        let store = archive_key.map(|key| (ArchiveTreeCache::open_default(), key));
        let mut cursor: Option<u64> = store
            .as_ref()
            .and_then(|(cache, key)| cache.probe_state(key).feed_cursor);
        if let Some(from) = cursor {
            debug!("change feed: {address} resuming from stored cursor {from}");
        }
        let mut failures: u32 = 0;
        let mut next_poll = Instant::now();

        loop {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            if Instant::now() < next_poll {
                std::thread::sleep(STOP_CHECK);
                continue;
            }

            match feed.poll_changes(cursor) {
                Ok(PollOutcome::Unsupported) => {
                    debug!("change feed: {address} has none; poller exiting");
                    return;
                }
                Ok(PollOutcome::Batch(batch)) => {
                    failures = 0;
                    let first = cursor.is_none();
                    let advanced = cursor != Some(batch.last);
                    cursor = Some(batch.last);
                    // Written back as it advances, so a long session does not
                    // lose its place on a crash and the next session's delta
                    // probe has something to replay from. Only on a real
                    // advance: an unchanged cursor is the common answer and
                    // does not deserve a write every interval.
                    if advanced && let Some((cache, key)) = &store {
                        let mut state = cache.probe_state(key);
                        state.feed_cursor = cursor;
                        cache.set_probe_state(key, &state);
                    }

                    // The cursor-establishing poll reports nothing by contract;
                    // guard anyway so a server that ignores `since` cannot make
                    // every patient look new on connect.
                    if !first && (!batch.scopes.is_empty() || batch.truncated) {
                        debug!(
                            "change feed: {address} reported {} scope(s){}",
                            batch.scopes.len(),
                            if batch.truncated { ", truncated" } else { "" }
                        );
                        if tx
                            .send(PollMessage {
                                scopes: batch.scopes,
                                truncated: batch.truncated,
                            })
                            .is_err()
                        {
                            return; // app dropped the poller
                        }
                        ctx.request_repaint();
                    }

                    // More is already waiting: keep going rather than draining
                    // a backlog one page per interval.
                    next_poll = if batch.done {
                        Instant::now() + interval
                    } else {
                        Instant::now()
                    };
                }
                Err(e) => {
                    failures += 1;
                    if failures == QUIET_FAILURES {
                        warn!("change feed: {address} unreachable ({e}); still trying quietly");
                    } else {
                        debug!("change feed: {address} poll failed: {e}");
                    }
                    // Keep the cursor: the changes are still on the server, and
                    // resetting it would replay or skip. A failed poll is not
                    // evidence that anything changed, so nothing is reported.
                    next_poll = Instant::now() + interval;
                }
            }
        }
    });
}
