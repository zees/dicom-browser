//! Per-browser-tab state: each browser tab owns its own backend connection,
//! patient tree and search state, so multiple archives can be open side by side.

use log::error;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::backend::delete::DeleteCapable;
use crate::backend::recording_backend::InstanceRecord;
use crate::backend::references::{InstanceReferences, ReferenceQueryable};
use crate::backend::{DicomBackend, Instance, Patient, QueryCancel, Series, Study};
use crate::config::Connection;
use crate::ui::structure_view::StructureViewContent;
use crate::ui::tree_view::{MultiSelection, SearchMarks, TreeSelection, TreeViewState};

use super::TempDirGuard;
use super::search::SearchUiState;
use super::types::{BrowseHint, PendingNavigation};

/// Minimum time between merges of partial query results into the tree
/// (plan-45 §3.3): often enough to look live, rarely enough that the list the
/// user is reading does not reflow every frame.
pub const PARTIAL_APPLY_INTERVAL: Duration = Duration::from_millis(250);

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
    /// The pane of the split Tree View this tab lives in (plan-81); `Left` for
    /// every tab while the Tree View is not split.
    pub pane: crate::config::PaneSide,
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
    /// Only populated for backends whose instances may be edited in place
    /// (filesystem). Makes attribute tabs opened from here editable (plan-55).
    pub edit_backend: Option<Arc<dyn crate::backend::edit::EditableStore>>,
    /// Only populated for backends that can report server-side changes
    /// (DICOMweb). Drives the change poller (plan-41).
    pub change_backend: Option<Arc<dyn crate::backend::watch::ChangeFeed>>,
    /// Only populated for backends that can be asked what changed since a
    /// stored probe state more cheaply than by listing everything, and only
    /// when this connection may remember its archive at all (plan-46 §4.4).
    /// `None` means every connect is a full sweep.
    pub delta_backend: Option<Arc<dyn crate::backend::delta::DeltaProbe>>,
    /// The archive key this tab's *current* top-level query may be stored
    /// under, or `None` when it may not be stored at all — the global switch
    /// or the connection's own `archive_cache` says no, or the query carries a
    /// search filter (the snapshot is the unfiltered query and nothing else).
    ///
    /// Set when the query starts, read when it finishes: the completion handler
    /// runs long after the address bar's search box may have been edited, and
    /// the decision has to be the one that was true for *this* query
    /// (plan-46 §4.6).
    pub snapshot_key: Option<String>,
    /// A Patient Overview asked to be rebuilt (plan-43 §6): re-run it once the
    /// refresh this flag was set alongside has landed, because the overview's
    /// scope comes from `patient.studies` and is only correct afterwards.
    pub pending_overview_reload: bool,
    /// Set when the watcher found the folder changed but the tree was not
    /// reloaded, or when the server reported a change this tree cannot show
    /// (an unknown patient, or a truncated feed). Cleared by the next refresh.
    pub folder_changed: bool,
    /// Patient IDs with data on the server that this tree does not show.
    ///
    /// Keyed by patient ID — **identity, not position**. `search_marks` is
    /// keyed by index into `patients` and has to be cleared whenever the tree
    /// changes shape; these marks are set by a background poll that knows
    /// nothing about the current tree and must survive inserts, removals and
    /// re-sorts.
    ///
    /// Every marked study and series also marks its ancestors here, so a
    /// collapsed patient row still shows that something below it moved.
    pub changed_patients: std::collections::HashSet<String>,
    /// Study Instance UIDs the feed flagged. A new *series* usually lands here
    /// rather than in `changed_series`: series are loaded lazily, so a series
    /// that just arrived has no row in the tree to mark.
    pub changed_studies: std::collections::HashSet<String>,
    /// Series Instance UIDs the feed flagged — an existing series that gained
    /// instances, or one already loaded when it changed.
    pub changed_series: std::collections::HashSet<String>,
    /// Patient IDs with a scoped reload in flight (plan-47 §4.7).
    ///
    /// Keyed by patient ID for the same reason the marks above are: the reload
    /// runs on a worker thread and the tree can gain or lose rows underneath
    /// it, so a position would name a different patient by the time it lands.
    pub reloading_patients: std::collections::HashSet<String>,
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
    /// Instances picked with Ctrl/Shift-click (plan-67 §7). Dropped whenever
    /// the tree is rebuilt.
    pub multi_selection: MultiSelection,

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
    /// Partial query results received but not merged into the tree yet
    /// (plan-45 §3.3). Merged at most every [`PARTIAL_APPLY_INTERVAL`] so a
    /// fast-streaming query does not reflow the list every frame.
    pub partial_inbox: Vec<Patient>,
    /// When partials were last merged into the tree. `Some` means this query
    /// has shown partial results, so its final result must be reconciled into
    /// the tree rather than replace it.
    pub partial_applied_at: Option<std::time::Instant>,
    /// Filesystem only: studies whose series or instances were read while the
    /// scan was still filling the index, and so may be incomplete. Re-read once
    /// the scan is done (plan-45 §3.5). Keyed by Study Instance UID.
    pub read_during_scan: std::collections::HashSet<String>,

    // Deferred navigation extracted from an address with /study.../series.../instance...
    pub pending_navigation: Option<PendingNavigation>,

    // Search state (sidebar search panel + background C-FIND queries).
    pub search: SearchUiState,
    // Tree node highlights for the last completed search.
    pub search_marks: SearchMarks,

    /// Which Structure View tab this browser tab shows. RT Bundles and Series
    /// Overview moved to the Viewer as the combined `PatientOverview` tab
    /// (plan-39) — this now only ever holds `QueryAttributes`, kept as an enum
    /// (rather than dropped) so the Structure View panel's extension point
    /// still exists for a future content type.
    pub structure_view_content: StructureViewContent,
}

