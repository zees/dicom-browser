//! Per-browser-tab state: each browser tab owns its own backend connection,
//! patient tree and search state, so multiple archives can be open side by side.

use log::error;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::backend::delete::DeleteCapable;
use crate::backend::recording_backend::InstanceRecord;
use crate::backend::references::{InstanceReferences, ReferenceQueryable};
use crate::backend::{DicomBackend, Patient, QueryCancel};
use crate::config::Connection;
use crate::model::{RtBundleState, SeriesOverviewState};
use crate::ui::structure_view::StructureViewContent;
use crate::ui::tree_view::{SearchMarks, TreeSelection, TreeViewState};

use super::TempDirGuard;
use super::search::SearchUiState;
use super::series_overview::ThumbQueue;
use super::types::{BrowseHint, PendingNavigation};
use crate::ui::series_overview::ThumbTextureCache;

/// Check-in schedule for an in-flight top-level query.
///
/// A slow query is never cancelled on a timer — once `due` passes, the tab asks
/// the user whether to keep waiting while the worker thread keeps running
/// untouched. Only the user's "Stop" signals `BrowserTab::query_cancel`.
#[derive(Clone)]
pub struct QueryCheckin {
    /// When the query started; the banner reports elapsed time from this.
    pub started: Instant,
    /// When to next ask. `None` while the prompt is up (nothing to re-fire) and
    /// after the user chose "don't ask again", which also covers a check-in
    /// interval of 0 ("never ask").
    pub due: Option<Instant>,
    /// Wait between check-ins; doubles on each "Keep waiting" so a long healthy
    /// scan asks a handful of times, not every few seconds.
    pub interval: Duration,
    /// The "still running — keep waiting?" prompt is currently shown.
    pub prompting: bool,
}

impl QueryCheckin {
    /// Start a schedule for a query beginning now. `interval_secs == 0` never
    /// asks; the query then runs until it finishes or the tab is closed.
    pub fn start(interval_secs: u64) -> Self {
        let now = Instant::now();
        let interval = Duration::from_secs(interval_secs);
        Self {
            started: now,
            due: (interval_secs > 0).then(|| now + interval),
            interval,
            prompting: false,
        }
    }

    /// Whole seconds since the query started.
    pub fn elapsed_secs(&self) -> u64 {
        self.started.elapsed().as_secs()
    }

    /// Answer the prompt with "keep waiting": schedule the next check-in at
    /// twice the previous interval, capped so the tab still checks back on a
    /// query that will never finish.
    pub fn keep_waiting(&mut self) {
        const MAX_INTERVAL: Duration = Duration::from_secs(300);
        self.interval = (self.interval * 2).min(MAX_INTERVAL);
        self.due = Some(Instant::now() + self.interval);
        self.prompting = false;
    }

    /// Answer the prompt with "keep waiting, don't ask again": run to completion
    /// without further check-ins.
    pub fn stop_asking(&mut self) {
        self.due = None;
        self.prompting = false;
    }
}

/// The complete per-connection state cluster. Everything in here is meaningful
/// only relative to this tab's backend; app-wide state (viewer tabs, dialogs,
/// status bar, diff base) stays on `DicomBrowserApp`.
pub(super) struct BrowserTab {
    /// Stable, monotonically-assigned id, never reused. Task results are routed
    /// by this id; it also salts per-tab egui widget state.
    pub id: u64,
    /// Address of this tab's connection (empty for a fresh blank tab).
    pub address: String,
    /// Resolved connection; `None` only for a blank tab that has not been
    /// connected yet (shows the connection picker instead of a tree).
    pub connection: Option<Connection>,

