use egui::{ComboBox, Grid};

use crate::config::{
    AppSettings, CFindCharacterSet, ContourDisplay, ImageInterpolation, IsoSurfaceSmoothing,
    LogLevel, TabBarPosition,
};

#[derive(PartialEq)]
enum Tab {
    General,
    Query,
    Image,
    Contour,
    ThreeD,
}

pub struct SettingsDialog {
    pub open: bool,
    active_tab: Tab,
    log_level: LogLevel,
    image_interpolation: ImageInterpolation,
    contour_display: ContourDisplay,
    show_contour_vertices: bool,
    iso_smoothing: IsoSurfaceSmoothing,
    show_bone_surface: bool,
    log_dir: std::path::PathBuf,
    dirty: bool,
    image_interpolation_changed: bool,
    contour_display_changed: bool,
    show_contour_vertices_changed: bool,
    iso_smoothing_changed: bool,
    show_bone_surface_changed: bool,
    disable_splash: bool,
    tab_bar_position: TabBarPosition,
    cfind_charset: CFindCharacterSet,
    /// Last valid parsed value; `query_timeout_text` is the editable buffer.
    query_timeout_secs: u64,
    query_timeout_text: String,
    /// Local port for the FHIR subscription webhook listener. `_text` is the
    /// editable buffer; `webhook_bind_port` holds the last valid parse.
    webhook_bind_port: u16,
    webhook_bind_port_text: String,
}

impl Default for SettingsDialog {
    fn default() -> Self {
        Self {
            open: false,
            active_tab: Tab::General,
            log_level: LogLevel::Info,
            image_interpolation: ImageInterpolation::Linear,
            contour_display: ContourDisplay::Smoothed,
            show_contour_vertices: false,
            iso_smoothing: IsoSurfaceSmoothing::default(),
            show_bone_surface: true,
            log_dir: crate::config::log_dir(),
            dirty: false,
            image_interpolation_changed: false,
            contour_display_changed: false,
            show_contour_vertices_changed: false,
            iso_smoothing_changed: false,
            show_bone_surface_changed: false,
            disable_splash: false,
            tab_bar_position: TabBarPosition::default(),
            cfind_charset: CFindCharacterSet::default(),
            query_timeout_secs: 10,
            query_timeout_text: "10".to_owned(),
            webhook_bind_port: 9090,
            webhook_bind_port_text: "9090".to_owned(),
        }
    }
}

impl SettingsDialog {
    pub fn open_with_settings(&mut self, s: &AppSettings) {
        self.disable_splash = s.disable_splash;
        self.tab_bar_position = s.tab_bar_position;
        self.log_level = s.log_level;
        self.image_interpolation = s.image_interpolation;
        self.contour_display = s.contour_display;
        self.show_contour_vertices = s.show_contour_vertices;
        self.iso_smoothing = s.iso_smoothing;
        self.show_bone_surface = s.show_bone_surface;
        self.cfind_charset = s.cfind_charset;
        self.query_timeout_secs = s.query_timeout_secs;
        self.query_timeout_text = s.query_timeout_secs.to_string();
        self.webhook_bind_port = s.webhook_bind_port;
        self.webhook_bind_port_text = s.webhook_bind_port.to_string();
        self.log_dir = crate::config::log_dir();
        self.dirty = false;
        self.image_interpolation_changed = false;
        self.contour_display_changed = false;
        self.show_contour_vertices_changed = false;
        self.iso_smoothing_changed = false;
        self.show_bone_surface_changed = false;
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
            .id(egui::Id::new("settings_dialog"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_size([400.0, 200.0])
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.active_tab, Tab::General, "General");
                    ui.selectable_value(&mut self.active_tab, Tab::Query, "Query");
                    ui.selectable_value(&mut self.active_tab, Tab::Image, "Image");
                    ui.selectable_value(&mut self.active_tab, Tab::Contour, "Contour");
                    ui.selectable_value(&mut self.active_tab, Tab::ThreeD, "3D");
                });
                ui.separator();
                ui.add_space(4.0);

                match self.active_tab {
                    Tab::General => self.show_general_tab(ui),
                    Tab::Query => self.show_query_tab(ui),
                    Tab::Image => self.show_image_tab(ui),
                    Tab::Contour => self.show_contour_tab(ui),
                    Tab::ThreeD => self.show_3d_tab(ui),
                }

                ui.add_space(4.0);
                ui.separator();
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(self.dirty, egui::Button::new("Apply"))
                        .clicked()
                    {
                        applied = true;
                        self.dirty = false;
                        self.open = false;
                    }
                    if ui.button("Close").clicked() {
                        self.open = false;
                    }
                });
                if self.dirty {
                    ui.add_space(2.0);
                    ui.label(
                        egui::RichText::new("Log level changes take effect on next startup.")
                            .small()
                            .italics(),
                    );
                }
            });

        self.open = open;
        applied
    }

    fn show_general_tab(&mut self, ui: &mut egui::Ui) {
        let before = self.disable_splash;
        ui.checkbox(&mut self.disable_splash, "Disable splash screen");
        if self.disable_splash != before {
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
            #[cfg(target_os = "linux")]
            let _ = std::process::Command::new("xdg-open")
                .arg(&self.log_dir)
                .spawn();
            #[cfg(target_os = "windows")]
            let _ = std::process::Command::new("explorer")
                .arg(&self.log_dir)
                .spawn();
            #[cfg(target_os = "macos")]
            let _ = std::process::Command::new("open")
                .arg(&self.log_dir)
                .spawn();
        }
    }

    fn show_query_tab(&mut self, ui: &mut egui::Ui) {
        Grid::new("settings_query_grid")
            .num_columns(2)
            .spacing([8.0, 6.0])
            .show(ui, |ui| {
                ui.label("Query time-out (s):");
                let before = self.query_timeout_text.clone();
                ui.add(
                    egui::TextEdit::singleline(&mut self.query_timeout_text).desired_width(60.0),
                );
                if self.query_timeout_text != before {
                    if let Ok(v) = self.query_timeout_text.trim().parse::<u64>() {
                        self.query_timeout_secs = v;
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
                "A query that runs longer than the time-out is cancelled on any backend, and \
                 you are asked to search for a specific patient name or ID. Use 0 to disable \
                 the time-out.",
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
            });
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
            });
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
                ui.checkbox(
                    &mut self.show_bone_surface,
                    "Show bone iso-surface (CT only)",
                );
                if self.show_bone_surface != before {
                    self.dirty = true;
                    self.show_bone_surface_changed = true;
                }
                ui.end_row();
            });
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

    pub fn applied_disable_splash(&self) -> bool {
        self.disable_splash
    }

    pub fn applied_tab_bar_position(&self) -> TabBarPosition {
        self.tab_bar_position
    }

    pub fn applied_cfind_charset(&self) -> CFindCharacterSet {
        self.cfind_charset
    }

    pub fn applied_query_timeout_secs(&self) -> u64 {
        self.query_timeout_secs
    }

    pub fn applied_webhook_bind_port(&self) -> u16 {
        self.webhook_bind_port
    }
}
