//! *Tools → Generate Phantom…* (plan-58 §6.1): the form that sets up a
//! synthetic head phantom, opens it in an MPR tab and exports it as DICOM.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};

use egui::RichText;
use phantom::{Kernel, PhantomParams};

use crate::model::phantom::{
    ExportGeometry, ExportGrid, GridPreset, MAX_NAME_FORM_CHARS, PhantomExportSettings,
    PhantomRecipe, StructureSetProfile, default_patient_id, default_patient_name,
};

mod metastases;

/// Seeds the dice draws stay below this, so names like `PHANTOM^SEED_123456`
/// stay short. Any `u64` can still be typed in.
const DICE_SEEDS: u64 = 1_000_000;

/// Noise σ (HU) restored when noise is switched back on.
const DEFAULT_NOISE_HU: f32 = 4.0;

/// What the form asks the app to do.
pub enum PhantomRequest {
    /// Render the recipe into a new MPR tab.
    Preview(PhantomRecipe),
    /// Render the recipe and write it as a DICOM CT series.
    Export(PhantomExportRequest),
}

/// Where an export goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExportDestination {
    Folder(PathBuf),
    Zip(PathBuf),
    /// The active browser tab's connection: a folder store, C-STORE or
    /// STOW-RS, whatever it is.
    ActiveConnection,
}

/// An export job, handed to the app (which owns the connections).
pub struct PhantomExportRequest {
    pub recipe: PhantomRecipe,
    pub settings: PhantomExportSettings,
    pub destination: ExportDestination,
    /// Progress back to this tab.
    pub reply: Sender<ExportEvent>,
    /// Set when the tab closes or a new export replaces this one.
    pub cancel: Arc<AtomicBool>,
}

