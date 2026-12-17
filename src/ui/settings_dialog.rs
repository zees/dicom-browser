use std::collections::HashSet;
use std::str::FromStr;

use egui::{Color32, ComboBox, Grid, TextEdit};
use egui_extras::{Column, TableBuilder};

use crate::config::{
    AppSettings, CFindCharacterSet, ContourCapture, ContourDisplay, DefaultSeriesView,
    DoseInterpolation, FigureHandColors, GridWheelStep, ImageInterpolation, IsoSurfaceSmoothing,
    LogLevel, OrientationMarker, StoreLayout, TabBarPosition, TextColors, VrColorRule,
};
use crate::model::OverviewViewMode;
use crate::model::timeline::Density;
use crate::ui::tab_strip::dialog_pages;

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    General,
    Downloads,
    Query,
    Image,
    Preview,
    SeriesOverview,
    Contour,
    Dose,
    ThreeD,
    TextColors,
    Atna,
    Telemetry,
}

mod atna;
mod telemetry;

/// A pending structural edit to the VR-rules table, applied after the table
/// closure returns so row indices stay valid while it's building.
enum VrRowEdit {
    Remove(usize),
    MoveUp(usize),
    MoveDown(usize),
}

/// Split a comma-separated Type(s) cell into normalized (trimmed, upper-case)
/// VR tokens, dropping empty ones.
fn parse_vr_tokens(text: &str) -> Vec<String> {
    text.split(',')
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Draws a "[x] Use theme default" checkbox plus a colour button (disabled
/// while checked, pre-filled with the current theme colour so unchecking is
/// not a jump). Returns `true` if the value changed.
fn show_default_color_row(
    ui: &mut egui::Ui,
    id_salt: &str,
    value: &mut Option<[u8; 3]>,
    theme_rgb: [u8; 3],
) -> bool {
    let mut changed = false;
    let mut use_theme = value.is_none();
    let mut color = value.unwrap_or(theme_rgb);
    ui.push_id(id_salt, |ui| {
        ui.horizontal(|ui| {
            if ui.checkbox(&mut use_theme, "Use theme default").changed() {
                changed = true;
            }
            ui.add_enabled_ui(!use_theme, |ui| {
                if ui.color_edit_button_srgb(&mut color).changed() {
                    changed = true;
                }
            });
        });
    });
    *value = if use_theme { None } else { Some(color) };
    changed
}

/// Returns the tokens in `vrs` that are either not a real DICOM VR, or are a
/// real VR already claimed by an earlier row (first match wins, so a later
/// row's claim on that VR never takes effect). Newly-claimed valid VRs are
/// added to `claimed` for subsequent rows to check against.
fn bad_vr_tokens(vrs: &[String], claimed: &mut HashSet<String>) -> Vec<String> {
    let mut bad = Vec::new();
    for tok in vrs {
        let is_valid = dicom_core::VR::from_str(tok).is_ok();
        let is_dup = is_valid && claimed.contains(tok);
        if !is_valid || is_dup {
            bad.push(tok.clone());
        }
        if is_valid {
            claimed.insert(tok.clone());
        }
    }
    bad
}

pub struct SettingsDialog {
    pub open: bool,
    active_tab: Tab,
    log_level: LogLevel,
    image_interpolation: ImageInterpolation,
    dose_interpolation: DoseInterpolation,
    orientation_marker: OrientationMarker,
    figure_hand_colors: FigureHandColors,
    show_value_tooltip: bool,
    fill_single_slice_gaps: bool,
    grid_wheel_step: GridWheelStep,
    default_series_view: DefaultSeriesView,
    contour_display: ContourDisplay,
    show_contour_vertices: bool,
    contour_capture: ContourCapture,
    contour_capture_mm: f32,
    iso_smoothing: IsoSurfaceSmoothing,
    show_bone_surface: bool,
    mr_bone_surface: bool,
    log_dir: std::path::PathBuf,
    dirty: bool,
    image_interpolation_changed: bool,
    dose_interpolation_changed: bool,
    orientation_marker_changed: bool,
    show_value_tooltip_changed: bool,
    contour_display_changed: bool,
    show_contour_vertices_changed: bool,
    contour_capture_changed: bool,
    iso_smoothing_changed: bool,
    show_bone_surface_changed: bool,
    mr_bone_surface_changed: bool,
    disable_splash: bool,
    tab_bar_position: TabBarPosition,
    /// The view a Series Overview opens in.
    series_overview_view: OverviewViewMode,
    /// The timeline density a Series Overview opens with.
    timeline_density: Density,
    /// Folder layout used by the tree's "Download…" action (plan-42).
    download_store_layout: StoreLayout,
    /// Ask before a drag-and-drop copy into a folder connection (plan-81).
    confirm_folder_drops: bool,
    cfind_charset: CFindCharacterSet,
    /// Last valid parsed value; `query_checkin_text` is the editable buffer.
    query_checkin_secs: u64,
    query_checkin_text: String,
    /// Local port for the FHIR subscription webhook listener. `_text` is the
    /// editable buffer; `webhook_bind_port` holds the last valid parse.
    webhook_bind_port: u16,
    webhook_bind_port_text: String,
    /// `true` once the log level has changed since the dialog was opened —
    /// gates the "takes effect on next startup" hint, which would otherwise
    /// misleadingly show for unrelated changes on other tabs.
    log_level_changed: bool,
    text_colors: TextColors,
    /// Editable Type(s) buffer per row, parallel to `text_colors.vr_rules` —
    /// kept separate so typing isn't fought by re-formatting on every keystroke.
    vr_row_texts: Vec<String>,
    /// `true` while the "Restore defaults" confirmation is showing.
    text_colors_restore_confirm: bool,
    // ── Series Overview thumbnails ──────────────────────────────────────────
    series_preview_thumb_px: u32,
    series_preview_parallel: usize,
    series_preview_cache_mb: u64,
    /// Cache size as of the last time the Preview tab measured it; `None`
    /// until measured. Refreshed on opening the tab and after clearing.
    preview_cache_stats: Option<crate::preview_cache::CacheStats>,
    /// RT scan cache size as of the last time the Preview tab measured it.
    rt_cache_stats: Option<crate::rt_bundle_cache::RtCacheStats>,
    /// Folder index files (plan-84), read when the cache section is shown.
    fs_index_stats: Option<crate::backend::filesystem::index_files::IndexStats>,
    // ── Archive tree cache (plan-46) ────────────────────────────────────────
    /// Site-wide master switch. Always wins over a connection's own
    /// *Remember this archive* setting, which is the per-archive refinement.
    archive_tree_cache: bool,
    archive_tree_cache_mb: u64,
    archive_tree_max_age_hours: u64,
    /// Show the change list before the attribute editor writes (plan-55).
    review_attribute_saves: bool,
    /// True once the user turned the master switch off in this session, so the
    /// stored trees are wiped on Save rather than merely orphaned.
    archive_tree_cache_turned_off: bool,
    archive_tree_stats: Option<crate::archive_tree_cache::TreeCacheStats>,
    // ── Instance cache (plan-50) ────────────────────────────────────────────
    /// Global switch; a connection must opt in as well.
    instance_cache: bool,
    instance_cache_gb: u32,
    instance_cache_retention_days: u32,
    /// Location override; `None` is `config::cache_dir()`.
    instance_cache_dir: Option<String>,
    /// The switch and the location as saved, so the dialog can say what
    /// Apply will delete.
    instance_cache_saved: bool,
    instance_cache_dir_saved: Option<String>,
    instance_cache_stats: Option<crate::instance_cache::InstanceCacheStats>,
    /// The ATNA / Audit page (plan-70).
    atna: atna::AtnaPage,
    telemetry: telemetry::TelemetryPage,
}

fn vr_row_texts_from(rules: &[VrColorRule]) -> Vec<String> {
    rules.iter().map(|r| r.vrs.join(", ")).collect()
}

impl Default for SettingsDialog {
    fn default() -> Self {
        Self {
            open: false,
            active_tab: Tab::General,
            log_level: LogLevel::Info,
            image_interpolation: ImageInterpolation::Linear,
            dose_interpolation: DoseInterpolation::Linear,
            orientation_marker: OrientationMarker::default(),
            figure_hand_colors: FigureHandColors::default(),
            show_value_tooltip: false,
            fill_single_slice_gaps: false,
            grid_wheel_step: GridWheelStep::Row,
            default_series_view: DefaultSeriesView::Mpr,
            contour_display: ContourDisplay::Smoothed,
            show_contour_vertices: false,
            contour_capture: ContourCapture::default(),
            contour_capture_mm: 1.0,
            iso_smoothing: IsoSurfaceSmoothing::default(),
            show_bone_surface: true,
            mr_bone_surface: false,
            log_dir: crate::config::log_dir(),
            dirty: false,
            image_interpolation_changed: false,
            dose_interpolation_changed: false,
            orientation_marker_changed: false,
            show_value_tooltip_changed: false,
            contour_display_changed: false,
            show_contour_vertices_changed: false,
            contour_capture_changed: false,
            iso_smoothing_changed: false,
            show_bone_surface_changed: false,
            mr_bone_surface_changed: false,
            disable_splash: false,
            tab_bar_position: TabBarPosition::default(),
            series_overview_view: OverviewViewMode::default(),
            timeline_density: Density::default(),
            download_store_layout: StoreLayout::default(),
            confirm_folder_drops: true,
            cfind_charset: CFindCharacterSet::default(),
            query_checkin_secs: 10,
            query_checkin_text: "10".to_owned(),
            webhook_bind_port: 9090,
            webhook_bind_port_text: "9090".to_owned(),
            log_level_changed: false,
            vr_row_texts: vr_row_texts_from(&TextColors::default().vr_rules),
            text_colors: TextColors::default(),
            text_colors_restore_confirm: false,
            series_preview_thumb_px: 128,
            series_preview_parallel: 4,
            series_preview_cache_mb: 512,
            preview_cache_stats: None,
            rt_cache_stats: None,
            fs_index_stats: None,
            archive_tree_cache: true,
            archive_tree_cache_mb: 256,
            archive_tree_max_age_hours: 24,
            review_attribute_saves: true,
            archive_tree_cache_turned_off: false,
            archive_tree_stats: None,
            instance_cache: false,
            instance_cache_gb: crate::instance_cache::DEFAULT_GB,
            instance_cache_retention_days: crate::instance_cache::DEFAULT_RETENTION_DAYS,
            instance_cache_dir: None,
            instance_cache_saved: false,
            instance_cache_dir_saved: None,
            instance_cache_stats: None,
            atna: atna::AtnaPage::default(),
            telemetry: telemetry::TelemetryPage::default(),
        }
    }
}

impl SettingsDialog {
    pub fn open_with_settings(&mut self, s: &AppSettings) {
        self.disable_splash = s.disable_splash;
        self.tab_bar_position = s.tab_bar_position;
        self.series_overview_view = s.series_overview_view;
        self.timeline_density = s.timeline_density;
        self.download_store_layout = s.download_store_layout;
        self.confirm_folder_drops = s.confirm_folder_drops;
        self.log_level = s.log_level;
        self.image_interpolation = s.image_interpolation;
        self.dose_interpolation = s.dose_interpolation;
        self.orientation_marker = s.orientation_marker;
        self.figure_hand_colors = s.figure_hand_colors;
        self.show_value_tooltip = s.show_value_tooltip;
        self.fill_single_slice_gaps = s.fill_single_slice_gaps;
        self.grid_wheel_step = s.grid_wheel_step;
        self.default_series_view = s.default_series_view;
        self.contour_display = s.contour_display;
        self.show_contour_vertices = s.show_contour_vertices;
        self.contour_capture = s.contour_capture;
        self.contour_capture_mm = s.contour_capture_mm;
        self.iso_smoothing = s.iso_smoothing;
        self.show_bone_surface = s.show_bone_surface;
        self.mr_bone_surface = s.mr_bone_surface;
        self.cfind_charset = s.cfind_charset;
        self.query_checkin_secs = s.query_checkin_secs;
        self.query_checkin_text = s.query_checkin_secs.to_string();
        self.webhook_bind_port = s.webhook_bind_port;
        self.webhook_bind_port_text = s.webhook_bind_port.to_string();
        self.text_colors = s.text_colors.clone();
        self.vr_row_texts = vr_row_texts_from(&self.text_colors.vr_rules);
        self.text_colors_restore_confirm = false;
        self.series_preview_thumb_px = s.series_preview_thumb_px;
        self.series_preview_parallel = s.series_preview_parallel;
        self.series_preview_cache_mb = s.series_preview_cache_mb;
        self.preview_cache_stats = None;
        self.rt_cache_stats = None;
        self.fs_index_stats = None;
        self.archive_tree_cache = s.archive_tree_cache;
        self.review_attribute_saves = s.review_attribute_saves;
        self.archive_tree_cache_mb = s.archive_tree_cache_mb;
        self.archive_tree_max_age_hours = s.archive_tree_max_age_hours;
        self.archive_tree_cache_turned_off = false;
        self.archive_tree_stats = None;
        self.instance_cache = s.instance_cache;
        self.instance_cache_gb = s.instance_cache_gb;
        self.instance_cache_retention_days = s.instance_cache_retention_days;
        self.instance_cache_dir = s.instance_cache_dir.clone();
        self.instance_cache_saved = s.instance_cache;
        self.instance_cache_dir_saved = s.instance_cache_dir.clone();
        self.instance_cache_stats = None;
        self.atna.load(&s.atna);
        self.telemetry.load(&s.telemetry);
        self.log_dir = crate::config::log_dir();
        self.dirty = false;
        self.log_level_changed = false;
        self.image_interpolation_changed = false;
        self.dose_interpolation_changed = false;
        self.orientation_marker_changed = false;
        self.show_value_tooltip_changed = false;
        self.contour_display_changed = false;
        self.show_contour_vertices_changed = false;
        self.contour_capture_changed = false;
        self.iso_smoothing_changed = false;
        self.show_bone_surface_changed = false;
        self.mr_bone_surface_changed = false;
        self.open = true;
    }

    /// Draw the dialog. Returns `true` when the user clicks Apply.
    /// Caller must then read `applied_log_level()` and persist `AppSettings`.
    pub fn show(&mut self, ctx: &egui::Context) -> bool {
        if !self.open {
            return false;
        }
        let mut applied = false;
        let mut open = self.open;

        egui::Window::new("Settings")
            .id(egui::Id::unique("settings_dialog"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size([560.0, 420.0])
            .show(ctx, |ui| {
                const TABS: [(Tab, &str); 12] = [
                    (Tab::General, "General"),
                    (Tab::Downloads, "Downloads"),
                    (Tab::Query, "Query"),
                    (Tab::Image, "Image"),
                    (Tab::Preview, "Preview"),
                    (Tab::SeriesOverview, "Series Overview"),
                    (Tab::Contour, "Contour"),
                    (Tab::Dose, "Dose"),
                    (Tab::ThreeD, "3D"),
                    (Tab::TextColors, "Text Colors"),
                    (Tab::Atna, "ATNA / Audit"),
                    (Tab::Telemetry, "Telemetry"),
                ];
                self.active_tab = dialog_pages(ui, self.active_tab, &TABS, |ui, tab| match tab {
                    Tab::General => self.show_general_tab(ui),
                    Tab::Downloads => self.show_downloads_tab(ui),
                    Tab::Preview => self.show_preview_tab(ui),
                    Tab::SeriesOverview => self.show_series_overview_tab(ui),
                    Tab::Query => self.show_query_tab(ui),
                    Tab::Image => self.show_image_tab(ui),
                    Tab::Contour => self.show_contour_tab(ui),
                    Tab::Dose => self.show_dose_tab(ui),
                    Tab::ThreeD => self.show_3d_tab(ui),
                    Tab::TextColors => self.show_text_colors_tab(ui),
                    Tab::Atna => {
                        if self.atna.show(ui) {
                            self.dirty = true;
                        }
                    }
                    Tab::Telemetry => {
                        if self.telemetry.show(ui) {
                            self.dirty = true;
                        }
                    }
                });

                ui.add_space(4.0);
                ui.separator();
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(self.dirty, egui::Button::new("Apply"))
                        .clicked()
                    {
                        // Apply persists the current settings but keeps the dialog
                        // open; clearing `dirty` disables the button until the user
                        // makes a further change. Only "Close" dismisses the dialog.
                        applied = true;
                        self.dirty = false;
                    }
                    if ui.button("Close").clicked() {
                        self.open = false;
                    }
                });
                if self.log_level_changed {
                    ui.add_space(2.0);
                    ui.label(
                        egui::RichText::new("Log level changes take effect on next startup.")
                            .small()
                            .italics(),
                    );
                }
            });

        // `open` only reflects egui's built-in titlebar close button; `self.open`
        // may already have been cleared by the Apply/Close buttons above, so
        // combine rather than overwrite.
        self.open = open && self.open;
        applied
    }

    fn show_general_tab(&mut self, ui: &mut egui::Ui) {
        let before = self.disable_splash;
        ui.checkbox(&mut self.disable_splash, "Disable splash screen");
        if self.disable_splash != before {
            self.dirty = true;
        }
        let before = self.review_attribute_saves;
        ui.checkbox(
            &mut self.review_attribute_saves,
            "Review changes before the attribute editor writes a file",
        );
        if self.review_attribute_saves != before {
            self.dirty = true;
        }

        ui.add_space(8.0);
        Grid::new("settings_layout_grid")
            .num_columns(2)
            .spacing([8.0, 6.0])
            .show(ui, |ui| {
                ui.label("Tab bar position:");
                let before = self.tab_bar_position;
                ComboBox::from_id_salt("tab_bar_position_combo")
                    .selected_text(self.tab_bar_position.label())
                    .show_ui(ui, |ui| {
                        for v in [TabBarPosition::Left, TabBarPosition::Top] {
                            ui.selectable_value(&mut self.tab_bar_position, v, v.label());
                        }
                    });
                if self.tab_bar_position != before {
                    self.dirty = true;
                }
                ui.end_row();

                ui.label("FHIR webhook port:");
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.webhook_bind_port_text)
                        .desired_width(80.0),
                );
                resp.on_hover_text(
                    "Local TCP port the FHIR subscription webhook listener binds. One \
                     listener serves all servers; each FHIR connection sets its own \
                     reachable callback URL.",
                );
                if let Ok(p) = self.webhook_bind_port_text.trim().parse::<u16>()
                    && p != 0
                    && p != self.webhook_bind_port
                {
                    self.webhook_bind_port = p;
                    self.dirty = true;
                }
                ui.end_row();
            });

        ui.add_space(8.0);
        Grid::new("settings_logging_grid")
            .num_columns(2)
            .spacing([8.0, 6.0])
            .show(ui, |ui| {
                ui.label("Log level:");
                let before = self.log_level;
                ComboBox::from_id_salt("log_level_combo")
                    .selected_text(self.log_level.label())
                    .show_ui(ui, |ui| {
                        for lvl in [
                            LogLevel::Error,
                            LogLevel::Warn,
                            LogLevel::Info,
                            LogLevel::Debug,
                            LogLevel::Trace,
                        ] {
                            ui.selectable_value(&mut self.log_level, lvl, lvl.label());
                        }
                    });
                if self.log_level != before {
                    self.dirty = true;
                    self.log_level_changed = true;
                }
                ui.end_row();

                ui.label("Log folder:");
                ui.label(
                    egui::RichText::new(self.log_dir.to_string_lossy())
                        .monospace()
                        .small(),
                );
                ui.end_row();
            });

        ui.add_space(4.0);
        if ui.button("Open Logs Folder").clicked() {
            let _ = std::fs::create_dir_all(&self.log_dir);
            let _ = crate::reveal::open_folder(&self.log_dir);
        }
    }

    fn show_series_overview_tab(&mut self, ui: &mut egui::Ui) {
        Grid::new("settings_series_overview_grid")
            .num_columns(2)
            .spacing([8.0, 6.0])
            .show(ui, |ui| {
                ui.label("Default view:");
                let before = self.series_overview_view;
                ComboBox::from_id_salt("series_overview_view_combo")
                    .selected_text(self.series_overview_view.label())
                    .show_ui(ui, |ui| {
                        for v in OverviewViewMode::ALL {
                            ui.selectable_value(&mut self.series_overview_view, v, v.label())
                                .on_hover_text(v.tip());
                        }
                    })
                    .response
                    .on_hover_text(
                        "The view a patient's Series Overview opens in. The view combo in its \
                         header changes the open tab only.\nWith Grid or Details List, a \
                         patient who has spatial registrations opens in the Registrations view \
                         instead.",
                    );
                if self.series_overview_view != before {
                    self.dirty = true;
                }
                ui.end_row();

                ui.label("Timeline density:");
                let before = self.timeline_density;
                ComboBox::from_id_salt("timeline_density_combo")
                    .selected_text(self.timeline_density.label())
                    .show_ui(ui, |ui| {
                        for d in Density::ALL {
                            ui.selectable_value(&mut self.timeline_density, d, d.label());
                        }
                    })
                    .response
                    .on_hover_text(
                        "How much each study shows in the Timeline view: Detailed expands every \
                         study to its series, Normal shows a strip of thumbnails per study, \
                         Compact one line per study. The density combo in the timeline's header \
                         changes the open tab only.",
                    );
                if self.timeline_density != before {
                    self.dirty = true;
                }
                ui.end_row();
            });
    }

    fn show_downloads_tab(&mut self, ui: &mut egui::Ui) {
        Grid::new("settings_downloads_grid")
            .num_columns(2)
            .spacing([8.0, 6.0])
            .show(ui, |ui| {
                ui.label("Store layout:");
                let before = self.download_store_layout;
                ComboBox::from_id_salt("download_store_layout_combo")
                    .selected_text(self.download_store_layout.label())
                    .width(280.0)
                    .show_ui(ui, |ui| {
                        for layout in StoreLayout::ALL {
                            ui.selectable_value(
                                &mut self.download_store_layout,
                                layout,
                                layout.label(),
                            );
                        }
                    })
                    .response
                    .on_hover_text(
                        "Folder structure used by the tree's \"Download…\" action:\n\
                         <patient>/<study>/<series>/<sop-uid>.dcm\n\n\
                         Applies to downloads only. A file system *connection* has \
                         its own store layout in the connection settings; this \
                         setting is used even when the folder you download into is \
                         also a saved connection.",
                    );
                if self.download_store_layout != before {
                    self.dirty = true;
                }
                ui.end_row();

                ui.label("Drag and drop:");
                if ui
                    .checkbox(
                        &mut self.confirm_folder_drops,
                        "Ask before copying into a folder connection",
                    )
                    .on_hover_text(
                        "Dropping data onto the other pane of the split Tree View asks                          first. Copies onto a remote archive always ask.",
                    )
                    .changed()
                {
                    self.dirty = true;
                }
                ui.end_row();
            });
    }

    fn show_query_tab(&mut self, ui: &mut egui::Ui) {
        Grid::new("settings_query_grid")
            .num_columns(2)
            .spacing([8.0, 6.0])
            .show(ui, |ui| {
                ui.label("Ask if query exceeds (s):");
                let before = self.query_checkin_text.clone();
                ui.add(
                    egui::TextEdit::singleline(&mut self.query_checkin_text).desired_width(60.0),
                );
                if self.query_checkin_text != before {
                    if let Ok(v) = self.query_checkin_text.trim().parse::<u64>() {
                        self.query_checkin_secs = v;
                    }
                    self.dirty = true;
                }
                ui.end_row();

                ui.label("C-FIND character set:");
                let before = self.cfind_charset;
                ComboBox::from_id_salt("cfind_charset_combo")
                    .selected_text(self.cfind_charset.label())
                    .show_ui(ui, |ui| {
                        for v in [
                            CFindCharacterSet::IsoIr192,
                            CFindCharacterSet::IsoIr100,
                            CFindCharacterSet::IsoIr101,
                            CFindCharacterSet::IsoIr144,
                            CFindCharacterSet::None,
                        ] {
                            ui.selectable_value(&mut self.cfind_charset, v, v.label());
                        }
                    });
                if self.cfind_charset != before {
                    self.dirty = true;
                }
                ui.end_row();
            });

        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(
                "A query is never cancelled automatically: once it has run this long the \
                 browser tab asks whether to keep waiting or stop. Each \"Keep waiting\" \
                 doubles the interval, so a slow but healthy query (e.g. indexing a large \
                 folder on a network share) does not keep asking. Use 0 to never ask.",
            )
            .small()
            .weak(),
        );
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(
                "Character set is declared via SpecificCharacterSet (0008,0005) in DIMSE C-FIND \
                 queries so non-ASCII search terms (e.g. patient name) are interpreted correctly. \
                 Choose \"Do not send\" for older archives that reject the attribute.",
            )
            .small()
            .weak(),
        );
    }

    /// Series Overview thumbnail settings, plus the on-disk cache they fill.
    ///
    /// Changing the size or parallelism affects the *next* overview opened;
    /// thumbnails already cached at another size stay valid and are not
    /// re-rendered, which is why there is no "takes effect" warning here.
    fn show_preview_tab(&mut self, ui: &mut egui::Ui) {
        let cache = crate::preview_cache::PreviewCache::open_default();
        if self.preview_cache_stats.is_none() {
            self.preview_cache_stats = Some(cache.stats());
        }

        Grid::new("settings_preview_grid")
            .num_columns(2)
            .spacing([8.0, 6.0])
            .show(ui, |ui| {
                ui.label("Thumbnail size:");
                let before = self.series_preview_thumb_px;
                ComboBox::from_id_salt("series_preview_thumb_px_combo")
                    .selected_text(format!("{} px", self.series_preview_thumb_px))
                    .show_ui(ui, |ui| {
                        for v in [64u32, 96, 128, 192, 256] {
                            ui.selectable_value(
                                &mut self.series_preview_thumb_px,
                                v,
                                format!("{v} px"),
                            );
                        }
                    });
                if self.series_preview_thumb_px != before {
                    self.dirty = true;
                }
                ui.end_row();

                ui.label("Parallel fetches:");
                let before = self.series_preview_parallel;
                ui.add(egui::Slider::new(&mut self.series_preview_parallel, 1..=16));
                if self.series_preview_parallel != before {
                    self.dirty = true;
                }
                ui.end_row();

                ui.label("Cache limit:");
                let before = self.series_preview_cache_mb;
                ui.add(
                    egui::Slider::new(&mut self.series_preview_cache_mb, 32..=4096).suffix(" MB"),
                );
                if self.series_preview_cache_mb != before {
                    self.dirty = true;
                }
                ui.end_row();
            });

        ui.add_space(8.0);
        ui.label(
            egui::RichText::new(
                "DIMSE connections also limit themselves to the connection's maximum \
                 associations, so parallel fetches is an upper bound.",
            )
            .small()
            .weak(),
        );

        ui.add_space(8.0);
        ui.separator();
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let stats = self.preview_cache_stats.unwrap_or_default();
            ui.label(format!(
                "Cache: {} thumbnail(s), {:.1} MB",
                stats.rows,
                stats.bytes as f64 / (1024.0 * 1024.0)
            ));
            if ui
                .button("Clear preview cache")
                .on_hover_text(format!("{}", cache.path().display()))
                .clicked()
            {
                cache.clear();
                self.preview_cache_stats = Some(cache.stats());
            }
        });

        // The RT scan cache (plan-37) is a separate store with its own file: it
        // holds RT discovery metadata rather than thumbnails, and has no size
        // slider: its metadata rows carry no blobs, and the card previews it
        // renders alongside them are capped by count.
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let rt_cache = crate::rt_bundle_cache::RtBundleCache::open_default();
            if self.rt_cache_stats.is_none() {
                self.rt_cache_stats = Some(rt_cache.stats());
            }
            let stats = self.rt_cache_stats.unwrap_or_default();
            ui.label(format!(
                "RT scan cache: {} object(s), {} preview(s), {:.1} MB",
                stats.rows,
                stats.previews,
                stats.bytes as f64 / (1024.0 * 1024.0)
            ));
            if ui
                .button("Clear RT scan cache")
                .on_hover_text(format!(
                    "{}

The next \"Patient Overview\" re-reads every RT object.",
                    rt_cache.path().display()
                ))
                .clicked()
            {
                rt_cache.clear();
                self.rt_cache_stats = Some(rt_cache.stats());
            }
        });

        // Folder connections' own indexes (plan-84): one file per folder,
        // rebuilt by the next scan, so clearing costs a rescan and nothing else.
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            use crate::backend::filesystem::index_files;
            let stats = *self.fs_index_stats.get_or_insert_with(index_files::stats);
            ui.label(format!(
                "Folder indexes: {} folder(s), {:.1} MB",
                stats.files,
                stats.bytes as f64 / (1024.0 * 1024.0)
            ));
            if ui
                .add_enabled(stats.files > 0, egui::Button::new("Clear folder indexes"))
                .on_hover_text(format!(
                    "{}\n\nEach folder is scanned again when it is next opened. \
                     An index a running scan holds open is kept.",
                    index_files::index_dir().display()
                ))
                .clicked()
            {
                index_files::clear_all();
                self.fs_index_stats = Some(index_files::stats());
            }
        });

        self.show_archive_tree_cache_block(ui);
        self.show_instance_cache_block(ui);
    }

    /// The local instance cache (plan-50): complete images of remote patients,
    /// kept on this computer. Off by default, and a connection must opt in as
    /// well, in Connection settings.
    fn show_instance_cache_block(&mut self, ui: &mut egui::Ui) {
        use crate::instance_cache::{InstanceCache, Limits, MAX_RETENTION_DAYS, cache_root};

        let saved_root = cache_root(self.instance_cache_dir_saved.as_deref());
        let root = cache_root(self.instance_cache_dir.as_deref());
        // Stats describe what is stored now, at the saved location.
        let stored = InstanceCache::at(&saved_root, Limits::default());
        if self.instance_cache_stats.is_none() {
            self.instance_cache_stats = Some(stored.stats());
        }

        ui.add_space(10.0);
        ui.separator();
        ui.add_space(4.0);
        ui.label(egui::RichText::new("Image cache").strong());

        let before = self.instance_cache;
        ui.checkbox(&mut self.instance_cache, "Cache retrieved images locally")
            .on_hover_text(
                "Images retrieved from remote archives are kept on this computer so they open \
                 without being downloaded again. This stores patient data locally, not \
                 encrypted by this application.\n\n\
                 Only connections where caching is also enabled are cached. Turning this \
                 off deletes everything stored.",
            );
        if self.instance_cache != before {
            self.dirty = true;
        }

        ui.add_enabled_ui(self.instance_cache, |ui| {
            Grid::new("settings_instance_cache_grid")
                .num_columns(2)
                .spacing([8.0, 6.0])
                .show(ui, |ui| {
                    ui.label("Size limit:");
                    let before = self.instance_cache_gb;
                    ui.add(egui::Slider::new(&mut self.instance_cache_gb, 1..=500).suffix(" GB"))
                        .on_hover_text(
                            "Whole series are dropped, least recently used first, to stay \
                             under this.",
                        );
                    if self.instance_cache_gb != before {
                        self.dirty = true;
                    }
                    ui.end_row();

                    ui.label("Keep for:");
                    let before = self.instance_cache_retention_days;
                    ui.add(
                        egui::Slider::new(
                            &mut self.instance_cache_retention_days,
                            1..=MAX_RETENTION_DAYS,
                        )
                        .suffix(" days after last use"),
                    )
                    .on_hover_text(
                        "Images not opened for this long are deleted. There is no \
                         \"keep forever\": the cache holds patient data.",
                    );
                    if self.instance_cache_retention_days != before {
                        self.dirty = true;
                    }
                    ui.end_row();

                    ui.label("Location:");
                    ui.horizontal(|ui| {
                        ui.label(root.display().to_string());
                        if ui.button("Change…").clicked()
                            && let Some(dir) =
                                rfd::FileDialog::new().set_directory(&root).pick_folder()
                        {
                            self.instance_cache_dir = Some(dir.to_string_lossy().into_owned());
                            self.dirty = true;
                        }
                        if self.instance_cache_dir.is_some() && ui.button("Default").clicked() {
                            self.instance_cache_dir = None;
                            self.dirty = true;
                        }
                    });
                    ui.end_row();
                });
        });

        // Say what Apply will delete before it does (plan-50 §4.2, §5.3).
        let stats = self.instance_cache_stats.unwrap_or_default();
        let warn = ui.visuals().warn_fg_color;
        if stats.instances > 0 && self.instance_cache_saved && !self.instance_cache {
            ui.label(
                egui::RichText::new("Everything stored is deleted on Apply.")
                    .small()
                    .color(warn),
            );
        } else if stats.instances > 0 && root != saved_root {
            ui.label(
                egui::RichText::new(format!(
                    "The cache is not moved: the {:.1} GB stored at {} are deleted on Apply.",
                    gb(stats.bytes),
                    saved_root.display()
                ))
                .small()
                .color(warn),
            );
        }

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(format!(
                "In use: {:.1} GB, {} series, {} archive(s)",
                gb(stats.bytes),
                stats.series,
                stats.archives
            ));
            if ui
                .add_enabled(stats.instances > 0, egui::Button::new("Clear image cache"))
                .on_hover_text(format!(
                    "{}\n\nThe next open of each series retrieves it from the archive again.",
                    stored.dir().display()
                ))
                .clicked()
            {
                // The live handle, when there is one, so its running byte
                // total is reset too. Removing many GB of files does not
                // belong on the UI thread.
                let target = crate::instance_cache::global()
                    .filter(|c| c.dir() == stored.dir())
                    .unwrap_or(stored);
                std::thread::spawn(move || target.clear());
                self.instance_cache_stats = Some(Default::default());
            }
        });
        ui.label(
            egui::RichText::new(
                "Images are not encrypted by this application; use the operating system's \
                 disk encryption (BitLocker, FileVault, LUKS) where that is required. \
                 Individual archives are enabled in Connection settings.",
            )
            .small()
            .weak(),
        );
    }

    /// The archive tree cache (plan-46): the last known patient/study list per
    /// remote archive, so reopening one paints instantly.
    ///
    /// This is the only one of the three stores that holds an archive's *whole*
    /// patient list, so it carries its disclosure here rather than leaving it
    /// to the per-connection hover text. Per-archive control lives in the
    /// connection settings, not here (plan-46 §6).
    fn show_archive_tree_cache_block(&mut self, ui: &mut egui::Ui) {
        let cache = crate::archive_tree_cache::ArchiveTreeCache::open_default();
        if self.archive_tree_stats.is_none() {
            self.archive_tree_stats = Some(cache.stats());
        }

        ui.add_space(10.0);
        ui.separator();
        ui.add_space(4.0);
        ui.label(egui::RichText::new("Remembered archive views").strong());

        let before = self.archive_tree_cache;
        ui.checkbox(
            &mut self.archive_tree_cache,
            "Remember each archive's patient and study list",
        )
        .on_hover_text(
            "When a remote archive is reopened, show its last known patient and study list \
             at once while it is brought up to date in the background.\n\n\
             Patient names, IDs, birth dates and study descriptions are stored on this \
             computer. Series, instances and images are never stored by this setting. \
             Individual archives can be excluded in Connection settings.",
        );
        if self.archive_tree_cache != before {
            self.dirty = true;
            if !self.archive_tree_cache {
                // Remembered so Save wipes what is stored; turning it back on
                // before saving cancels that, and nothing has been deleted yet.
                self.archive_tree_cache_turned_off = true;
            } else {
                self.archive_tree_cache_turned_off = false;
            }
        }

        ui.add_enabled_ui(self.archive_tree_cache, |ui| {
            Grid::new("settings_archive_tree_grid")
                .num_columns(2)
                .spacing([8.0, 6.0])
                .show(ui, |ui| {
                    ui.label("Cache limit:");
                    let before = self.archive_tree_cache_mb;
                    ui.add(
                        egui::Slider::new(&mut self.archive_tree_cache_mb, 16..=2048).suffix(" MB"),
                    )
                    .on_hover_text(
                        "Whole archives are dropped, least recently opened first, to stay \
                         under this.",
                    );
                    if self.archive_tree_cache_mb != before {
                        self.dirty = true;
                    }
                    ui.end_row();

                    ui.label("Full refresh every:");
                    let before = self.archive_tree_max_age_hours;
                    ui.add(
                        egui::Slider::new(&mut self.archive_tree_max_age_hours, 1..=168)
                            .suffix(" h"),
                    )
                    .on_hover_text(
                        "A remembered list is normally updated by asking the archive only \
                         what changed. No archive can answer that perfectly, so a full \
                         query runs at least this often — in the background, behind the \
                         list you are already browsing.",
                    );
                    if self.archive_tree_max_age_hours != before {
                        self.dirty = true;
                    }
                    ui.end_row();
                });
        });

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let stats = self.archive_tree_stats.unwrap_or_default();
            ui.label(format!(
                "Stored: {} archive(s), {} patient(s), {} study(ies), {:.1} MB",
                stats.archives,
                stats.patients,
                stats.studies,
                stats.bytes as f64 / (1024.0 * 1024.0)
            ));
            if ui
                .button("Clear cached archive views")
                .on_hover_text(format!(
                    "{}

The next connect to each archive queries it in full.",
                    cache.path().display()
                ))
                .clicked()
            {
                cache.clear();
                self.archive_tree_stats = Some(cache.stats());
            }
        });
    }

    fn show_image_tab(&mut self, ui: &mut egui::Ui) {
        Grid::new("settings_image_grid")
            .num_columns(2)
            .spacing([8.0, 6.0])
            .show(ui, |ui| {
                ui.label("Image interpolation:");
                let before = self.image_interpolation;
                ComboBox::from_id_salt("image_interpolation_combo")
                    .selected_text(self.image_interpolation.label())
                    .show_ui(ui, |ui| {
                        for v in [ImageInterpolation::Linear, ImageInterpolation::Nearest] {
                            ui.selectable_value(&mut self.image_interpolation, v, v.label());
                        }
                    });
                if self.image_interpolation != before {
                    self.dirty = true;
                    self.image_interpolation_changed = true;
                }
                ui.end_row();

                ui.label("Orientation marker:");
                let before = self.orientation_marker;
                ComboBox::from_id_salt("orientation_marker_combo")
                    .selected_text(self.orientation_marker.label())
                    .show_ui(ui, |ui| {
                        for v in [OrientationMarker::Figure, OrientationMarker::LettersOnly] {
                            ui.selectable_value(&mut self.orientation_marker, v, v.label());
                        }
                    });
                if self.orientation_marker != before {
                    self.dirty = true;
                    self.orientation_marker_changed = true;
                }
                ui.end_row();

                ui.label("Figure hand colours:");
                let before = self.figure_hand_colors;
                let figure_shown = self.orientation_marker.shows_figure();
                ui.add_enabled_ui(figure_shown, |ui| {
                    ComboBox::from_id_salt("figure_hand_colors_combo")
                        .selected_text(self.figure_hand_colors.label())
                        .show_ui(ui, |ui| {
                            for v in [FigureHandColors::RedRight, FigureHandColors::RedLeft] {
                                ui.selectable_value(&mut self.figure_hand_colors, v, v.label());
                            }
                        });
                });
                if self.figure_hand_colors != before {
                    self.dirty = true;
                }
                ui.end_row();

                ui.label("Value tooltip:");
                let before = self.show_value_tooltip;
                ui.checkbox(
                    &mut self.show_value_tooltip,
                    "Show coordinate / value / dose under the cursor",
                )
                .on_hover_text(
                    "Follows the cursor in the MPR viewports with the patient (LPS) coordinate, \
                     the image value at that voxel, and the dose there when a dose overlay is \
                     shown. A right-button double-click inside a viewport turns it on or off for \
                     that viewer without changing this default.",
                );
                if self.show_value_tooltip != before {
                    self.dirty = true;
                    self.show_value_tooltip_changed = true;
                }
                ui.end_row();

                ui.label("Missing slices:");
                let before = self.fill_single_slice_gaps;
                ui.checkbox(
                    &mut self.fill_single_slice_gaps,
                    "Fill a one-slice gap with a copy of its neighbour",
                )
                .on_hover_text(
                    "A series missing an instance is reconstructed with the hole left open, so \
                     the slices around it keep their true patient position. Turn this on to \
                     paper over a hole exactly one slice wide by repeating the slice below it. \
                     Wider gaps are never filled — that would invent anatomy that was never \
                     acquired. Applies to series opened after Apply; a filled slice is a copy, \
                     not an instance, so it has no attributes to open.",
                );
                if self.fill_single_slice_gaps != before {
                    self.dirty = true;
                }
                ui.end_row();

                ui.label("Grid view scrolling:");
                let before = self.grid_wheel_step;
                ComboBox::from_id_salt("grid_wheel_step_combo")
                    .selected_text(self.grid_wheel_step.label())
                    .show_ui(ui, |ui| {
                        for v in [GridWheelStep::Row, GridWheelStep::Image] {
                            ui.selectable_value(&mut self.grid_wheel_step, v, v.label());
                        }
                    })
                    .response
                    .on_hover_text(
                        "How far one mouse-wheel notch scrolls a series shown as an image grid. \
                         Shift+wheel scrolls by the other unit.",
                    );
                if self.grid_wheel_step != before {
                    self.dirty = true;
                }
                ui.end_row();

                ui.label("Default series viewer:");
                let before = self.default_series_view;
                ComboBox::from_id_salt("default_series_view_combo")
                    .selected_text(self.default_series_view.label())
                    .show_ui(ui, |ui| {
                        for v in [DefaultSeriesView::Mpr, DefaultSeriesView::Grid] {
                            ui.selectable_value(&mut self.default_series_view, v, v.label());
                        }
                    })
                    .response
                    .on_hover_text(
                        "The view an image series opens in. Either way, the ▦ button in the MPR \
                         layout and the MPR button in the grid header switch between the two. RTSTRUCT, SEG, KOS, dose and \
                         registration tabs always open in the MPR layout, since the grid does \
                         not draw their overlays. Applies to series opened after Apply.",
                    );
                if self.default_series_view != before {
                    self.dirty = true;
                }
                ui.end_row();
            });
    }

    fn show_dose_tab(&mut self, ui: &mut egui::Ui) {
        Grid::new("settings_dose_grid")
            .num_columns(2)
            .spacing([8.0, 6.0])
            .show(ui, |ui| {
                ui.label("Dose interpolation:");
                let before = self.dose_interpolation;
                ComboBox::from_id_salt("dose_interpolation_combo")
                    .selected_text(self.dose_interpolation.label())
                    .show_ui(ui, |ui| {
                        for v in [DoseInterpolation::Linear, DoseInterpolation::Nearest] {
                            ui.selectable_value(&mut self.dose_interpolation, v, v.label());
                        }
                    });
                if self.dose_interpolation != before {
                    self.dirty = true;
                    self.dose_interpolation_changed = true;
                }
                ui.end_row();
            });
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new(
                "Applies to the dose wash, point-dose readouts (cursor tooltip, \
                 plan markers, newly placed markers), the DVH and the conformity \
                 metrics. Nearest treats each dose voxel as a box of its stored \
                 value. The 3D isodose surfaces are unaffected.",
            )
            .small()
            .italics(),
        );
    }

    fn show_contour_tab(&mut self, ui: &mut egui::Ui) {
        Grid::new("settings_contour_grid")
            .num_columns(2)
            .spacing([8.0, 6.0])
            .show(ui, |ui| {
                ui.label("Contour display:");
                let before = self.contour_display;
                ComboBox::from_id_salt("contour_display_combo")
                    .selected_text(self.contour_display.label())
                    .show_ui(ui, |ui| {
                        for v in [ContourDisplay::Smoothed, ContourDisplay::Raw] {
                            ui.selectable_value(&mut self.contour_display, v, v.label());
                        }
                    });
                if self.contour_display != before {
                    self.dirty = true;
                    self.contour_display_changed = true;
                }
                ui.end_row();

                ui.label("Contour vertices:");
                let before = self.show_contour_vertices;
                let raw_active = matches!(self.contour_display, ContourDisplay::Raw);
                ui.add_enabled(
                    raw_active,
                    egui::Checkbox::new(
                        &mut self.show_contour_vertices,
                        "Show dots at recorded points (raw mode only)",
                    ),
                );
                if self.show_contour_vertices != before {
                    self.dirty = true;
                    self.show_contour_vertices_changed = true;
                }
                ui.end_row();

                ui.label("Capture range:");
                let cap_before = self.contour_capture;
                ui.add_enabled_ui(raw_active, |ui| {
                    ComboBox::from_id_salt("contour_capture_combo")
                        .selected_text(self.contour_capture.label())
                        .show_ui(ui, |ui| {
                            for v in [
                                ContourCapture::Auto,
                                ContourCapture::SliceSpacing,
                                ContourCapture::Custom,
                            ] {
                                ui.selectable_value(&mut self.contour_capture, v, v.label());
                            }
                        });
                });
                if self.contour_capture != cap_before {
                    self.dirty = true;
                    self.contour_capture_changed = true;
                }
                ui.end_row();

                ui.label("Custom range (mm):");
                let mm_before = self.contour_capture_mm;
                let custom_active =
                    raw_active && matches!(self.contour_capture, ContourCapture::Custom);
                ui.add_enabled(
                    custom_active,
                    egui::DragValue::new(&mut self.contour_capture_mm)
                        .speed(0.05)
                        .range(0.05..=10.0)
                        .suffix(" mm"),
                );
                if self.contour_capture_mm != mm_before {
                    self.dirty = true;
                    self.contour_capture_changed = true;
                }
                ui.end_row();
            });

        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(
                "Capture range controls which recorded contour planes appear on a transversal slice \
                 in raw mode. \"Auto\" adapts to the contour spacing, so dense (HDSS) stacks show \
                 only the nearest plane instead of piling several onto one image slice.",
            )
            .small()
            .weak(),
        );
    }

    fn show_3d_tab(&mut self, ui: &mut egui::Ui) {
        Grid::new("settings_3d_grid")
            .num_columns(2)
            .spacing([8.0, 6.0])
            .show(ui, |ui| {
                ui.label("Surface smoothing:");
                let before = self.iso_smoothing;
                ComboBox::from_id_salt("iso_smoothing_combo")
                    .selected_text(self.iso_smoothing.label())
                    .show_ui(ui, |ui| {
                        for v in [
                            IsoSurfaceSmoothing::Coarse,
                            IsoSurfaceSmoothing::Medium,
                            IsoSurfaceSmoothing::Smooth,
                        ] {
                            ui.selectable_value(&mut self.iso_smoothing, v, v.label());
                        }
                    });
                if self.iso_smoothing != before {
                    self.dirty = true;
                    self.iso_smoothing_changed = true;
                }
                ui.end_row();

                ui.label("Bone surface:");
                let before = self.show_bone_surface;
                ui.checkbox(&mut self.show_bone_surface, "Show bone iso-surface")
                    .on_hover_text(
                        "Draw the opaque bone surface inside the translucent body envelope. \
                         Turning it off gives an unobstructed view of the RT structures. It \
                         hides whichever bone mesh exists — the calibrated one on CT, or the \
                         estimate below on MR.",
                    );
                if self.show_bone_surface != before {
                    self.dirty = true;
                    self.show_bone_surface_changed = true;
                }
                ui.end_row();

                ui.label("MR bone surface:");
                let before = self.mr_bone_surface;
                ui.checkbox(
                    &mut self.mr_bone_surface,
                    "Estimate bone surface on MR (experimental)",
                )
                .on_hover_text(
                    "MR shows cortical bone as a signal void, so the skull can only be \
                     estimated — from a dark layer sandwiched between bright scalp and bright \
                     brain. Reasonable on near-isotropic head MR (1-1.5 mm); it degrades badly \
                     at 4-5 mm slice spacing, is wrong over the face and the skull base, and is \
                     never attempted outside the head. This is a plausibility rendering, not a \
                     segmentation. Switching it on rebuilds the 3D surfaces.",
                );
                if self.mr_bone_surface != before {
                    self.dirty = true;
                    self.mr_bone_surface_changed = true;
                }
                ui.end_row();
            });

        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(
                "Surface smoothing pre-blurs the volume (CT) or the body's distance field (MR) \
                 before the surfaces are extracted; it changes the meshes, so a change rebuilds \
                 them. The bone toggles only hide or show a mesh — except the MR estimate, which \
                 does not exist until it is enabled.",
            )
            .small()
            .weak(),
        );
    }

    fn show_text_colors_tab(&mut self, ui: &mut egui::Ui) {
        let theme_rgb = {
            let c = ui.visuals().text_color();
            [c.r(), c.g(), c.b()]
        };

        Grid::new("text_colors_defaults_grid")
            .num_columns(2)
            .spacing([8.0, 6.0])
            .show(ui, |ui| {
                ui.label("Attribute viewer text:");
                if show_default_color_row(
                    ui,
                    "attr_default",
                    &mut self.text_colors.attribute_default,
                    theme_rgb,
                ) {
                    self.dirty = true;
                }
                ui.end_row();

                ui.label("Tree view text:");
                if show_default_color_row(
                    ui,
                    "tree_default",
                    &mut self.text_colors.tree_default,
                    theme_rgb,
                ) {
                    self.dirty = true;
                }
                ui.end_row();
            });

        ui.add_space(8.0);
        if ui
            .checkbox(
                &mut self.text_colors.colorize_values,
                "Colorize attribute values by VR",
            )
            .changed()
        {
            self.dirty = true;
        }

        ui.add_space(6.0);
        let colorize = self.text_colors.colorize_values;
        let mut pending_edit: Option<VrRowEdit> = None;
        let mut row_changed = false;
        ui.add_enabled_ui(colorize, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("text_colors_vr_table_scroll")
                .max_height(220.0)
                .show(ui, |ui| {
                    TableBuilder::new(ui)
                        .id_salt("text_colors_vr_table")
                        .striped(true)
                        .column(Column::initial(140.0).at_least(80.0))
                        .column(Column::initial(200.0).at_least(120.0))
                        .column(Column::exact(50.0))
                        .column(Column::exact(44.0))
                        .column(Column::exact(26.0))
                        .header(20.0, |mut h| {
                            for label in ["Description", "Type(s)", "Color", "", ""] {
                                h.col(|ui| {
                                    ui.label(egui::RichText::new(label).strong().small());
                                });
                            }
                        })
                        .body(|mut body| {
                            let mut claimed: HashSet<String> = HashSet::new();
                            let row_count = self.text_colors.vr_rules.len();
                            for idx in 0..row_count {
                                body.row(22.0, |mut row| {
                                    row.col(|ui| {
                                        if ui
                                            .add(TextEdit::singleline(
                                                &mut self.text_colors.vr_rules[idx].description,
                                            ))
                                            .changed()
                                        {
                                            row_changed = true;
                                        }
                                    });
                                    row.col(|ui| {
                                        let bad = bad_vr_tokens(
                                            &self.text_colors.vr_rules[idx].vrs,
                                            &mut claimed,
                                        );
                                        let mut edit_box =
                                            TextEdit::singleline(&mut self.vr_row_texts[idx]);
                                        if !bad.is_empty() {
                                            edit_box = edit_box
                                                .background_color(Color32::from_rgb(110, 40, 40));
                                        }
                                        let mut resp = ui.add(edit_box);
                                        if !bad.is_empty() {
                                            resp = resp.on_hover_text(format!(
                                                "Unknown or duplicate VR: {}",
                                                bad.join(", ")
                                            ));
                                        }
                                        if resp.changed() {
                                            self.text_colors.vr_rules[idx].vrs =
                                                parse_vr_tokens(&self.vr_row_texts[idx]);
                                            row_changed = true;
                                        }
                                    });
                                    row.col(|ui| {
                                        if ui
                                            .color_edit_button_srgb(
                                                &mut self.text_colors.vr_rules[idx].color,
                                            )
                                            .changed()
                                        {
                                            row_changed = true;
                                        }
                                    });
                                    row.col(|ui| {
                                        ui.horizontal(|ui| {
                                            if ui.small_button("▲").clicked() && idx > 0 {
                                                pending_edit = Some(VrRowEdit::MoveUp(idx));
                                            }
                                            if ui.small_button("▼").clicked() && idx + 1 < row_count
                                            {
                                                pending_edit = Some(VrRowEdit::MoveDown(idx));
                                            }
                                        });
                                    });
                                    row.col(|ui| {
                                        if ui.small_button("✕").clicked() {
                                            pending_edit = Some(VrRowEdit::Remove(idx));
                                        }
                                    });
                                });
                            }
                        });
                });
        });
        if row_changed {
            self.dirty = true;
        }

        match pending_edit {
            Some(VrRowEdit::Remove(idx)) => {
                self.text_colors.vr_rules.remove(idx);
                self.vr_row_texts.remove(idx);
                self.dirty = true;
            }
            Some(VrRowEdit::MoveUp(idx)) => {
                self.text_colors.vr_rules.swap(idx, idx - 1);
                self.vr_row_texts.swap(idx, idx - 1);
                self.dirty = true;
            }
            Some(VrRowEdit::MoveDown(idx)) => {
                self.text_colors.vr_rules.swap(idx, idx + 1);
                self.vr_row_texts.swap(idx, idx + 1);
                self.dirty = true;
            }
            None => {}
        }

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui.button("Add row").clicked() {
                self.text_colors.vr_rules.push(VrColorRule {
                    description: String::new(),
                    vrs: Vec::new(),
                    color: [128, 128, 128],
                });
                self.vr_row_texts.push(String::new());
                self.dirty = true;
            }
            if self.text_colors_restore_confirm {
                ui.label("Really restore defaults? User rows will be lost.");
                if ui.button("Yes, restore").clicked() {
                    self.text_colors.vr_rules = TextColors::default().vr_rules;
                    self.vr_row_texts = vr_row_texts_from(&self.text_colors.vr_rules);
                    self.text_colors_restore_confirm = false;
                    self.dirty = true;
                }
                if ui.button("Cancel").clicked() {
                    self.text_colors_restore_confirm = false;
                }
            } else if ui.button("Restore defaults").clicked() {
                self.text_colors_restore_confirm = true;
            }
        });

        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(
                "Colours apply to the Value column only. Sequences, sequence items, AT \
                 attributes, and XML/JSON/YAML rows always keep the default colour.",
            )
            .small()
            .weak(),
        );
    }

    /// Text colours applied on Apply. Caller assigns to `AppSettings::text_colors`
    /// and calls `crate::ui::text_colors::set` to make it live immediately.
    pub fn applied_series_preview_thumb_px(&self) -> u32 {
        self.series_preview_thumb_px
    }

    pub fn applied_series_preview_parallel(&self) -> usize {
        self.series_preview_parallel
    }

    pub fn applied_series_preview_cache_mb(&self) -> u64 {
        self.series_preview_cache_mb
    }

    pub fn applied_archive_tree_cache(&self) -> bool {
        self.archive_tree_cache
    }

    pub fn applied_review_attribute_saves(&self) -> bool {
        self.review_attribute_saves
    }

    pub fn applied_archive_tree_cache_mb(&self) -> u64 {
        self.archive_tree_cache_mb
    }

    pub fn applied_archive_tree_max_age_hours(&self) -> u64 {
        self.archive_tree_max_age_hours
    }

    /// Whether the master switch was turned **off** during this session.
    ///
    /// The app wipes the stored trees on Save when it was: a cache that is
    /// switched off must discard what it holds, not merely stop adding to it
    /// (plan-46 §6.1).
    pub fn archive_tree_cache_turned_off(&self) -> bool {
        self.archive_tree_cache_turned_off
    }

    /// `(switch, GB, retention days, location override)` of the instance
    /// cache (plan-50).
    pub fn applied_instance_cache(&self) -> (bool, u32, u32, Option<String>) {
        (
            self.instance_cache,
            self.instance_cache_gb,
            self.instance_cache_retention_days,
            self.instance_cache_dir.clone(),
        )
    }

    pub fn applied_text_colors(&self) -> TextColors {
        self.text_colors.clone()
    }

    pub fn applied_atna(&self) -> crate::config::AtnaSettings {
        self.atna.settings.clone()
    }

    pub fn applied_telemetry(&self) -> crate::config::TelemetrySettings {
        self.telemetry.settings.clone()
    }

    pub fn applied_log_level(&self) -> LogLevel {
        self.log_level
    }

    pub fn applied_image_interpolation(&self) -> ImageInterpolation {
        self.image_interpolation
    }

    /// `true` if image interpolation changed since the dialog was opened — used by
    /// the caller to decide whether to propagate the change to active viewers.
    pub fn image_interpolation_changed(&self) -> bool {
        self.image_interpolation_changed
    }

    pub fn applied_dose_interpolation(&self) -> DoseInterpolation {
        self.dose_interpolation
    }

    /// `true` if dose interpolation changed since the dialog was opened.
    pub fn dose_interpolation_changed(&self) -> bool {
        self.dose_interpolation_changed
    }

    pub fn applied_contour_display(&self) -> ContourDisplay {
        self.contour_display
    }

    pub fn contour_display_changed(&self) -> bool {
        self.contour_display_changed
    }

    pub fn applied_show_contour_vertices(&self) -> bool {
        self.show_contour_vertices
    }

    pub fn show_contour_vertices_changed(&self) -> bool {
        self.show_contour_vertices_changed
    }

    pub fn applied_contour_capture(&self) -> (ContourCapture, f32) {
        (self.contour_capture, self.contour_capture_mm)
    }

    pub fn contour_capture_changed(&self) -> bool {
        self.contour_capture_changed
    }

    pub fn applied_orientation_marker(&self) -> OrientationMarker {
        self.orientation_marker
    }

    pub fn applied_figure_hand_colors(&self) -> FigureHandColors {
        self.figure_hand_colors
    }

    pub fn orientation_marker_changed(&self) -> bool {
        self.orientation_marker_changed
    }

    pub fn applied_show_value_tooltip(&self) -> bool {
        self.show_value_tooltip
    }

    pub fn applied_fill_single_slice_gaps(&self) -> bool {
        self.fill_single_slice_gaps
    }

    pub fn applied_grid_wheel_step(&self) -> GridWheelStep {
        self.grid_wheel_step
    }

    pub fn applied_default_series_view(&self) -> DefaultSeriesView {
        self.default_series_view
    }

    /// `true` if the value-tooltip default changed since the dialog was opened —
    /// only then is it pushed into already-open viewers, so a viewer whose
    /// tooltip was toggled by right double-click keeps its own state.
    pub fn show_value_tooltip_changed(&self) -> bool {
        self.show_value_tooltip_changed
    }

    pub fn applied_iso_smoothing(&self) -> IsoSurfaceSmoothing {
        self.iso_smoothing
    }

    pub fn iso_smoothing_changed(&self) -> bool {
        self.iso_smoothing_changed
    }

    pub fn applied_show_bone_surface(&self) -> bool {
        self.show_bone_surface
    }

    pub fn show_bone_surface_changed(&self) -> bool {
        self.show_bone_surface_changed
    }

    pub fn applied_mr_bone_surface(&self) -> bool {
        self.mr_bone_surface
    }

    /// `true` when the MR bone estimate was toggled since the dialog opened.
    /// Unlike the CT bone toggle this forces an iso-surface rebuild, so it
    /// must only fire on a real change.
    pub fn mr_bone_surface_changed(&self) -> bool {
        self.mr_bone_surface_changed
    }

    pub fn applied_disable_splash(&self) -> bool {
        self.disable_splash
    }

    pub fn applied_download_store_layout(&self) -> StoreLayout {
        self.download_store_layout
    }

    pub fn applied_confirm_folder_drops(&self) -> bool {
        self.confirm_folder_drops
    }

    pub fn applied_tab_bar_position(&self) -> TabBarPosition {
        self.tab_bar_position
    }

    pub fn applied_series_overview_view(&self) -> OverviewViewMode {
        self.series_overview_view
    }

    pub fn applied_timeline_density(&self) -> Density {
        self.timeline_density
    }

    pub fn applied_cfind_charset(&self) -> CFindCharacterSet {
        self.cfind_charset
    }

    pub fn applied_query_checkin_secs(&self) -> u64 {
        self.query_checkin_secs
    }

    pub fn applied_webhook_bind_port(&self) -> u16 {
        self.webhook_bind_port
    }
}

/// Bytes as GB, for the cache stats line.
fn gb(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0 * 1024.0)
}