impl BrowserTab {
    pub fn new(id: u64) -> Self {
        let patients = Vec::new();
        let tree_state = TreeViewState::from_patients(&patients);
        Self {
            id,
            pane: crate::config::PaneSide::Left,
            address: String::new(),
            connection: None,
            backend: None,
            reference_backend: None,
            delete_backend: None,
            watch_backend: None,
            edit_backend: None,
            change_backend: None,
            delta_backend: None,
            snapshot_key: None,
            pending_overview_reload: false,
            folder_changed: false,
            changed_patients: std::collections::HashSet::new(),
            changed_studies: std::collections::HashSet::new(),
            changed_series: std::collections::HashSet::new(),
            reloading_patients: std::collections::HashSet::new(),
            backend_zip_guard: None,
            instance_record: Arc::new(InstanceRecord::default()),
            instance_refs: std::collections::HashMap::new(),
            patients,
            tree_state,
            selection: TreeSelection::default(),
            multi_selection: MultiSelection::default(),
            loading_patients: false,
            patients_load_progress: None,
            query_generation: 0,
            query_checkin: None,
            query_cancel: None,
            browse_hint: BrowseHint::None,
            partial_inbox: Vec::new(),
            partial_applied_at: None,
            read_during_scan: std::collections::HashSet::new(),
            pending_navigation: None,
            search: SearchUiState::default(),
            search_marks: SearchMarks::default(),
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
        self.query_checkin = None;
        if let Some(backend) = self.backend.take()
            && let Err(e) = backend.shutdown()
        {
            error!("[APP] backend shutdown failed: {e}");
        }
        self.backend_zip_guard = None;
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

    /// Whether this tab browses a local folder, whose series and instance
    /// queries read the same index a running scan is still filling.
    pub fn is_filesystem(&self) -> bool {
        matches!(self.connection, Some(Connection::FileSystem(_)))
    }
}

/// Tree nodes by position (plan-77 phase 3). Every lookup is checked: a
/// position that no longer exists — the tree was re-queried or reloaded since
/// it was taken — answers `None` instead of panicking. The rest of the tree
/// code indexes `patients` only through these.
impl BrowserTab {
    /// Whether the scope node `(pi, si?, ri?, ii?)` exists — the levels below
    /// the first `None` are ignored, as in a scope action.
    pub fn has_node(
        &self,
        pi: usize,
        si: Option<usize>,
        ri: Option<usize>,
        ii: Option<usize>,
    ) -> bool {
        match (si, ri, ii) {
            (Some(si), Some(ri), Some(ii)) => self.instance(pi, si, ri, ii).is_some(),
            (Some(si), Some(ri), None) => self.series(pi, si, ri).is_some(),
            (Some(si), None, _) => self.study(pi, si).is_some(),
            (None, _, _) => self.patient(pi).is_some(),
        }
    }

    pub fn patient(&self, pi: usize) -> Option<&Patient> {
        self.patients.get(pi)
    }

    pub fn patient_mut(&mut self, pi: usize) -> Option<&mut Patient> {
        self.patients.get_mut(pi)
    }

    pub fn study(&self, pi: usize, si: usize) -> Option<&Study> {
        self.patient(pi)?.studies.get(si)
    }

    pub fn study_mut(&mut self, pi: usize, si: usize) -> Option<&mut Study> {
        self.patient_mut(pi)?.studies.get_mut(si)
    }

    pub fn series(&self, pi: usize, si: usize, ri: usize) -> Option<&Series> {
        self.study(pi, si)?.series.get(ri)
    }

    pub fn series_mut(&mut self, pi: usize, si: usize, ri: usize) -> Option<&mut Series> {
        self.study_mut(pi, si)?.series.get_mut(ri)
    }

    pub fn instance(&self, pi: usize, si: usize, ri: usize, ii: usize) -> Option<&Instance> {
        self.series(pi, si, ri)?.instances.get(ii)
    }
}

/// A scope node's position `(pi, si?, ri?, ii?)`, levels below the node `None`.
pub type NodePos = (usize, Option<usize>, Option<usize>, Option<usize>);

/// A tree node by identity (plan-77 phase 5): the patient, and below it the
/// UIDs down to the node's level, `None` below it. State that outlives the
/// frame it was taken in holds this, not a [`NodePos`], and resolves it with
/// [`BrowserTab::find_node`] where it is used — positions shift whenever the
/// tree is reloaded, merged or re-sorted.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NodeKey {
    pub patient_id: String,
    pub study_uid: Option<String>,
    pub series_uid: Option<String>,
    pub sop_uid: Option<String>,
}

impl BrowserTab {
    /// The identity of the node at `(pi, si?, ri?, ii?)`, or `None` if it does
    /// not exist. Levels below the first `None` are ignored, as in
    /// [`has_node`](Self::has_node).
    pub fn node_key(
        &self,
        pi: usize,
        si: Option<usize>,
        ri: Option<usize>,
        ii: Option<usize>,
    ) -> Option<NodeKey> {
        let mut key = NodeKey {
            patient_id: self.patient(pi)?.patient_id.clone(),
            ..NodeKey::default()
        };
        let Some(si) = si else {
            return Some(key);
        };
        key.study_uid = Some(self.study(pi, si)?.study_instance_uid.clone());
        let Some(ri) = ri else {
            return Some(key);
        };
        key.series_uid = Some(self.series(pi, si, ri)?.series_instance_uid.clone());
        let Some(ii) = ii else {
            return Some(key);
        };
        key.sop_uid = Some(self.instance(pi, si, ri, ii)?.sop_instance_uid.clone());
        Some(key)
    }

