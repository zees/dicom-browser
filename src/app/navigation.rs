use std::sync::Arc;

use log::info;

use crate::archive_tree_cache::{ArchiveTreeCache, SnapshotOrigin};
use crate::backend::delta::{DeltaOutcome, DeltaProbe, ProbeState};
use crate::backend::watch::ChangedScope;
use crate::backend::{
    BackendError, DicomBackend, LoadState, NavigationTarget, Patient, QueryCancel, StudyQuery,
    StudyQueryObserver, address_problem, looks_like_address_input, resolve_address,
};
use crate::config::{ArchiveCacheMode, Config, Connection};
use crate::ui::attribute_editor::AttributeEditorDialog;
use crate::ui::tree_view::{PendingScroll, TreeSelection, TreeViewState};

use super::DicomBrowserApp;
use super::browser_tab::QueryCheckin;
use super::recent_items::RecentItemKind;
use super::tree_update::StudyKey;
use super::types::{
    BrowseHint, DiffSelection, DiffSource, PatientTag, PendingNavigation, SpecializedViewAction,
    TabContent, TabGroup, TaskResult, ViewerTabInit,
};

/// Forwards what a running top-level query learns to the UI thread, where the
/// tab batches partials into the tree (plan-45 §3.3).
struct QueryForwarder {
    tx: std::sync::mpsc::Sender<TaskResult>,
    browser_id: u64,
    query_gen: u64,
}

impl StudyQueryObserver for QueryForwarder {
    fn progress(&mut self, processed: usize, total: usize, parsed: usize) {
        let _ = self.tx.send(TaskResult::PatientsLoadProgress {
            browser_id: self.browser_id,
            query_gen: self.query_gen,
            processed,
            total,
            parsed,
        });
    }

    fn partial(&mut self, patients: Vec<crate::backend::Patient>) {
        if patients.is_empty() {
            return;
        }
        let _ = self.tx.send(TaskResult::PatientsPartial {
            browser_id: self.browser_id,
            query_gen: self.query_gen,
            patients,
        });
    }

    fn wants_partials(&self) -> bool {
        true
    }
}

/// What a connection is allowed to remember about its archive, folding the
/// global master switch together with the connection's own
/// [`ArchiveCacheMode`] (plan-46 §6.3).
///
/// The global switch is the site-wide "no" and always wins; the per-connection
/// field is the per-archive refinement. Nothing reads one without the other, so
/// this is the one place the two meet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ArchiveCachePolicy {
    /// May this archive's patient and study rows be painted and stored?
    pub snapshot: bool,
    /// May a probe's own state — a feed cursor, a capability flag — be
    /// persisted? True in every mode but `Off`: it is an integer, not patient
    /// data.
    pub probe_state: bool,
}

impl ArchiveCachePolicy {
    /// Remember nothing — the global switch is off, or there is no connection.
    pub const NONE: Self = Self {
        snapshot: false,
        probe_state: false,
    };
}

/// Resolve `connection` against the global switch.
pub(super) fn archive_cache_policy(
    connection: Option<&Connection>,
    global_on: bool,
) -> ArchiveCachePolicy {
    let Some(connection) = connection.filter(|_| global_on) else {
        return ArchiveCachePolicy::NONE;
    };
    let mode = connection.archive_cache();
    ArchiveCachePolicy {
        snapshot: mode.stores_snapshot(),
        probe_state: mode.stores_probe_state(),
    }
}

/// Whether a top-level query may start from what is stored about the archive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RefreshKind {
    /// Paint the stored snapshot first, and let a delta probe replace the
    /// sweep if it can. Only a *connect* does this.
    Cached,
    /// Ask the archive for everything, as before plan-46. What ⟳ means, and
    /// what every internal re-query means: none of them is on the
    /// connect-latency path, and all of them exist because something needs to
    /// be known for certain.
    FullSweep,
}

/// Everything the query thread needs to know about the cache, captured on the
/// UI thread before it is spawned.
struct QueryCacheJob {
    /// `None` when nothing about this archive may be read or written.
    key: Option<String>,
    policy: ArchiveCachePolicy,
    /// False for a search-filtered query: the snapshot is the *unfiltered*
    /// top-level query and nothing else.
    unfiltered: bool,
    probe: Option<Arc<dyn DeltaProbe>>,
    /// How long a snapshot may go without a full sweep before one runs
    /// regardless of what a probe says (plan-46 §4.6).
    max_age: std::time::Duration,
}

/// Re-ask the archive about exactly the patients a probe named.
///
/// One unfiltered patient-ID query per distinct patient, which is what
/// `reconcile_scopes` downstream expects and what plan-47's reload worker
/// already does for a single patient. A scope naming a study still re-queries
/// its whole patient: the narrowing that matters is "not the whole archive",
/// and `reconcile_scopes` limits what the answer is allowed to remove.
fn query_scopes(
    backend: &Arc<dyn DicomBackend>,
    scopes: &[ChangedScope],
) -> Result<Vec<Patient>, BackendError> {
    let mut patient_ids: Vec<&str> = scopes.iter().map(|s| s.patient_id.as_str()).collect();
    patient_ids.sort_unstable();
    patient_ids.dedup();

    let mut fresh: Vec<Patient> = Vec::new();
    for patient_id in patient_ids {
        let query = StudyQuery {
            patient_id: Some(patient_id.to_owned()),
            ..StudyQuery::default()
        };
        // `Ok(vec![])` is a real answer — the patient is gone, and
        // `reconcile_scopes` removes it. `Err` is not: one unreachable patient
        // must not be read as a deletion, so the whole probe result is
        // abandoned and the caller sweeps instead.
        fresh.extend(backend.query_studies(&query)?);
    }
    Ok(fresh)
}

/// Direction of a keyboard arrow-key move over the patient tree.
#[derive(Clone, Copy)]
pub(super) enum TreeNav {
    Up,
    Down,
    Left,
    Right,
}

/// Hierarchy depth of a selection (1 = patient … 4 = instance).
fn tree_level(s: &TreeSelection) -> u8 {
    if s.instance_idx.is_some() {
        4
    } else if s.series_idx.is_some() {
        3
    } else if s.study_idx.is_some() {
        2
    } else {
        1
    }
}

/// Parent selection one level up, or `None` for a patient (top level).
fn tree_parent(s: &TreeSelection) -> Option<TreeSelection> {
    if s.instance_idx.is_some() {
        Some(TreeSelection {
            instance_idx: None,
            ..s.clone()
        })
    } else if s.series_idx.is_some() {
        Some(TreeSelection {
            series_idx: None,
            ..s.clone()
        })
    } else if s.study_idx.is_some() {
        Some(TreeSelection {
            study_idx: None,
            ..s.clone()
        })
    } else {
        None
    }
}

/// Whether a node can be folded/unfolded (everything but an instance leaf).
fn tree_expandable(s: &TreeSelection) -> bool {
    s.patient_idx.is_some() && s.instance_idx.is_none()
}

/// Current fold state of a node (false for a non-expandable/out-of-range node).
fn tree_node_open(st: &TreeViewState, s: &TreeSelection) -> bool {
    match (s.patient_idx, s.study_idx, s.series_idx, s.instance_idx) {
        (Some(pi), None, None, None) => st.patients_open.get(pi).copied().unwrap_or(false),
        (Some(pi), Some(si), None, None) => st
            .studies_open
            .get(pi)
            .and_then(|v| v.get(si))
            .copied()
            .unwrap_or(false),
        (Some(pi), Some(si), Some(ri), None) => st
            .series_open
            .get(pi)
            .and_then(|v| v.get(si))
            .and_then(|v| v.get(ri))
            .copied()
            .unwrap_or(false),
        _ => false,
    }
}

/// Set a node's fold state (no-op for a leaf or out-of-range node).
fn set_tree_node_open(st: &mut TreeViewState, s: &TreeSelection, open: bool) {
    match (s.patient_idx, s.study_idx, s.series_idx, s.instance_idx) {
        (Some(pi), None, None, None) => {
            if let Some(v) = st.patients_open.get_mut(pi) {
                *v = open;
            }
        }
        (Some(pi), Some(si), None, None) => {
            if let Some(v) = st.studies_open.get_mut(pi).and_then(|v| v.get_mut(si)) {
                *v = open;
            }
        }
        (Some(pi), Some(si), Some(ri), None) => {
            if let Some(v) = st
                .series_open
                .get_mut(pi)
                .and_then(|v| v.get_mut(si))
                .and_then(|v| v.get_mut(ri))
            {
                *v = open;
            }
        }
        _ => {}
    }
}