/// Progress of an export, sent by the worker.
pub enum ExportEvent {
    Progress {
        label: String,
        fraction: f32,
    },
    Done {
        written: usize,
        failed: usize,
        location: String,
    },
    Failed(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DestinationKind {
    Folder,
    Zip,
    ActiveConnection,
}

enum ExportState {
    Idle,
    Running { label: String, fraction: f32 },
    Done(String),
    Failed(String),
}

pub struct PhantomTab {
    pub recipe: PhantomRecipe,
    /// Noise σ to restore when the checkbox is switched back on.
    noise_sigma_when_on: f32,
    /// Outcome of the last recipe load or save.
    status: Option<Result<String, String>>,
    export: PhantomExportSettings,
    destination: DestinationKind,
    export_state: ExportState,
    export_rx: Option<Receiver<ExportEvent>>,
    export_cancel: Arc<AtomicBool>,
    metastases: metastases::MetastasisForm,
}

impl Drop for PhantomTab {
    fn drop(&mut self) {
        // Closing the tab stops a running export.
        self.export_cancel.store(true, Ordering::Relaxed);
    }
}

impl Default for PhantomTab {
    fn default() -> Self {
        Self::new()
    }
}

impl PhantomTab {
    /// A form with a random seed.
    pub fn new() -> Self {
        let recipe = PhantomRecipe::from_seed(random_seed());
        Self {
            noise_sigma_when_on: recipe.ct.noise_sigma_hu.max(DEFAULT_NOISE_HU),
            export: PhantomExportSettings::for_seed(recipe.seed()),
            recipe,
            status: None,
            destination: DestinationKind::Folder,
            export_state: ExportState::Idle,
            export_rx: None,
            export_cancel: Arc::new(AtomicBool::new(false)),
            metastases: Default::default(),
        }
    }

    /// Switch to another seed's anatomy. A patient name or id still at the
    /// old seed's default follows the seed; an edited one stays. The
    /// metastases stay: they are not drawn from the seed.
    fn set_seed(&mut self, seed: u64) {
        let old = self.recipe.seed();
        if self.export.patient_name == default_patient_name(old) {
            self.export.patient_name = default_patient_name(seed);
        }
        if self.export.patient_id == default_patient_id(old) {
            self.export.patient_id = default_patient_id(seed);
        }
        self.recipe.anatomy = from_seed_keeping_metastases(seed, &self.recipe.anatomy);
    }

    pub fn context_label(&self) -> String {
        self.recipe.title()
    }

    pub fn show_inline(&mut self, ui: &mut egui::Ui) -> Option<PhantomRequest> {
        self.poll_export(ui.ctx());
        self.metastases.poll(&self.recipe.anatomy, ui.ctx());
        let mut request = None;
        egui::ScrollArea::vertical()
            .id_salt("phantom_tab")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.strong("Generate Phantom");
                    ui.weak("Synthetic head CT — not patient data");
                });
                ui.add_space(4.0);

                self.name_row(ui);
                self.seed_row(ui);
                ui.add_space(4.0);
                egui::CollapsingHeader::new("Anatomy parameters")
                    .id_salt("phantom_anatomy")
                    .default_open(false)
                    .show(ui, |ui| anatomy_grid(ui, &mut self.recipe.anatomy));
                egui::CollapsingHeader::new("Brain metastases")
                    .id_salt("phantom_metastases")
                    .default_open(false)
                    .show(ui, |ui| self.metastases.show(ui, &mut self.recipe.anatomy));
                ui.add_space(4.0);
                self.acquisition_grid(ui);

                ui.separator();
                ui.horizontal(|ui| {
                    if ui
                        .button(RichText::new("▶ Preview").strong())
                        .on_hover_text("Render the phantom and open it in a new viewer tab")
                        .clicked()
                    {
                        request = Some(PhantomRequest::Preview(self.recipe.clone()));
                    }
                    ui.separator();
                    if ui.button("Load recipe…").clicked() {
                        self.load_recipe();
                    }
                    if ui.button("Save recipe…").clicked() {
                        self.save_recipe();
                    }
                });
                match &self.status {
                    Some(Ok(msg)) => {
                        ui.weak(msg);
                    }
                    Some(Err(msg)) => {
                        ui.colored_label(ui.visuals().error_fg_color, msg);
                    }
                    None => {}
                }
                ui.add_space(6.0);
                egui::CollapsingHeader::new("Export DICOM")
                    .id_salt("phantom_export")
                    .default_open(true)
                    .show(ui, |ui| {
                        if let Some(r) = self.export_section(ui) {
                            request = Some(r);
                        }
                    });
                ui.add_space(4.0);
                ui.weak(format!(
                    "Anatomy v{} · recipe {}",
                    self.recipe.anatomy.version,
                    self.recipe.fingerprint()
                ));
            });
        request
    }

    fn name_row(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("Name");
            let hint = format!("Phantom seed {}", self.recipe.seed());
            ui.add(
                egui::TextEdit::singleline(&mut self.recipe.name)
                    .id_salt("phantom_name")
                    .hint_text(hint)
                    .char_limit(MAX_NAME_FORM_CHARS)
                    .desired_width(280.0),
            )
            .on_hover_text(
                "Optional. Shown on the viewer tab, written as the study and series \
                 descriptions of an export and saved with the recipe. It does not \
                 change the phantom.",
            );
        });
    }

    fn seed_row(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("Seed");
            let mut seed = self.recipe.seed();
            let changed = ui
                .add(egui::DragValue::new(&mut seed).speed(1.0))
                .on_hover_text("Every value of the anatomy is drawn from this seed")
                .changed();
            let rolled = ui.button("🎲").on_hover_text("New random seed").clicked();
            if rolled {
                seed = random_seed();
            }
            if changed || rolled {
                self.set_seed(seed);
                self.status = None;
            }
            let pristine =
                self.recipe.anatomy == from_seed_keeping_metastases(seed, &self.recipe.anatomy);
            if ui
                .add_enabled(!pristine, egui::Button::new("Reset parameters"))
                .on_hover_text("Discard edited parameters and use the seed's values")
                .clicked()
            {
                self.recipe.anatomy = from_seed_keeping_metastases(seed, &self.recipe.anatomy);
            }
            if !pristine {
                ui.weak("(parameters edited)");
            }
        });
    }

    fn acquisition_grid(&mut self, ui: &mut egui::Ui) {
        egui::Grid::new("phantom_acquisition")
            .num_columns(2)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                ui.label("Internal grid");
                egui::ComboBox::from_id_salt("phantom_grid")
                    .selected_text(self.recipe.grid.label())
                    .show_ui(ui, |ui| {
                        for p in GridPreset::ALL {
                            ui.selectable_value(&mut self.recipe.grid, p, p.label());
                        }
                    })
                    .response
                    .on_hover_text(
                        "Where the preview renders: the reference that exports \
                         are compared against. The exported CT has its own image \
                         grid (Export DICOM).",
                    );
                ui.end_row();

                ui.label("Kernel");
                egui::ComboBox::from_id_salt("phantom_kernel")
                    .selected_text(kernel_label(self.recipe.ct.kernel))
                    .show_ui(ui, |ui| {
                        for k in Kernel::ALL {
                            ui.selectable_value(&mut self.recipe.ct.kernel, k, kernel_label(k));
                        }
                    });
                ui.end_row();

                ui.label("Image noise");
                ui.horizontal(|ui| {
                    let sigma = &mut self.recipe.ct.noise_sigma_hu;
                    let mut on = *sigma > 0.0;
                    if ui.checkbox(&mut on, "").changed() {
                        if on {
                            *sigma = self.noise_sigma_when_on;
                        } else {
                            self.noise_sigma_when_on = *sigma;
                            *sigma = 0.0;
                        }
                    }
                    ui.add_enabled(
                        on,
                        egui::DragValue::new(sigma)
                            .range(0.5..=50.0)
                            .speed(0.1)
                            .suffix(" HU σ"),
                    );
                });
                ui.end_row();
            });
    }

    fn load_recipe(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Phantom recipe", &["json"])
            .pick_file()
        else {
            return;
        };
        self.status = Some(
            std::fs::read_to_string(&path)
                .map_err(|e| format!("Reading {}: {e}", path.display()))
                .and_then(|text| PhantomRecipe::from_json(&text))
                .map(|(mut recipe, legacy_grid)| {
                    if recipe.ct.noise_sigma_hu > 0.0 {
                        self.noise_sigma_when_on = recipe.ct.noise_sigma_hu;
                    }
                    let upgraded = recipe.upgrade_anatomy();
                    self.set_seed(recipe.seed());
                    self.recipe = recipe;
                    let mut msg = format!("Loaded {}.", path.display());
                    if let Some(grid) = legacy_grid {
                        self.export.export_grid = grid;
                        msg += &format!(
                            " Its grid is now the export image grid ({}); the \
                             internal grid is Preview.",
                            grid.label()
                        );
                    }
                    if let Some(old) = upgraded {
                        msg += &format!(
                            " It was made with anatomy v{old}; this version builds \
                             a different head from it."
                        );
                    }
                    msg
                }),
        );
    }

    fn save_recipe(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .set_file_name(format!("{}.json", self.recipe.file_stem()))
            .add_filter("Phantom recipe", &["json"])
            .save_file()
        else {
            return;
        };
        self.status = Some(
            std::fs::write(&path, self.recipe.to_json())
                .map(|_| format!("Saved {}", path.display()))
                .map_err(|e| format!("Writing {}: {e}", path.display())),
        );
    }
}