    /// Where the node `key` names sits in the tree now, or `None` if it has
    /// left it. A patient ID shown twice (two issuers) resolves to the first
    /// row that holds the whole key, as [`StudyKey::resolve`] does.
    ///
    /// [`StudyKey::resolve`]: super::tree_update::StudyKey::resolve
    pub fn find_node(&self, key: &NodeKey) -> Option<NodePos> {
        self.patients
            .iter()
            .enumerate()
            .filter(|(_, p)| p.patient_id == key.patient_id)
            .find_map(|(pi, patient)| {
                let Some(study_uid) = &key.study_uid else {
                    return Some((pi, None, None, None));
                };
                let si = patient
                    .studies
                    .iter()
                    .position(|s| s.study_instance_uid == *study_uid)?;
                let Some(series_uid) = &key.series_uid else {
                    return Some((pi, Some(si), None, None));
                };
                let series = &patient.studies[si].series;
                let ri = series
                    .iter()
                    .position(|s| s.series_instance_uid == *series_uid)?;
                let Some(sop_uid) = &key.sop_uid else {
                    return Some((pi, Some(si), Some(ri), None));
                };
                let ii = series[ri]
                    .instances
                    .iter()
                    .position(|i| i.sop_instance_uid == *sop_uid)?;
                Some((pi, Some(si), Some(ri), Some(ii)))
            })
    }

    /// Where the search's scope node sits now; `None` if no search has run
    /// or its node has left the tree.
    pub(super) fn search_scope(&self) -> Option<NodePos> {
        self.find_node(self.search.scope.as_ref()?)
    }
}

#[cfg(test)]
mod accessor_tests {
    use super::*;
    use crate::backend::LoadState;