    // Active backend + data
    pub backend: Option<Arc<dyn DicomBackend>>,
    /// Only populated when the backend is a FilesystemBackend.
    pub reference_backend: Option<Arc<dyn ReferenceQueryable>>,
    /// Only populated for backends that support deletion; enables the
    /// Delete / Delete-tree commands.
    pub delete_backend: Option<Arc<dyn DeleteCapable>>,
    /// Only populated for backends whose storage is a watchable directory tree
    /// (filesystem). Drives the folder watcher (plan-35).
    pub watch_backend: Option<Arc<dyn crate::backend::watch::WatchableRoot>>,
    /// Set when the watcher found the folder changed but the tree was not
    /// reloaded. Cleared by the next refresh.
    pub folder_changed: bool,
    /// Holds the extracted temp dir alive while a zip-backed backend is active.
    pub backend_zip_guard: Option<Arc<TempDirGuard>>,
    /// Every instance this tab's session fetched, filed by the
    /// [`RecordingBackend`](crate::backend::recording_backend::RecordingBackend)
    /// that wraps `backend`. This is the file manifest a self-contained
    /// workspace export (`.dwz`) bundles; it is replaced on every connect.
    pub instance_record: Arc<InstanceRecord>,
    /// Cached reference data keyed by SOP Instance UID. Only populated for
    /// filesystem backends.
    pub instance_refs: std::collections::HashMap<String, InstanceReferences>,
    pub patients: Vec<Patient>,

    // Tree state
    pub tree_state: TreeViewState,
    pub selection: TreeSelection,

    // True while the initial patient/study query is in flight
    pub loading_patients: bool,
    // Filesystem scan progress: (processed files, total files, parsed files)
    pub patients_load_progress: Option<(usize, usize, usize)>,
    // Bumped on each top-level query; a result whose generation no longer
    // matches is discarded (superseded or stopped).
    pub query_generation: u64,
    // Check-in schedule for the in-flight top-level query; `None` when no query
    // is running.
    pub query_checkin: Option<QueryCheckin>,
    // Cancellation handle for the in-flight top-level query.
    pub query_cancel: Option<QueryCancel>,
    // Message shown in the empty browser tree (stopped / connect-without-query).
    pub browse_hint: BrowseHint,

    // Deferred navigation extracted from an address with /study.../series.../instance...
    pub pending_navigation: Option<PendingNavigation>,

    // Search state (sidebar search panel + background C-FIND queries).
    pub search: SearchUiState,
    // Tree node highlights for the last completed search.
    pub search_marks: SearchMarks,

    // Structure View state. Both belong to the tab rather than to the app:
    // `RtBundleState::pi` indexes *this* tab's `patients`, and its rows resolve
    // against this tab's backend, so sharing them across tabs would address the
    // wrong archive.
    /// RT bundles queried for a scope in this tab; `None` until "View RT Data"
    /// runs. Its presence is what puts the RT Bundles tab in the strip.
    pub rt_bundle_state: Option<RtBundleState>,
    /// Bumped per "View RT Data" run. A reply carrying an older generation is
    /// dropped: the cached phase paints instantly, so a slow reply from a
    /// superseded run must not overwrite it (plan-37).
    pub rt_bundle_generation: u64,
    /// Series Overview for a scope in this tab; `None` until "Series Overview"
    /// runs. Its presence is what puts the Series tab in the strip.
    pub series_overview_state: Option<SeriesOverviewState>,
    /// Shared thumbnail work queue for the in-flight overview run. The panel
    /// pushes the series it is showing into it each frame so visible cards are
    /// fetched first; `None` once the pool has drained or been stopped.
    pub series_overview_queue: Option<Arc<ThumbQueue>>,
    /// Cancellation handle for the in-flight overview run.
    pub series_overview_cancel: Option<QueryCancel>,
    /// Bumped on each overview open; a result whose generation no longer
    /// matches is discarded, so a slow thumbnail from the previous patient
    /// cannot land in the current one.
    pub series_overview_generation: u64,
    /// Id of the thumbnail pool currently believed to be running. Stop/Resume
    /// can leave an old pool draining while a new one runs on the same
    /// generation, so completion is matched on this rather than on generation
    /// alone — otherwise the old pool's "done" would clear the new one's queue.
    pub series_overview_pool_id: u64,
    /// GPU textures for the thumbnails on screen, bounded and keyed by series
    /// UID. Lives on the tab because the overview does.
    pub series_overview_textures: ThumbTextureCache,
    /// GPU textures for the RT bundle card previews, keyed by the SOP UID each
    /// was rendered from. Same bounded cache as the Series Overview's, kept
    /// separate so closing one tab's panel does not evict the other's.
    pub rt_bundle_textures: ThumbTextureCache,
    /// Which Structure View tab this browser tab shows.
    pub structure_view_content: StructureViewContent,
}

