use log::{debug, error, warn};
use std::sync::{Arc, mpsc::{self, Receiver}};

use eframe::CreationContext;
use egui::{Color32, RichText};
use rfd::FileDialog;

mod diff;
mod dose_worker;
mod local_files;
mod navigation;
mod recent_items;
mod reg_worker;
mod rtplan_worker;
mod rt_bundle_worker;
mod rtstruct_worker;
mod search;
mod series_worker;
mod tabs;
mod task_handler;
mod trans_move;
mod tree_actions;
mod types;

use crate::backend::{DicomBackend, Patient};
use crate::backend::references::{InstanceReferences, ReferenceQueryable};
use crate::config::{AppSettings, Config};
use crate::model::{RawFrame, RtBundleState};
use crate::ui::{
    address_bar::AddressBar,
    attribute_lookup_dialog::AttributeLookupDialog,
    get_updates_dialog::GetUpdatesDialog,
    settings_dialog::SettingsDialog,
    structure_view::{self, QueryAttributesSearch, StructureViewContent},
    trans_move_dialog::TransMoveDialog,
    tree_view::{self, SearchMarks, TreeSelection, TreeViewState},
};

use self::search::SearchUiState;
use self::tabs::{show_instance_tabs, show_loading_spinner, TabAction};
use self::types::{DiffSource, PendingNavigation, TabContent, TaskResult, ViewerTab};
use self::recent_items::{RecentItem, RecentItemsStore};

#[derive(Clone)]
struct TlsCertPromptState {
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

    // Channel for receiving background task results
    task_rx: Receiver<TaskResult>,
    task_tx: mpsc::Sender<TaskResult>,

    // Frames buffered from the worker; released in small batches per repaint
    // so the progress bar advances visibly.
    frame_inbox: std::collections::VecDeque<(usize, usize, usize, RawFrame)>,
    // Tab indices for which SeriesViewerDone arrived but frame_inbox still
    // holds frames; finalized once the inbox drains.
    pending_done: std::collections::HashSet<usize>,

    // True while the initial patient/study query is in flight
    loading_patients: bool,
    // Filesystem scan progress: (processed files, total files, parsed files)
    patients_load_progress: Option<(usize, usize, usize)>,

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

    // Get Updates (FHIR subscription) dialog.
    get_updates_dialog: GetUpdatesDialog,

    // True while an MPR viewer is covering the full window (no panels, no title bar).
    mpr_fullscreen: bool,
}

