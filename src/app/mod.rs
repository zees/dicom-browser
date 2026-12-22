use log::warn;
use spawn::spawn_detached;
use std::sync::mpsc::{self, Receiver};

use eframe::CreationContext;

mod anonymize_worker;
mod attr_edit;
mod browser_tab;
mod bundle_image_sets;
pub(crate) mod change_poll;
pub(crate) mod deface_coverage;
mod deformable_reg;
mod delete_worker;
mod dicom_export;
mod diff;
mod dose_worker;
mod drop_import;
mod extract_data_worker;
pub(crate) mod fhir_state;
pub(crate) mod folder_watch;
mod for_graph;
mod frame_decode;
mod instance_title;
mod kos_refs;
mod kos_worker;
mod local_files;
mod metaimage_export;
mod metaimage_worker;
mod navigation;
mod object_download;
mod pdf_external;
mod pdf_open;
mod phantom_export;
mod phantom_source;
mod phantom_worker;
mod query_browser;
mod query_library;
mod query_worker;
mod recent_dialog;
mod recent_items;
mod reference_selection_worker;
mod reg_worker;
mod rt_bundle_worker;
mod rt_image_set_worker;
mod rtimage_worker;
mod rtplan_worker;
pub(crate) mod rtstruct_to_seg;
mod rtstruct_worker;
mod scope_fetch_worker;
mod search;
mod search_results;
mod seg_worker;
mod series_overview;
mod series_worker;
mod shell;
mod spawn;
mod tab_ids;
mod tabs;
mod task_handler;
pub(crate) mod temp_dir;
mod tls_prompt;
mod trace_worker;
mod trans_move;
mod trans_move_worker;
mod tree_actions;
mod tree_drop;
mod tree_split;
pub(crate) mod tree_update;
mod types;
mod update_check;
mod workspace_export;
mod workspace_ops;
mod workspace_restore;
mod zip_extract;

pub(crate) use temp_dir::TempDirGuard;
pub(crate) use types::TabId;

use crate::config::{AppSettings, Config};
use crate::ui::{
    address_bar::AddressBar, attribute_lookup_dialog::AttributeLookupDialog,
    fhir_subscriptions_dialog::FhirSubscriptionsDialog, settings_dialog::SettingsDialog,
    trans_move_dialog::TransMoveDialog,
};

use self::browser_tab::BrowserTab;
use self::recent_items::RecentItemsStore;
use self::types::{DiffSource, PatientTag, TabGroup, TaskResult, ViewerTab};

#[derive(Clone)]
pub(super) struct TlsCertPromptState {
    diagnostics: crate::backend::tls::CertDiagnostics,
    error: String,
}

pub struct DicomBrowserApp {
    // Address bar
    address_bar: AddressBar,

    // Browser tabs: each owns its own backend connection + patient tree.
    // Invariant: never empty; `active_browser` is always a valid index.
    browser_tabs: Vec<BrowserTab>,
    active_browser: usize,
    // Next id handed to a new browser tab (monotonic, never reused).
    next_browser_id: u64,
    // The split Tree View (plan-81): `Some` while two panes are shown. The
    // focused pane is derived from `active_browser`, see `tree_split.rs`.
    tree_split: Option<tree_split::TreeSplit>,
    // Orientation and divider position of the split; kept while it is closed
    // so reopening it restores them.
    tree_split_layout: crate::config::TreeSplitLayout,
    // A drag-and-drop copy waiting for its confirmation (plan-81 §5.3).
    pending_drop: Option<tree_drop::PendingDrop>,
    // The drop verdict for the (source, target) tab pair under the pointer,
    // with whether a transfer was running: computed once per hover, since it
    // canonicalises folder paths.
    drop_hover: Option<tree_drop::DropHover>,
    // OS files dropped on the window, waiting for Open or Import (plan-85).
    drop_import: Option<drop_import::DropImport>,

    // Panel visibility (toggled via View menu)
    show_browser: bool,
    show_structure_view: bool,
    show_viewer: bool,

    // Tabbed viewer (attribute views + series image views). Flat: the Viewer's
    // patient tabs are a display-time partition of this vector. Positions in it
    // shift when a tab closes, so anything that outlives a frame (task results,
    // `tab_pending`) addresses a tab by its `TabId` (plan-54).
    instance_tabs: Vec<ViewerTab>,
    // Next id handed to a new viewer tab (monotonic, never reused).
    next_tab_id: TabId,
    active_tab: usize,
    // Per patient group (`None` = "Misc."), the position *within that group* of
    // the tab last active in it, so switching patient tabs returns to what the
    // user was looking at. A cache: clamped on use, never authoritative.
    last_active_in_group: std::collections::HashMap<Option<(String, String)>, usize>,
    // Where the tab bar sits relative to the views (from AppSettings).
    tab_bar_position: crate::config::TabBarPosition,

