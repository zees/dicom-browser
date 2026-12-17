//! Applying the settings dialog's result: save `settings.toml` and push the
//! live settings into the app and every open tab.

use super::super::DicomBrowserApp;
use super::super::types::TabContent;
use crate::app::spawn::spawn_detached;
use crate::config::AppSettings;

impl DicomBrowserApp {
    /// The settings dialog was confirmed this frame.
    pub(super) fn apply_settings_dialog(&mut self) {
        let mut s = AppSettings::load_or_default();
        s.log_level = self.settings_dialog.applied_log_level();
        s.image_interpolation = self.settings_dialog.applied_image_interpolation();
        s.dose_interpolation = self.settings_dialog.applied_dose_interpolation();
        s.orientation_marker = self.settings_dialog.applied_orientation_marker();
        s.figure_hand_colors = self.settings_dialog.applied_figure_hand_colors();
        s.show_value_tooltip = self.settings_dialog.applied_show_value_tooltip();
        s.fill_single_slice_gaps = self.settings_dialog.applied_fill_single_slice_gaps();
        s.grid_wheel_step = self.settings_dialog.applied_grid_wheel_step();
        s.default_series_view = self.settings_dialog.applied_default_series_view();
        s.contour_display = self.settings_dialog.applied_contour_display();
        s.show_contour_vertices = self.settings_dialog.applied_show_contour_vertices();
        (s.contour_capture, s.contour_capture_mm) = self.settings_dialog.applied_contour_capture();
        s.iso_smoothing = self.settings_dialog.applied_iso_smoothing();
        s.show_bone_surface = self.settings_dialog.applied_show_bone_surface();
        s.mr_bone_surface = self.settings_dialog.applied_mr_bone_surface();
        s.disable_splash = self.settings_dialog.applied_disable_splash();
        s.tab_bar_position = self.settings_dialog.applied_tab_bar_position();
        s.download_store_layout = self.settings_dialog.applied_download_store_layout();
        s.confirm_folder_drops = self.settings_dialog.applied_confirm_folder_drops();
        s.cfind_charset = self.settings_dialog.applied_cfind_charset();
        s.query_checkin_secs = self.settings_dialog.applied_query_checkin_secs();
        s.webhook_bind_port = self.settings_dialog.applied_webhook_bind_port();
        s.text_colors = self.settings_dialog.applied_text_colors();
        s.series_preview_thumb_px = self.settings_dialog.applied_series_preview_thumb_px();
        s.series_preview_parallel = self.settings_dialog.applied_series_preview_parallel();
        s.series_preview_cache_mb = self.settings_dialog.applied_series_preview_cache_mb();
        s.series_overview_view = self.settings_dialog.applied_series_overview_view();
        self.series_overview_view = s.series_overview_view;
        s.timeline_density = self.settings_dialog.applied_timeline_density();
        self.timeline_density = s.timeline_density;
        s.archive_tree_cache = self.settings_dialog.applied_archive_tree_cache();
        s.review_attribute_saves = self.settings_dialog.applied_review_attribute_saves();
        self.review_attribute_saves = s.review_attribute_saves;
        for tab in &mut self.instance_tabs {
            if let TabContent::Attribute { viewer, .. } = &mut tab.content {
                viewer.set_review_before_save(s.review_attribute_saves);
            }
        }
        s.archive_tree_cache_mb = self.settings_dialog.applied_archive_tree_cache_mb();
        s.archive_tree_max_age_hours = self.settings_dialog.applied_archive_tree_max_age_hours();
        self.series_preview_thumb_px = s.series_preview_thumb_px;
        self.series_preview_parallel = s.series_preview_parallel;
        self.archive_tree_cache = s.archive_tree_cache;
        self.archive_tree_max_age_hours = s.archive_tree_max_age_hours;
        // Switching the master switch off must discard what is stored, not
        // merely stop adding to it (plan-46 §6.1).
        if self.settings_dialog.archive_tree_cache_turned_off() {
            spawn_detached("tree-cache-clear", || {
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
        s.atna = self.settings_dialog.applied_atna();
        // Read at startup only, like the log level (plan-86 decision 4).
        s.telemetry = self.settings_dialog.applied_telemetry();
        let image_interp_changed = self.settings_dialog.image_interpolation_changed();
        if let Err(e) = s.save() {
            self.status = format!("Failed to save settings: {e}");
        } else {
            // Live once saved, so the running trail matches settings.toml.
            crate::audit::reconfigure(&s.atna);
            // Switching ATNA mode on closes the webhook at once (plan-70 §3);
            // tabs already connected keep their backend until reconnected.
            if s.atna.enabled {
                self.fhir_state.close_listener_for_atna();
            }
            self.status = format!(
                "Log level set to {}. Takes effect on next startup.",
                s.log_level.label()
            );
            log::info!("Log level changed to {:?} (next startup)", s.log_level);
        }
        self.push_settings_to_tabs(&s, image_interp_changed);
    }

    /// Hand the display settings that changed to every open viewer, so they
    /// take effect without reopening the tab.
    fn push_settings_to_tabs(&mut self, s: &AppSettings, image_interp_changed: bool) {
        // Cheap and idempotent, so pushed unconditionally rather than tracked.
        for tab in &mut self.instance_tabs {
            if let TabContent::Mpr { viewer, .. } = &mut tab.content {
                viewer.set_grid_wheel_step(s.grid_wheel_step);
            }
        }
        if image_interp_changed {
            for tab in &mut self.instance_tabs {
                match &mut tab.content {
                    crate::app::types::TabContent::Mpr { viewer, .. } => {
                        viewer.set_image_interpolation(s.image_interpolation);
                    }
                    crate::app::types::TabContent::RtImages { viewer, .. } => {
                        viewer.set_image_interpolation(s.image_interpolation);
                    }
                    _ => {}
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
}