impl DicomBrowserApp {
    pub fn new(cc: &CreationContext, ipc_rx: Option<Receiver<Vec<std::path::PathBuf>>>) -> Self {
        Self::new_with_options(cc, true, true, ipc_rx, None, None)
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
                    let _ = task_tx.send(TaskResult::ExternalOpenPaths {
                        paths,
                        focus: true,
                    });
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
            task_rx,
            task_tx,
            frame_inbox: std::collections::VecDeque::new(),
            pending_done: std::collections::HashSet::new(),
            loading_patients: false,
            patients_load_progress: None,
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
            get_updates_dialog: GetUpdatesDialog::default(),
            mpr_fullscreen: false,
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

    fn handle_tab_actions(&mut self, actions: Vec<TabAction>, ctx: &egui::Context) {
        for action in actions {
            match action {
                TabAction::ViewRegistration(tab_idx) => {
                    let Some(tab) = self.instance_tabs.get(tab_idx) else {
                        continue;
                    };
                    let source = match &tab.content {
                        TabContent::Attribute { diff_source, .. } => diff_source.clone(),
                        _ => continue,
                    };

                    match source {
                        DiffSource::Remote(selection) => {
                            if let Some((pi, si, ri, ii)) = self.find_instance_indices_by_selection(&selection) {
                                self.open_remote_registration_view(pi, si, ri, ii, ctx);
                            } else {
                                self.status = "Could not resolve the selected registration instance.".to_owned();
                            }
                        }
                        DiffSource::Local { sop_uid, .. } => {
                            if let Some((pi, si, ri, ii)) = self.find_instance_indices_by_sop_uid(&sop_uid) {
                                self.open_remote_registration_view(pi, si, ri, ii, ctx);
                            } else {
                                self.status = "View Registration requires the instance to be available in the active backend.".to_owned();
                            }
                        }
                    }
                }
                TabAction::ViewStructuredReport(tab_idx) => {
                    let Some(tab) = self.instance_tabs.get(tab_idx) else {
                        continue;
                    };
                    let source = match &tab.content {
                        TabContent::Attribute { diff_source, .. } => diff_source.clone(),
                        _ => continue,
                    };

                    match source {
                        DiffSource::Remote(selection) => {
                            if let Some((pi, si, ri, ii)) = self.find_instance_indices_by_selection(&selection) {
                                self.open_remote_structured_report_view(pi, si, ri, ii, ctx);
                            } else {
                                self.status = "Could not resolve the selected structured report instance.".to_owned();
                            }
                        }
                        DiffSource::Local { path, .. } => {
                            self.open_local_structured_report_file(path);
                        }
                    }
                }
                TabAction::SetDiffBase(tab_idx) => {
                    let Some(source) = self.diff_source_for_tab(tab_idx) else {
                        self.status = "The selected tab is not ready for diff yet.".to_owned();
                        continue;
                    };
                    self.status = format!("Diff file A selected: {}", source.label());
                    self.diff_base = Some(source);
                }
                TabAction::CompareWithDiffBase(tab_idx) => {
                    let Some(base) = self.diff_base.clone() else {
                        self.status = "No diff file A selected yet.".to_owned();
                        continue;
                    };
                    let Some(right) = self.diff_source_for_tab(tab_idx) else {
                        self.status = "The selected tab is not ready for diff yet.".to_owned();
                        continue;
                    };
                    self.open_diff_between(base, right, ctx);
                }
                TabAction::CompareWithOpenTab {
                    current_idx,
                    other_idx,
                } => {
                    let Some(current) = self.diff_source_for_tab(current_idx) else {
                        self.status = "The selected tab is not ready for diff yet.".to_owned();
                        continue;
                    };
                    let Some(other) = self.diff_source_for_tab(other_idx) else {
                        self.status = "The selected open file is not ready for diff yet.".to_owned();
                        continue;
                    };
                    self.open_diff_between(other, current, ctx);
                }
                TabAction::OpenTransMove(tab_idx) => {
                    let Some(source) = self.diff_source_for_tab(tab_idx) else {
                        self.status = "The selected tab is not ready for Trans-Move yet.".to_owned();
                        warn!("[TAB] Trans-Move ignored: tab {tab_idx} not ready");
                        continue;
                    };
                    match source {
                        DiffSource::Remote(selection) => {
                            debug!(
                                "[TAB] Trans-Move requested for remote instance: study={} series={} sop={}",
                                selection.study_uid,
                                selection.series_uid,
                                selection.sop_uid,
                            );
                            if let Some(spec) = self.build_trans_move_spec_for_selection(&selection) {
                                let Some(backend) = self.backend.as_ref() else {
                                    self.status = "Trans-Move: no active source backend.".to_owned();
                                    ctx.request_repaint();
                                    continue;
                                };
                                let first_addr = self.address_bar.history.first()
                                    .map(|c| c.address().to_owned());
                                self.status = format!("Opening Trans-Move for {}", selection.label);
                                self.trans_move_dialog.open_for(
                                    spec,
                                    crate::ui::trans_move_dialog::TransMoveSource::Backend(std::sync::Arc::clone(backend)),
                                    first_addr.as_deref(),
                                );
                                ctx.request_repaint();
                            } else {
                                self.status = format!(
                                    "Could not resolve the tab instance for Trans-Move: {}",
                                    selection.label,
                                );
                                warn!(
                                    "[TAB] Trans-Move resolve failed: study={} series={} sop={}",
                                    selection.study_uid,
                                    selection.series_uid,
                                    selection.sop_uid,
                                );
                                ctx.request_repaint();
                            }
                        }
                        DiffSource::Local { path, label, .. } => {
                            match self.build_local_send_context(&path, &label) {
                                Ok((spec, source)) => {
                                    let first_addr = self.address_bar.history.first()
                                        .map(|c| c.address().to_owned());
                                    self.status = format!("Opening Send dialog for {}", label);
                                    self.trans_move_dialog.open_for(
                                        spec,
                                        source,
                                        first_addr.as_deref(),
                                    );
                                    debug!(
                                        "[TAB] Send requested for local file: {}",
                                        path.display(),
                                    );
                                }
                                Err(error) => {
                                    self.status = error.clone();
                                    error!(
                                        "[TAB] Send setup failed for local file {}: {}",
                                        path.display(),
                                        error,
                                    );
                                }
                            }
                            ctx.request_repaint();
                        }
                    }
                }
            }
        }
    }
}

impl Drop for DicomBrowserApp {
    fn drop(&mut self) {
        if let Some(backend) = self.backend.as_ref() {
            if let Err(e) = backend.shutdown() {
                error!("[APP] backend shutdown failed: {e}");
            }
        }
    }
}

impl eframe::App for DicomBrowserApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.handle_os_drop(ui.ctx());
        self.process_background_results(ui);