impl DicomBrowserApp {
    /// Switch the active browser tab to the backend for the current address
    /// bar value, then refresh data from it.
    pub(super) fn connect_to_address(&mut self) {
        let mut addr = self.address_bar.current.trim().to_owned();
        if let Some(search) = self.address_bar.search_value()
            && looks_like_address_input(&search)
        {
            addr = search;
            self.address_bar.current = addr.clone();
            self.address_bar.editing = addr.clone();
            self.address_bar.search.clear();
        }

        if addr.is_empty() {
            self.status = "Address is empty".to_owned();
            return;
        }

        let bi = self.active_browser;
        self.browser_tabs[bi].address = addr;
        self.connect_tab(bi, true);
    }

    /// Connect the given browser tab to its `address`, replacing any backend it
    /// had. `record_recent` is false during startup restore so restoring several
    /// tabs doesn't flood the recent-items store.
    pub(super) fn connect_tab(&mut self, tab_idx: usize, record_recent: bool) {
        let addr = self.browser_tabs[tab_idx].address.trim().to_owned();
        if addr.is_empty() {
            self.status = "Address is empty".to_owned();
            return;
        }
        if let Some(problem) = address_problem(&addr) {
            log::warn!("Not connecting to '{addr}': {problem}");
            self.status = problem;
            return;
        }

        let resolved = resolve_address(&addr, &self.address_bar.history);
        // Connecting to another archive (or for the first time), as opposed to
        // re-querying the one the tab already shows — pressing Search.
        let switches_archive = self.browser_tabs[tab_idx]
            .connection
            .as_ref()
            .is_none_or(|c| c.address() != resolved.connection.address());

        self.persist_address_history();

        let tab = &mut self.browser_tabs[tab_idx];
        tab.pending_navigation = None;
        // Shut down the old backend (also drops the zip temp dir afterwards so
        // in-flight SQLite operations finish before the directory is removed).
        tab.shutdown();
        tab.reference_backend = None;
        tab.delete_backend = None;
        tab.watch_backend = None;
        tab.edit_backend = None;
        tab.change_backend = None;
        tab.delta_backend = None;
        tab.snapshot_key = None;
        tab.folder_changed = false;
        tab.changed_patients.clear();
        tab.changed_studies.clear();
        tab.changed_series.clear();
        tab.reloading_patients.clear();
        tab.instance_refs.clear();
        // Search marks are positional indices into the patient tree; they are
        // meaningless (and misleading) once the archive changes.
        tab.search = super::search::SearchUiState::default();
        tab.search_marks.clear();
        tab.address = addr.clone();
        tab.connection = Some(resolved.connection.clone());
        // Capture the connection (for a possible availability probe) and its
        // "Query on Connect" preference before the value is moved into the backend.
        let connection_for_probe = resolved.connection.clone();
        let query_on_connect = resolved.connection.query_on_connect();
        let default_query = resolved.connection.default_query().map(str::to_owned);
        let recent_kind = match &resolved.connection {
            Connection::Dimse(_) | Connection::DicomWeb(_) | Connection::Fhir(_) => {
                RecentItemKind::ServerAddress
            }
            Connection::FileSystem(_) => RecentItemKind::LocalFolder,
        };
        // Non-standard DICOMweb DELETE extension; servers without it answer 405,
        // which the delete tab surfaces as a failure.
        //
        // The backend is wrapped in a `RecordingBackend`: every instance any
        // worker fetches through this tab is filed into `instance_record`, which
        // is the file manifest a self-contained workspace export bundles. The
        // record starts empty for this connection.
        let built = crate::backend::recording_backend::build_recording_backend(resolved.connection);
        tab.reference_backend = built.reference;
        tab.delete_backend = built.delete;
        tab.watch_backend = built.watch;
        tab.edit_backend = built.edit;
        tab.change_backend = built.changes;
        tab.delta_backend = built.delta;
        tab.instance_record = built.record;
        tab.backend = Some(built.backend);
        if record_recent && let Some(store) = self.recent_items.as_mut() {
            let _ = match recent_kind {
                RecentItemKind::LocalFolder => {
                    store.record_local_folder(std::path::Path::new(&addr))
                }
                _ => store.record_server_address(&addr),
            };
        }

        match resolved.target {
            NavigationTarget::BrowseRoot | NavigationTarget::LocalBrowse { .. } => {}
            NavigationTarget::BrowseStudy { study_instance_uid } => {
                self.browser_tabs[tab_idx].pending_navigation = Some(PendingNavigation::Remote {
                    study_uid: Some(study_instance_uid),
                    series_uid: None,
                    sop_uid: None,
                });
            }
            NavigationTarget::BrowseSeries {
                study_instance_uid,
                series_instance_uid,
            } => {
                self.browser_tabs[tab_idx].pending_navigation = Some(PendingNavigation::Remote {
                    study_uid: Some(study_instance_uid),
                    series_uid: Some(series_instance_uid),
                    sop_uid: None,
                });
            }
            NavigationTarget::ViewInstance {
                study_instance_uid,
                series_instance_uid,
                sop_instance_uid,
            } => {
                self.browser_tabs[tab_idx].pending_navigation = Some(PendingNavigation::Remote {
                    study_uid: Some(study_instance_uid),
                    series_uid: Some(series_instance_uid),
                    sop_uid: Some(sop_instance_uid),
                });
            }
            NavigationTarget::LocalInstance { path } => {
                if path
                    .extension()
                    .map(|e| e.eq_ignore_ascii_case("zip"))
                    .unwrap_or(false)
                {
                    self.start_zip_extraction(path);
                } else {
                    self.open_local_instance_file(path);
                }
            }
        }

        if self.browser_tabs[tab_idx].backend.is_some() {
            // A new connection supersedes any query/echo still in flight, so the
            // in-flight guard in refresh_tab_from_backend must not block it.
            self.browser_tabs[tab_idx].loading_patients = false;
            // Pre-fill the connection's default query into the empty search
            // field. Only when switching archives: on a re-query the user may
            // have just cleared the field to list everything. Never for a
            // deep link, whose target the filter could hide.
            if let Some(q) = default_query
                && switches_archive
                && tab_idx == self.active_browser
                && self.address_bar.search_value().is_none()
                && self.browser_tabs[tab_idx].pending_navigation.is_none()
            {
                self.address_bar.search = q;
            }
            // Query immediately when the connection is configured to, when the
            // user supplied a search term, or when a deep-link target must be
            // resolved. Otherwise only verify the archive is reachable and ask
            // the user to search.
            let has_search =
                tab_idx == self.active_browser && self.address_bar.search_value().is_some();
            if query_on_connect
                || has_search
                || self.browser_tabs[tab_idx].pending_navigation.is_some()
            {
                // The one place the stored snapshot is painted and a probe may
                // replace the sweep: the user is waiting on a tree that is not
                // on screen yet (plan-46 §4.3).
                self.query_tab_from_backend(tab_idx, RefreshKind::Cached);
            } else {
                self.verify_availability_without_query(tab_idx, connection_for_probe);
            }
        }
    }

    /// Connect-without-querying: verify the archive is reachable (C-ECHO for
    /// DIMSE, an HTTP probe for DICOMweb/FHIR, a folder check for the filesystem)
    /// and prompt the user to search instead of listing every patient.
    pub(super) fn verify_availability_without_query(
        &mut self,
        tab_idx: usize,
        connection: Connection,
    ) {
        let tab = &mut self.browser_tabs[tab_idx];
        tab.patients = Vec::new();
        tab.tree_state = TreeViewState::from_patients(&tab.patients);
        tab.selection = TreeSelection::default();
        tab.multi_selection.clear();
        tab.patients_load_progress = None;
        tab.partial_inbox.clear();
        tab.partial_applied_at = None;
        tab.read_during_scan.clear();
        tab.query_checkin = None;
        tab.query_cancel = None;
        tab.snapshot_key = None;
        tab.browse_hint = BrowseHint::None;
        tab.query_generation += 1;
        let query_gen = tab.query_generation;
        let browser_id = tab.id;
        // Reuse the loading flag purely to drive per-frame repaints so the probe
        // result is drained promptly; it is cleared when the result arrives.
        tab.loading_patients = true;
        self.status = "Checking archive availability…".to_owned();

        let tx = self.task_tx.clone();
        std::thread::spawn(move || {
            let result = crate::backend::echo_connection(&connection);
            let _ = tx.send(TaskResult::AvailabilityChecked {
                browser_id,
                query_gen,
                result,
            });
        });
    }

    /// Open a new blank browser tab (shows the connection picker) and make it
    /// the active one.
    pub(super) fn new_browser_tab(&mut self) {
        let id = self.next_browser_id;
        self.next_browser_id += 1;
        self.browser_tabs.push(super::BrowserTab::new(id));
        self.active_browser = self.browser_tabs.len() - 1;
        self.sync_address_bar_to_active_tab();
        self.persist_address_history();
    }