    // Channel for receiving background task results
    task_rx: Receiver<TaskResult>,
    task_tx: mpsc::Sender<TaskResult>,
    /// For workers started where no frame's context is at hand (a capture
    /// file opened by drag & drop), so they can still wake the UI.
    egui_ctx: egui::Context,
    /// DICOM Trace live capture (plan-65 §6.3): `None` until the startup
    /// probe answers.
    trace_live: Option<dicom_trace::LiveAvailability>,
    /// A probe is running, and when the last one started (retries are
    /// throttled).
    trace_probe: Option<std::time::Instant>,
    trace_probe_running: bool,

    // Per-tab state kept across frames: buffered streamed frames, pending
    // `SeriesViewerDone`s, workspace MPR settings waiting for their data.
    tab_pending: tab_ids::PendingTabState,

    // Seconds a top-level query may run before the tab asks the user whether to
    // keep waiting (0 = never ask). Mirrors AppSettings::query_checkin_secs.
    query_checkin_secs: u64,

    // Folder layout used by the tree's "Download…" action (plan-42). Mirrors
    // AppSettings::download_store_layout; read when a download starts.
    download_store_layout: crate::config::StoreLayout,

    // Series Overview thumbnail settings. Mirror AppSettings; read when a run
    // starts, so changing them in Settings affects the next overview opened.
    series_preview_thumb_px: u32,
    series_preview_parallel: usize,
    // The view and timeline density a Series Overview opens with. Mirror
    // AppSettings.
    series_overview_view: crate::model::OverviewViewMode,
    timeline_density: crate::model::timeline::Density,

    // Archive tree cache (plan-46). Mirror AppSettings; read when a connect
    // starts. `archive_tree_cache` is the site-wide master switch, and always
    // wins over a connection's own `archive_cache`;
    // `archive_tree_max_age_hours` is how long a stored snapshot may go without
    // a full sweep before one runs regardless of what a probe says.
    archive_tree_cache: bool,
    archive_tree_max_age_hours: u64,

    // Attribute editor (plan-55). Mirrors AppSettings.
    review_attribute_saves: bool,
    /// The window was asked to close while attribute tabs held unsaved edits.
    quit_confirm: bool,
    /// The user chose to quit anyway; the next close request goes through.
    quit_confirmed: bool,

    // Status bar message
    status: String,

    // Pending app-wide TLS certificate trust prompt from backend operations.
    tls_cert_prompt: Option<TlsCertPromptState>,

    // Base instance chosen as File A for DICOM diffing.
    diff_base: Option<DiffSource>,
    /// Where *Open in PDF viewer* writes its files (plan-63 §5.1); removed
    /// when the app exits.
    pdf_session: std::sync::Arc<pdf_external::PdfSessionDir>,

    // About window visibility.
    show_about_dialog: bool,
    /// *Help → Check for updates…*: `Some` while its window is open.
    update_check: Option<update_check::UpdateCheck>,

    // Workspace save/load UI state.
    show_workspace_save: bool,
    workspace_save_name: String,
    workspace_save_description: String,
    /// A loaded workspace (with its file path) awaiting the Replace-vs-Merge choice.
    workspace_load_pending: Option<(std::path::PathBuf, crate::workspace::Workspace)>,
    /// Extraction of the `.dwz` staged in `workspace_load_pending`, held until
    /// the user answers the Replace-vs-Merge prompt. `None` for a plain `.json`.
    workspace_load_bundle: Option<std::sync::Arc<TempDirGuard>>,
    /// A `.dwz` whose extracted archive is still being indexed; its viewer tabs
    /// are re-opened once the scan reports back.
    pending_bundle_restore: Option<workspace_restore::PendingBundleRestore>,
    /// Recent workspaces (Workspaces → Recent Workspaces); mirrors AppSettings.
    recent_workspaces: Vec<crate::config::RecentWorkspace>,
    /// Open Export-Workspace dialog, with the scope it was opened for.
    workspace_export: Option<workspace_export::ExportDialog>,
    /// Running `.dwz` export, driving the progress dialog.
    workspace_export_progress: Option<workspace_export::ExportProgress>,

    // Settings dialog.
    settings_dialog: SettingsDialog,

    // Trans-Move dialog.
    trans_move_dialog: TransMoveDialog,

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