        // ── Sync MPR fullscreen state from the active viewer ──────────────────
        // Read what the viewer decided last frame, then update the OS viewport.
        let viewer_wants_fullscreen = self.instance_tabs.get(self.active_tab)
            .and_then(|tab| match &tab.content {
                TabContent::Mpr { viewer, .. } => Some(viewer.app_fullscreen),
                _ => None,
            })
            .unwrap_or(false);
        if viewer_wants_fullscreen != self.mpr_fullscreen {
            self.mpr_fullscreen = viewer_wants_fullscreen;
            ui.ctx().send_viewport_cmd(
                egui::ViewportCommand::Fullscreen(self.mpr_fullscreen),
            );
        }

        // ----------------------------------------------------------------
        // Top bar: View menu + optional address bar (shown when browser is on)
        // ----------------------------------------------------------------
        if !self.mpr_fullscreen {
        egui::Panel::top("top_panel")
            .show_inside(ui, |ui| {
                egui::MenuBar::new().ui(ui, |ui| {
                    ui.menu_button("File", |ui| {
                        if ui.button("Open File...").clicked() {
                            if let Some(path) = FileDialog::new().pick_file() {
                                self.process_local_paths(vec![path]);
                            }
                            ui.close();
                        }
                        if ui.button("Open Recent...").clicked() {
                            self.show_recent_items_dialog = true;
                            ui.close();
                        }
                        if ui.button("Open Folder...").clicked() {
                            if let Some(path) = FileDialog::new().pick_folder() {
                                self.process_local_paths(vec![path]);
                            }
                            ui.close();
                        }
                        if ui.button("Settings...").clicked() {
                            self.settings_dialog.open_with_settings(&AppSettings::load_or_default());
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("Exit").clicked() {
                            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                            ui.close();
                        }
                    });
                    ui.menu_button("View", |ui| {
                        ui.checkbox(&mut self.show_browser, "Browser");
                        ui.checkbox(&mut self.show_structure_view, "Structure View");
                        ui.checkbox(&mut self.show_viewer, "Viewer");
                    });
                    ui.menu_button("Tools", |ui| {
                        if ui.button("Lookup Attribute...").clicked() {
                            self.attribute_lookup_dialog.open();
                            ui.close();
                        }
                        if ui.button("Get Updates...").clicked() {
                            self.get_updates_dialog.open();
                            ui.close();
                        }
                    });
                    ui.menu_button("Help", |ui| {
                        if ui.button("About").clicked() {
                            self.show_about_dialog = true;
                            ui.close();
                        }
                    });
                });
                if self.show_browser {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.heading("🏥");
                        ui.add_space(4.0);
                        if self.address_bar.show(ui, &mut self.send_destinations) {
                            self.connect_to_address();
                        }
                        if self.address_bar.settings_changed {
                            self.persist_address_history();
                        }
                    });
                    ui.add_space(4.0);
                }
            });
        } // end if !self.mpr_fullscreen (top panel)

        if self.show_about_dialog {
            let mut about_open = self.show_about_dialog;
            egui::Window::new("About")
                .open(&mut about_open)
                .collapsible(false)
                .resizable(false)
                .show(ui.ctx(), |ui| {
                    ui.heading("DICOM Browser");
                    ui.label(format!("Version {}", env!("CARGO_PKG_VERSION")));
                    ui.add_space(6.0);
                    ui.label("Open DICOM files, browse studies/series/instances, and compare instances.");
                    ui.add_space(6.0);
                    ui.label("NOTE: This is not a medical device. Do not use for clinical diagnosis or treatment decisions.");
                });
            self.show_about_dialog = about_open;
        }

        if self.settings_dialog.open
            && self.settings_dialog.show(ui.ctx())
        {
            let mut s = AppSettings::load_or_default();
            s.log_level = self.settings_dialog.applied_log_level();
            s.image_interpolation = self.settings_dialog.applied_image_interpolation();
            s.contour_display = self.settings_dialog.applied_contour_display();
            s.show_contour_vertices = self.settings_dialog.applied_show_contour_vertices();
            s.iso_smoothing = self.settings_dialog.applied_iso_smoothing();
            s.show_bone_surface = self.settings_dialog.applied_show_bone_surface();
            let image_interp_changed = self.settings_dialog.image_interpolation_changed();
            if let Err(e) = s.save() {
                self.status = format!("Failed to save settings: {e}");
            } else {
                self.status = format!(
                    "Log level set to {}. Takes effect on next startup.",
                    s.log_level.label()
                );
                log::info!("Log level changed to {:?} (next startup)", s.log_level);
            }
            if image_interp_changed {
                for tab in &mut self.instance_tabs {
                    if let crate::app::types::TabContent::Mpr { viewer, .. } = &mut tab.content {
                        viewer.set_image_interpolation(s.image_interpolation);
                    }
                }
                log::info!("Image interpolation set to {:?}", s.image_interpolation);
            }
            if self.settings_dialog.contour_display_changed() {
                for tab in &mut self.instance_tabs {
                    if let crate::app::types::TabContent::Mpr { viewer, .. } = &mut tab.content {
                        viewer.set_contour_display(s.contour_display);
                    }
                }
                log::info!("Contour display set to {:?}", s.contour_display);
            }
            if self.settings_dialog.show_contour_vertices_changed() {
                for tab in &mut self.instance_tabs {
                    if let crate::app::types::TabContent::Mpr { viewer, .. } = &mut tab.content {
                        viewer.set_show_contour_vertices(s.show_contour_vertices);
                    }
                }
                log::info!("Show contour vertices set to {}", s.show_contour_vertices);
            }
            if self.settings_dialog.iso_smoothing_changed() {
                for tab in &mut self.instance_tabs {
                    if let crate::app::types::TabContent::Mpr { viewer, .. } = &mut tab.content {
                        viewer.set_iso_smoothing(s.iso_smoothing);
                    }
                }
                log::info!("3D iso-surface smoothing set to {:?}", s.iso_smoothing);
            }
            if self.settings_dialog.show_bone_surface_changed() {
                for tab in &mut self.instance_tabs {
                    if let crate::app::types::TabContent::Mpr { viewer, .. } = &mut tab.content {
                        viewer.set_show_bone_surface(s.show_bone_surface);
                    }
                }
                log::info!("3D bone surface display set to {}", s.show_bone_surface);
            }
        }

        if self.show_recent_items_dialog {
            self.show_recent_items_window(ui.ctx());
        }

        if let Some(dlg) = self.mlc_viewer_dialog.as_mut() {
            dlg.show(ui.ctx());
            if !dlg.open {
                self.mlc_viewer_dialog = None;
            }
        }

        self.attribute_lookup_dialog.show(ui.ctx());
        self.get_updates_dialog.show(ui.ctx(), &self.address_bar.history);
        self.show_tls_cert_prompt(ui.ctx());

        if !self.mpr_fullscreen {
        // ----------------------------------------------------------------
        // Status bar (bottom)
        // ----------------------------------------------------------------
        egui::Panel::bottom("status_bar")
            .min_size(24.0)
            .show_inside(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(&self.status)
                            .small()
                            .color(Color32::from_gray(160)),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(self.backend.as_ref().map(|b| b.name()).unwrap_or("No backend"))
                                .small()
                                .color(Color32::from_gray(120)),
                        );
                    });
                });
            });

        // ----------------------------------------------------------------
        // Right panels — added furthest-right first.
        // Viewer is only a side panel when the browser is also
        // visible; when the browser is off it fills the central panel.
        // ----------------------------------------------------------------
        if self.show_viewer && self.show_browser {
            let two_third_screen = ui.ctx().content_rect().width() * 2.0 / 3.0;
            let five_sixth_screen = ui.ctx().content_rect().width() * 5.0 / 6.0;
            egui::Panel::right("viewer_panel")
                .resizable(true)
                .default_size(two_third_screen)
                .min_size(400.0)
                .max_size(five_sixth_screen)
                .show_inside(ui, |ui| {
                    let actions = show_instance_tabs(
                        &mut self.instance_tabs,
                        &mut self.active_tab,
                        ui,
                    );
                    self.handle_tab_actions(actions, ui.ctx());
                    if self.instance_tabs.is_empty() {
                        self.show_viewer = false;
                    }
                });
        }

        if self.show_structure_view {
            let half_screen = ui.ctx().content_rect().width() / 2.0;
            egui::Panel::right("structure_view_panel")
                .resizable(true)
                .default_size(420.0)
                .min_size(280.0)
                .max_size(half_screen)
                .show_inside(ui, |ui| {
                    let mut search_ctx = QueryAttributesSearch {
                        active: self.search.active,
                        text: &mut self.search.text,
                        running: self.search.running,
                        pending: self.search.pending,
                        total: self.search.total,
                    };
                    let mut rt_bundle_actions = Vec::new();
                    let panel_action = structure_view::show_structure_view(
                        ui,
                        &self.structure_view_content,
                        &self.patients,
                        &self.selection,
                        &mut search_ctx,
                        self.rt_bundle_state.as_ref(),
                        &mut rt_bundle_actions,
                    );
                    match self.structure_view_content {
                        StructureViewContent::QueryAttributes => {
                            if panel_action {
                                if self.search.running {
                                    // Queue for after current search finishes
                                    self.search.queued = Some(self.search.text.clone());
                                } else if self.search.text.is_empty() {
                                    // "Clear" pressed
                                    self.search_marks.clear();
                                } else {
                                    self.start_search_queries(ui.ctx());
                                }
                            }
                        }
                        StructureViewContent::RtBundles => {
                            if panel_action {
                                // User clicked "← Back": return to query attributes view.
                                self.structure_view_content = StructureViewContent::QueryAttributes;
                                self.rt_bundle_state = None;
                            }
                        }
                    }
                    if !rt_bundle_actions.is_empty() {
                        self.handle_tree_actions(rt_bundle_actions, ui);
                    }
                });
        }
        } // end if !self.mpr_fullscreen (status bar + side panels)

        // ----------------------------------------------------------------
        // Central panel: tree view when browser is on; full-width instance
        // viewer when browser is off; otherwise an empty placeholder.
        // In fullscreen mode: render only the active MPR viewer.
        // ----------------------------------------------------------------
        egui::CentralPanel::default().show_inside(ui, |ui| {
            if self.mpr_fullscreen {
                if let Some(tab) = self.instance_tabs.get_mut(self.active_tab) {
                    if let TabContent::Mpr { viewer, .. } = &mut tab.content {
                        viewer.show(ui);
                    }
                }
            } else if self.show_browser {
                ui.horizontal(|ui| {
                    ui.heading("Patients / Studies");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button(" ⟳ ").on_hover_text("Refresh").clicked() {
                            self.refresh_from_backend();
                        }
                        if ui.small_button(" + ").on_hover_text("Unfold all").clicked() {
                            for v in &mut self.tree_state.patients_open {
                                *v = true;
                            }
                            for row in &mut self.tree_state.studies_open {
                                for v in row {
                                    *v = true;
                                }
                            }
                        }
                        if ui.small_button(" - ").on_hover_text("Collapse all").clicked() {
                            for v in &mut self.tree_state.patients_open {
                                *v = false;
                            }
                        }
                    });
                });
                ui.separator();

                if self.loading_patients {
                    if let Some((processed, total, parsed)) = self.patients_load_progress {
                        if total > 0 {
                            let progress = processed as f32 / total as f32;
                            ui.add(
                                egui::ProgressBar::new(progress)
                                    .text(format!(
                                        "Scanning files: {processed} / {total} (parsed: {parsed})"
                                    ))
                                    .animate(true),
                            );
                        } else {
                            show_loading_spinner(ui, "Querying patients…");
                        }
                    } else {
                        show_loading_spinner(ui, "Querying patients…");
                    }
                    ui.ctx().request_repaint();
                }
                let open_attribute_files: Vec<(String, String)> = self
                    .instance_tabs
                    .iter()
                    .filter_map(|tab| {
                        if let TabContent::Attribute {
                            sop_uid,
                            path,
                            loading,
                            ..
                        } = &tab.content
                        {
                            if *loading || path.as_os_str().is_empty() {
                                return None;
                            }
                            let file_name = path
                                .file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .into_owned();
                            let label = if file_name.is_empty() {
                                tab.label.clone()
                            } else {
                                format!("{}: {}", tab.label, file_name)
                            };
                            Some((sop_uid.clone(), label))
                        } else {
                            None
                        }
                    })
                    .collect();
                let actions = tree_view::show_tree(
                    ui,
                    &self.patients,
                    &mut self.tree_state,
                    &mut self.selection,
                    &open_attribute_files,
                    &self.search_marks,
                    &self.instance_refs,
                    self.reference_backend.is_some(),
                );
                self.handle_tree_actions(actions, ui);
            } else if self.show_viewer {
                // Browser is off — viewer fills the full central panel.
                let actions = show_instance_tabs(
                    &mut self.instance_tabs,
                    &mut self.active_tab,
                    ui,
                );
                self.handle_tab_actions(actions, ui.ctx());
                if self.instance_tabs.is_empty() {
                    self.show_viewer = false;
                }
            } else {
                ui.centered_and_justified(|ui| {
                    ui.label(
                        RichText::new("All panels hidden. Use the View menu to show panels.")
                            .italics()
                            .color(Color32::GRAY),
                    );
                });
            }
        });

        // Trans-Move dialog — show after panel actions so a tab-menu request can
        // open the dialog in the same frame.
        if self.trans_move_dialog.open {
            let ctx = ui.ctx().clone();
            if let Some(req) = self.trans_move_dialog.show(
                &ctx,
                ui,
                &mut self.address_bar.history,
                &mut self.send_destinations,
            ) {
                self.persist_address_history();
                self.start_trans_move(req, &ctx);
            }
        }
    }
}