    /// Close a browser tab, shutting its backend down. The last remaining tab
    /// cannot be closed.
    pub(super) fn close_browser_tab(&mut self, idx: usize) {
        if self.browser_tabs.len() <= 1 || idx >= self.browser_tabs.len() {
            return;
        }
        self.browser_tabs[idx].shutdown();
        self.browser_tabs.remove(idx);
        if idx < self.active_browser {
            self.active_browser -= 1;
        } else if self.active_browser >= self.browser_tabs.len() {
            self.active_browser = self.browser_tabs.len() - 1;
        }
        self.sync_address_bar_to_active_tab();
        self.persist_address_history();
    }

    pub(super) fn activate_browser_tab(&mut self, idx: usize) {
        if idx >= self.browser_tabs.len() || idx == self.active_browser {
            return;
        }
        self.active_browser = idx;
        self.sync_address_bar_to_active_tab();
        self.persist_address_history();
    }

    /// The global address bar always shows the active tab's connection.
    fn sync_address_bar_to_active_tab(&mut self) {
        let addr = self.browser_tabs[self.active_browser].address.clone();
        self.address_bar.current = addr.clone();
        self.address_bar.editing = addr;
        self.address_bar.search.clear();
    }

    /// Evict everything the app-level caches hold for archives that just
    /// stopped existing — a saved connection deleted, or edited to point at a
    /// different address.
    ///
    /// All three caches age out or LRU-evict on their own, so this is about
    /// hygiene rather than size: the rows hold patient ids and names, rendered
    /// patient pixels, plan and structure-set labels, and a whole patient and
    /// study list, and deleting a connection is an explicit
    /// "I am done with this archive". Nothing is lost that a rescan cannot
    /// rebuild, so an archive still reachable ad hoc from the address bar just
    /// opens cold once.
    ///
    /// An archive another saved connection still points at is kept: two
    /// connections can share one `archive_key`.
    pub(super) fn forget_cached_archives(&mut self, dropped: Vec<Connection>) {
        if dropped.is_empty() {
            return;
        }
        let still_saved: std::collections::HashSet<String> = self
            .address_bar
            .history
            .iter()
            .map(crate::sqlite_cache::archive_key)
            .collect();
        let keys: Vec<String> = dropped
            .iter()
            .map(crate::sqlite_cache::archive_key)
            .filter(|k| !still_saved.contains(k))
            .collect();
        if keys.is_empty() {
            return;
        }
        self.status = format!("Cleared cached data for {} archive(s)", keys.len());
        // Off the UI thread: two DELETEs plus a VACUUM.
        std::thread::spawn(move || {
            let previews = crate::preview_cache::PreviewCache::open_default();
            let rt = crate::rt_bundle_cache::RtBundleCache::open_default();
            let trees = ArchiveTreeCache::open_default();
            let instances = crate::instance_cache::global();
            for key in &keys {
                info!("[cache] forgetting archive {key}");
                previews.forget_archive(key);
                rt.forget_archive(key);
                trees.forget_archive(key);
                if let Some(instances) = &instances {
                    instances.forget_archive(key);
                }
            }
        });
    }

    pub(super) fn persist_address_history(&self) {
        use crate::ui::address_bar::should_persist_in_server_history;

        let mut cfg = Config::load_or_default();
        cfg.connections = self.address_bar.history.clone();
        // Legacy field, still written so downgrading to a pre-browser-tabs
        // build keeps the active connection.
        cfg.last_connection_idx = self
            .address_bar
            .history
            .iter()
            .position(|c| c.address() == self.address_bar.current);
        // Open browser tabs, skipping blank tabs and ephemeral addresses
        // (zip temp dirs, single files).
        cfg.open_tabs = Vec::new();
        cfg.active_tab = None;
        for (i, tab) in self.browser_tabs.iter().enumerate() {
            let addr = tab.address.trim();
            if addr.is_empty() || !should_persist_in_server_history(addr) {
                continue;
            }
            if i == self.active_browser {
                cfg.active_tab = Some(cfg.open_tabs.len());
            }
            cfg.open_tabs.push(addr.to_owned());
        }
        cfg.send_destinations = self.send_destinations.clone();
        let _ = cfg.save();
    }

    /// Re-run the top-level query for `tab_idx`.
    ///
    /// This is the **full sweep**: nothing is painted from the stored snapshot
    /// and no delta probe runs. That is what ⟳ has always meant, and it is the
    /// escape hatch every probe's "misses" column relies on — the user presses
    /// it when something looks wrong, and it has to be able to find out
    /// (plan-46 §4.6). The result is still *stored*, so the next connect paints
    /// it.
    ///
    /// [`connect_tab`](Self::connect_tab) is the one caller that takes the
    /// cached path instead, because it is the only one where the user is
    /// waiting to see a tree that does not exist yet.
    pub(super) fn refresh_tab_from_backend(&mut self, tab_idx: usize) {
        self.query_tab_from_backend(tab_idx, RefreshKind::FullSweep);
    }

    fn query_tab_from_backend(&mut self, tab_idx: usize, kind: RefreshKind) {
        // The search field applies to the tab the user is looking at; refreshes
        // of background tabs (e.g. after a delete) query unfiltered.
        let search_value = if tab_idx == self.active_browser {
            self.address_bar.search_value().map(|v| {
                if v.starts_with('*') && v.ends_with('*') {
                    v
                } else {
                    format!("*{}*", v.trim_matches('*'))
                }
            })
        } else {
            None
        };

        let query_checkin_secs = self.query_checkin_secs;
        let global_cache_on = self.archive_tree_cache;
        let max_age =
            std::time::Duration::from_secs(self.archive_tree_max_age_hours.saturating_mul(3600));
        let tab = &mut self.browser_tabs[tab_idx];
        let Some(backend) = tab.backend.clone() else {
            self.status = "No active backend".to_owned();
            return;
        };

        if tab.loading_patients {
            return; // query already in flight
        }

        // What this connect may read from and write to the archive tree cache.
        // Decided here, before the generation is bumped and before anything is
        // spawned, because the completion handler runs long after the search box
        // may have been edited and must use the decision that was true for
        // *this* query.
        let policy = archive_cache_policy(tab.connection.as_ref(), global_cache_on);
        let archive_key = tab
            .connection
            .as_ref()
            .filter(|_| policy.probe_state || policy.snapshot)
            .map(crate::sqlite_cache::archive_key);
        let unfiltered = search_value.is_none();
        // The write-back is the same either way: a full sweep's answer is the
        // best snapshot there is.
        tab.snapshot_key = archive_key
            .clone()
            .filter(|_| policy.snapshot && unfiltered);
        let cache_job = QueryCacheJob {
            key: archive_key.filter(|_| kind == RefreshKind::Cached),
            policy,
            unfiltered,
            probe: tab.delta_backend.clone(),
            max_age,
        };

        tab.patients = Vec::new();
        tab.tree_state = TreeViewState::from_patients(&tab.patients);
        tab.selection = TreeSelection::default();
        tab.multi_selection.clear();
        tab.search_marks.clear();
        tab.loading_patients = true;
        tab.patients_load_progress = None;
        tab.partial_inbox.clear();
        tab.partial_applied_at = None;
        tab.read_during_scan.clear();
        tab.folder_changed = false;
        tab.changed_patients.clear();
        tab.changed_studies.clear();
        tab.changed_series.clear();
        tab.reloading_patients.clear();
        tab.browse_hint = BrowseHint::None;
        tab.query_generation += 1;
        let query_gen = tab.query_generation;
        let browser_id = tab.id;
        // The handle only carries an explicit stop; nothing cancels this query on
        // a timer. The check-in schedule drives the "keep waiting?" prompt.
        let cancel = QueryCancel::new();
        tab.query_checkin = Some(QueryCheckin::start(query_checkin_secs));
        tab.query_cancel = Some(cancel.clone());
        self.status = if let Some(v) = &search_value {
            format!("Querying… (search: {v})")
        } else {
            "Querying…".to_owned()
        };

        let tx = self.task_tx.clone();
        // The spinner in the tree area calls request_repaint() every frame, so
        // the channel will be drained promptly once the query result arrives.
        std::thread::spawn(move || {
            // Reading the snapshot, probing and sweeping all happen here, in
            // that order, and every step is allowed to fall through to the next
            // (plan-46 §4.3 and §4.4).
            let sweep_reason = run_cached_connect(&cache_job, &backend, &tx, browser_id, query_gen);
            let Some(reason) = sweep_reason else {
                return; // a probe answered; no top-level query runs at all
            };
            if reason != NOTHING_TO_PROBE {
                info!("[archive_cache] full query: {reason}");
            }
            let query = StudyQuery {
                patient_name: search_value,
                ..StudyQuery::default()
            };
            let mut forwarder = QueryForwarder {
                tx: tx.clone(),
                browser_id,
                query_gen,
            };
            let result = backend.query_studies_cancellable(&query, &cancel, &mut forwarder);
            let _ = tx.send(TaskResult::PatientsLoaded {
                browser_id,
                query_gen,
                result,
            });
        });
    }