    // Watches the folders of open filesystem tabs and reconciles the index when
    // they change underneath us (plan-35).
    pub(super) folder_watch: crate::app::folder_watch::FolderWatchState,
    pub(super) change_poll: crate::app::change_poll::ChangePollState,
    // Hash of the open tabs' watch-relevant state; the watcher set is only
    // rebuilt when this changes, not every frame.
    pub(super) folder_watch_signature: Option<u64>,
    pub(super) change_poll_signature: Option<u64>,

    // True while an MPR viewer is covering the full window (no panels, no title bar).
    mpr_fullscreen: bool,

    // Splash screen: instant at startup, cleared after 3 seconds.
    splash_start: Option<std::time::Instant>,
    logo_texture: Option<egui::TextureHandle>,
}

impl DicomBrowserApp {
    pub fn new(cc: &CreationContext, ipc_rx: Option<Receiver<Vec<std::path::PathBuf>>>) -> Self {
        // The Structure View drawer starts hidden; it opens on demand (View menu,
        // or a tree action that fills it).
        Self::new_with_options(cc, true, false, ipc_rx, None, None, false)
    }

    /// Address of the archive the active browser tab is connected to. Recorded
    /// as the origin on newly opened viewer tabs so a workspace save knows which
    /// backend each tab came from. Empty when there is no connected browser tab.
    pub(super) fn active_origin_address(&self) -> String {
        self.browser_tabs
            .get(self.active_browser)
            .map(|t| t.address.clone())
            .unwrap_or_default()
    }

    /// The browser tab in front (plan-77 phase 3).
    pub(in crate::app) fn browser(&self) -> &BrowserTab {
        &self.browser_tabs[self.active_browser]
    }

    pub(in crate::app) fn browser_mut(&mut self) -> &mut BrowserTab {
        &mut self.browser_tabs[self.active_browser]
    }