impl PhantomTab {
    fn export_section(&mut self, ui: &mut egui::Ui) -> Option<PhantomRequest> {
        let running = matches!(self.export_state, ExportState::Running { .. });
        egui::Grid::new("phantom_export_grid")
            .num_columns(2)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                ui.label("Patient name");
                ui.text_edit_singleline(&mut self.export.patient_name);
                ui.end_row();
                ui.label("Patient ID");
                ui.text_edit_singleline(&mut self.export.patient_id);
                ui.end_row();

                ui.label("Image grid");
                ui.horizontal(|ui| {
                    egui::ComboBox::from_id_salt("phantom_export_grid")
                        .selected_text(self.export_grid_label(self.export.export_grid))
                        .show_ui(ui, |ui| {
                            for g in ExportGrid::ALL {
                                let label = self.export_grid_label(g);
                                ui.selectable_value(&mut self.export.export_grid, g, label);
                            }
                        })
                        .response
                        .on_hover_text(
                            "The grid the exported CT is rendered on. The 512² \
                             presets cover a 250 mm field of view; their first \
                             slice lies on the internal grid's first plane.",
                        );
                    let internal_mm = self.recipe.grid.spacing_mm();
                    // A tilted stack crosses the internal planes on purpose.
                    if self.export.turn().is_none()
                        && !self
                            .export
                            .export_grid
                            .slices_on_internal_planes(internal_mm)
                    {
                        ui.colored_label(
                            ui.visuals().warn_fg_color,
                            format!(
                                "⚠ slice spacing is not a multiple of the internal \
                                 {internal_mm} mm: slice centres miss the internal planes"
                            ),
                        );
                    }
                });
                ui.end_row();

                ui.label("Geometry");
                ui.horizontal(|ui| {
                    let geometry = &mut self.export.geometry;
                    ui.radio_value(geometry, ExportGeometry::Axial, "Axial")
                        .on_hover_text("Axis-aligned slices");
                    ui.radio_value(geometry, ExportGeometry::Tilted, "Tilted")
                        .on_hover_text(
                            "An orthogonal stack in a rotated orientation (oblique \
                             IOP), turned about the head's centre. Rotation about the \
                             patient L–R, A–P and S–I axes, applied in that order. A \
                             512² preset keeps its 250 mm field of view, so a large \
                             angle can cut off part of the head.",
                        );
                    ui.radio_value(geometry, ExportGeometry::Sheared, "Sheared (gantry tilt)")
                        .on_hover_text(
                            "A gantry-tilted CT: the image planes tilt about L–R, but \
                             the slices advance along S–I (the table feed), so the stack \
                             is sheared and not along the plane normal. \
                             GantryDetectorTilt is written. The viewer stacks slices \
                             along the normal and does not show such a stack correctly \
                             yet.",
                        );
                    if self.export.geometry == ExportGeometry::Sheared {
                        ui.add(
                            egui::DragValue::new(&mut self.export.gantry_tilt_deg)
                                .range(-30.0..=30.0)
                                .speed(0.5)
                                .max_decimals(2)
                                .suffix("°"),
                        );
                    }
                    if self.export.geometry == ExportGeometry::Tilted {
                        for (axis, deg) in ["L–R", "A–P", "S–I"]
                            .into_iter()
                            .zip(self.export.tilt_deg.iter_mut())
                        {
                            ui.label(axis);
                            ui.add(
                                egui::DragValue::new(deg)
                                    .range(-90.0..=90.0)
                                    .speed(0.5)
                                    .max_decimals(2)
                                    .suffix("°"),
                            );
                        }
                    }
                });
                ui.end_row();

                ui.label("Destination");
                ui.horizontal(|ui| {
                    ui.radio_value(&mut self.destination, DestinationKind::Folder, "Folder…");
                    ui.radio_value(&mut self.destination, DestinationKind::Zip, "Zip file…");
                    ui.radio_value(
                        &mut self.destination,
                        DestinationKind::ActiveConnection,
                        "Active connection",
                    )
                    .on_hover_text(
                        "Store into the connection of the active browser tab \
                         (folder, C-STORE or STOW-RS)",
                    );
                });
                ui.end_row();

                ui.label("Also write");
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.export.include_seg, "Segmentation (SEG)")
                        .on_hover_text("One segment per ROI, in the CT's geometry");
                    ui.checkbox(&mut self.export.include_rtstruct, "RT Structure Set")
                        .on_hover_text("Contours for every ROI (profile below)");
                });
                ui.end_row();

                ui.label("RT Structure Set");
                ui.add_enabled_ui(self.export.include_rtstruct, |ui| {
                    ui.horizontal(|ui| {
                        let profile = &mut self.export.rtstruct_profile;
                        ui.radio_value(profile, StructureSetProfile::Brto, "BRTO")
                            .on_hover_text("Contours on the CT slices, each referencing its image");
                        ui.radio_value(profile, StructureSetProfile::Hdss, "HDSS")
                            .on_hover_text(
                                "High-definition: contours on the internal grid's planes \
                                 (the structures the preview shows), described by Source \
                                 Pixel Planes, without image references. A coarse CT then \
                                 carries fine contours.",
                            );
                        if *profile == StructureSetProfile::Hdss {
                            ui.weak(format!(
                                "contours every {} mm",
                                self.recipe.grid.spacing_mm()
                            ));
                        }
                    });
                });
                ui.end_row();

                ui.label("Holes");
                ui.add_enabled(
                    self.export.include_rtstruct,
                    egui::Checkbox::new(
                        &mut self.export.flag_xor_holes,
                        "Type contours of ROIs with holes CLOSEDPLANAR_XOR",
                    ),
                )
                .on_hover_text(
                    "Off (recommended): holes are nested CLOSED_PLANAR contours, \
                     which every consumer reads. CLOSEDPLANAR_XOR is a late addition \
                     to the standard that most consumers do not support yet.",
                );
                ui.end_row();

                ui.label("Pixel data");
                ui.horizontal(|ui| {
                    ui.radio_value(
                        &mut self.export.signed_pixels,
                        false,
                        "Unsigned, intercept −1024",
                    )
                    .on_hover_text("The most common CT encoding");
                    ui.radio_value(&mut self.export.signed_pixels, true, "Signed, intercept 0");
                });
                ui.end_row();

                ui.label("UIDs");
                ui.checkbox(
                    &mut self.export.deterministic_uids,
                    "Same UIDs on every export of this recipe",
                )
                .on_hover_text(
                    "For test fixtures: the same settings always write the same \
                     series and instance UIDs. Off: every export adds new series. \
                     Study and frame of reference are the same for every export \
                     of this phantom either way.",
                );
                ui.end_row();
            });
        ui.weak(format!(
            "Image grid: {} — marked SyntheticData = YES, manufacturer IHERO",
            self.export_grid_label(self.export.export_grid)
        ));

        let mut request = None;
        ui.horizontal(|ui| {
            let ready = !self.export.patient_name.trim().is_empty()
                && !self.export.patient_id.trim().is_empty();
            if ui
                .add_enabled(!running && ready, egui::Button::new("💾 Export…"))
                .on_disabled_hover_text(if running {
                    "An export is running"
                } else {
                    "Patient name and ID are required"
                })
                .clicked()
                && let Some(destination) = self.pick_destination()
            {
                request = Some(PhantomRequest::Export(self.start_export(destination)));
            }
            if running && ui.button("Cancel").clicked() {
                self.export_cancel.store(true, Ordering::Relaxed);
                self.export_rx = None;
                self.export_state = ExportState::Failed("Export cancelled.".to_owned());
            }
        });
        match &self.export_state {
            ExportState::Idle => {}
            ExportState::Running { label, fraction } => {
                ui.add(
                    egui::ProgressBar::new(*fraction)
                        .text(format!("{label}… {:.0} %", fraction * 100.0))
                        .animate(true),
                );
            }
            ExportState::Done(msg) => {
                ui.label(format!("✔ {msg}"));
            }
            ExportState::Failed(msg) => {
                ui.colored_label(ui.visuals().error_fg_color, msg);
            }
        }
        request
    }

    /// An export grid's label; the internal one names its spacing.
    fn export_grid_label(&self, grid: ExportGrid) -> String {
        match grid {
            ExportGrid::Internal => format!(
                "{} ({} mm isotropic)",
                grid.label(),
                self.recipe.grid.spacing_mm()
            ),
            _ => grid.label().to_owned(),
        }
    }

    fn pick_destination(&self) -> Option<ExportDestination> {
        match self.destination {
            DestinationKind::Folder => rfd::FileDialog::new()
                .set_title("Export phantom into folder")
                .pick_folder()
                .map(ExportDestination::Folder),
            DestinationKind::Zip => rfd::FileDialog::new()
                .set_file_name(format!("{}.zip", self.recipe.file_stem()))
                .add_filter("Zip archive", &["zip"])
                .save_file()
                .map(ExportDestination::Zip),
            DestinationKind::ActiveConnection => Some(ExportDestination::ActiveConnection),
        }
    }

    fn start_export(&mut self, destination: ExportDestination) -> PhantomExportRequest {
        // A fresh flag per export: cancelling one never reaches the next.
        self.export_cancel.store(true, Ordering::Relaxed);
        self.export_cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();
        self.export_rx = Some(rx);
        self.export_state = ExportState::Running {
            label: "Starting".to_owned(),
            fraction: 0.0,
        };
        PhantomExportRequest {
            recipe: self.recipe.clone(),
            settings: self.export.clone(),
            destination,
            reply: tx,
            cancel: Arc::clone(&self.export_cancel),
        }
    }

    fn poll_export(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.export_rx else {
            return;
        };
        let mut finished = false;
        loop {
            match rx.try_recv() {
                Ok(ExportEvent::Progress { label, fraction }) => {
                    self.export_state = ExportState::Running { label, fraction };
                }
                Ok(ExportEvent::Done {
                    written,
                    failed,
                    location,
                }) => {
                    self.export_state = ExportState::Done(if failed == 0 {
                        format!("{written} instances written to {location}")
                    } else {
                        format!("{written} instances written to {location}, {failed} failed")
                    });
                    finished = true;
                }
                Ok(ExportEvent::Failed(e)) => {
                    self.export_state = ExportState::Failed(format!("Export failed: {e}"));
                    finished = true;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    if matches!(self.export_state, ExportState::Running { .. }) {
                        self.export_state =
                            ExportState::Failed("Export stopped unexpectedly.".to_owned());
                    }
                    finished = true;
                    break;
                }
            }
        }
        if finished {
            self.export_rx = None;
        } else {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }
}