    /// Paint this archive's stored snapshot into a tab that was connected
    /// *without* querying, and leave it at that (plan-46 §5).
    ///
    /// The user asked not to query, so nothing is queried: the tree appears,
    /// the stale marker stays up, and ⟳ is what turns it into a live one.
    pub(super) fn show_last_known_view(&mut self, tab_idx: usize) {
        let tab = &self.browser_tabs[tab_idx];
        let policy = archive_cache_policy(tab.connection.as_ref(), self.archive_tree_cache);
        let Some(key) = tab
            .connection
            .as_ref()
            .filter(|_| policy.snapshot)
            .map(crate::sqlite_cache::archive_key)
        else {
            self.status = "Nothing stored for this archive".to_owned();
            return;
        };
        let browser_id = tab.id;
        let query_gen = tab.query_generation;
        let tx = self.task_tx.clone();
        self.status = "Showing the last known view…".to_owned();
        std::thread::spawn(move || {
            let Some(cached) = ArchiveTreeCache::open_default().load(&key) else {
                return;
            };
            let _ = tx.send(TaskResult::CachedTreeLoaded {
                browser_id,
                query_gen,
                patients: cached.patients,
                fetched_at: cached.fetched_at,
                complete: cached.complete,
            });
        });
    }

    /// Store this tab's tree as the archive's snapshot, if this query was one
    /// whose answer may be stored at all (plan-46 §4.6).
    ///
    /// `complete` is false when the query was stopped or failed partway. Such a
    /// snapshot is still worth painting next time, but a probe against it can
    /// only answer `Unknown`.
    pub(in crate::app) fn store_archive_snapshot(
        &mut self,
        bi: usize,
        complete: bool,
        origin: SnapshotOrigin,
    ) {
        let tab = &self.browser_tabs[bi];
        let Some(key) = tab.snapshot_key.clone() else {
            return;
        };
        if !may_store(complete, tab.patients.is_empty(), &tab.browse_hint) {
            return;
        }
        let patients = tab.patients.clone();
        // Off the UI thread: one transaction over every patient and study.
        std::thread::spawn(move || {
            // `None`: this thread never held the probe state, and a sweep is no
            // evidence that a stored cursor became invalid.
            ArchiveTreeCache::open_default().store(&key, &patients, complete, None, origin);
        });
    }

    /// Apply a changed *Remember this archive* setting to what is already
    /// stored (plan-46 §6.1).
    ///
    /// Switching a cache off must **discard** what it holds, not merely stop
    /// adding to it — anything else leaves patient data on disk for a user who
    /// explicitly said no.
    pub(super) fn apply_archive_cache_modes(&mut self, changed: Vec<Connection>) {
        if changed.is_empty() {
            return;
        }
        let jobs: Vec<(String, ArchiveCacheMode)> = changed
            .iter()
            .map(|c| (crate::sqlite_cache::archive_key(c), c.archive_cache()))
            .collect();
        let dropped = jobs
            .iter()
            .filter(|(_, mode)| !mode.stores_snapshot())
            .count();
        if dropped > 0 {
            self.status = format!("Stopped remembering {dropped} archive(s)");
        }
        std::thread::spawn(move || {
            let cache = ArchiveTreeCache::open_default();
            for (key, mode) in jobs {
                match mode {
                    ArchiveCacheMode::RememberAndUpdate => {}
                    // The cursor is an integer, not patient data, and keeping it
                    // is the whole point of this mode.
                    ArchiveCacheMode::ProbeStateOnly => cache.forget_patients(&key),
                    ArchiveCacheMode::Off => cache.forget_archive(&key),
                }
            }
        });
    }

    /// Take the instance cache settings from the Settings dialog into `s` and
    /// apply them to the process-wide store (plan-50 §5.1).
    ///
    /// Switching the cache off deletes everything stored, and so does moving
    /// it: the old location is not migrated. Either way that runs off the UI
    /// thread. Open tabs keep their decorator until they reconnect; it stops
    /// writing at once.
    pub(super) fn apply_instance_cache_settings(&mut self, s: &mut crate::config::AppSettings) {
        use crate::instance_cache::{InstanceCache, Limits, cache_root, configure, global};

        let was_on = s.instance_cache;
        let old_root = cache_root(s.instance_cache_dir.as_deref());
        (
            s.instance_cache,
            s.instance_cache_gb,
            s.instance_cache_retention_days,
            s.instance_cache_dir,
        ) = self.settings_dialog.applied_instance_cache();
        let root = cache_root(s.instance_cache_dir.as_deref());
        let limits = Limits::new(s.instance_cache_gb, s.instance_cache_retention_days);
        // The live handle on the old store, captured before it is replaced so
        // its in-memory totals go with the files.
        let old_store = global().unwrap_or_else(|| InstanceCache::at(&old_root, limits));
        configure(s.instance_cache, &root, limits);

        let deletes_old = (was_on && !s.instance_cache) || old_root != root;
        let now = global();
        std::thread::spawn(move || {
            crate::backend::activity::run_in_background(|| {
                if deletes_old {
                    old_store.clear();
                }
                // A lowered size limit or retention applies now, not at the
                // next start.
                if let Some(cache) = now {
                    cache.enforce_limits();
                }
            });
        });
        if deletes_old && was_on {
            log::info!(
                "[instance_cache] deleting the store at {}",
                old_root.display()
            );
        }
    }

    /// The instance cache and archive key a browser tab's retrievals are
    /// cached under, if they are (plan-50 §5.3).
    pub(in crate::app) fn tab_instance_cache(
        &self,
        bi: usize,
    ) -> Option<(crate::instance_cache::InstanceCache, String)> {
        let conn = self.browser_tabs.get(bi)?.connection.as_ref()?;
        if !conn.instance_cache() {
            return None;
        }
        Some((
            crate::instance_cache::global()?,
            crate::sqlite_cache::archive_key(conn),
        ))
    }

    /// Drop the cached instances of studies known to have changed on the
    /// archive behind browser tab `bi` — a change-feed mark or a reload that
    /// found them updated (plan-50 §4.5). Off the UI thread.
    pub(in crate::app) fn forget_cached_studies(&self, bi: usize, study_uids: Vec<String>) {
        if study_uids.is_empty() {
            return;
        }
        let Some((cache, key)) = self.tab_instance_cache(bi) else {
            return;
        };
        std::thread::spawn(move || cache.forget_studies(&key, &study_uids));
    }

    /// Apply a changed *Cache retrieved images* switch (plan-50 §5.3).
    ///
    /// Switching it off **deletes** that archive's cached instances, and stops
    /// tabs that still hold a caching decorator from writing more; switching it
    /// on takes effect at the next connect.
    pub(super) fn apply_instance_cache_modes(&mut self, changed: Vec<Connection>) {
        let Some(cache) = crate::instance_cache::global() else {
            return; // nothing is stored while the global switch is off
        };
        let mut dropped = Vec::new();
        for conn in &changed {
            let key = crate::sqlite_cache::archive_key(conn);
            cache.set_archive_enabled(&key, conn.instance_cache());
            if !conn.instance_cache() {
                dropped.push(key);
            }
        }
        if dropped.is_empty() {
            return;
        }
        self.status = format!("Deleting cached images of {} archive(s)", dropped.len());
        std::thread::spawn(move || {
            for key in dropped {
                cache.forget_archive(&key);
            }
        });
    }