impl BrowserTab {
    pub fn new(id: u64) -> Self {
        let patients = Vec::new();
        let tree_state = TreeViewState::from_patients(&patients);
        Self {
            id,
            address: String::new(),
            connection: None,
            backend: None,
            reference_backend: None,
            delete_backend: None,
            watch_backend: None,
            folder_changed: false,
            backend_zip_guard: None,
            instance_record: Arc::new(InstanceRecord::default()),
            instance_refs: std::collections::HashMap::new(),
            patients,
            tree_state,
            selection: TreeSelection::default(),
            loading_patients: false,
            patients_load_progress: None,
            query_generation: 0,
            query_checkin: None,
            query_cancel: None,
            browse_hint: BrowseHint::None,
            pending_navigation: None,
            search: SearchUiState::default(),
            search_marks: SearchMarks::default(),
            rt_bundle_state: None,
            rt_bundle_generation: 0,
            series_overview_state: None,
            series_overview_queue: None,
            series_overview_cancel: None,
            series_overview_generation: 0,
            series_overview_pool_id: 0,
            series_overview_textures: ThumbTextureCache::default(),
            rt_bundle_textures: ThumbTextureCache::default(),
            structure_view_content: StructureViewContent::default(),
        }
    }

    /// Cancel any in-flight query and shut the backend down. The zip temp dir
    /// is dropped after backend shutdown so in-flight SQLite operations finish
    /// before the directory is removed.
    pub fn shutdown(&mut self) {
        if let Some(cancel) = self.query_cancel.take() {
            cancel.cancel();
        }
        self.stop_series_overview();
        self.query_checkin = None;
        if let Some(backend) = self.backend.take()
            && let Err(e) = backend.shutdown()
        {
            error!("[APP] backend shutdown failed: {e}");
        }
        self.backend_zip_guard = None;
    }

    /// Tear the whole overview run down — used when re-scoping or closing.
    /// Cancels the metadata sweep as well as the thumbnail pool.
    pub fn stop_series_overview(&mut self) {
        if let Some(cancel) = self.series_overview_cancel.take() {
            cancel.cancel();
        }
        self.pause_series_overview_thumbs();
    }

    /// The user's "Stop": close the queue so no *further* thumbnails are handed
    /// out, but leave the run's cancellation flag alone.
    ///
    /// Deliberately not a cancel. The metadata sweep may still be running — the
    /// Stop button appears as soon as the first rows arrive — and killing it
    /// would cost the user the series list they came for. A worker already
    /// inside a retrieval finishes it, which is a few hundred milliseconds of
    /// work that would otherwise be thrown away.
    pub fn pause_series_overview_thumbs(&mut self) {
        if let Some(queue) = self.series_overview_queue.take() {
            queue.close();
        }
    }

    /// Tab label: the connection name (mandatory since browser tabs exist).
    pub fn label(&self) -> String {
        match &self.connection {
            Some(conn) => conn
                .name()
                .filter(|n| !n.trim().is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| conn.derived_name()),
            None => "New Tab".to_owned(),
        }
    }

    /// Hover tooltip: `"<Backend type>: <Address>"`.
    pub fn hover_text(&self) -> String {
        match &self.connection {
            Some(conn) => format!("{}: {}", conn.kind_label(), conn.address()),
            None => "Select a connection".to_owned(),
        }
    }

    pub fn is_loading(&self) -> bool {
        self.loading_patients
    }
}