    fn tab_with_one_instance() -> BrowserTab {
        let instance = Instance {
            sop_instance_uid: "SOP".to_owned(),
            sop_class_uid: "CLASS".to_owned(),
            instance_number: "1".to_owned(),
            attributes: Vec::new(),
        };
        let series = Series {
            series_instance_uid: "SE".to_owned(),
            series_number: "1".to_owned(),
            modality: "CT".to_owned(),
            series_description: String::new(),
            series_date: String::new(),
            series_time: String::new(),
            instances: vec![instance],
            attributes: Vec::new(),
            number_of_series_related_instances: None,
            load_state: LoadState::Loaded,
        };
        let study = Study {
            study_instance_uid: "ST".to_owned(),
            study_date: String::new(),
            study_description: String::new(),
            accession_number: String::new(),
            series: vec![series],
            attributes: Vec::new(),
            load_state: LoadState::Loaded,
        };
        let mut tab = BrowserTab::new(1);
        tab.patients = vec![Patient {
            patient_id: "P".to_owned(),
            patient_name: String::new(),
            birth_date: String::new(),
            sex: String::new(),
            studies: vec![study],
            attributes: Vec::new(),
        }];
        tab
    }

    #[test]
    fn a_position_that_exists_is_found_at_every_level() {
        let tab = tab_with_one_instance();
        assert_eq!(tab.patient(0).unwrap().patient_id, "P");
        assert_eq!(tab.study(0, 0).unwrap().study_instance_uid, "ST");
        assert_eq!(tab.series(0, 0, 0).unwrap().series_instance_uid, "SE");
        assert_eq!(tab.instance(0, 0, 0, 0).unwrap().sop_instance_uid, "SOP");
    }

    #[test]
    fn a_stale_position_is_none_not_a_panic() {
        let mut tab = tab_with_one_instance();
        assert!(tab.patient(1).is_none());
        assert!(tab.study(0, 1).is_none());
        assert!(tab.series(0, 0, 1).is_none());
        assert!(tab.instance(0, 0, 0, 1).is_none());
        assert!(
            tab.study(1, 0).is_none(),
            "a missing parent is a missing node"
        );
        assert!(tab.study_mut(0, 1).is_none());
        assert!(tab.series_mut(1, 0, 0).is_none());
    }

    #[test]
    fn has_node_checks_down_to_the_first_unset_level() {
        let tab = tab_with_one_instance();
        assert!(tab.has_node(0, None, None, None));
        assert!(tab.has_node(0, Some(0), None, None));
        assert!(tab.has_node(0, Some(0), Some(0), None));
        assert!(tab.has_node(0, Some(0), Some(0), Some(0)));
        assert!(!tab.has_node(0, Some(0), Some(0), Some(1)));
        assert!(!tab.has_node(0, Some(1), None, None));
        assert!(!tab.has_node(1, None, None, None));
        // Levels below a `None` are not looked at, as in a scope action.
        assert!(tab.has_node(0, None, Some(9), Some(9)));
    }

    #[test]
    fn a_node_key_resolves_back_to_its_position_at_every_level() {
        let tab = tab_with_one_instance();
        for pos in [
            (0, None, None, None),
            (0, Some(0), None, None),
            (0, Some(0), Some(0), None),
            (0, Some(0), Some(0), Some(0)),
        ] {
            let key = tab.node_key(pos.0, pos.1, pos.2, pos.3).unwrap();
            assert_eq!(tab.find_node(&key), Some(pos));
        }
        assert!(tab.node_key(0, Some(1), None, None).is_none());
    }

    #[test]
    fn a_node_key_follows_its_node_when_the_tree_shifts() {
        let mut tab = tab_with_one_instance();
        let key = tab.node_key(0, Some(0), Some(0), Some(0)).unwrap();
        let mut other = tab.patients[0].clone();
        other.patient_id = "OTHER".to_owned();
        tab.patients.insert(0, other);
        assert_eq!(
            tab.find_node(&key),
            Some((1, Some(0), Some(0), Some(0))),
            "the node moved down a row; its key follows it"
        );
        tab.patients.remove(1);
        assert_eq!(tab.find_node(&key), None, "gone, not the row now at 1");
    }

    #[test]
    fn a_shared_patient_id_resolves_to_the_row_holding_the_study() {
        let mut tab = tab_with_one_instance();
        let key = tab.node_key(0, Some(0), None, None).unwrap();
        let mut same_id = tab.patients[0].clone();
        same_id.studies[0].study_instance_uid = "ST2".to_owned();
        tab.patients.insert(0, same_id);
        assert_eq!(tab.find_node(&key), Some((1, Some(0), None, None)));
    }
}
