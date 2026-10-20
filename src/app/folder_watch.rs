//! Watching open folder connections for outside changes (plan-35, phase 1).
//!
//! Shaped after [`FhirState`](crate::app::fhir_state::FhirState), the other
//! external-event source in this app: background machinery owned by the app,
//! drained once per frame by [`FolderWatchState::pump`], stopped on `Drop`.
//!
//! What arrives here is a *coalesced set of changed paths*, which is exactly
//! the input `WatchableRoot::sync_paths` takes — the reconciliation itself is
//! incremental and never re-walks the whole root.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use log::{debug, info, warn};
use notify::{RecommendedWatcher, RecursiveMode};
use notify_debouncer_mini::{DebouncedEvent, Debouncer, new_debouncer};

use crate::backend::DicomBackend;
use crate::backend::watch::WatchableRoot;
use crate::config::WatchMode;

use super::DicomBrowserApp;
use super::types::{FolderUpdate, TaskResult};

/// Quiet period the debouncer coalesces over.
///
/// A send into a watched folder writes hundreds of files; without this the app
/// would sync once per file. Long enough to batch a burst, short enough that a
/// single dropped-in study feels immediate.
const DEBOUNCE: Duration = Duration::from_millis(750);

/// One watcher, shared by every tab open on the same root.
struct WatchEntry {
    /// Dropping this unwatches. Never read — held for its `Drop`.
    _debouncer: Debouncer<RecommendedWatcher>,
    rx: mpsc::Receiver<Vec<PathBuf>>,
    /// Tabs currently open on this root; the watcher lives while any remain.
    browser_ids: Vec<u64>,
    /// The handle used to reconcile the index for this root.
    backend: Arc<dyn WatchableRoot>,
    /// The same connection, for the node-content queries.
    query: Arc<dyn DicomBackend>,
}

/// One tab's request to watch a root.
pub struct WatchRequest {
    pub browser_id: u64,
    pub mode: WatchMode,
    pub watch: Arc<dyn WatchableRoot>,
    /// The same connection as a query backend, so the worker can re-read the
    /// series of an expanded study through the ordinary `query_series`.
    pub query: Arc<dyn DicomBackend>,
}

/// A batch of changed paths under one root, ready to be synced.
pub struct FolderChange {
    pub browser_ids: Vec<u64>,
    pub backend: Arc<dyn WatchableRoot>,
    pub query: Arc<dyn DicomBackend>,
    pub paths: Vec<PathBuf>,
}

#[derive(Default)]
pub struct FolderWatchState {
    /// Keyed by the root's display string, so two tabs on one folder share a
    /// single watcher.
    watches: HashMap<String, WatchEntry>,
}

impl FolderWatchState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Start watchers for roots that want one and stop those no longer open.
    ///
    /// `wanted` is `(browser_id, mode, backend)` for every open tab whose
    /// backend is watchable — the caller filters by connection, this decides
    /// what that means for the watcher set.
    pub fn sync_watches(&mut self, wanted: &[WatchRequest]) {
        // Group the requests by root, dropping the ones switched off.
        let mut by_root: HashMap<String, WatchGroup> = HashMap::new();
        for req in wanted {
            if matches!(req.mode, WatchMode::Off) {
                continue;
            }
            let key = req.watch.watch_root().to_string_lossy().into_owned();
            by_root
                .entry(key)
                .and_modify(|(ids, _, _, _)| ids.push(req.browser_id))
                .or_insert_with(|| {
                    (
                        vec![req.browser_id],
                        req.mode,
                        Arc::clone(&req.watch),
                        Arc::clone(&req.query),
                    )
                });
        }

        // Stop watchers whose root no longer has an open tab.
        self.watches.retain(|root, _| {
            let keep = by_root.contains_key(root);
            if !keep {
                info!("folder watch: stopped watching {root}");
            }
            keep
        });

        // Start the missing ones, and refresh the tab list on those we keep.
        for (root, (ids, mode, backend, query)) in by_root {
            if let Some(entry) = self.watches.get_mut(&root) {
                entry.browser_ids = ids;
                entry.query = query;
                continue;
            }
            match start_watcher(&backend, mode) {
                Ok((debouncer, rx)) => {
                    info!("folder watch: watching {root} ({mode:?})");
                    self.watches.insert(
                        root,
                        WatchEntry {
                            _debouncer: debouncer,
                            rx,
                            browser_ids: ids,
                            backend,
                            query,
                        },
                    );
                }
                Err(e) => {
                    // Not fatal: the folder simply behaves as it did before,
                    // and the user can still refresh by hand.
                    warn!("folder watch: cannot watch {root}: {e}");
                }
            }
        }
    }

    /// Drain every watcher once per frame. Returns one batch per root that
    /// reported changes, with duplicate paths collapsed.
    #[must_use]
    pub fn pump(&mut self) -> Vec<FolderChange> {
        let mut out = Vec::new();
        for (root, entry) in &mut self.watches {
            let mut paths: Vec<PathBuf> = Vec::new();
            // Several debounce ticks can land between two frames.
            while let Ok(batch) = entry.rx.try_recv() {
                paths.extend(batch);
            }
            if paths.is_empty() {
                continue;
            }
            paths.sort();
            paths.dedup();
            debug!("folder watch: {} changed path(s) under {root}", paths.len());
            out.push(FolderChange {
                browser_ids: entry.browser_ids.clone(),
                backend: Arc::clone(&entry.backend),
                query: Arc::clone(&entry.query),
                paths,
            });
        }
        out
    }
}

