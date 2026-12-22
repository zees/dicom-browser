//! *Tools → Generate Phantom…* (plan-58 §6.1, plan-61 §8): the form that
//! sets up a synthetic phantom of one of the kinds, opens it in an MPR tab
//! and exports it as DICOM.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};

use egui::RichText;
use phantom::glam::Vec3;
use phantom::{Aabb, Grid, Kernel, Supersample};

use log::debug;

use crate::model::phantom::{
    ExportGeometry, ExportGrid, GridLayout, GridPreset, KindTag, MAX_CUSTOM_LENGTH_MM,
    MAX_NAME_FORM_CHARS, MIN_CUSTOM_SPACING_MM, PhantomDefinition, PhantomExportSettings,
    PhantomRecipe, StructureSetProfile,
};
use crate::model::phantom_structures::{ResolvedStructureSet, StructurePhantom};

mod cranial;
mod geometric;
mod metastases;
mod structures;

/// Seeds the dice draws stay below this, so names like `PHANTOM^SEED_123456`
/// stay short. Any `u64` can still be typed in.
const DICE_SEEDS: u64 = 1_000_000;

/// Noise σ (HU) restored when noise is switched back on.
const DEFAULT_NOISE_HU: f32 = 4.0;

/// What the form asks the app to do.
pub enum PhantomRequest {
    /// Render the recipe into a new MPR tab.
    Preview(Box<PhantomRecipe>),
    /// Render the recipe and write it as a DICOM CT series.
    Export(Box<PhantomExportRequest>),
    /// Find and read the structure set with this SOP Instance UID: a loaded
    /// recipe's source (plan-90 §2.2).
    FindSource(String),
}

/// What the phantom form does with a structure set read for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourcePurpose {
    /// *Create Phantom from Structure Set…*: a new recipe with the defaults.
    NewRecipe,
    /// The source of a recipe that has none attached (a loaded one).
    Attach,
}

use super::export_job::DestinationKind;
pub use super::export_job::{ExportDestination, ExportEvent};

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

enum ExportState {
    Idle,
    Running { label: String, fraction: f32 },
    Done(String),
    Failed(String),
}

pub struct PhantomTab {
    pub recipe: PhantomRecipe,
    /// The other kinds' recipes while another kind is shown, so switching
    /// back and forth loses no edits (plan-61 §8). Their names are unused:
    /// the name is shared.
    other_kinds: Vec<PhantomRecipe>,
    /// Noise σ to restore when the checkbox is switched back on.
    noise_sigma_when_on: f32,
    /// Outcome of the last recipe load or save.
    status: Option<Result<String, String>>,
    export: PhantomExportSettings,
    destination: DestinationKind,
    export_state: ExportState,
    export_rx: Option<Receiver<ExportEvent>>,
    export_cancel: Arc<AtomicBool>,
    cranial: cranial::CranialForm,
    geometric: geometric::GeometricForm,
    structures: structures::StructuresForm,
    /// A loaded recipe's source to look for, asked of the app next frame.
    find_source: Option<String>,
    /// The export's image grid as the form shows it, with what it was
    /// computed from; rebuilt when recipe or export grid change.
    export_grid_cache: Option<(String, Grid)>,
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
    /// A form for a cranial phantom with a random seed.
    pub fn new() -> Self {
        let recipe = PhantomRecipe::from_seed(random_seed());
        Self {
            noise_sigma_when_on: recipe.ct.noise_sigma_hu.max(DEFAULT_NOISE_HU),
            export: PhantomExportSettings::for_recipe(&recipe),
            recipe,
            other_kinds: Vec::new(),
            status: None,
            destination: DestinationKind::Folder,
            export_state: ExportState::Idle,
            export_rx: None,
            export_cancel: Arc::new(AtomicBool::new(false)),
            cranial: Default::default(),
            geometric: Default::default(),
            structures: Default::default(),
            find_source: None,
            export_grid_cache: None,
        }
    }

