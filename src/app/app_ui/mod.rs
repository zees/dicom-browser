mod browser_body;
mod tab_actions;
mod viewer_area;
mod workspace_dialogs;

use egui::{Color32, RichText};
use rfd::FileDialog;

use super::DicomBrowserApp;
use super::types::{TabContent, TaskResult};
use crate::config::AppSettings;

impl eframe::App for DicomBrowserApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // ── Splash screen ─────────────────────────────────────────────────────
        if let Some(start) = self.splash_start {
            let elapsed = start.elapsed();
            const SPLASH_DURATION: f32 = 3.0;
            if elapsed.as_secs_f32() < SPLASH_DURATION {
                crate::ui::splash::show_splash(
                    ui,
                    elapsed.as_secs_f32() / SPLASH_DURATION,
                    self.logo_texture.as_ref(),
                );
                ui.ctx().request_repaint();
                return;
            } else {
                self.splash_start = None;
            }
        }

        self.handle_os_drop(ui.ctx());
        self.process_background_results(ui);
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
        self.pump_folder_watch(ui.ctx());
        self.pump_change_poll(ui.ctx());

        // Ctrl-Tab / Ctrl-Shift-Tab cycle the active viewer tab. Handled before
        // the fullscreen sync below so a switch is reflected the same frame.
        self.handle_viewer_tab_shortcuts(ui.ctx());

        // Ctrl+1..9 switch the active browser tab (backend) in the tree view.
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
                    });
                    self.show_actions_menu(ui, &mut menu_tree_actions);
                    ui.menu_button("Tools", |ui| {
                        self.reprobe_trace_if_stale();
                        if ui.button("Lookup Attribute...").clicked() {
                            self.attribute_lookup_dialog.open();
                            ui.close();
                        }
                        if ui.button("Generate Phantom...").clicked() {
                            self.open_phantom_tab();
                            ui.close();
                        }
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

        self.render_workspace_dialogs(ui);

        if self.settings_dialog.open && self.settings_dialog.show(ui.ctx()) {
            let mut s = AppSettings::load_or_default();
            s.log_level = self.settings_dialog.applied_log_level();
            s.image_interpolation = self.settings_dialog.applied_image_interpolation();
            s.dose_interpolation = self.settings_dialog.applied_dose_interpolation();
            s.orientation_marker = self.settings_dialog.applied_orientation_marker();
            s.figure_hand_colors = self.settings_dialog.applied_figure_hand_colors();
            s.show_value_tooltip = self.settings_dialog.applied_show_value_tooltip();
            s.fill_single_slice_gaps = self.settings_dialog.applied_fill_single_slice_gaps();
            s.contour_display = self.settings_dialog.applied_contour_display();
            s.show_contour_vertices = self.settings_dialog.applied_show_contour_vertices();
            (s.contour_capture, s.contour_capture_mm) =
                self.settings_dialog.applied_contour_capture();
            s.iso_smoothing = self.settings_dialog.applied_iso_smoothing();
            s.show_bone_surface = self.settings_dialog.applied_show_bone_surface();
            s.mr_bone_surface = self.settings_dialog.applied_mr_bone_surface();
            s.disable_splash = self.settings_dialog.applied_disable_splash();
            s.tab_bar_position = self.settings_dialog.applied_tab_bar_position();
            s.download_store_layout = self.settings_dialog.applied_download_store_layout();
            s.cfind_charset = self.settings_dialog.applied_cfind_charset();
            s.query_checkin_secs = self.settings_dialog.applied_query_checkin_secs();
            s.webhook_bind_port = self.settings_dialog.applied_webhook_bind_port();
            s.text_colors = self.settings_dialog.applied_text_colors();
            s.series_preview_thumb_px = self.settings_dialog.applied_series_preview_thumb_px();
            s.series_preview_parallel = self.settings_dialog.applied_series_preview_parallel();
            s.series_preview_cache_mb = self.settings_dialog.applied_series_preview_cache_mb();
            s.archive_tree_cache = self.settings_dialog.applied_archive_tree_cache();
            s.review_attribute_saves = self.settings_dialog.applied_review_attribute_saves();
            self.review_attribute_saves = s.review_attribute_saves;
            for tab in &mut self.instance_tabs {
                if let TabContent::Attribute { viewer, .. } = &mut tab.content {
                    viewer.set_review_before_save(s.review_attribute_saves);
                }
            }
            s.archive_tree_cache_mb = self.settings_dialog.applied_archive_tree_cache_mb();
            s.archive_tree_max_age_hours =
                self.settings_dialog.applied_archive_tree_max_age_hours();
            self.series_preview_thumb_px = s.series_preview_thumb_px;
            self.series_preview_parallel = s.series_preview_parallel;
            self.archive_tree_cache = s.archive_tree_cache;
            self.archive_tree_max_age_hours = s.archive_tree_max_age_hours;
            // Switching the master switch off must discard what is stored, not
            // merely stop adding to it (plan-46 §6.1).
            if self.settings_dialog.archive_tree_cache_turned_off() {
                std::thread::spawn(|| {
                    crate::archive_tree_cache::ArchiveTreeCache::open_default().clear();
                });
            }
            self.apply_instance_cache_settings(&mut s);
            self.tab_bar_position = s.tab_bar_position;
            self.download_store_layout = s.download_store_layout;
            self.query_checkin_secs = s.query_checkin_secs;
            // Apply the new webhook port live; it rebinds on the next create/refresh.
            self.fhir_state.bind_port = s.webhook_bind_port;
            crate::ui::text_colors::set(&s.text_colors);
            // Process-global, so every open badge picks it up on the next
            // frame — no per-viewer plumbing to keep in step.
            crate::ui::mpr_viewer::set_figure_hand_colors(s.figure_hand_colors);
            if s.disable_splash {
                self.splash_start = None;
            }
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
            if self.settings_dialog.dose_interpolation_changed() {
                for tab in &mut self.instance_tabs {
                    if let crate::app::types::TabContent::Mpr { viewer, .. } = &mut tab.content {
                        viewer.set_dose_interpolation(s.dose_interpolation);
                    }
                }
                log::info!("Dose interpolation set to {:?}", s.dose_interpolation);
            }
            if self.settings_dialog.orientation_marker_changed() {
                for tab in &mut self.instance_tabs {
                    match &mut tab.content {
                        crate::app::types::TabContent::Mpr { viewer, .. } => {
                            viewer.set_orientation_marker(s.orientation_marker);
                        }
                        // The standalone MLC viewer draws the same room badge.
                        crate::app::types::TabContent::MlcLeaves { viewer, .. } => {
                            viewer.set_orientation_marker(s.orientation_marker);
                        }
                        _ => {}
                    }
                }
                log::info!("Orientation marker set to {:?}", s.orientation_marker);
            }
            if self.settings_dialog.show_value_tooltip_changed() {
                for tab in &mut self.instance_tabs {
                    if let crate::app::types::TabContent::Mpr { viewer, .. } = &mut tab.content {
                        viewer.set_show_value_tooltip(s.show_value_tooltip);
                    }
                }
                log::info!("MPR value tooltip set to {}", s.show_value_tooltip);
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
            if self.settings_dialog.contour_capture_changed() {
                for tab in &mut self.instance_tabs {
                    if let crate::app::types::TabContent::Mpr { viewer, .. } = &mut tab.content {
                        viewer.set_contour_capture(s.contour_capture, s.contour_capture_mm);
                    }
                }
                log::info!(
                    "Contour capture set to {:?} ({} mm)",
                    s.contour_capture,
                    s.contour_capture_mm
                );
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
            if self.settings_dialog.mr_bone_surface_changed() {
                for tab in &mut self.instance_tabs {
                    if let crate::app::types::TabContent::Mpr { viewer, .. } = &mut tab.content {
                        viewer.set_mr_bone_surface(s.mr_bone_surface);
                    }
                }
                log::info!("3D MR bone estimate set to {}", s.mr_bone_surface);
            }
        }

        if self.show_recent_items_dialog {
            self.show_recent_items_window(ui.ctx());
        }

        self.attribute_lookup_dialog.show(ui.ctx());
        let active_fhir_addr = self.active_fhir_config().map(|c| c.address);
        if self.fhir_subscriptions_dialog.show(
            ui.ctx(),
            &mut self.fhir_state,
            &self.address_bar.history,
            active_fhir_addr.as_deref(),
        ) {
            self.open_fhir_notifications();
        }
        self.show_tls_cert_prompt(ui.ctx());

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
                                    self.browser_tabs[self.active_browser]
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

// ---------------------------------------------------------------------------
// Folder watching (plan-35)
// ---------------------------------------------------------------------------

impl super::DicomBrowserApp {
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
            let wanted: Vec<crate::app::folder_watch::WatchRequest> = self
                .browser_tabs
                .iter()
                .filter_map(|tab| {
                    let watch = tab.watch_backend.as_ref()?;
                    let query = tab.backend.as_ref()?;
                    // Only a filesystem connection carries a watch preference;
                    // anything else that became watchable defaults to Native.
                    let mode = match &tab.connection {
                        Some(crate::config::Connection::FileSystem(cfg)) => cfg.watch,
                        _ => crate::config::WatchMode::default(),
                    };
                    Some(crate::app::folder_watch::WatchRequest {
                        browser_id: tab.id,
                        mode,
                        watch: std::sync::Arc::clone(watch),
                        query: std::sync::Arc::clone(query),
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

    /// Keep the change-feed pollers in step with the open tabs, then forward
    /// whatever they reported (plan-41).
    ///
    /// Unlike the folder watcher this dispatches no worker: the poller thread
    /// has already done the I/O, and what arrives is a list of patient IDs that
    /// only has to reach the tab state.
    pub(super) fn pump_change_poll(&mut self, ctx: &egui::Context) {
        let signature = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            for tab in &self.browser_tabs {
                if tab.change_backend.is_none() {
                    continue;
                }
                tab.id.hash(&mut h);
                tab.address.hash(&mut h);
                // A tab can have its interval edited without its id changing.
                if let Some(crate::config::Connection::DicomWeb(cfg)) = &tab.connection {
                    cfg.change_poll_secs.hash(&mut h);
                }
            }
            h.finish()
        };
        if self.change_poll_signature != Some(signature) {
            self.change_poll_signature = Some(signature);
            let wanted: Vec<crate::app::change_poll::PollRequest> = self
                .browser_tabs
                .iter()
                .filter_map(|tab| {
                    let feed = tab.change_backend.as_ref()?;
                    // Only a DICOMweb connection carries a poll interval, and
                    // only a DICOMweb backend offers a feed at all.
                    let secs = match &tab.connection {
                        Some(crate::config::Connection::DicomWeb(cfg)) => cfg.change_poll_secs,
                        _ => return None,
                    };
                    Some(crate::app::change_poll::PollRequest {
                        browser_id: tab.id,
                        address: tab.address.clone(),
                        feed: std::sync::Arc::clone(feed),
                        interval: std::time::Duration::from_secs(secs),
                        // Only the cursor, never the tree: this is what
                        // `ProbeStateOnly` sells, and it is an integer
                        // (plan-46 §6.1).
                        archive_key: crate::app::navigation::archive_cache_policy(
                            tab.connection.as_ref(),
                            self.archive_tree_cache,
                        )
                        .probe_state
                        .then(|| {
                            tab.connection
                                .as_ref()
                                .map(crate::sqlite_cache::archive_key)
                        })
                        .flatten(),
                    })
                })
                .collect();
            self.change_poll.sync_pollers(&wanted, ctx);
        }

        for report in self.change_poll.pump() {
            let _ = self.task_tx.send(TaskResult::ChangesPolled {
                browser_ids: report.browser_ids,
                scopes: report.scopes,
                truncated: report.truncated,
            });
        }
    }
}

/// Reconcile the index for the changed paths, then fetch what the tree update
/// needs. Runs on a worker thread; every call here reads the index, none walks
/// the filesystem.
fn gather_folder_update(
    change: &crate::app::folder_watch::FolderChange,
    loaded_studies: &[(String, String)],
) -> crate::app::types::FolderUpdate {
    use crate::app::types::FolderUpdate;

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