impl DicomBrowserApp {
    pub(super) fn try_open_tls_prompt_for_current_error(&mut self, error: &str) -> bool {
        if self.tls_cert_prompt.is_some() {
            return true;
        }

        let resolved = crate::backend::resolve_address(&self.address_bar.current, &self.address_bar.history);
        let likely_cert_problem = crate::backend::tls::looks_like_certificate_error(error);
        let likely_tls_problem = crate::backend::tls::looks_like_tls_handshake_error(error);

        let should_probe = match &resolved.connection {
            crate::config::Connection::DicomWeb(cfg) => {
                let is_https = cfg.address.trim_start().to_ascii_lowercase().starts_with("https://");
                is_https || likely_cert_problem || likely_tls_problem
            }
            crate::config::Connection::Fhir(cfg) => {
                let is_https = cfg.address.trim_start().to_ascii_lowercase().starts_with("https://");
                is_https || likely_cert_problem || likely_tls_problem
            }
            crate::config::Connection::Dimse(cfg) => {
                let dimse_tls_enabled = cfg.use_tls || cfg.address.starts_with("dimses://");
                if dimse_tls_enabled {
                    true
                } else {
                    likely_cert_problem || likely_tls_problem
                }
            }
            crate::config::Connection::FileSystem(_) => false,
        };
        if !should_probe {
            return false;
        }

        let diagnostics = match resolved.connection {
            crate::config::Connection::DicomWeb(cfg) => {
                crate::backend::tls::diagnose_https_certificate(&cfg.address).ok()
            }
            crate::config::Connection::Fhir(cfg) => {
                crate::backend::tls::diagnose_https_certificate(&cfg.address).ok()
            }
            crate::config::Connection::Dimse(cfg) => {
                crate::backend::tls::diagnose_dimse_certificate(&cfg.address, cfg.tls_server_name.as_deref()).ok()
            }
            crate::config::Connection::FileSystem(_) => None,
        };

        if let Some(diag) = diagnostics {
            self.tls_cert_prompt = Some(TlsCertPromptState {
                diagnostics: diag,
                error: error.to_owned(),
            });
            self.status = "TLS certificate validation failed. Review certificate details before trusting.".to_owned();
            true
        } else {
            false
        }
    }