fn kernel_label(k: Kernel) -> &'static str {
    match k {
        Kernel::Soft => "Soft (σ 0.7 mm)",
        Kernel::Standard => "Standard (σ 0.5 mm)",
        Kernel::Bone => "Bone (σ 0.3 mm)",
    }
}

/// The seed's anatomy with the metastases of `current`.
fn from_seed_keeping_metastases(seed: u64, current: &PhantomParams) -> PhantomParams {
    PhantomParams {
        metastases: current.metastases.clone(),
        ..PhantomParams::from_seed(seed)
    }
}

fn random_seed() -> u64 {
    uuid::Uuid::new_v4().as_u64_pair().0 % DICE_SEEDS
}

/// One editable row per anatomy parameter.
fn anatomy_grid(ui: &mut egui::Ui, p: &mut PhantomParams) {
    fn row(
        ui: &mut egui::Ui,
        label: &str,
        value: &mut f32,
        range: std::ops::RangeInclusive<f32>,
        suffix: &str,
    ) {
        ui.label(label);
        let span = range.end() - range.start();
        ui.add(
            egui::DragValue::new(value)
                .range(range)
                .speed(span / 300.0)
                .max_decimals(2)
                .suffix(suffix),
        );
        ui.end_row();
    }
    egui::Grid::new("phantom_anatomy_grid")
        .num_columns(2)
        .spacing([12.0, 4.0])
        .striped(true)
        .show(ui, |ui| {
            let [lr, ap, si] = &mut p.head_scale;
            row(ui, "Head width (L–R)", lr, 0.85..=1.15, " ×");
            row(ui, "Head length (A–P)", ap, 0.85..=1.15, " ×");
            row(ui, "Head height (S–I)", si, 0.85..=1.15, " ×");
            row(
                ui,
                "Skull thickness",
                &mut p.skull_thickness_mm,
                3.0..=12.0,
                " mm",
            );
            row(ui, "Diploë fraction", &mut p.diploe_fraction, 0.2..=0.7, "");
            row(
                ui,
                "Scalp thickness",
                &mut p.scalp_thickness_mm,
                2.0..=12.0,
                " mm",
            );
            row(ui, "CSF layer", &mut p.csf_gap_mm, 0.5..=6.0, " mm");
            row(
                ui,
                "Cortex thickness",
                &mut p.cortex_thickness_mm,
                1.5..=4.5,
                " mm",
            );
            let c = &mut p.cortex;
            row(
                ui,
                "Gyral period",
                &mut c.gyral_period_mm,
                8.0..=30.0,
                " mm",
            );
            row(
                ui,
                "Sulcal depth",
                &mut c.sulcal_depth_mm,
                5.0..=20.0,
                " mm",
            );
            // The fundus keeps its share of the surface width.
            let [surface, fundus] = &mut c.sulcal_halfwidth_mm;
            let ratio = if *surface > 0.0 {
                *fundus / *surface
            } else {
                0.4
            };
            let before = *surface;
            row(ui, "Sulcal width (half)", surface, 0.3..=3.0, " mm");
            if *surface != before {
                *fundus = *surface * ratio;
            }
            row(
                ui,
                "Sylvian fissure depth",
                &mut c.sylvian_depth_mm,
                15.0..=35.0,
                " mm",
            );
            row(
                ui,
                "Cerebellar folia period",
                &mut c.folia_period_mm,
                2.0..=6.0,
                " mm",
            );
            row(
                ui,
                "Ventricle size",
                &mut p.ventricle_scale,
                0.5..=2.5,
                " ×",
            );
            row(
                ui,
                "Globe diameter",
                &mut p.globe_diameter_mm,
                20.0..=28.0,
                " mm",
            );
            row(
                ui,
                "Eye distance",
                &mut p.interocular_mm,
                50.0..=75.0,
                " mm",
            );
            row(
                ui,
                "Face soft tissue",
                &mut p.face_soft_tissue_mm,
                4.0..=20.0,
                " mm",
            );
            row(ui, "Nose length", &mut p.nose_length_mm, 35.0..=65.0, " mm");
            row(
                ui,
                "Nose projection",
                &mut p.nose_projection_mm,
                12.0..=32.0,
                " mm",
            );
            row(
                ui,
                "Frontal sinus (0 = none)",
                &mut p.frontal_sinus_scale,
                0.0..=1.5,
                " ×",
            );
            row(
                ui,
                "Maxillary sinuses",
                &mut p.maxillary_sinus_scale,
                0.7..=1.3,
                " ×",
            );
            row(
                ui,
                "Jaw half-width",
                &mut p.mandible_width_mm,
                40.0..=56.0,
                " mm",
            );
            row(ui, "Ear length", &mut p.ear_length_mm, 48.0..=75.0, " mm");
            row(
                ui,
                "Ear protrusion",
                &mut p.ear_protrusion_deg,
                5.0..=45.0,
                "°",
            );
            ui.label("Missing teeth");
            ui.horizontal(|ui| {
                ui.label(p.missing_teeth.count_ones().to_string());
                if p.missing_teeth != 0 && ui.small_button("Restore all").clicked() {
                    p.missing_teeth = 0;
                }
            });
            ui.end_row();
            row(ui, "Neck radius", &mut p.neck_radius_mm, 42.0..=66.0, " mm");
            row(ui, "Thyroid", &mut p.thyroid_scale, 0.6..=1.6, " ×");
            row(ui, "Parotids", &mut p.parotid_scale, 0.7..=1.3, " ×");
            row(
                ui,
                "Jugular veins, right / left",
                &mut p.jugular_ratio,
                0.6..=1.8,
                " ×",
            );
            row(
                ui,
                "Lowest slice (z)",
                &mut p.fov_inferior_mm,
                -250.0..=-80.0,
                " mm",
            );
        });
}
