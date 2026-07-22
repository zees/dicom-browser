mod browser_body;
mod tab_actions;

use egui::{Color32, RichText};
use rfd::FileDialog;

use crate::config::AppSettings;
use crate::ui::structure_view::{self, QueryAttributesSearch, StructureViewContent};

use super::DicomBrowserApp;
use super::tabs::{BrowserTabAction, area_title_tab, show_browser_tab_strip, show_instance_tabs};
use super::types::TabContent;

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

        if self.settings_dialog.open && self.settings_dialog.show(ui.ctx()) {
            let mut s = AppSettings::load_or_default();
            s.log_level = self.settings_dialog.applied_log_level();
            s.image_interpolation = self.settings_dialog.applied_image_interpolation();
            s.contour_display = self.settings_dialog.applied_contour_display();
            s.show_contour_vertices = self.settings_dialog.applied_show_contour_vertices();
            s.iso_smoothing = self.settings_dialog.applied_iso_smoothing();
            s.show_bone_surface = self.settings_dialog.applied_show_bone_surface();
            s.disable_splash = self.settings_dialog.applied_disable_splash();
            s.tab_bar_position = self.settings_dialog.applied_tab_bar_position();
            s.cfind_charset = self.settings_dialog.applied_cfind_charset();
            s.query_timeout_secs = self.settings_dialog.applied_query_timeout_secs();
            s.webhook_bind_port = self.settings_dialog.applied_webhook_bind_port();
            s.text_colors = self.settings_dialog.applied_text_colors();
            self.tab_bar_position = s.tab_bar_position;
            self.query_timeout_secs = s.query_timeout_secs;
            // Apply the new webhook port live; it rebinds on the next create/refresh.
            self.fhir_state.bind_port = s.webhook_bind_port;
            crate::ui::text_colors::set(&s.text_colors);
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
            // Right panels — added furthest-right first.
            // Viewer is only a side panel when the browser is also
            // visible; when the browser is off it fills the central panel.
            // ----------------------------------------------------------------
            // Every visible area keeps at least its minimum width so that no panel
            // can be dragged (or a window resize can't squeeze it) wide enough to
            // completely cover another. `available_width()` shrinks as each right
            // panel is added, so each cap reserves room for what is still to its left.
            const MIN_CENTRAL_WIDTH: f32 = 260.0;
            const VIEWER_MIN_WIDTH: f32 = 400.0;
            const STRUCTURE_MIN_WIDTH: f32 = 280.0;

            if self.show_viewer && self.show_browser {
                let two_third_screen = ui.ctx().content_rect().width() * 2.0 / 3.0;
                // Reserve room for the browser (central) and, when shown, the
                // structure view, so the viewer can't cover either of them.
                let reserved = MIN_CENTRAL_WIDTH
                    + if self.show_structure_view {
                        STRUCTURE_MIN_WIDTH
                    } else {
                        0.0
                    };
                let viewer_max = (ui.available_width() - reserved).max(VIEWER_MIN_WIDTH);
                egui::Panel::right("viewer_panel")
                    .resizable(true)
                    .default_size(two_third_screen)
                    .min_size(VIEWER_MIN_WIDTH)
                    .max_size(viewer_max)
                    .show(ui, |ui| {
                        if area_title_tab(ui, "Viewer") {
                            self.show_viewer = false;
                        }
                        let actions = show_instance_tabs(
                            &mut self.instance_tabs,
                            &mut self.active_tab,
                            self.tab_bar_position,
                            &mut self.fhir_state,
                            ui,
                        );
                        self.handle_tab_actions(actions, ui.ctx());
                    });
            }

            if self.show_structure_view {
                // `available_width()` here already excludes the viewer side panel;
                // reserve room so whatever fills the central panel (browser or
                // viewer) can't be completely covered by the structure view.
                let structure_max =
                    (ui.available_width() - MIN_CENTRAL_WIDTH).max(STRUCTURE_MIN_WIDTH);
                egui::Panel::right("structure_view_panel")
                    .resizable(true)
                    .default_size(420.0)
                    .min_size(STRUCTURE_MIN_WIDTH)
                    .max_size(structure_max)
                    .show(ui, |ui| {
                        if area_title_tab(ui, "Structure View") {
                            self.show_structure_view = false;
                        }
                        let tab = &mut self.browser_tabs[self.active_browser];
                        let mut search_ctx = QueryAttributesSearch {
                            active: tab.search.active,
                            text: &mut tab.search.text,
                            running: tab.search.running,
                            pending: tab.search.pending,
                            total: tab.search.total,
                        };
                        let mut rt_bundle_actions = Vec::new();
                        let panel_action = structure_view::show_structure_view(
                            ui,
                            &self.structure_view_content,
                            &tab.patients,
                            &tab.selection,
                            &mut search_ctx,
                            self.rt_bundle_state.as_ref(),
                            &mut rt_bundle_actions,
                        );
                        match self.structure_view_content {
                            StructureViewContent::QueryAttributes => {
                                if panel_action {
                                    if self.browser_tabs[self.active_browser].search.running {
                                        // Queue for after current search finishes
                                        self.browser_tabs[self.active_browser].search.queued = Some(
                                            self.browser_tabs[self.active_browser]
                                                .search
                                                .text
                                                .clone(),
                                        );
                                    } else if self.browser_tabs[self.active_browser]
                                        .search
                                        .text
                                        .is_empty()
                                    {
                                        // "Clear" pressed
                                        self.browser_tabs[self.active_browser].search_marks.clear();
                                    } else {
                                        self.start_search_queries(self.active_browser, ui.ctx());
                                    }
                                }
                            }
                            StructureViewContent::RtBundles => {
                                if panel_action {
                                    // User clicked "← Back": return to query attributes view.
                                    self.structure_view_content =
                                        StructureViewContent::QueryAttributes;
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
                    let tab_actions =
                        show_browser_tab_strip(ui, &self.browser_tabs, self.active_browser);
                    for action in tab_actions {
                        match action {
                            BrowserTabAction::Select(i) => self.activate_browser_tab(i),
                            BrowserTabAction::Close(i) => self.close_browser_tab(i),
                            BrowserTabAction::NewTab => self.new_browser_tab(),
                        }
                    }
                    if self.browser_tabs[self.active_browser].connection.is_none() {
                        self.show_browser_tab_picker(ui);
                    } else {
                        self.show_browser_body(ui);
                    }
                } else if self.show_viewer {
                    // Browser is off — viewer fills the full central panel.
                    if area_title_tab(ui, "Viewer") {
                        self.show_viewer = false;
                    }
                    let actions = show_instance_tabs(
                        &mut self.instance_tabs,
                        &mut self.active_tab,
                        self.tab_bar_position,
                        &mut self.fhir_state,
                        ui,
                    );
                    self.handle_tab_actions(actions, ui.ctx());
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