    fn show_tls_cert_prompt(&mut self, ctx: &egui::Context) {
        let Some(prompt) = self.tls_cert_prompt.clone() else {
            return;
        };

        let mut open = true;
        let action = crate::ui::tls_cert_dialog::show_tls_cert_dialog(
            ctx,
            &mut open,
            &prompt.diagnostics,
            &prompt.error,
            crate::ui::tls_cert_dialog::TlsCertDialogTexts {
                title: "Untrusted TLS Certificate",
                warning: "Certificate was collected using unverified diagnostics mode.",
                warning_color: egui::Color32::DARK_RED,
                trust_label: "Trust & reconnect",
                cancel_label: "Cancel",
                min_width: 640.0,
                id_prefix: "app",
            },
        );

        if matches!(action, crate::ui::tls_cert_dialog::TlsCertDialogAction::Trust) {
            let current_conn = self.address_bar.history
                .iter()
                .find(|c| c.address() == self.address_bar.current)
                .cloned()
                .unwrap_or_else(|| crate::backend::default_connection_for_address(&self.address_bar.current));

            let result = crate::backend::tls::apply_cert_trust(current_conn, &prompt.diagnostics);

            if let Some(entry) = self.address_bar.history.iter_mut().find(|c| c.address() == self.address_bar.current) {
                *entry = result.connection.clone();
            }
            if result.address_rewritten {
                if let crate::config::Connection::DicomWeb(cfg) = &result.connection {
                    if self.address_bar.current.starts_with("https://") {
                        self.address_bar.current = cfg.address.clone();
                        self.address_bar.editing = cfg.address.clone();
                    }
                }
            }

            self.persist_address_history();
            self.status = result.status_message("Reconnecting...");
            self.tls_cert_prompt = None;
            if result.can_proceed() {
                self.connect_to_address();
            }
        } else if matches!(action, crate::ui::tls_cert_dialog::TlsCertDialogAction::Cancel) {
            self.tls_cert_prompt = None;
            self.status = "Certificate trust was cancelled".to_owned();
        }
    }