    /// Stop the in-flight top-level query in `tab_idx` at the user's request.
    ///
    /// Signals the backend to unwind and frees the tab immediately. Clearing
    /// `loading_patients` is what discards the query's late results — the
    /// generation is deliberately *not* bumped, because it also guards the
    /// series/instance loads the user started in the partial tree, which stays
    /// on screen and browsable (plan-45 §3.4). Backends that persist partial
    /// work (the filesystem scan commits in chunks) keep it, so a re-query
    /// resumes rather than restarts.
    pub(super) fn stop_patient_query(&mut self, tab_idx: usize) {
        let tab = &mut self.browser_tabs[tab_idx];
        if !tab.loading_patients {
            return;
        }
        let elapsed_secs = tab
            .query_checkin
            .as_ref()
            .map_or(0, QueryCheckin::elapsed_secs);
        if let Some(cancel) = tab.query_cancel.take() {
            cancel.cancel();
        }
        tab.loading_patients = false;
        tab.patients_load_progress = None;
        tab.query_checkin = None;
        // Whatever arrived but was not merged yet is as good as what was; show it.
        self.flush_partial_patients(tab_idx);
        let tab = &mut self.browser_tabs[tab_idx];
        tab.partial_applied_at = None;
        // The index is as partial as what was read from it; re-reading would
        // return the same.
        tab.read_during_scan.clear();
        let shown = tab.patients.len();
        // A stopped query never reaches `on_patients_loaded`, so the write-back
        // happens here. `complete = false`: a probe against a list that was
        // never complete can only answer `Unknown` (plan-46 §4.6). Before the
        // hint is overwritten, because the hint is what records that this tree
        // came from the stored snapshot in the first place.
        self.store_archive_snapshot(tab_idx, false, SnapshotOrigin::Sweep);
        self.browser_tabs[tab_idx].browse_hint = BrowseHint::Stopped(elapsed_secs);
        self.status = if shown > 0 {
            format!(
                "Query stopped after {elapsed_secs}s — showing the {shown} patient(s) found so far"
            )
        } else {
            format!(
                "Query stopped after {elapsed_secs}s — search for a specific patient name or ID"
            )
        };
    }

    /// Answer the check-in prompt in `tab_idx` with "keep waiting". The worker
    /// was never interrupted, so this only reschedules the next check-in (or
    /// disables it entirely when `ask_again` is false).
    pub(super) fn keep_waiting_for_query(&mut self, tab_idx: usize, ask_again: bool) {
        let Some(checkin) = self.browser_tabs[tab_idx].query_checkin.as_mut() else {
            return;
        };
        if ask_again {
            checkin.keep_waiting();
        } else {
            checkin.stop_asking();
        }
        self.status = format!("Still querying {}…", self.browser_tabs[tab_idx].label());
    }

    /// "Find in Tree" from a viewer tab's menu: switch to the browser tab the
    /// instance was opened from and select it there, loading its study and
    /// series on the way if the tree has not expanded them yet.
    ///
    /// The browser tab is matched by the backend the instance was fetched
    /// through, falling back to its address (the connection may have been
    /// rebuilt since, e.g. by a reconnect).
    pub(super) fn find_tab_instance_in_tree(&mut self, tab_idx: usize, ctx: &egui::Context) {
        let Some(DiffSource::Remote {
            selection, backend, ..
        }) = self.diff_source_for_tab(tab_idx)
        else {
            self.status = "This tab's instance is not in a browser tree.".to_owned();
            return;
        };
        let origin = &self.instance_tabs[tab_idx].origin_address;
        let Some(bi) = self
            .browser_tabs
            .iter()
            .position(|t| t.backend.as_ref().is_some_and(|b| Arc::ptr_eq(b, &backend)))
            .or_else(|| self.browser_tabs.iter().position(|t| t.address == *origin))
        else {
            self.status = "The browser tab this instance came from is closed.".to_owned();
            return;
        };
        self.activate_browser_tab(bi);
        self.show_browser = true;
        self.browser_tabs[bi].pending_navigation = Some(PendingNavigation::Remote {
            study_uid: Some(selection.study_uid),
            series_uid: Some(selection.series_uid),
            sop_uid: Some(selection.sop_uid),
        });
        self.try_progress_pending_navigation(bi, ctx);
    }

