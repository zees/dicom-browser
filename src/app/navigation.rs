use std::sync::Arc;

use log::info;

use crate::backend::{
    LoadState, NavigationTarget, QueryCancel, StudyQuery, StudyQueryObserver,
    looks_like_address_input, resolve_address,
};
use crate::config::{Config, Connection};
use crate::ui::attribute_editor::AttributeEditorDialog;
use crate::ui::tree_view::{PendingScroll, TreeSelection, TreeViewState};

use super::DicomBrowserApp;
use super::browser_tab::QueryCheckin;
use super::recent_items::RecentItemKind;
use super::tree_update::StudyKey;
use super::types::{
    BrowseHint, DiffSelection, DiffSource, PatientTag, PendingNavigation, SpecializedViewAction,
    TabContent, TabGroup, TaskResult, ViewerTab,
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

        let resolved = resolve_address(&addr, &self.address_bar.history);

        self.persist_address_history();

        let tab = &mut self.browser_tabs[tab_idx];
        tab.pending_navigation = None;
        // Shut down the old backend (also drops the zip temp dir afterwards so
        // in-flight SQLite operations finish before the directory is removed).
        tab.shutdown();
        tab.reference_backend = None;
        tab.delete_backend = None;
        tab.watch_backend = None;
        tab.change_backend = None;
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
        tab.change_backend = built.changes;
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
                self.refresh_tab_from_backend(tab_idx);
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
        tab.patients_load_progress = None;
        tab.partial_inbox.clear();
        tab.partial_applied_at = None;
        tab.read_during_scan.clear();
        tab.query_checkin = None;
        tab.query_cancel = None;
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
    /// Both caches age out or LRU-evict on their own, so this is about hygiene
    /// rather than size: the rows hold patient ids, rendered patient pixels,
    /// plan and structure-set labels, and deleting a connection is an explicit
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
            for key in &keys {
                info!("[cache] forgetting archive {key}");
                previews.forget_archive(key);
                rt.forget_archive(key);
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

    pub(super) fn refresh_tab_from_backend(&mut self, tab_idx: usize) {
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
        let tab = &mut self.browser_tabs[tab_idx];
        let Some(backend) = tab.backend.clone() else {
            self.status = "No active backend".to_owned();
            return;
        };

        if tab.loading_patients {
            return; // query already in flight
        }

        tab.patients = Vec::new();
        tab.tree_state = TreeViewState::from_patients(&tab.patients);
        tab.selection = TreeSelection::default();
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
        tab.browse_hint = BrowseHint::Stopped(elapsed_secs);
        let shown = tab.patients.len();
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
            let new_tab_idx = self.instance_tabs.len();
            self.instance_tabs.push(ViewerTab {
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
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let result =
                    backend.get_instance_object(&study_uid, &series_uid, &sop_uid, &sop_class_uid);
                let _ = tx.send(TaskResult::InstanceFileReady {
                    series_desc,
                    inst_num,
                    tab_idx: new_tab_idx,
                    result,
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