    /// A patient name or ID still at `before`, the recipe's defaults before
    /// a change, follows the recipe's defaults now; an edited one stays.
    fn follow_patient_defaults(&mut self, before: (String, String, String)) {
        if self.export.patient_name == before.0 {
            self.export.patient_name = self.recipe.default_patient_name();
        }
        if self.export.patient_id == before.1 {
            self.export.patient_id = self.recipe.default_patient_id();
        }
        if self.export.patient_sex == before.2 {
            self.export.patient_sex = self.recipe.default_patient_sex();
        }
    }

    /// Show `recipe` instead of the current one.
    fn replace_recipe(&mut self, recipe: PhantomRecipe) {
        if recipe.ct.noise_sigma_hu > 0.0 {
            self.noise_sigma_when_on = recipe.ct.noise_sigma_hu;
        }
        self.recipe = recipe;
    }

    /// Switch to another kind's seed. The metastases stay: they are not
    /// drawn from the seed.
    fn set_seed(&mut self, seed: u64) {
        let mut recipe = self.recipe.clone();
        if let Some(p) = recipe.cranial_mut() {
            *p = cranial::from_seed_keeping_metastases(seed, p);
        }
        self.replace_recipe(recipe);
    }

    /// Show the form of another kind: its last state in this tab, or its
    /// defaults. The name stays.
    fn switch_kind(&mut self, tag: KindTag) {
        if self.recipe.kind.tag() == tag {
            return;
        }
        let next = match self.other_kinds.iter().position(|r| r.kind.tag() == tag) {
            Some(i) => self.other_kinds.remove(i),
            None => match tag.new_recipe(random_seed()) {
                Some(r) => r,
                None => return,
            },
        };
        let next = PhantomRecipe {
            name: self.recipe.name.clone(),
            ..next
        };
        let current = self.recipe.clone();
        self.replace_recipe(next);
        self.other_kinds.push(current);
        self.status = None;
    }

    pub fn context_label(&self) -> String {
        self.recipe.title()
    }

    /// A structure set is being read for this form.
    pub fn reading_source(&mut self) {
        self.structures.reading = true;
        self.structures.error = None;
    }

    /// A structure set read for this form (plan-90 §2.1): a new recipe from
    /// it, or the source of the recipe waiting for it.
    pub fn source_ready(
        &mut self,
        purpose: SourcePurpose,
        result: Result<Arc<ResolvedStructureSet>, String>,
    ) {
        self.structures.reading = false;
        let resolved = match result {
            Ok(r) => r,
            Err(e) => {
                self.structures.error = Some(e);
                return;
            }
        };
        match purpose {
            SourcePurpose::NewRecipe => {
                let defaults = (
                    self.recipe.default_patient_name(),
                    self.recipe.default_patient_id(),
                    self.recipe.default_patient_sex(),
                );
                self.adopt(PhantomRecipe::structures(StructurePhantom::from_source(
                    resolved,
                )));
                self.follow_patient_defaults(defaults);
                self.status = None;
            }
            SourcePurpose::Attach => {
                // The shown recipe, or a stashed one, that waits for it.
                let waiting = std::iter::once(&mut self.recipe)
                    .chain(self.other_kinds.iter_mut())
                    .filter_map(|r| r.structures_mut())
                    .find(|s| {
                        s.resolved.is_none() && s.source.sop_instance_uid == resolved.sop_instance_uid
                    });
                match waiting {
                    Some(s) => {
                        if let Err(e) = s.attach(resolved) {
                            self.structures.error = Some(e);
                        }
                    }
                    None => debug!("[PHANTOM] no recipe waits for the structure set read"),
                }
            }
        }
    }

    pub fn show_inline(&mut self, ui: &mut egui::Ui) -> Option<PhantomRequest> {
        let defaults = (
            self.recipe.default_patient_name(),
            self.recipe.default_patient_id(),
            self.recipe.default_patient_sex(),
        );
        let request = self.show_form(ui);
        self.follow_patient_defaults(defaults);
        request
    }

