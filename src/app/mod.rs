use log::{error, warn};
use std::sync::{
    Arc,
    mpsc::{self, Receiver},
};

use eframe::CreationContext;

mod app_ui;
mod create_zip_worker;
mod delete_worker;
mod diff;
mod dose_worker;
mod extract_data_worker;
pub(crate) mod fhir_state;
mod for_graph;
mod kos_worker;
mod local_files;
mod navigation;
mod recent_dialog;
mod recent_items;
mod reg_worker;
mod rt_bundle_worker;
mod rtplan_worker;
mod rtstruct_worker;
mod search;
mod seg_worker;
mod series_worker;
mod tabs;
mod task_handler;
pub(crate) mod temp_dir;
mod tls_prompt;
mod trans_move;
mod trans_move_worker;
mod tree_actions;
mod types;
mod zip_extract;

pub(crate) use temp_dir::TempDirGuard;

use crate::backend::delete::DeleteCapable;
use crate::backend::references::{InstanceReferences, ReferenceQueryable};
use crate::backend::{DicomBackend, Patient};
use crate::config::{AppSettings, Config};
use crate::model::{RawFrame, RtBundleState};
use crate::ui::{
    address_bar::AddressBar,
    attribute_lookup_dialog::AttributeLookupDialog,
    fhir_subscriptions_dialog::FhirSubscriptionsDialog,
    settings_dialog::SettingsDialog,
    structure_view::StructureViewContent,
    trans_move_dialog::TransMoveDialog,
    tree_view::{SearchMarks, TreeSelection, TreeViewState},
};

use self::recent_items::RecentItemsStore;
use self::search::SearchUiState;
use self::types::{DiffSource, PendingNavigation, TaskResult, ViewerTab};

#[derive(Clone)]
pub(super) struct TlsCertPromptState {
    diagnostics: crate::backend::tls::CertDiagnostics,
    error: String,
}

pub struct DicomBrowserApp {
    // Address bar
    address_bar: AddressBar,

    // Active backend + data
    backend: Option<Arc<dyn DicomBackend>>,
    /// Only populated when the active backend is a FilesystemBackend.
    reference_backend: Option<Arc<dyn ReferenceQueryable>>,
    /// Only populated when the active backend is a FilesystemBackend; enables the
    /// Delete / Delete-tree commands.
    delete_backend: Option<Arc<dyn DeleteCapable>>,
    /// Holds the extracted temp dir alive while a zip-backed backend is active.
    backend_zip_guard: Option<Arc<TempDirGuard>>,
    /// Cached reference data keyed by SOP Instance UID. Only populated for filesystem backend.
    instance_refs: std::collections::HashMap<String, InstanceReferences>,
    patients: Vec<Patient>,

    // Tree state
    tree_state: TreeViewState,
    selection: TreeSelection,

    // Panel visibility (toggled via View menu)
    show_browser: bool,
    show_structure_view: bool,
    show_viewer: bool,
    // Which content the Structure View panel displays.
    structure_view_content: StructureViewContent,

    // Tabbed viewer (attribute views + series image views)
    instance_tabs: Vec<ViewerTab>,
    active_tab: usize,
    // Where the tab bar sits relative to the views (from AppSettings).
    tab_bar_position: crate::config::TabBarPosition,

    // Channel for receiving background task results
    task_rx: Receiver<TaskResult>,
    task_tx: mpsc::Sender<TaskResult>,

    // Frames buffered from the worker; released in small batches per repaint
    // so the progress bar advances visibly.
    frame_inbox: std::collections::VecDeque<(usize, usize, usize, RawFrame, String)>,
    // Tab indices for which SeriesViewerDone arrived but frame_inbox still
    // holds frames; finalized once the inbox drains.
    pending_done: std::collections::HashSet<usize>,

    // True while the initial patient/study query is in flight
    loading_patients: bool,
    // Filesystem scan progress: (processed files, total files, parsed files)
    patients_load_progress: Option<(usize, usize, usize)>,
    // Maximum seconds a top-level query may run before it is cancelled
    // (0 = no timeout). Mirrors AppSettings::query_timeout_secs.
    query_timeout_secs: u64,
    // Bumped on each top-level query; a result whose generation no longer
    // matches is discarded (superseded or timed out).
    query_generation: u64,
    // When the in-flight top-level query should be abandoned (if a timeout is set).
    query_deadline: Option<std::time::Instant>,
    // Cancellation handle for the in-flight top-level query.
    query_cancel: Option<crate::backend::QueryCancel>,
    // Message shown in the empty browser tree (timeout / connect-without-query).
    browse_hint: crate::app::types::BrowseHint,