    /// The patient group for a tree patient in the active browser tab. Every
    /// viewer tab opened from the tree is filed under it.
    pub(in crate::app) fn patient_group(&self, pi: usize) -> TabGroup {
        match self.browser().patients.get(pi) {
            Some(p) => TabGroup::of(PatientTag::from_patient(p)),
            None => TabGroup::Unresolved,
        }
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
        let send_destinations = cfg.send_destinations.clone();
        let app_settings = AppSettings::load_or_default();
        crate::ui::text_colors::set(&app_settings.text_colors);

        // Sweep both app-level caches down to their limits, off the UI thread:
        // they walk whole tables and may VACUUM, neither of which belongs in
        // startup's critical path.
        {
            let cap = app_settings
                .series_preview_cache_mb
                .saturating_mul(1024 * 1024);
            let tree_cap = app_settings
                .archive_tree_cache_mb
                .saturating_mul(1024 * 1024);
            spawn_detached("cache-prune", move || {
                crate::preview_cache::PreviewCache::open_default().prune(cap);
                crate::rt_bundle_cache::RtBundleCache::open_default().prune(
                    crate::rt_bundle_cache::DEFAULT_MAX_ROWS,
                    crate::rt_bundle_cache::DEFAULT_MAX_UNSEEN_DAYS,
                );
                crate::archive_tree_cache::ArchiveTreeCache::open_default()
                    .prune(tree_cap, crate::archive_tree_cache::DEFAULT_MAX_AGE_DAYS);
                // PDFs a crashed session left for the system viewer (plan-63).
                pdf_external::sweep_stale(&std::env::temp_dir(), pdf_external::STALE_AFTER);
                // Folder indexes not opened for 90 days, those of vanished zip
                // temp folders, and the shared index of earlier versions
                // (plan-84 §2.3).
                crate::backend::filesystem::index_files::sweep();
            });
        }
        // The instance cache (plan-50): switch the process-wide store on or
        // off, then reconcile it with its files and apply retention and the
        // size limit, in the background.
        crate::instance_cache::configure(
            app_settings.instance_cache,
            &crate::instance_cache::cache_root(app_settings.instance_cache_dir.as_deref()),
            crate::instance_cache::Limits::new(
                app_settings.instance_cache_gb,
                app_settings.instance_cache_retention_days,
            ),
        );
        if let Some(cache) = crate::instance_cache::global() {
            spawn_detached("instance-cache-reconcile", move || {
                crate::backend::activity::run_in_background(|| {
                    cache.reconcile();
                    cache.enforce_limits();
                });
            });
        }
        crate::ui::mpr_viewer::set_figure_hand_colors(app_settings.figure_hand_colors);

        // Restore the browser tabs open when the app last exited (legacy
        // configs are migrated to a single tab in Config::load_or_default).
        // …with their panes of the split Tree View (plan-81).
        let (mut browser_tabs, active_browser, tree_split) = tree_split::restore_session_tabs(&cfg);
        let next_browser_id = browser_tabs.len() as u64;
        let tree_split_layout = cfg.tree_split.unwrap_or_default();

        // A CLI address overrides the active tab only (keeps deep-link
        // navigation semantics).
        if let Some(input) = startup_input {
            let input = input.trim();
            if !input.is_empty() {
                browser_tabs[active_browser].address = input.to_owned();
            }
        }

        let active_address = browser_tabs[active_browser].address.clone();
        let address_bar = AddressBar::from_history(cfg.connections, active_address);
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
            browser_tabs,
            active_browser,
            next_browser_id,
            tree_split,
            tree_split_layout,
            pending_drop: None,
            drop_hover: None,
            drop_import: None,
            show_browser,
            show_structure_view,
            show_viewer: preload_file.is_some(),
            instance_tabs,
            next_tab_id: TabId::FIRST,
            active_tab: 0,
            last_active_in_group: std::collections::HashMap::new(),
            tab_bar_position: AppSettings::load_or_default().tab_bar_position,
            task_rx,
            task_tx,
            egui_ctx: cc.egui_ctx.clone(),
            trace_live: None,
            trace_probe: None,
            trace_probe_running: false,
            tab_pending: tab_ids::PendingTabState::default(),
            query_checkin_secs: app_settings.query_checkin_secs,
            download_store_layout: app_settings.download_store_layout,
            series_preview_thumb_px: app_settings.series_preview_thumb_px,
            series_preview_parallel: app_settings.series_preview_parallel,
            series_overview_view: app_settings.series_overview_view,
            timeline_density: app_settings.timeline_density,
            archive_tree_cache: app_settings.archive_tree_cache,
            archive_tree_max_age_hours: app_settings.archive_tree_max_age_hours,
            review_attribute_saves: app_settings.review_attribute_saves,
            quit_confirm: false,
            quit_confirmed: false,
            status: if preload_file.is_some() {
                "File opened for viewing.".to_owned()
            } else {
                "Ready - enter an address and connect".to_owned()
            },
            tls_cert_prompt: None,
            diff_base: None,
            pdf_session: std::sync::Arc::new(pdf_external::PdfSessionDir::new()),
            show_about_dialog: false,
            update_check: None,
            show_workspace_save: false,
            workspace_save_name: String::new(),
            workspace_save_description: String::new(),
            workspace_load_pending: None,
            workspace_load_bundle: None,
            pending_bundle_restore: None,
            recent_workspaces: AppSettings::load_or_default().recent_workspaces,
            workspace_export: None,
            workspace_export_progress: None,
            settings_dialog: SettingsDialog::default(),
            trans_move_dialog: TransMoveDialog::default(),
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
            folder_watch: crate::app::folder_watch::FolderWatchState::new(),
            change_poll: crate::app::change_poll::ChangePollState::new(),
            folder_watch_signature: None,
            change_poll_signature: None,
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
            let path = std::path::PathBuf::from(path);
            if trace_worker::is_capture_file(&path) {
                app.open_trace_file(path);
            } else {
                app.open_local_instance_file(path);
                app.status = "File opened for viewing.".to_owned();
            }
        }
        app.start_trace_probe();

        if show_browser {
            // Reconnect every restored tab; only the active one records a
            // recent-items entry so a restore doesn't flood the store.
            for i in 0..app.browser_tabs.len() {
                if !app.browser_tabs[i].address.trim().is_empty() {
                    app.connect_tab(i, i == app.active_browser);
                }
            }
        }

        app
    }

    /// Resolve a browser tab id (as carried by task results) to its current
    /// index, or `None` if the tab has been closed.
    pub(super) fn browser_idx_by_id(&self, id: u64) -> Option<usize> {
        self.browser_tabs.iter().position(|t| t.id == id)
    }

    /// Startup mode for two local files from CLI:
    /// open only the diff viewer initially, while View menu can re-enable panels.
    pub fn open_startup_local_diff_files(
        &mut self,
        left_path: std::path::PathBuf,
        right_path: std::path::PathBuf,
    ) {
        self.show_browser = false;
        self.show_viewer = true;
        self.open_local_diff_files(left_path, right_path);
    }
}

impl Drop for DicomBrowserApp {
    fn drop(&mut self) {
        for tab in &mut self.browser_tabs {
            tab.shutdown();
        }
    }
}