    pub(super) fn try_progress_pending_navigation(&mut self, tab_idx: usize, ctx: &egui::Context) {
        let Some(PendingNavigation::Remote {
            study_uid,
            series_uid,
            sop_uid,
        }) = self.browser_tabs[tab_idx].pending_navigation.clone()
        else {
            return;
        };

        let Some(target_study_uid) = study_uid else {
            self.browser_tabs[tab_idx].pending_navigation = None;
            return;
        };

        let Some((pi, si)) = self.browser_tabs[tab_idx]
            .patients
            .iter()
            .enumerate()
            .find_map(|(pi, patient)| {
                patient.studies.iter().enumerate().find_map(|(si, study)| {
                    (study.study_instance_uid == target_study_uid).then_some((pi, si))
                })
            })
        else {
            // The query is still streaming patients in; the study may simply not
            // have arrived yet. This runs again after every merge and on
            // completion (plan-45).
            if self.browser_tabs[tab_idx].loading_patients {
                return;
            }
            self.status = format!("Study not found: {target_study_uid}");
            self.browser_tabs[tab_idx].pending_navigation = None;
            return;
        };

        self.browser_tabs[tab_idx].selection = TreeSelection {
            patient_idx: Some(pi),
            study_idx: Some(si),
            series_idx: None,
            instance_idx: None,
        };
        self.browser_tabs[tab_idx].tree_state.patients_open[pi] = true;
        self.browser_tabs[tab_idx].tree_state.studies_open[pi][si] = true;

        if self.browser_tabs[tab_idx].patients[pi].studies[si].load_state == LoadState::NotLoaded {
            let uid = self.browser_tabs[tab_idx].patients[pi].studies[si]
                .study_instance_uid
                .clone();
            self.browser_tabs[tab_idx].patients[pi].studies[si].load_state = LoadState::Loading;
            let browser_id = self.browser_tabs[tab_idx].id;
            let query_gen = self.browser_tabs[tab_idx].query_generation;
            let tx = self.task_tx.clone();
            let backend = Arc::clone(
                self.browser_tabs[tab_idx]
                    .backend
                    .as_ref()
                    .expect("backend should exist"),
            );
            let ctx = ctx.clone();
            let study = StudyKey::of(&self.browser_tabs[tab_idx].patients, pi, si);
            std::thread::spawn(move || {
                let tx_item = tx.clone();
                let ctx_item = ctx.clone();
                let result = backend.query_series_stream(&uid, &mut |series| {
                    let _ = tx_item.send(TaskResult::SeriesStreamItem {
                        browser_id,
                        query_gen,
                        study: study.clone(),
                        series,
                    });
                    ctx_item.request_repaint();
                });
                let _ = tx.send(TaskResult::SeriesStreamDone {
                    browser_id,
                    query_gen,
                    study,
                    result,
                });
                ctx.request_repaint();
            });
            return;
        }

        if self.browser_tabs[tab_idx].patients[pi].studies[si].load_state == LoadState::Loading {
            return;
        }

        let Some(target_series_uid) = series_uid else {
            self.browser_tabs[tab_idx].pending_navigation = None;
            self.status = format!("Loaded study: {target_study_uid}");
            return;
        };

        let Some(ri) = self.browser_tabs[tab_idx].patients[pi].studies[si]
            .series
            .iter()
            .position(|series| series.series_instance_uid == target_series_uid)
        else {
            self.status = format!("Series not found: {target_series_uid}");
            self.browser_tabs[tab_idx].pending_navigation = None;
            return;
        };

        self.browser_tabs[tab_idx].selection.series_idx = Some(ri);
        self.browser_tabs[tab_idx].tree_state.series_open[pi][si][ri] = true;

        if self.browser_tabs[tab_idx].patients[pi].studies[si].series[ri].load_state
            == LoadState::NotLoaded
        {
            let study_uid = self.browser_tabs[tab_idx].patients[pi].studies[si]
                .study_instance_uid
                .clone();
            let series_uid = self.browser_tabs[tab_idx].patients[pi].studies[si].series[ri]
                .series_instance_uid
                .clone();
            let modality = self.browser_tabs[tab_idx].patients[pi].studies[si].series[ri]
                .modality
                .clone();
            self.browser_tabs[tab_idx].patients[pi].studies[si].series[ri].load_state =
                LoadState::Loading;
            let browser_id = self.browser_tabs[tab_idx].id;
            let query_gen = self.browser_tabs[tab_idx].query_generation;
            let tx = self.task_tx.clone();
            let backend = Arc::clone(
                self.browser_tabs[tab_idx]
                    .backend
                    .as_ref()
                    .expect("backend should exist"),
            );
            let ctx = ctx.clone();
            let study = StudyKey::of(&self.browser_tabs[tab_idx].patients, pi, si);
            std::thread::spawn(move || {
                let result = backend.query_instances(&study_uid, &series_uid, &modality);
                let _ = tx.send(TaskResult::InstancesLoaded {
                    browser_id,
                    query_gen,
                    study,
                    series_uid,
                    search_gen: None,
                    result,
                });
                ctx.request_repaint();
            });
            return;
        }

        if self.browser_tabs[tab_idx].patients[pi].studies[si].series[ri].load_state
            == LoadState::Loading
        {
            return;
        }

        let Some(target_sop_uid) = sop_uid else {
            self.browser_tabs[tab_idx].pending_navigation = None;
            self.status = format!("Loaded series: {target_series_uid}");
            return;
        };

        let Some(ii) = self.browser_tabs[tab_idx].patients[pi].studies[si].series[ri]
            .instances
            .iter()
            .position(|inst| inst.sop_instance_uid == target_sop_uid)
        else {
            self.status = format!("Instance not found: {target_sop_uid}");
            self.browser_tabs[tab_idx].pending_navigation = None;
            return;
        };

        self.browser_tabs[tab_idx].selection.instance_idx = Some(ii);
        self.browser_tabs[tab_idx].tree_state.scroll_to_selection = PendingScroll::Center;
        self.browser_tabs[tab_idx]
            .tree_state
            .refs_open
            .insert((pi, si, ri, ii), true);

        let study = &self.browser_tabs[tab_idx].patients[pi].studies[si];
        let series = &study.series[ri];
        let instance = &series.instances[ii];
        let study_uid = study.study_instance_uid.clone();
        let series_uid = series.series_instance_uid.clone();
        let sop_uid = instance.sop_instance_uid.clone();
        let sop_class_uid = instance.sop_class_uid.clone();
        let modality = series.modality.clone();
        let series_desc = series.series_description.clone();
        let inst_num = instance.instance_number.clone();
        let group = TabGroup::of(PatientTag::from_patient(
            &self.browser_tabs[tab_idx].patients[pi],
        ));

        let already_open = self.instance_tabs.iter().position(
            |t| matches!(&t.content, TabContent::Attribute { sop_uid: u, .. } if *u == sop_uid),
        );
        if let Some(idx) = already_open {
            self.active_tab = idx;
            self.show_viewer = true;
        } else {
            // Not `tab_idx` — that is the *browser* tab this navigation runs in,
            // and it is still needed below to reach the right backend.
            let (new_tab_idx, new_tab_id) = self.push_tab(ViewerTabInit {
                origin_address: self.active_origin_address(),
                group: group.clone(),
                label: modality.clone(),
                detail: None,
                content: TabContent::Attribute {
                    sop_uid: sop_uid.clone(),
                    path: std::path::PathBuf::new(),
                    diff_source: DiffSource::Remote {
                        selection: DiffSelection {
                            study_uid: study_uid.clone(),
                            series_uid: series_uid.clone(),
                            sop_uid: sop_uid.clone(),
                            sop_class_uid: sop_class_uid.clone(),
                            label: format!("{} #{}", series.modality, instance.instance_number),
                        },
                        backend: Arc::clone(
                            self.browser_tabs[tab_idx]
                                .backend
                                .as_ref()
                                .expect("backend should exist"),
                        ),
                        group,
                    },
                    specialized_view: SpecializedViewAction::for_instance(
                        &modality,
                        &sop_class_uid,
                    ),
                    viewer: Box::new(AttributeEditorDialog::default()),
                    loading: true,
                    edit: self.edit_target_of(tab_idx),
                },
            });
            self.active_tab = new_tab_idx;
            self.show_viewer = true;

            let tx = self.task_tx.clone();
            let backend = Arc::clone(
                self.browser_tabs[tab_idx]
                    .backend
                    .as_ref()
                    .expect("backend should exist"),
            );
            let edit_store = self.browser_tabs[tab_idx].edit_backend.clone();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let (result, raw) = super::tree_actions::retrieve_for_view(
                    &*backend,
                    &study_uid,
                    &series_uid,
                    &sop_uid,
                    &sop_class_uid,
                );
                let edit_path = super::attr_edit::locate_for_edit(
                    edit_store.as_ref(),
                    &study_uid,
                    &series_uid,
                    &sop_uid,
                );
                let _ = tx.send(TaskResult::InstanceFileReady {
                    series_desc,
                    inst_num,
                    tab_id: new_tab_id,
                    result,
                    edit_path,
                    raw,
                });
                ctx.request_repaint();
            });
        }

        self.browser_tabs[tab_idx].pending_navigation = None;
    }

    /// Flatten the currently visible tree rows (patient → study → series →
    /// instance) in display order, honouring the fold state. Reference
    /// sub-nodes are omitted; they have no `TreeSelection` representation.
    fn visible_tree_rows(&self, tab_idx: usize) -> Vec<TreeSelection> {
        let tab = &self.browser_tabs[tab_idx];
        let st = &tab.tree_state;
        let mut rows = Vec::new();
        for (pi, patient) in tab.patients.iter().enumerate() {
            rows.push(TreeSelection {
                patient_idx: Some(pi),
                ..Default::default()
            });
            if !st.patients_open.get(pi).copied().unwrap_or(false) {
                continue;
            }
            for (si, study) in patient.studies.iter().enumerate() {
                rows.push(TreeSelection {
                    patient_idx: Some(pi),
                    study_idx: Some(si),
                    ..Default::default()
                });
                if !st
                    .studies_open
                    .get(pi)
                    .and_then(|v| v.get(si))
                    .copied()
                    .unwrap_or(false)
                {
                    continue;
                }
                for (ri, series) in study.series.iter().enumerate() {
                    rows.push(TreeSelection {
                        patient_idx: Some(pi),
                        study_idx: Some(si),
                        series_idx: Some(ri),
                        ..Default::default()
                    });
                    if !st
                        .series_open
                        .get(pi)
                        .and_then(|v| v.get(si))
                        .and_then(|v| v.get(ri))
                        .copied()
                        .unwrap_or(false)
                    {
                        continue;
                    }
                    for ii in 0..series.instances.len() {
                        rows.push(TreeSelection {
                            patient_idx: Some(pi),
                            study_idx: Some(si),
                            series_idx: Some(ri),
                            instance_idx: Some(ii),
                        });
                    }
                }
            }
        }
        rows
    }

    /// Toggle the fold state of the selected node (Enter on a patient/study/
    /// series, mirroring a double-click). No-op on an instance leaf.
    pub(super) fn toggle_tree_selection(&mut self, tab_idx: usize) {
        let tab = &mut self.browser_tabs[tab_idx];
        let cur = tab.selection.clone();
        if tree_expandable(&cur) {
            let open = tree_node_open(&tab.tree_state, &cur);
            set_tree_node_open(&mut tab.tree_state, &cur, !open);
        }
    }

    /// Move the tree selection with an arrow key: Up/Down step to the
    /// previous/next visible row, Right unfolds (or descends into an already
    /// unfolded node), Left folds (or ascends to the parent). Requests a
    /// scroll so the new selection stays in view.
    pub(super) fn navigate_tree(&mut self, tab_idx: usize, nav: TreeNav) {
        let rows = self.visible_tree_rows(tab_idx);
        if rows.is_empty() {
            return;
        }
        let tab = &mut self.browser_tabs[tab_idx];
        let cur = tab.selection.clone();
        let cur_idx = rows.iter().position(|r| *r == cur);

        match nav {
            TreeNav::Down => {
                let i = cur_idx.map_or(0, |i| (i + 1).min(rows.len() - 1));
                tab.selection = rows[i].clone();
                tab.tree_state.scroll_to_selection = PendingScroll::Visible;
            }
            TreeNav::Up => {
                let i = cur_idx.map_or(0, |i| i.saturating_sub(1));
                tab.selection = rows[i].clone();
                tab.tree_state.scroll_to_selection = PendingScroll::Visible;
            }
            TreeNav::Right => {
                if tree_expandable(&cur) && !tree_node_open(&tab.tree_state, &cur) {
                    // Unfold in place; the tree render lazily loads children.
                    set_tree_node_open(&mut tab.tree_state, &cur, true);
                } else if let Some(i) = cur_idx
                    && let Some(next) = rows.get(i + 1)
                    && tree_level(next) > tree_level(&cur)
                {
                    // Already unfolded: descend to the first child.
                    tab.selection = next.clone();
                    tab.tree_state.scroll_to_selection = PendingScroll::Visible;
                }
            }
            TreeNav::Left => {
                if tree_expandable(&cur) && tree_node_open(&tab.tree_state, &cur) {
                    set_tree_node_open(&mut tab.tree_state, &cur, false);
                } else if let Some(parent) = tree_parent(&cur) {
                    tab.selection = parent;
                    tab.tree_state.scroll_to_selection = PendingScroll::Visible;
                }
            }
        }
    }
}

/// Whether a tab's tree may be written back as the archive's snapshot.
///
/// A *complete* answer always may: it is the best description of the archive
/// there is. A partial one — a stopped query, a query that failed partway — is
/// more delicate, and the two refusals here are both about not making the
/// stored view *worse* than it already is (plan-46 §4.6, §9.7).
fn may_store(complete: bool, tree_is_empty: bool, hint: &BrowseHint) -> bool {
    if complete {
        return true;
    }
    // An empty partial tree says nothing a cold query would not say, and
    // storing it would paint an empty tree next connect.
    if tree_is_empty {
        return false;
    }
    // The tree on screen is mostly, or entirely, the snapshot that was painted
    // into it — so writing it back as *partial* would downgrade a complete
    // stored view on the strength of a dropped connection, and cost every later
    // connect its probe shortcut for nothing. The stored view is already at
    // least as good as this one. The hint is what records where the tree came
    // from; nothing else in the tab does.
    !matches!(hint, BrowseHint::Cached { .. })
}