    // Status bar message
    status: String,

    // Deferred navigation extracted from an address with /study.../series.../instance...
    pending_navigation: Option<PendingNavigation>,

    // Pending app-wide TLS certificate trust prompt from backend operations.
    tls_cert_prompt: Option<TlsCertPromptState>,

    // Base instance chosen as File A for DICOM diffing.
    diff_base: Option<DiffSource>,

    // About window visibility.
    show_about_dialog: bool,

    // Settings dialog.
    settings_dialog: SettingsDialog,

    // Trans-Move dialog.
    trans_move_dialog: TransMoveDialog,

    // Search state (sidebar search panel + background C-FIND queries).
    search: SearchUiState,
    // Tree node highlights for the last completed search.
    search_marks: SearchMarks,

    // RT Bundle viewer state. Populated when the user triggers "View RT Data".
    rt_bundle_state: Option<RtBundleState>,

    // Standalone MLC leaf position viewer dialog.
    mlc_viewer_dialog: Option<crate::ui::mlc_view::MlcViewerDialog>,

    // Recent open items (local files now; URL-backed items later).
    recent_items: Option<RecentItemsStore>,
    recent_items_error: Option<String>,
    show_recent_items_dialog: bool,
    recent_items_search: String,
    recent_items_selected: Option<String>,

    // Named DICOM destinations for Send push modes.
    pub(super) send_destinations: Vec<crate::config::SendDestination>,

    // Lookup Attribute dialog.
    attribute_lookup_dialog: AttributeLookupDialog,

    // FHIR subscription management dialog.
    fhir_subscriptions_dialog: FhirSubscriptionsDialog,
    // Shared FHIR subscription/notification state (webhook listener, fetched
    // subscriptions, received notifications). Read by both the management dialog
    // and the notifications tree tab.
    pub(super) fhir_state: crate::app::fhir_state::FhirState,
    // Whether the one-time startup FHIR-subscription discovery sweep has run.
    fhir_startup_done: bool,

    // True while an MPR viewer is covering the full window (no panels, no title bar).
    mpr_fullscreen: bool,

    // Splash screen: instant at startup, cleared after 3 seconds.
    splash_start: Option<std::time::Instant>,
    logo_texture: Option<egui::TextureHandle>,
}

impl DicomBrowserApp {
    pub fn new(cc: &CreationContext, ipc_rx: Option<Receiver<Vec<std::path::PathBuf>>>) -> Self {
        Self::new_with_options(cc, true, true, ipc_rx, None, None, false)
    }