    fn show_form(&mut self, ui: &mut egui::Ui) -> Option<PhantomRequest> {
        self.poll_export(ui.ctx());
        if let Some(p) = self.recipe.cranial() {
            self.cranial.poll(p, ui.ctx());
        }
        let mut request = self.find_source.take().map(PhantomRequest::FindSource);
        egui::ScrollArea::vertical()
            .id_salt("phantom_tab")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.strong("Generate Phantom");
                    if self.recipe.structures_part().is_some() {
                        ui.colored_label(
                            ui.visuals().warn_fg_color,
                            "Synthetic CT from a patient's structure set — not anonymous data",
                        );
                    } else {
                        ui.weak("Synthetic CT — not patient data");
                    }
                });
                ui.add_space(4.0);

                // Three sections, each saying what it is for: what the volume
                // holds, how it is rendered, and what an export writes.
                egui::CollapsingHeader::new(section_title(ui, "Phantom", ""))
                    .id_salt("phantom_section_phantom")
                    .default_open(true)
                    .show(ui, |ui| {
                        if let Some(r) = self.phantom_section(ui) {
                            request = Some(r);
                        }
                    });
                let ct = section_title(ui, "CT rendering", &self.ct_summary());
                egui::CollapsingHeader::new(ct)
                    .id_salt("phantom_section_ct")
                    .default_open(false)
                    .show(ui, |ui| {
                        ui.weak(
                            "How the phantom becomes CT voxels: the reference grid, \
                             sharpness, noise and partial volume. Preview and export \
                             both render this way.",
                        );
                        self.acquisition_grid(ui);
                    });

                ui.separator();
                let buildable = self
                    .recipe
                    .structures_part()
                    .is_none_or(|s| s.resolved.is_some());
                if ui
                    .add_enabled(
                        buildable,
                        egui::Button::new(RichText::new("▶ Preview").strong()),
                    )
                    .on_hover_text("Render the phantom and open it in a new viewer tab")
                    .on_disabled_hover_text("The source structure set is not available")
                    .clicked()
                {
                    request = Some(PhantomRequest::Preview(Box::new(self.recipe.clone())));
                }
                // The outcome of *Tools → Phantom Definition → Load/Save Recipe…*.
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
                egui::CollapsingHeader::new(section_title(ui, "Export DICOM", ""))
                    .id_salt("phantom_export")
                    .default_open(true)
                    .show(ui, |ui| {
                        ui.weak(
                            "What an export writes and where: the patient, the CT \
                             series and the objects that go with it.",
                        );
                        if let Some(r) = self.export_section(ui) {
                            request = Some(r);
                        }
                    });
                ui.add_space(4.0);
                ui.weak(format!(
                    "{} · recipe {}",
                    capitalized(&self.recipe.model_version()),
                    self.recipe.fingerprint()
                ));
            });
        request
    }

    /// *Phantom*: kind, name and the kind's own form.
    fn phantom_section(&mut self, ui: &mut egui::Ui) -> Option<PhantomRequest> {
        ui.weak(match self.recipe.kind.tag() {
            KindTag::Geometric => {
                "What the volume contains: a body and shapes you place, each with \
                 its CT value."
            }
            KindTag::Structures => {
                "What the volume contains: the structure set's External as the body, \
                 its ROIs as tissues or as ROIs only."
            }
            _ => {
                "What the volume contains: an anatomy drawn from the seed, which \
                 every parameter below can override."
            }
        });
        self.kind_row(ui);
        self.name_row(ui);
        let mut new_seed = None;
        if let Some(p) = self.recipe.cranial_mut() {
            new_seed = self.cranial.show(ui, p);
        }
        if let Some(g) = self.recipe.geometric_mut() {
            self.geometric.show(ui, g);
        }
        let mut request = None;
        let tissues = self.recipe.ct.tissues.clone();
        if let Some(s) = self.recipe.structures_mut() {
            request = self
                .structures
                .show(ui, s, &tissues)
                .map(|structures::Request::FindSource(uid)| PhantomRequest::FindSource(uid));
        }
        if let Some(seed) = new_seed {
            self.set_seed(seed);
            self.status = None;
        }
        request
    }

    /// The *CT rendering* settings in a line, for the collapsed header:
    /// "1 mm isotropic, Standard kernel, noise 4 HU σ, adaptive".
    fn ct_summary(&self) -> String {
        let ct = &self.recipe.ct;
        let kernel = kernel_label(ct.kernel)
            .split(' ')
            .next()
            .unwrap_or_default();
        let noise = if ct.noise_sigma_hu > 0.0 {
            format!("noise {} HU σ", ct.noise_sigma_hu)
        } else {
            "no noise".to_owned()
        };
        let partial = match ct.supersample {
            Supersample::Auto => "adaptive".to_owned(),
            Supersample::Regular(n) => format!("regular {n}³"),
        };
        format!(
            "{}, {kernel} kernel, {noise}, {partial}",
            self.recipe.grid.spacing_label()
        )
    }

    /// *Kind*: what to generate. A kind this build cannot make yet is shown
    /// disabled.
    fn kind_row(&mut self, ui: &mut egui::Ui) {
        let current = self.recipe.kind.tag();
        let mut chosen = None;
        ui.horizontal(|ui| {
            ui.label("Kind");
            for tag in KindTag::ALL {
                // A structure-based recipe needs a source: there is one only
                // when this form was given one.
                let available = tag.new_recipe(0).is_some()
                    || current == tag
                    || self.other_kinds.iter().any(|r| r.kind.tag() == tag);
                let response = ui
                    .add_enabled(
                        available,
                        egui::Button::selectable(current == tag, tag.label()),
                    )
                    .on_disabled_hover_text(match tag {
                        KindTag::Structures => {
                            "Made from an RT Structure Set: right-click one in the \
                             browser tree, Create Phantom from Structure Set…"
                        }
                        _ => "Not available yet",
                    });
                if response.clicked() {
                    chosen = Some(tag);
                }
            }
        });
        if let Some(tag) = chosen {
            self.switch_kind(tag);
        }
    }

    fn name_row(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("Name");
            let hint = PhantomRecipe {
                name: String::new(),
                ..self.recipe.clone()
            }
            .title();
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

    fn acquisition_grid(&mut self, ui: &mut egui::Ui) {
        form_grid("phantom_acquisition").show(ui, |ui| {
            ui.label("Internal grid");
            ui.horizontal(|ui| {
                let grid = &mut self.recipe.grid;
                let custom = matches!(grid, GridPreset::Custom { .. });
                egui::ComboBox::from_id_salt("phantom_grid")
                    .selected_text(if custom {
                        "Custom".to_owned()
                    } else {
                        grid.label()
                    })
                    .show_ui(ui, |ui| {
                        for p in GridPreset::ALL {
                            ui.selectable_value(grid, p, p.label());
                        }
                        if ui.selectable_label(custom, "Custom").clicked() && !custom {
                            *grid = GridPreset::Custom {
                                xy_mm: grid.pixel_mm(),
                                z_mm: grid.slice_mm(),
                            };
                        }
                    })
                    .response
                    .on_hover_text(
                        "Where the preview renders: the reference that exports \
                             are compared against. The exported CT has its own image \
                             grid (Export DICOM).",
                    );
                if let GridPreset::Custom { xy_mm, z_mm } = grid {
                    for (label, v) in [("pixel", xy_mm), ("slice", z_mm)] {
                        ui.label(label);
                        ui.add(
                            egui::DragValue::new(v)
                                .range(MIN_CUSTOM_SPACING_MM..=10.0)
                                .speed(0.05)
                                .max_decimals(3)
                                .suffix(" mm"),
                        );
                    }
                }
            });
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

            ui.label("Partial volume");
            ui.horizontal(|ui| {
                let ss = &mut self.recipe.ct.supersample;
                ui.radio_value(ss, Supersample::Auto, "Adaptive")
                    .on_hover_text(
                        "2 × 2 samples in-plane and as many through the slice as \
                             keep them about as dense, slightly jittered",
                    );
                let regular = matches!(ss, Supersample::Regular(_));
                if ui
                    .radio(regular, "Regular")
                    .on_hover_text(
                        "n³ samples on a regular lattice without jitter, as \
                             virtual-ct samples",
                    )
                    .clicked()
                    && !regular
                {
                    *ss = Supersample::Regular(4);
                }
                if let Supersample::Regular(n) = ss {
                    ui.add(
                        egui::DragValue::new(n)
                            .range(1..=8)
                            .prefix("n = ")
                            .suffix("³"),
                    );
                }
            });
            ui.end_row();
        });
    }

    /// *Tools → Phantom Definition → Load Recipe…*: a recipe of any kind,
    /// with its export settings.
    pub fn load_recipe(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Phantom recipe", &["json"])
            .pick_file()
        else {
            return;
        };
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) => {
                self.status = Some(Err(format!("Reading {}: {e}", path.display())));
                return;
            }
        };
        self.status = Some(PhantomDefinition::from_json(&text).map(|mut def| {
            let upgraded = def.recipe.upgrade_model();
            let now = def.recipe.model_version();
            // Its contours are not in it: look its source up (plan-90 §2.2).
            self.find_source = def
                .recipe
                .structures_part()
                .map(|s| s.source.sop_instance_uid.clone());
            self.structures.error = None;
            self.adopt(def.recipe);
            self.export = def.export;
            let mut msg = format!("Loaded {}.", path.display());
            if let Some(old) = upgraded {
                msg += &format!(
                    " It was made with v{old}; this version ({now}) \
                         builds a different phantom from it."
                );
            }
            msg
        }));
    }

    /// Show a loaded recipe; the current one goes to the stash when it is
    /// of another kind.
    fn adopt(&mut self, recipe: PhantomRecipe) {
        if recipe.kind.tag() != self.recipe.kind.tag() {
            let current = self.recipe.clone();
            self.other_kinds
                .retain(|r| r.kind.tag() != recipe.kind.tag());
            self.other_kinds.push(current);
        }
        self.replace_recipe(recipe);
    }

    /// *Tools → Phantom Definition → Save Recipe…*: the phantom and its
    /// export settings.
    pub fn save_recipe(&mut self) {
        let mut dialog = rfd::FileDialog::new();
        if self.recipe.structures_part().is_some() {
            // Plan-90 §2.3: say what of the patient's data goes in the file.
            dialog = dialog.set_title(
                "Save Recipe (it holds the source structure set's SOP Instance UID \
                 and ROI names)",
            );
        }
        let Some(path) = dialog
            .set_file_name(format!("{}.json", self.recipe.file_stem()))
            .add_filter("Phantom recipe", &["json"])
            .save_file()
        else {
            return;
        };
        let def = PhantomDefinition {
            recipe: self.recipe.clone(),
            export: self.export.clone(),
        };
        self.status = Some(
            std::fs::write(&path, def.to_json())
                .map(|_| format!("Saved {}", path.display()))
                .map_err(|e| format!("Writing {}: {e}", path.display())),
        );
    }
}

