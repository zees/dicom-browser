//! The parts of one frame, in the order `eframe::App::ui` runs them
//! (plan-77 phase 2). egui lays panels out in call order, so the order of the
//! calls there is the layout: top bar, then the bottom status bar and the right
//! viewer panel, then the central panel that takes what is left.

use egui::{Color32, RichText};
use rfd::FileDialog;

use super::super::DicomBrowserApp;
use super::super::types::TabContent;
use crate::config::AppSettings;

/// The audit trail in the status bar (plan-70 decision 4): quiet while all is
/// well, orange while messages wait for an unreachable repository, red once
/// any were dropped. Nothing at all while ATNA mode is off and the queue is
/// empty.
fn audit_badge(ui: &mut egui::Ui) {
    let Some(st) = crate::audit::status() else {
        return;
    };
    if !st.enabled && st.backlog == 0 && st.dropped == 0 {
        return;
    }
    let (text, color) = if st.dropped > 0 {
        (
            format!("Audit: {} dropped", st.dropped),
            Color32::from_rgb(230, 90, 80),
        )
    } else if st.needs_attention() {
        (
            format!("Audit: {} queued", st.backlog),
            Color32::from_rgb(230, 160, 60),
        )
    } else {
        ("Audit".to_owned(), Color32::from_gray(120))
    };
    let detail = match &st.link {
        crate::audit::LinkState::Failing(e) => format!("Repository unreachable: {e}"),
        crate::audit::LinkState::NotConfigured => "No repository configured".to_owned(),
        crate::audit::LinkState::Connected => "Connected to the repository".to_owned(),
        crate::audit::LinkState::Idle => "Nothing to send".to_owned(),
    };
    ui.add_space(12.0);
    ui.label(RichText::new(text).small().color(color))
        .on_hover_text(format!(
            "ATNA audit trail — {detail}; {} message(s) queued. Settings → ATNA / Audit.",
            st.backlog
        ));
}