impl Drop for FolderWatchState {
    fn drop(&mut self) {
        // Dropping each `Debouncer` releases its OS watch and joins its thread.
        self.watches.clear();
    }
}

// ---------------------------------------------------------------------------
// Per-frame driver
// ---------------------------------------------------------------------------

impl DicomBrowserApp {
    /// Keep the watcher set in step with the open tabs, then dispatch whatever
    /// the watchers reported to a worker thread.
    ///
    /// The reconciliation is `sync_paths` — incremental, scoped to the changed
    /// paths — so it must not run on the UI thread but is far cheaper than the
    /// full rescan a query performs.
    pub(super) fn pump_folder_watch(&mut self, ctx: &egui::Context) {
        // Rebuilding the watch set means allocating a root string per tab, and
        // this runs every frame — so do it only when the tabs actually changed.
        // Address and mode are in the signature because a tab can be
        // reconnected to a different folder, or have its setting edited,
        // without its id changing.
        let signature = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            for tab in &self.browser_tabs {
                if tab.watch_backend.is_none() {
                    continue;
                }
                tab.id.hash(&mut h);
                tab.address.hash(&mut h);
                if let Some(crate::config::Connection::FileSystem(cfg)) = &tab.connection {
                    cfg.watch.hash(&mut h);
                }
            }
            h.finish()
        };
        if self.folder_watch_signature != Some(signature) {
            self.folder_watch_signature = Some(signature);
            let wanted: Vec<WatchRequest> = self
                .browser_tabs
                .iter()
                .filter_map(|tab| {
                    let watch = tab.watch_backend.as_ref()?;
                    let query = tab.backend.as_ref()?;
                    // Only a filesystem connection carries a watch preference;
                    // anything else that became watchable defaults to Native.
                    let mode = match &tab.connection {
                        Some(crate::config::Connection::FileSystem(cfg)) => cfg.watch,
                        _ => WatchMode::default(),
                    };
                    Some(WatchRequest {
                        browser_id: tab.id,
                        mode,
                        watch: Arc::clone(watch),
                        query: Arc::clone(query),
                    })
                })
                .collect();
            self.folder_watch.sync_watches(&wanted);
        }

        for change in self.folder_watch.pump() {
            let tx = self.task_tx.clone();
            let ctx = ctx.clone();
            // Which studies are expanded is UI state, so it is snapshotted here
            // and handed to the worker; the worker never touches the tree.
            let loaded: Vec<(String, String)> = self
                .browser_tabs
                .iter()
                .filter(|t| change.browser_ids.contains(&t.id))
                .flat_map(|t| {
                    t.patients.iter().flat_map(|p| {
                        p.studies
                            .iter()
                            .filter(|s| s.load_state == crate::backend::LoadState::Loaded)
                            .map(|s| (p.patient_id.clone(), s.study_instance_uid.clone()))
                    })
                })
                .collect();

            std::thread::spawn(move || {
                let update = gather_folder_update(&change, &loaded);
                let _ = tx.send(TaskResult::FolderSynced {
                    browser_ids: change.browser_ids,
                    update: Box::new(update),
                });
                ctx.request_repaint();
            });
        }
    }
}