    fn show_recent_items_window(&mut self, ctx: &egui::Context) {
        let mut open = self.show_recent_items_dialog;
        let mut selected_item: Option<RecentItem> = None;
        egui::Window::new("Open Recent")
            .open(&mut open)
            .default_size([720.0, 420.0])
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Search:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.recent_items_search)
                            .desired_width(f32::INFINITY)
                            .hint_text("File name, path, patient, ID, modality, UID"),
                    );
                });
                ui.add_space(8.0);

                let Some(store) = self.recent_items.as_ref() else {
                    let message = self
                        .recent_items_error
                        .as_deref()
                        .unwrap_or("Recent items are currently unavailable.");
                    ui.label(RichText::new(message).color(Color32::from_rgb(200, 80, 80)));
                    return;
                };

                let items = match store.query(&self.recent_items_search, 100) {
                    Ok(items) => items,
                    Err(error) => {
                        ui.label(RichText::new(error).color(Color32::from_rgb(200, 80, 80)));
                        return;
                    }
                };

                if items.is_empty() {
                    ui.centered_and_justified(|ui| {
                        ui.label(
                            RichText::new("No recent items found")
                                .italics()
                                .color(Color32::GRAY),
                        );
                    });
                    return;
                }

                egui::ScrollArea::vertical()
                    .id_salt("recent_items_scroll")
                    .show(ui, |ui| {
                        for item in &items {
                            let selected = self.recent_items_selected.as_deref() == Some(item.locator.as_str());
                            ui.group(|ui| {
                                ui.horizontal(|ui| {
                                    let response = ui
                                        .selectable_label(selected, &item.display_name)
                                        .on_hover_text(item.details());
                                    if response.clicked() {
                                        self.recent_items_selected = Some(item.locator.clone());
                                    }
                                    if response.double_clicked() && item.exists() {
                                        selected_item = Some(item.clone());
                                    }
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        ui.label(
                                            RichText::new(item.opened_at_label())
                                                .small()
                                                .color(Color32::from_gray(160)),
                                        );
                                    });
                                });
                                if !item.subtitle().is_empty() {
                                    ui.label(RichText::new(item.subtitle()).small().color(Color32::from_gray(180)));
                                }
                                ui.label(
                                    RichText::new(&item.locator)
                                        .small()
                                        .monospace()
                                        .color(Color32::from_gray(140)),
                                );
                                if !item.exists() {
                                    ui.label(
                                        RichText::new("Missing")
                                            .small()
                                            .color(Color32::from_rgb(220, 140, 80)),
                                    );
                                }
                            });
                            ui.add_space(4.0);
                        }
                    });

                if let Some(locator) = self.recent_items_selected.as_deref() {
                    if let Some(item) = items.iter().find(|item| item.locator == locator) {
                        ui.separator();
                        let can_open = item.exists();
                        if ui
                            .add_enabled(can_open, egui::Button::new("Open Selected"))
                            .clicked()
                        {
                            selected_item = Some(item.clone());
                        }
                    }
                }
            });
        self.show_recent_items_dialog = open;

        if let Some(item) = selected_item {
            self.open_recent_item(item);
            self.show_recent_items_dialog = false;
        }
    }

    fn open_recent_item(&mut self, item: RecentItem) {
        match item.kind {
            recent_items::RecentItemKind::LocalFile | recent_items::RecentItemKind::LocalFolder => {
                if let Some(path) = item.local_path() {
                    self.process_local_paths(vec![path]);
                }
            }
            recent_items::RecentItemKind::ServerAddress => {
                self.address_bar.current = item.locator.clone();
                self.address_bar.editing = item.locator.clone();
                self.connect_to_address();
            }
            recent_items::RecentItemKind::DicomwebUrl => {
                self.status = "Reopening DICOMWeb recent items is not implemented yet.".to_owned();
            }
        }
    }
}