    /// Create the app with explicit panel visibility and an optional file to preload
    /// into the instance viewer.
    pub fn new_with_options(
        cc: &CreationContext,
        show_browser: bool,
        show_structure_view: bool,
        ipc_rx: Option<Receiver<Vec<std::path::PathBuf>>>,
        preload_file: Option<&str>,
        startup_input: Option<&str>,
        skip_splash: bool,
    ) -> Self {
        // Register the GPU resources used by the 3D info pane. Needs the wgpu
        // render state, which is only present because we asked eframe for the
        // wgpu renderer in main.rs.
        if let Some(render_state) = cc.wgpu_render_state.as_ref() {
            crate::ui::mpr_viewer::three_d_ensure_renderer(render_state);
        }

        let cfg = Config::load_or_default();
        let last_address = cfg.last_address().unwrap_or("").to_owned();
        let send_destinations = cfg.send_destinations.clone();
        let mut address_bar = AddressBar::from_history(cfg.connections, last_address);

        if let Some(input) = startup_input {
            let input = input.trim();
            if !input.is_empty() {
                address_bar.current = input.to_owned();
                address_bar.editing = input.to_owned();
            }
        }
        let patients = Vec::new();
        let tree_state = TreeViewState::from_patients(&patients);
        let instance_tabs: Vec<ViewerTab> = Vec::new();

        let (task_tx, task_rx) = mpsc::channel::<TaskResult>();
        if let Some(ipc_rx) = ipc_rx {
            let task_tx = task_tx.clone();
            let egui_ctx = cc.egui_ctx.clone();
            std::thread::spawn(move || {
                for paths in ipc_rx {
                    let _ = task_tx.send(TaskResult::ExternalOpenPaths { paths, focus: true });
                    egui_ctx.request_repaint();
                }
            });
        }

        let (recent_items, recent_items_error) = match RecentItemsStore::open_default() {
            Ok(store) => (Some(store), None),
            Err(error) => {
                warn!("[APP] recent-items DB unavailable: {error}");
                (None, Some(error))
            }
        };

        let mut app = Self {
            address_bar,
            backend: None,
            reference_backend: None,
            delete_backend: None,
            backend_zip_guard: None,
            instance_refs: std::collections::HashMap::new(),
            patients,
            tree_state,
            selection: TreeSelection::default(),
            show_browser,
            show_structure_view,
            show_viewer: preload_file.is_some(),
            structure_view_content: StructureViewContent::default(),
            instance_tabs,
            active_tab: 0,
            tab_bar_position: AppSettings::load_or_default().tab_bar_position,
            task_rx,
            task_tx,
            frame_inbox: std::collections::VecDeque::new(),
            pending_done: std::collections::HashSet::new(),
            loading_patients: false,
            patients_load_progress: None,
            query_timeout_secs: AppSettings::load_or_default().query_timeout_secs,
            query_generation: 0,
            query_deadline: None,
            query_cancel: None,
            browse_hint: crate::app::types::BrowseHint::None,
            status: if preload_file.is_some() {
                "File opened for viewing.".to_owned()
            } else {
                "Ready - enter an address and connect".to_owned()
            },
            pending_navigation: None,
            tls_cert_prompt: None,
            diff_base: None,
            show_about_dialog: false,
            settings_dialog: SettingsDialog::default(),
            trans_move_dialog: TransMoveDialog::default(),
            search: SearchUiState::default(),
            search_marks: SearchMarks::default(),
            rt_bundle_state: None,
            mlc_viewer_dialog: None,
            recent_items,
            recent_items_error,
            show_recent_items_dialog: false,
            recent_items_search: String::new(),
            recent_items_selected: None,
            send_destinations,
            attribute_lookup_dialog: AttributeLookupDialog::default(),
            fhir_subscriptions_dialog: FhirSubscriptionsDialog::default(),
            fhir_state: {
                let mut s = AppSettings::load_or_default();
                let client_id = s.ensure_client_id();
                crate::app::fhir_state::FhirState::new(client_id, s.webhook_bind_port)
            },
            fhir_startup_done: false,
            mpr_fullscreen: false,
            splash_start: if skip_splash || AppSettings::load_or_default().disable_splash {
                None
            } else {
                Some(std::time::Instant::now())
            },
            logo_texture: {
                let png_bytes = include_bytes!("../../icon/dicom_browser_logo.png");
                if let Ok(img) = image::load_from_memory(png_bytes) {
                    let rgba = img.to_rgba8();
                    let (w, h) = rgba.dimensions();
                    let pixels: Vec<egui::Color32> = rgba
                        .pixels()
                        .map(|p| egui::Color32::from_rgba_unmultiplied(p[0], p[1], p[2], p[3]))
                        .collect();
                    let color_image = egui::ColorImage {
                        size: [w as usize, h as usize],
                        pixels,
                        source_size: egui::epaint::vec2(w as f32, h as f32),
                    };
                    Some(cc.egui_ctx.load_texture(
                        "splash_logo",
                        color_image,
                        egui::TextureOptions::default(),
                    ))
                } else {
                    None
                }
            },
        };

        if let Some(path) = preload_file {
            app.open_local_instance_file(std::path::PathBuf::from(path));
            app.status = "File opened for viewing.".to_owned();
        }

        if show_browser && !app.address_bar.current.is_empty() {
            app.connect_to_address();
        }

        app
    }

    /// Startup mode for two local files from CLI:
    /// open only the diff viewer initially, while View menu can re-enable panels.
    pub fn open_startup_local_diff_files(
        &mut self,
        left_path: std::path::PathBuf,
        right_path: std::path::PathBuf,
    ) {
        self.show_browser = false;
        self.show_structure_view = false;
        self.show_viewer = true;
        self.open_local_diff_files(left_path, right_path);
    }
}

impl Drop for DicomBrowserApp {
    fn drop(&mut self) {
        if let Some(backend) = self.backend.as_ref()
            && let Err(e) = backend.shutdown()
        {
            error!("[APP] backend shutdown failed: {e}");
        }
    }
}