/// Width of the form's label column, so the separate grids line up.
const LABEL_COLUMN_WIDTH: f32 = 110.0;

/// A label–control grid of the form.
fn form_grid(id_salt: &str) -> egui::Grid {
    egui::Grid::new(id_salt)
        .num_columns(2)
        .spacing([12.0, 6.0])
        .min_col_width(LABEL_COLUMN_WIDTH)
}

/// A section's header text: its name in bold, then what it is set to.
fn section_title(ui: &egui::Ui, name: &str, summary: &str) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    let (style, font, align) = (
        ui.style(),
        egui::FontSelection::Default,
        egui::Align::Center,
    );
    RichText::new(name)
        .strong()
        .append_to(&mut job, style, font.clone(), align);
    if !summary.is_empty() {
        RichText::new(format!("   {summary}"))
            .weak()
            .append_to(&mut job, style, font, align);
    }
    job
}

/// A group heading inside a section, with what the group is for.
fn subsection(ui: &mut egui::Ui, name: &str, purpose: &str) {
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.strong(name);
        ui.weak(format!("— {purpose}"));
    });
}

/// "anatomy v6" → "Anatomy v6".
fn capitalized(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

impl PhantomTab {
    fn export_section(&mut self, ui: &mut egui::Ui) -> Option<PhantomRequest> {
        let running = matches!(self.export_state, ExportState::Running { .. });
        subsection(ui, "Patient", "Who the export is filed under");
        form_grid("phantom_export_patient").show(ui, |ui| {
            ui.label("Patient name");
            ui.text_edit_singleline(&mut self.export.patient_name);
            ui.end_row();
            ui.label("Patient ID");
            ui.text_edit_singleline(&mut self.export.patient_id);
            ui.end_row();
            ui.label("Patient sex");
            ui.horizontal(|ui| {
                for (value, label) in [("", "none"), ("M", "M"), ("F", "F"), ("O", "O")] {
                    if ui
                        .selectable_label(self.export.patient_sex == value, label)
                        .clicked()
                    {
                        self.export.patient_sex = value.to_owned();
                    }
                }
            });
            ui.end_row();
        });

        subsection(
            ui,
            "CT series",
            "The image grid and orientation of the exported slices; the phantom stays put",
        );
        form_grid("phantom_export_series").show(ui, |ui| {
            ui.label("Image grid");
            ui.horizontal(|ui| {
                let current = self.export_grid_now().clone();
                let custom = matches!(self.export.export_grid, ExportGrid::Custom { .. });
                let hover = match self.recipe.grid_layout() {
                    GridLayout::Anchored { fov_mm } => format!(
                        "The grid the exported CT is rendered on. The 512² presets \
                             cover a {fov_mm} mm field of view; their first slice lies on \
                             the internal grid's first plane."
                    ),
                    GridLayout::Centred => "The grid the exported CT is rendered on, \
                             centred on the body. The 512² presets have the internal \
                             grid's pixel spacing."
                        .to_owned(),
                };
                egui::ComboBox::from_id_salt("phantom_export_grid")
                    .selected_text(if custom {
                        "Custom".to_owned()
                    } else {
                        self.export_grid_label(self.export.export_grid)
                    })
                    .show_ui(ui, |ui| {
                        for g in ExportGrid::ALL {
                            let label = self.export_grid_label(g);
                            ui.selectable_value(&mut self.export.export_grid, g, label);
                        }
                        if ui
                            .selectable_label(custom, "Custom — 512², any spacing")
                            .clicked()
                            && !custom
                        {
                            // Start from the grid in use.
                            self.export.export_grid = ExportGrid::Custom {
                                pixel_mm: current.spacing[0],
                                slice_mm: current.spacing[2],
                                length_mm: current.nz() as f64 * current.spacing[2],
                            };
                        }
                    })
                    .response
                    .on_hover_text(hover);
                if let ExportGrid::Custom {
                    pixel_mm,
                    slice_mm,
                    length_mm,
                } = &mut self.export.export_grid
                {
                    for (label, v, max, hint) in [
                        ("pixel", pixel_mm, 10.0, "Pixel spacing; the matrix is 512²"),
                        ("slice", slice_mm, 20.0, "Slice spacing = slice thickness"),
                    ] {
                        ui.label(label);
                        ui.add(
                            egui::DragValue::new(v)
                                .range(MIN_CUSTOM_SPACING_MM..=max)
                                .speed(0.05)
                                .max_decimals(3)
                                .suffix(" mm"),
                        )
                        .on_hover_text(hint);
                    }
                    ui.label("length");
                    ui.add(
                        egui::DragValue::new(length_mm)
                            .range(1.0..=MAX_CUSTOM_LENGTH_MM)
                            .speed(1.0)
                            .max_decimals(1)
                            .suffix(" mm"),
                    )
                    .on_hover_text(
                        "Length of the stack along S–I: the slice count is \
                             length / slice, rounded. Ignored when tilted or \
                             sheared, which cover the phantom.",
                    );
                }
                let internal_mm = self.recipe.grid.slice_mm();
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
        });

        subsection(
            ui,
            "Objects",
            "What goes with the CT, in its frame of reference",
        );
        form_grid("phantom_export_objects").show(ui, |ui| {
            ui.label("Also write");
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.export.include_seg, "Segmentation (SEG)")
                    .on_hover_text("One segment per ROI, in the CT's geometry");
                ui.checkbox(&mut self.export.include_rtstruct, "RT Structure Set")
                    .on_hover_text("Contours for every ROI (profile below)");
                let has_targets = self.recipe.has_targets();
                ui.add_enabled(
                    has_targets && self.export.include_rtstruct,
                    egui::Checkbox::new(&mut self.export.include_rt_dose, "RT Plan + RT Dose"),
                )
                .on_hover_text(
                    "A plan without beams that prescribes its dose to every target \
                         (typed PTV), referencing the structure set, and an RT Dose on the \
                         internal grid holding that dose inside each target, 0 elsewhere",
                )
                .on_disabled_hover_text(if has_targets {
                    "Needs the RT Structure Set, which the plan references"
                } else {
                    "No target: give a shape a dose, or add metastases"
                });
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
                        ui.weak(format!("contours every {} mm", self.recipe.grid.slice_mm()));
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
        });

        egui::CollapsingHeader::new("Encoding")
            .id_salt("phantom_export_encoding")
            .default_open(false)
            .show(ui, |ui| {
                ui.weak("How the files are written; the defaults suit most readers.");
                form_grid("phantom_export_encoding_grid").show(ui, |ui| {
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
            });

        ui.add_space(4.0);
        form_grid("phantom_export_destination").show(ui, |ui| {
            ui.strong("Destination");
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
        });
        ui.weak(format!(
            "Image grid: {} — marked SyntheticData = YES, manufacturer IHERO",
            grid_summary(self.export_grid_now())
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
                request = Some(PhantomRequest::Export(Box::new(
                    self.start_export(destination),
                )));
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

    /// The grid the export's CT would be rendered on now. Building the
    /// phantom for its extent is cheap but not free, so it is cached.
    fn export_grid_now(&mut self) -> &Grid {
        let key = format!(
            "{} {:?} {}",
            self.recipe.fingerprint(),
            self.export.export_grid,
            self.export.geometry_key()
        );
        if self
            .export_grid_cache
            .as_ref()
            .is_none_or(|(k, _)| *k != key)
        {
            // Without a phantom to measure (a structure set not attached),
            // a 100 mm cube stands in until there is one.
            let bounds = self
                .recipe
                .bounds()
                .unwrap_or_else(|_| Aabb::around(Default::default(), Vec3::splat(50.0)));
            let grid = self.recipe.grids(&self.export, &bounds).1;
            self.export_grid_cache = Some((key, grid));
        }
        &self.export_grid_cache.as_ref().expect("just filled").1
    }

    /// The recipe's fingerprint, the grid its export would be rendered on
    /// now and a summary of that grid: what a preview of this recipe
    /// outlines.
    pub fn preview_export_grid(&mut self) -> (String, Grid, String) {
        let fingerprint = self.recipe.fingerprint();
        let grid = self.export_grid_now().clone();
        let mut summary = grid_summary(&grid);
        let geometry = self.export.geometry_label();
        if !geometry.is_empty() {
            summary += &format!(",{geometry}");
        }
        (fingerprint, grid, summary)
    }

    /// An export grid's label; the internal one names its spacing.
    fn export_grid_label(&self, grid: ExportGrid) -> String {
        match grid {
            ExportGrid::Internal => {
                format!("{} ({})", grid.label(), self.recipe.grid.spacing_label())
            }
            _ => grid.label().to_owned(),
        }
    }

    fn pick_destination(&self) -> Option<ExportDestination> {
        self.destination.pick(
            "Export phantom",
            &format!("{}.zip", self.recipe.file_stem()),
        )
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
                // The phantom export sends none.
                Ok(ExportEvent::Notice(_)) => {}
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

/// "512 × 512 × 120 voxels of 0.488 × 0.488 × 1 mm, 250 × 250 × 120 mm".
fn grid_summary(g: &Grid) -> String {
    let [nx, ny, nz] = g.dims;
    let [dx, dy, dz] = g.spacing;
    let mm = |v: f64| (v * 1000.0).round() / 1000.0;
    format!(
        "{nx} × {ny} × {nz} voxels of {} × {} × {} mm, {} × {} × {} mm",
        mm(dx),
        mm(dy),
        mm(dz),
        mm(nx as f64 * dx),
        mm(ny as f64 * dy),
        mm(nz as f64 * dz),
    )
}

fn kernel_label(k: Kernel) -> &'static str {
    match k {
        Kernel::Soft => "Soft (σ 0.7 mm)",
        Kernel::Standard => "Standard (σ 0.5 mm)",
        Kernel::Bone => "Bone (σ 0.3 mm)",
        Kernel::None => "None (no blur)",
    }
}

pub(super) fn random_seed() -> u64 {
    uuid::Uuid::new_v4().as_u64_pair().0 % DICE_SEEDS
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::phantom_structures::tests::source;

    fn resolved() -> Arc<ResolvedStructureSet> {
        Arc::new(ResolvedStructureSet::resolve(&source()).unwrap())
    }

    #[test]
    fn a_read_structure_set_becomes_the_shown_recipe() {
        let mut form = PhantomTab::new();
        let cranial = form.recipe.clone();
        form.reading_source();
        form.source_ready(SourcePurpose::NewRecipe, Ok(resolved()));
        assert!(!form.structures.reading);
        let s = form.recipe.structures_part().expect("a structures recipe");
        assert!(s.resolved.is_some());
        // The cranial one waits in the stash, and the kind can be switched
        // back and forth.
        assert_eq!(form.other_kinds, vec![cranial]);
        form.switch_kind(KindTag::Cranial);
        form.switch_kind(KindTag::Structures);
        assert!(form.recipe.structures_part().unwrap().resolved.is_some());
        // The export's patient follows the new recipe.
        assert_eq!(form.export.patient_id, form.recipe.default_patient_id());
    }

    #[test]
    fn a_loaded_recipe_gets_its_source_attached() {
        let mut form = PhantomTab::new();
        form.source_ready(SourcePurpose::NewRecipe, Ok(resolved()));
        let made = form.recipe.clone();
        // As after a load: the same recipe without its source.
        let def = PhantomDefinition {
            recipe: made.clone(),
            export: form.export.clone(),
        };
        let loaded = PhantomDefinition::from_json(&def.to_json()).unwrap().recipe;
        assert!(loaded.structures_part().unwrap().resolved.is_none());
        form.adopt(loaded);
        form.source_ready(SourcePurpose::Attach, Ok(resolved()));
        assert_eq!(form.recipe, made);
        assert!(form.structures.error.is_none());
    }

    #[test]
    fn a_changed_or_missing_source_is_reported() {
        let mut form = PhantomTab::new();
        form.source_ready(SourcePurpose::NewRecipe, Ok(resolved()));
        let s = form.recipe.structures_mut().unwrap();
        s.resolved = None;
        s.source.contour_hash ^= 1;
        form.source_ready(SourcePurpose::Attach, Ok(resolved()));
        assert!(form.recipe.structures_part().unwrap().resolved.is_none());
        assert!(form.structures.error.as_deref().unwrap().contains("changed"));

        form.reading_source();
        assert!(form.structures.error.is_none());
        form.source_ready(SourcePurpose::Attach, Err("not in the index".to_owned()));
        assert_eq!(form.structures.error.as_deref(), Some("not in the index"));
    }
}