/// Reconcile the index for the changed paths, then fetch what the tree update
/// needs. Runs on a worker thread; every call here reads the index, none walks
/// the filesystem.
fn gather_folder_update(
    change: &FolderChange,
    loaded_studies: &[(String, String)],
) -> FolderUpdate {
    let failed = || FolderUpdate {
        failed: true,
        ..FolderUpdate::default()
    };

    let delta = match change.backend.sync_paths(&change.paths) {
        Ok(d) => d,
        Err(e) => {
            log::warn!("folder watch: sync failed: {e}");
            return failed();
        }
    };
    if delta.is_empty() {
        return FolderUpdate::default();
    }

    let touched_studies = delta.study_uids();
    let fresh = match change.backend.refresh_studies(&touched_studies) {
        Ok(p) => p,
        Err(e) => {
            // The index is correct; only the tree update could not be built, so
            // fall back to the badge rather than leaving the tree wrong.
            log::warn!("folder watch: refresh_studies failed: {e}");
            return failed();
        }
    };

    // Only studies the user has actually expanded need their series re-read.
    let mut series = Vec::new();
    for (patient_id, study_uid) in loaded_studies {
        if !touched_studies.contains(study_uid) {
            continue;
        }
        match change.query.query_series(study_uid) {
            Ok(list) => series.push((patient_id.clone(), study_uid.clone(), list)),
            Err(e) => log::warn!("folder watch: query_series({study_uid}) failed: {e}"),
        }
    }

    FolderUpdate {
        touched_studies,
        fresh,
        series,
        failed: false,
    }
}

/// The tabs, mode and handles collected for one root in `sync_watches`.
type WatchGroup = (
    Vec<u64>,
    WatchMode,
    Arc<dyn WatchableRoot>,
    Arc<dyn DicomBackend>,
);

type StartedWatcher = (Debouncer<RecommendedWatcher>, mpsc::Receiver<Vec<PathBuf>>);

/// Build a debounced recursive watcher for `backend`'s root.
///
/// The debouncer's own thread forwards batches over an `mpsc` channel, so
/// `pump` never blocks the UI thread.
fn start_watcher(
    backend: &Arc<dyn WatchableRoot>,
    mode: WatchMode,
) -> Result<StartedWatcher, notify::Error> {
    let root = backend.watch_root();
    let (tx, rx) = mpsc::channel::<Vec<PathBuf>>();

    let config = match mode {
        // `Poll` re-stats the whole tree every interval — the cost the
        // incremental sync exists to avoid — so it is opt-in, for shares whose
        // kernel never reports remote writes.
        WatchMode::Poll { secs } => notify::Config::default()
            .with_poll_interval(Duration::from_secs(u64::from(secs.max(1))))
            .with_compare_contents(false),
        WatchMode::Native | WatchMode::Off => notify::Config::default(),
    };

    let mut debouncer = new_debouncer(
        DEBOUNCE,
        move |res: notify_debouncer_mini::DebounceEventResult| {
            match res {
                Ok(events) => {
                    let paths: Vec<PathBuf> =
                        events.into_iter().map(|e: DebouncedEvent| e.path).collect();
                    if !paths.is_empty() {
                        // Receiver gone means the app dropped the watch; nothing to do.
                        let _ = tx.send(paths);
                    }
                }
                Err(e) => warn!("folder watch: {e}"),
            }
        },
    )?;

    debouncer
        .watcher()
        .configure(config)
        .map(|_| ())
        .unwrap_or_else(|e| debug!("folder watch: config not applied: {e}"));
    debouncer.watcher().watch(&root, RecursiveMode::Recursive)?;
    Ok((debouncer, rx))
}
