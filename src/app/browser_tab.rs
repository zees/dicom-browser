//! Per-browser-tab state: each browser tab owns its own backend connection,
//! patient tree and search state, so multiple archives can be open side by side.

use log::error;
use std::sync::Arc;

use crate::backend::delete::DeleteCapable;
use crate::backend::references::{InstanceReferences, ReferenceQueryable};
use crate::backend::{DicomBackend, Patient, QueryCancel};
use crate::config::Connection;
use crate::ui::tree_view::{SearchMarks, TreeSelection, TreeViewState};

use super::TempDirGuard;
use super::search::SearchUiState;
use super::types::{BrowseHint, PendingNavigation};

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
    /// Holds the extracted temp dir alive while a zip-backed backend is active.
    pub backend_zip_guard: Option<Arc<TempDirGuard>>,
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
    // matches is discarded (superseded or timed out).
    pub query_generation: u64,
    // When the in-flight top-level query should be abandoned (if a timeout is set).
    pub query_deadline: Option<std::time::Instant>,
    // Cancellation handle for the in-flight top-level query.
    pub query_cancel: Option<QueryCancel>,
    // Message shown in the empty browser tree (timeout / connect-without-query).
    pub browse_hint: BrowseHint,

    // Deferred navigation extracted from an address with /study.../series.../instance...
    pub pending_navigation: Option<PendingNavigation>,

    // Search state (sidebar search panel + background C-FIND queries).
    pub search: SearchUiState,
    // Tree node highlights for the last completed search.
    pub search_marks: SearchMarks,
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
            backend_zip_guard: None,
            instance_refs: std::collections::HashMap::new(),
            patients,
            tree_state,
            selection: TreeSelection::default(),
            loading_patients: false,
            patients_load_progress: None,
            query_generation: 0,
            query_deadline: None,
            query_cancel: None,
            browse_hint: BrowseHint::None,
            pending_navigation: None,
            search: SearchUiState::default(),
            search_marks: SearchMarks::default(),
        }
    }

    /// Cancel any in-flight query and shut the backend down. The zip temp dir
    /// is dropped after backend shutdown so in-flight SQLite operations finish
    /// before the directory is removed.
    pub fn shutdown(&mut self) {
        if let Some(cancel) = self.query_cancel.take() {
            cancel.cancel();
        }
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
}