impl DicomBrowserApp {
    /// Per-frame work that draws nothing: results from workers, FHIR and
    /// folder-watch pumps, keyboard shortcuts, the fullscreen sync.
    pub(super) fn frame_housekeeping(&mut self, ui: &mut egui::Ui) {
        self.handle_os_drop(ui.ctx());
        self.process_background_results(ui);
        // Before the panes, so its Enter / Esc are not taken by the tree.
        self.show_drop_import(ui.ctx());
        self.sync_phantom_export_grid();
        self.guard_unsaved_edits_on_close(ui.ctx());

        // One-time background sweep of all configured FHIR servers: discover our
        // subscriptions and reactivate any the server dropped, so the webhook is
        // ready independently of which backend we're browsing.
        if !self.fhir_startup_done {
            self.fhir_startup_done = true;
            let fhir_conns: Vec<crate::config::FhirConfig> = self
                .address_bar
                .history
                .iter()
                .filter_map(|c| match c {
                    crate::config::Connection::Fhir(cfg) => Some(cfg.clone()),
                    _ => None,
                })
                .collect();
            self.fhir_state.begin_startup_discovery(fhir_conns);
        }

        // Drain FHIR webhook/patient channels every frame so notifications are
        // never dropped while the dialog/tab is closed. A returned label means a
        // new notification arrived — surface it in the status bar.
        if let Some(msg) = self.fhir_state.pump(ui.ctx()) {
            self.status = msg;
        }

        // Same contract for watched folder connections: keep the watcher set in
        // step with the open tabs, then hand any coalesced change batches to a
        // worker (plan-35).
        self.pump_folder_watch();
        self.pump_change_poll(ui.ctx());

        // Ctrl-Tab / Ctrl-Shift-Tab cycle the active viewer tab. Handled before
        // the fullscreen sync below so a switch is reflected the same frame.
        self.handle_viewer_tab_shortcuts(ui.ctx());

        // Repair the split Tree View against whatever moved `active_browser`
        // since last frame (plan-81 §3.1) — before anything reads it.
        self.normalize_tree_split();

        // Ctrl+1..9 switch the active browser tab (backend) in the tree view;
        // Ctrl+Shift+D / F6 open the split / switch its pane.
        self.handle_browser_tab_shortcuts(ui.ctx());

        // ── Sync MPR fullscreen state from the active viewer ──────────────────
        // Read what the viewer decided last frame, then update the OS viewport.
        let viewer_wants_fullscreen = self
            .instance_tabs
            .get(self.active_tab)
            .and_then(|tab| match &tab.content {
                TabContent::Mpr { viewer, .. } => Some(viewer.app_fullscreen),
                _ => None,
            })
            .unwrap_or(false);
        if viewer_wants_fullscreen != self.mpr_fullscreen {
            self.mpr_fullscreen = viewer_wants_fullscreen;
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.mpr_fullscreen));
        }
    }

    /// The top panel: menu bar and, with the browser shown, the address bar.
    pub(super) fn menu_bar(&mut self, ui: &mut egui::Ui) {
        // ----------------------------------------------------------------
        // Top bar: View menu + optional address bar (shown when browser is on)
        // ----------------------------------------------------------------
        // Tree actions raised from the menu bar's "Actions" entry. Collected
        // inside the panel closure (which holds `&mut self`) and dispatched once
        // it returns, per the deferred-changes rule.
        let mut menu_tree_actions: Vec<crate::ui::tree_view::TreeAction> = Vec::new();
        if !self.mpr_fullscreen {
            egui::Panel::top("top_panel").show(ui, |ui| {
                egui::MenuBar::new().ui(ui, |ui| {
                    ui.menu_button("File", |ui| {
                        if ui.button("Open File...").clicked() {
                            if let Some(path) = FileDialog::new().pick_file() {
                                self.process_local_paths(vec![path]);
                            }
                            ui.close();
                        }
                        if ui.button("Open Folder...").clicked() {
                            if let Some(path) = FileDialog::new().pick_folder() {
                                self.process_local_paths(vec![path]);
                            }
                            ui.close();
                        }
                        if ui
                            .button("Open MetaImage Folder...")
                            .on_hover_text("List the .mha / .mhd files of a folder")
                            .clicked()
                        {
                            if let Some(path) = FileDialog::new().pick_folder() {
                                self.open_metaimage_folder(path);
                            }
                            ui.close();
                        }
                        ui.separator();
                        // Plan-85 phase 3: the drop dialog's import without a
                        // drag, into the focused (or other) pane's tab.
                        let can_import = self.can_import_into_pane();
                        let import_hover = "Copy files into the archive or folder this \
                                            tab browses (asks first, like a drop)";
                        let no_import = "Focus a tab connected to an archive or folder \
                                         that can receive DICOM";
                        if ui
                            .add_enabled(
                                can_import,
                                egui::Button::new("Import Files into This Tab..."),
                            )
                            .on_hover_text(import_hover)
                            .on_disabled_hover_text(no_import)
                            .clicked()
                        {
                            if let Some(paths) = FileDialog::new().pick_files() {
                                self.import_picked_paths(paths);
                            }
                            ui.close();
                        }
                        if ui
                            .add_enabled(
                                can_import,
                                egui::Button::new("Import Folder into This Tab..."),
                            )
                            .on_hover_text(import_hover)
                            .on_disabled_hover_text(no_import)
                            .clicked()
                        {
                            if let Some(path) = FileDialog::new().pick_folder() {
                                self.import_picked_paths(vec![path]);
                            }
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("Open Recent...").clicked() {
                            self.show_recent_items_dialog = true;
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("Settings...").clicked() {
                            self.settings_dialog
                                .open_with_settings(&AppSettings::load_or_default());
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("Exit").clicked() {
                            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                            ui.close();
                        }
                    });
                    self.show_workspaces_menu(ui);
                    ui.menu_button("View", |ui| {
                        ui.checkbox(&mut self.show_browser, "Browser");
                        ui.checkbox(&mut self.show_structure_view, "Structure View");
                        ui.checkbox(&mut self.show_viewer, "Viewer");
                        ui.separator();
                        self.show_split_view_menu(ui);
                    });
                    self.show_actions_menu(ui, &mut menu_tree_actions);
                    ui.menu_button("Tools", |ui| {
                        self.reprobe_trace_if_stale();
                        if ui.button("Lookup Attribute...").clicked() {
                            self.attribute_lookup_dialog.open();
                            ui.close();
                        }
                        if ui
                            .button("New Query...")
                            .on_hover_text("Build a C-FIND by hand and see every response raw")
                            .clicked()
                        {
                            self.open_query_tab(None);
                            ui.close();
                        }
                        ui.menu_button("Phantom Definition", |ui| {
                            if ui.button("Generate Phantom...").clicked() {
                                self.open_phantom_tab();
                                ui.close();
                            }
                            ui.separator();
                            if ui
                                .button("Load Recipe...")
                                .on_hover_text(
                                    "Open a saved phantom with its export settings \
                                     in the phantom form",
                                )
                                .clicked()
                            {
                                self.load_phantom_recipe();
                                ui.close();
                            }
                            let has_form = self.phantom_form().is_some();
                            if ui
                                .add_enabled(has_form, egui::Button::new("Save Recipe..."))
                                .on_hover_text(
                                    "Save the phantom form's phantom, CT rendering and \
                                     export settings as JSON",
                                )
                                .on_disabled_hover_text("Open Generate Phantom first")
                                .clicked()
                            {
                                self.save_phantom_recipe();
                                ui.close();
                            }
                        });
                        ui.menu_button("DICOM Trace", |ui| {
                            if ui
                                .button("Open Capture File...")
                                .on_hover_text(
                                    "Decode the DICOM traffic in a pcap/pcapng capture \
                                     (tcpdump, Wireshark)",
                                )
                                .clicked()
                            {
                                if let Some(path) = FileDialog::new()
                                    .add_filter("Packet capture", &["pcapng", "pcap", "cap"])
                                    .add_filter("All files", &["*"])
                                    .pick_file()
                                {
                                    self.open_trace_file(path);
                                }
                                ui.close();
                            }
                            self.live_capture_menu_item(ui);
                        });
                    });
                    ui.menu_button("FHIR", |ui| {
                        if ui.button("FHIR Subscriptions...").clicked() {
                            self.fhir_subscriptions_dialog.open();
                            ui.close();
                        }
                        if ui.button("FHIR Notifications").clicked() {
                            self.open_fhir_notifications();
                            ui.close();
                        }
                    });
                    ui.menu_button("Help", |ui| {
                        if ui.button("Check for updates…").clicked() {
                            self.start_update_check();
                            ui.close();
                        }
                        if ui.button("About").clicked() {
                            self.show_about_dialog = true;
                            ui.close();
                        }
                    });
                });
                if self.show_browser {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.heading("🖥");
                        ui.add_space(4.0);
                        if self.address_bar.show(ui, &mut self.send_destinations) {
                            self.connect_to_address();
                        }
                        if std::mem::take(&mut self.address_bar.query_requested) {
                            self.open_query_tab(None);
                        }
                        if self.address_bar.settings_changed {
                            self.persist_address_history();
                            let dropped = self.address_bar.take_dropped_connections();
                            self.forget_cached_archives(dropped);
                            let retuned = self.address_bar.take_cache_mode_changes();
                            self.apply_archive_cache_modes(retuned);
                            let image_cache = self.address_bar.take_instance_cache_changes();
                            self.apply_instance_cache_modes(image_cache);
                        }
                    });
                    ui.add_space(4.0);
                }
            });
            if !menu_tree_actions.is_empty() {
                self.handle_tree_actions(menu_tree_actions, ui);
            }
        } // end if !self.mpr_fullscreen (top panel)
    }

    /// Floating windows: About, workspaces, settings, recent items, attribute
    /// lookup, FHIR subscriptions, TLS certificate prompt.
    pub(super) fn dialogs(&mut self, ui: &mut egui::Ui) {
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

        self.show_update_check_window(ui.ctx());

        self.render_workspace_dialogs(ui);

        if self.settings_dialog.open && self.settings_dialog.show(ui.ctx()) {
            self.apply_settings_dialog();
        }

        if self.show_recent_items_dialog {
            self.show_recent_items_window(ui.ctx());
        }

        self.attribute_lookup_dialog.show(ui.ctx());
        let active_fhir_addr = self.active_fhir_config().map(|c| c.address);
        let fhir_response = self.fhir_subscriptions_dialog.show(
            ui.ctx(),
            &self.fhir_state.subscriptions_view(),
            &self.address_bar.history,
            active_fhir_addr.as_deref(),
        );
        if !fhir_response.ops.is_empty() {
            for op in fhir_response.ops {
                self.fhir_state.run_op(op);
            }
            // The dialog rendered before the ops ran; show their result now.
            ui.ctx().request_repaint();
        }
        if fhir_response.open_notifications {
            self.open_fhir_notifications();
        }
        self.show_tls_cert_prompt(ui.ctx());
    }

    /// The bottom status bar and the right-hand viewer panel (both hidden in
    /// MPR fullscreen).
    pub(super) fn side_panels(&mut self, ui: &mut egui::Ui) {
        if !self.mpr_fullscreen {
            // ----------------------------------------------------------------
            // Status bar (bottom)
            // ----------------------------------------------------------------
            let unread = self.fhir_state.unread();
            let mut open_notifs = false;
            egui::Panel::bottom("status_bar")
                .min_size(24.0)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(&self.status)
                                .small()
                                .color(Color32::from_gray(160)),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                RichText::new(
                                    self.browser()
                                        .backend
                                        .as_ref()
                                        .map(|b| b.name())
                                        .unwrap_or("No backend"),
                                )
                                .small()
                                .color(Color32::from_gray(120)),
                            );
                            // Unread FHIR notifications badge — click to open the
                            // Notifications view (independent of any backend).
                            if unread > 0 {
                                ui.add_space(12.0);
                                if ui
                                    .button(RichText::new(format!("🔔 {unread} FHIR")).small())
                                    .on_hover_text("New FHIR notifications — click to view")
                                    .clicked()
                                {
                                    open_notifs = true;
                                }
                            }
                            audit_badge(ui);
                        });
                    });
                });
            if open_notifs {
                self.open_fhir_notifications();
            }

            // ----------------------------------------------------------------
            // The two main views — Tree View and Viewer — share the window
            // width across a single splitter. The Viewer is that right panel;
            // the Tree View fills the central panel to its left. The Structure
            // View is NOT a top-level panel: it is a pane *inside* the Tree
            // View (see `show_tree_view_area`).
            //
            // The Tree View may take at most two-thirds of the window, the
            // Viewer at most four-fifths — on wide screens the tree is mostly
            // empty space, so the Viewer may push well into it. The Viewer is
            // thus bounded to `[w/3, 4·w/5]`; `VIEWER_MIN` / `TREE_MIN` are
            // small absolute floors so neither can be dragged unusably thin on
            // a narrow window. These bounds depend only on the window width —
            // never on a measured panel size — so there is no cross-panel
            // feedback loop.
            // ----------------------------------------------------------------
            const VIEWER_MIN: f32 = 400.0;
            const TREE_MIN: f32 = 250.0;

            if self.show_viewer && self.show_browser {
                let w = ui.available_width();
                let viewer_min = (w / 3.0).max(VIEWER_MIN);
                // `.max(viewer_min)` guards the degenerate case of a window too
                // narrow to honour both floors, keeping the range non-inverted.
                let viewer_max = (w * 4.0 / 5.0).min(w - TREE_MIN).max(viewer_min);
                let viewer_default = (w * 2.0 / 3.0).clamp(viewer_min, viewer_max);
                egui::Panel::right("viewer_panel")
                    .resizable(true)
                    .default_size(viewer_default)
                    .min_size(viewer_min)
                    .max_size(viewer_max)
                    .show(ui, |ui| {
                        self.show_viewer_area(ui);
                    });
            }
        } // end if !self.mpr_fullscreen (status bar + side panels)
    }

    /// The central panel, which takes the space the side panels left.
    pub(super) fn central_area(&mut self, ui: &mut egui::Ui) {
        // ----------------------------------------------------------------
        // Central panel: tree view when browser is on; full-width instance
        // viewer when browser is off; otherwise an empty placeholder.
        // In fullscreen mode: render only the active MPR viewer.
        // ----------------------------------------------------------------
        // Match the side panels' top inner margin (2) so the Browser title tab
        // lines up horizontally with the Structure View / Viewer tabs.
        let central_frame = egui::Frame::central_panel(ui.style()).inner_margin(egui::Margin {
            left: 8,
            right: 8,
            top: 2,
            bottom: 8,
        });
        egui::CentralPanel::default()
            .frame(central_frame)
            .show(ui, |ui| {
                if self.mpr_fullscreen {
                    if let Some(tab) = self.instance_tabs.get_mut(self.active_tab)
                        && let TabContent::Mpr { viewer, .. } = &mut tab.content
                    {
                        viewer.show(ui);
                    }
                } else if self.show_browser {
                    self.show_tree_view_area(ui);
                } else if self.show_viewer {
                    // Browser is off — viewer fills the full central panel.
                    self.show_viewer_area(ui);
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
    }

    /// The Trans-Move dialog.
    pub(super) fn trans_move_window(&mut self, ui: &mut egui::Ui) {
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