/// The reason string for "there was nothing to probe with in the first place",
/// which is the ordinary path and does not deserve a log line of its own.
const NOTHING_TO_PROBE: &str = "no stored view";

/// The cache-aware half of a connect, run on the query thread (plan-46 §4.3,
/// §4.4).
///
/// 1. Paint the stored snapshot, as the query's first *partial* — the pathway
///    plan-45 already built, which is why no `seeded_from_cache` flag and no
///    change to the reconcile condition are needed here.
/// 2. Ask the cheapest question this archive can answer.
/// 3. Return `Some(reason)` when the caller must run today's full sweep, or
///    `None` when a probe answered and no top-level query runs at all.
///
/// Every step fails towards the sweep. A probe that cannot tell, a snapshot
/// that was never complete, a targeted re-query that failed — all of them end
/// here as `Some(reason)`, never as a silent "nothing changed".
fn run_cached_connect(
    job: &QueryCacheJob,
    backend: &Arc<dyn DicomBackend>,
    tx: &std::sync::mpsc::Sender<TaskResult>,
    browser_id: u64,
    query_gen: u64,
) -> Option<&'static str> {
    let Some(key) = job.key.as_deref() else {
        return Some(NOTHING_TO_PROBE);
    };
    let cache = ArchiveTreeCache::open_default();

    // A search-filtered connect neither paints nor probes: the snapshot is the
    // unfiltered tree, and merging it under a filter would show patients the
    // search never matched.
    let cached = (job.policy.snapshot && job.unfiltered)
        .then(|| cache.load(key))
        .flatten();
    let probe_state = match &cached {
        Some(c) => c.probe.clone(),
        None if job.policy.probe_state => cache.probe_state(key),
        None => ProbeState::default(),
    };

    if let Some(cached) = &cached {
        let _ = tx.send(TaskResult::CachedTreeLoaded {
            browser_id,
            query_gen,
            patients: cached.patients.clone(),
            fetched_at: cached.fetched_at,
            complete: cached.complete,
        });
    }

    let outcome = probe_outcome(job, cached.as_ref(), &probe_state);
    match outcome {
        DeltaOutcome::Unknown(reason) => Some(reason),
        DeltaOutcome::UpToDate { probe } => {
            if job.policy.probe_state {
                cache.set_probe_state(key, &probe);
            }
            let _ = tx.send(TaskResult::ArchiveDeltaApplied {
                browser_id,
                query_gen,
                summary: DeltaOutcome::UpToDate { probe }.summary(),
                scopes: Vec::new(),
                fresh: Vec::new(),
            });
            None
        }
        DeltaOutcome::Scoped { scopes, probe } => {
            let summary = DeltaOutcome::Scoped {
                scopes: scopes.clone(),
                probe: probe.clone(),
            }
            .summary();
            match query_scopes(backend, &scopes) {
                Ok(fresh) => {
                    if job.policy.probe_state {
                        cache.set_probe_state(key, &probe);
                    }
                    let _ = tx.send(TaskResult::ArchiveDeltaApplied {
                        browser_id,
                        query_gen,
                        summary,
                        scopes,
                        fresh,
                    });
                    None
                }
                // The cursor is deliberately *not* advanced: those changes are
                // still unseen, and the sweep that follows re-grounds the tree
                // anyway.
                Err(e) => {
                    log::warn!("[archive_cache] targeted re-query failed ({e}); sweeping");
                    Some("targeted re-query failed")
                }
            }
        }
    }
}

/// Which question to ask, and whether it may be asked at all.
///
/// The three refusals here are the ones plan-46 §9.2 requires: no probe, no
/// tree to apply a delta to, and a tree too old or too partial to reason about.
fn probe_outcome(
    job: &QueryCacheJob,
    cached: Option<&crate::archive_tree_cache::CachedTree>,
    probe_state: &ProbeState,
) -> DeltaOutcome {
    let Some(probe) = job.probe.as_ref() else {
        return DeltaOutcome::Unknown("no delta capability");
    };
    let Some(cached) = cached else {
        // A delta is a statement about a tree; with none stored there is
        // nothing for it to be a statement about.
        return DeltaOutcome::Unknown(NOTHING_TO_PROBE);
    };
    if !cached.complete {
        return DeltaOutcome::Unknown("stored view is incomplete");
    }
    // Because no probe is exact, an archive that is only ever probed still gets
    // re-grounded on this schedule — in the background, under a painted tree.
    if cached
        .fetched_at
        .elapsed()
        .is_ok_and(|age| age > job.max_age)
    {
        return DeltaOutcome::Unknown("scheduled full refresh due");
    }
    probe.probe(probe_state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{DicomWebConfig, FileSystemConfig};
    use std::time::{Duration, SystemTime};

    /// A probe that answers whatever it was built with, and counts how often it
    /// was asked — so "it was never asked" is a thing a test can assert.
    struct FakeProbe {
        answer: fn(&ProbeState) -> DeltaOutcome,
        asked: std::sync::atomic::AtomicUsize,
    }

    impl DeltaProbe for FakeProbe {
        fn probe(&self, since: &ProbeState) -> DeltaOutcome {
            self.asked
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            (self.answer)(since)
        }
    }

    fn fake(answer: fn(&ProbeState) -> DeltaOutcome) -> Arc<FakeProbe> {
        Arc::new(FakeProbe {
            answer,
            asked: std::sync::atomic::AtomicUsize::new(0),
        })
    }

    fn job(probe: Option<Arc<dyn DeltaProbe>>) -> QueryCacheJob {
        QueryCacheJob {
            key: Some("web:pacs".to_owned()),
            policy: ArchiveCachePolicy {
                snapshot: true,
                probe_state: true,
            },
            unfiltered: true,
            probe,
            max_age: Duration::from_secs(24 * 3600),
        }
    }

    fn cached(complete: bool, age: Duration) -> crate::archive_tree_cache::CachedTree {
        crate::archive_tree_cache::CachedTree {
            patients: Vec::new(),
            fetched_at: SystemTime::now() - age,
            complete,
            probe: ProbeState::default(),
        }
    }

    fn reason(outcome: &DeltaOutcome) -> &'static str {
        match outcome {
            DeltaOutcome::Unknown(r) => r,
            DeltaOutcome::UpToDate { .. } => "up-to-date",
            DeltaOutcome::Scoped { .. } => "scoped",
        }
    }

    // ── Which question gets asked at all (plan-46 §4.4, §9.2) ─────────────

    #[test]
    fn a_backend_with_no_probe_sweeps_and_nothing_is_asked() {
        let outcome = probe_outcome(
            &job(None),
            Some(&cached(true, Duration::ZERO)),
            &ProbeState::default(),
        );
        assert_eq!(reason(&outcome), "no delta capability");
    }

    /// A delta is a statement *about a tree*. With none stored there is nothing
    /// for it to be a statement about, so the probe is not even asked.
    #[test]
    fn with_no_stored_tree_the_probe_is_not_asked() {
        let probe = fake(|_| DeltaOutcome::UpToDate {
            probe: ProbeState::default(),
        });
        let outcome = probe_outcome(
            &job(Some(Arc::clone(&probe) as Arc<dyn DeltaProbe>)),
            None,
            &ProbeState::default(),
        );
        assert_eq!(reason(&outcome), NOTHING_TO_PROBE);
        assert_eq!(probe.asked.load(std::sync::atomic::Ordering::Relaxed), 0);
    }

    /// A list that was never complete cannot say what did *not* change, so it
    /// can never take the up-to-date shortcut however cheerful the probe is.
    #[test]
    fn an_incomplete_snapshot_can_never_be_declared_up_to_date() {
        let probe = fake(|_| DeltaOutcome::UpToDate {
            probe: ProbeState::default(),
        });
        let outcome = probe_outcome(
            &job(Some(Arc::clone(&probe) as Arc<dyn DeltaProbe>)),
            Some(&cached(false, Duration::ZERO)),
            &ProbeState::default(),
        );
        assert_eq!(reason(&outcome), "stored view is incomplete");
        assert_eq!(probe.asked.load(std::sync::atomic::Ordering::Relaxed), 0);
    }

    /// Because no probe is exact, an archive that is only ever probed still gets
    /// re-grounded on a schedule (§4.6).
    #[test]
    fn a_snapshot_past_the_max_age_sweeps_however_current_the_probe_says_it_is() {
        let probe = fake(|_| DeltaOutcome::UpToDate {
            probe: ProbeState::default(),
        });
        let outcome = probe_outcome(
            &job(Some(Arc::clone(&probe) as Arc<dyn DeltaProbe>)),
            Some(&cached(true, Duration::from_secs(48 * 3600))),
            &ProbeState::default(),
        );
        assert_eq!(reason(&outcome), "scheduled full refresh due");
        assert_eq!(probe.asked.load(std::sync::atomic::Ordering::Relaxed), 0);
    }

    #[test]
    fn a_complete_recent_snapshot_is_what_a_probe_is_actually_asked_about() {
        let probe = fake(|_| DeltaOutcome::UpToDate {
            probe: ProbeState::default(),
        });
        let outcome = probe_outcome(
            &job(Some(Arc::clone(&probe) as Arc<dyn DeltaProbe>)),
            Some(&cached(true, Duration::from_secs(60))),
            &ProbeState::default(),
        );
        assert_eq!(reason(&outcome), "up-to-date");
        assert_eq!(probe.asked.load(std::sync::atomic::Ordering::Relaxed), 1);
    }

    /// The probe is handed the state that was stored, not a fresh one — a
    /// cursor it cannot see is a cursor it cannot replay from.
    #[test]
    fn the_stored_probe_state_is_what_the_probe_is_given() {
        let probe = fake(|since| match since.feed_cursor {
            Some(4711) => DeltaOutcome::Scoped {
                scopes: vec![ChangedScope::patient("P1")],
                probe: since.clone(),
            },
            _ => DeltaOutcome::Unknown("wrong cursor"),
        });
        let stored = ProbeState {
            feed_cursor: Some(4711),
            ..ProbeState::default()
        };
        let outcome = probe_outcome(
            &job(Some(probe as Arc<dyn DeltaProbe>)),
            Some(&cached(true, Duration::from_secs(60))),
            &stored,
        );
        assert_eq!(reason(&outcome), "scoped");
    }

    // ── What a scoped answer actually re-asks (plan-46 §4.4) ──────────────

    /// Records what it was asked and answers a fixed patient per ID.
    struct RecordingArchive {
        asked: std::sync::Mutex<Vec<String>>,
        fail: bool,
    }

    impl crate::backend::DicomBackend for RecordingArchive {
        fn name(&self) -> &str {
            "recording"
        }
        fn query_studies(&self, q: &StudyQuery) -> Result<Vec<Patient>, BackendError> {
            let id = q.patient_id.clone().unwrap_or_default();
            self.asked.lock().unwrap().push(id.clone());
            if self.fail {
                return Err(BackendError("timed out".to_owned()));
            }
            Ok(vec![Patient {
                patient_id: id,
                patient_name: String::new(),
                birth_date: String::new(),
                sex: String::new(),
                studies: Vec::new(),
                attributes: Vec::new(),
            }])
        }
        fn query_series(&self, _: &str) -> Result<Vec<crate::backend::Series>, BackendError> {
            Ok(Vec::new())
        }
        fn query_instances(
            &self,
            _: &str,
            _: &str,
            _: &str,
        ) -> Result<Vec<crate::backend::Instance>, BackendError> {
            Ok(Vec::new())
        }
        fn get_instance_object(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &str,
        ) -> Result<dicom_object::DefaultDicomObject, BackendError> {
            Err(BackendError("not used".to_owned()))
        }
        fn store_instance(&self, _: &std::path::Path) -> Result<(), BackendError> {
            Ok(())
        }
        fn store_instance_object(
            &self,
            _: &dicom_object::DefaultDicomObject,
        ) -> Result<(), BackendError> {
            Ok(())
        }
    }

    fn recording(fail: bool) -> Arc<RecordingArchive> {
        Arc::new(RecordingArchive {
            asked: std::sync::Mutex::new(Vec::new()),
            fail,
        })
    }

    #[test]
    fn a_scoped_answer_re_asks_only_the_patients_it_named() {
        let archive = recording(false);
        let backend: Arc<dyn DicomBackend> = archive.clone();
        let scopes = vec![ChangedScope::patient("P1"), ChangedScope::patient("P7")];

        let fresh = query_scopes(&backend, &scopes).unwrap();

        assert_eq!(*archive.asked.lock().unwrap(), vec!["P1", "P7"]);
        assert_eq!(fresh.len(), 2);
    }

    /// Two scopes inside one patient are one query, not two: the scope list is
    /// where something changed, not a work list.
    #[test]
    fn two_scopes_in_one_patient_cost_one_query() {
        let archive = recording(false);
        let backend: Arc<dyn DicomBackend> = archive.clone();
        let scopes = vec![
            ChangedScope {
                patient_id: "P1".to_owned(),
                study_instance_uid: Some("S1".to_owned()),
                series_instance_uid: None,
            },
            ChangedScope {
                patient_id: "P1".to_owned(),
                study_instance_uid: Some("S2".to_owned()),
                series_instance_uid: None,
            },
        ];

        query_scopes(&backend, &scopes).unwrap();

        assert_eq!(*archive.asked.lock().unwrap(), vec!["P1"]);
    }

    /// One unreachable patient must not be read as a deletion, so the whole
    /// probe result is abandoned and the caller sweeps instead.
    #[test]
    fn a_failed_targeted_query_is_not_an_answer() {
        let archive = recording(true);
        let backend: Arc<dyn DicomBackend> = archive.clone();
        assert!(query_scopes(&backend, &[ChangedScope::patient("P1")]).is_err());
    }

    // ── What may be written back (plan-46 §4.6, §9.7) ─────────────────────

    fn cached_hint() -> BrowseHint {
        BrowseHint::Cached {
            fetched_at: SystemTime::now(),
            complete: true,
            failure: None,
        }
    }

    #[test]
    fn a_complete_answer_is_always_stored() {
        assert!(may_store(true, false, &BrowseHint::None));
        assert!(may_store(true, false, &cached_hint()));
        // Even an empty one: an archive with no patients is a fact, and the
        // next connect should paint nothing rather than query cold.
        assert!(may_store(true, true, &BrowseHint::None));
    }

    #[test]
    fn a_partial_answer_that_found_something_new_is_stored() {
        assert!(may_store(false, false, &BrowseHint::None));
    }

    #[test]
    fn an_empty_partial_answer_is_not_stored() {
        assert!(!may_store(false, true, &BrowseHint::None));
    }

    /// A dropped connection on a connect that painted the stored view must not
    /// downgrade that view to partial: doing so would cost every later connect
    /// its probe shortcut, on no evidence at all.
    #[test]
    fn a_failed_refresh_of_a_painted_tree_leaves_the_stored_view_alone() {
        assert!(!may_store(false, false, &cached_hint()));
    }

    // ── Global switch vs. per-connection setting (plan-46 §6.3) ───────────

    fn web(mode: ArchiveCacheMode) -> Connection {
        let mut cfg = DicomWebConfig::new("https://pacs.example.org/dicom-web");
        cfg.archive_cache = mode;
        Connection::DicomWeb(cfg)
    }

    #[test]
    fn the_global_switch_is_the_site_wide_no_and_always_wins() {
        for mode in ArchiveCacheMode::ALL {
            assert_eq!(
                archive_cache_policy(Some(&web(mode)), false),
                ArchiveCachePolicy::NONE,
                "{mode:?}"
            );
        }
    }

    #[test]
    fn the_default_mode_remembers_both_the_tree_and_the_cursor() {
        let policy = archive_cache_policy(Some(&web(ArchiveCacheMode::RememberAndUpdate)), true);
        assert!(policy.snapshot);
        assert!(policy.probe_state);
    }

    /// The honest middle: no patient data on disk, but the cursor survives, so
    /// change markers resume instead of silently resetting.
    #[test]
    fn probe_state_only_keeps_the_cursor_and_no_patient_rows() {
        let policy = archive_cache_policy(Some(&web(ArchiveCacheMode::ProbeStateOnly)), true);
        assert!(!policy.snapshot);
        assert!(policy.probe_state);
    }

    #[test]
    fn off_remembers_nothing_at_all() {
        assert_eq!(
            archive_cache_policy(Some(&web(ArchiveCacheMode::Off)), true),
            ArchiveCachePolicy::NONE
        );
    }

    #[test]
    fn a_filesystem_connection_stores_no_separate_tree() {
        let fs = Connection::FileSystem(FileSystemConfig::new("/mnt/data/dcm"));
        assert_eq!(
            archive_cache_policy(Some(&fs), true),
            ArchiveCachePolicy::NONE
        );
    }

    #[test]
    fn a_tab_with_no_connection_remembers_nothing() {
        assert_eq!(archive_cache_policy(None, true), ArchiveCachePolicy::NONE);
    }
}
