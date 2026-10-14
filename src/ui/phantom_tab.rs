//! *Tools → Generate Phantom…* (plan-58 §6.1): the form that sets up a
//! synthetic head phantom and opens it in an MPR tab.

use egui::RichText;
use phantom::{Kernel, PhantomParams};

use crate::model::phantom::{GridPreset, PhantomRecipe};

/// Seeds the dice draws stay below this, so names like `PHANTOM^SEED_123456`
/// stay short. Any `u64` can still be typed in.
const DICE_SEEDS: u64 = 1_000_000;

/// Noise σ (HU) restored when noise is switched back on.
const DEFAULT_NOISE_HU: f32 = 4.0;

/// What the form asks the app to do.
pub enum PhantomRequest {
    /// Render the recipe into a new MPR tab.
    Preview(PhantomRecipe),
}

pub struct PhantomTab {
    pub recipe: PhantomRecipe,
    /// Noise σ to restore when the checkbox is switched back on.
    noise_sigma_when_on: f32,
    /// Outcome of the last recipe load or save.
    status: Option<Result<String, String>>,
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
            recipe,
            status: None,
        }
    }

    pub fn context_label(&self) -> String {
        format!("Phantom seed {}", self.recipe.seed())
    }

    pub fn show_inline(&mut self, ui: &mut egui::Ui) -> Option<PhantomRequest> {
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

                self.seed_row(ui);
                ui.add_space(4.0);
                egui::CollapsingHeader::new("Anatomy parameters")
                    .id_salt("phantom_anatomy")
                    .default_open(false)
                    .show(ui, |ui| anatomy_grid(ui, &mut self.recipe.anatomy));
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
                ui.add_space(4.0);
                ui.weak(format!(
                    "Anatomy v{} · recipe {}",
                    self.recipe.anatomy.version,
                    self.recipe.fingerprint()
                ));
            });
        request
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
                self.recipe.anatomy = PhantomParams::from_seed(seed);
                self.status = None;
            }
            let pristine = self.recipe.anatomy == PhantomParams::from_seed(seed);
            if ui
                .add_enabled(!pristine, egui::Button::new("Reset parameters"))
                .on_hover_text("Discard edited parameters and use the seed's values")
                .clicked()
            {
                self.recipe.anatomy = PhantomParams::from_seed(seed);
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
                ui.label("Grid");
                egui::ComboBox::from_id_salt("phantom_grid")
                    .selected_text(self.recipe.grid.label())
                    .show_ui(ui, |ui| {
                        for p in GridPreset::ALL {
                            ui.selectable_value(&mut self.recipe.grid, p, p.label());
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
                .map(|recipe| {
                    if recipe.ct.noise_sigma_hu > 0.0 {
                        self.noise_sigma_when_on = recipe.ct.noise_sigma_hu;
                    }
                    self.recipe = recipe;
                    format!("Loaded {}", path.display())
                }),
        );
    }

    fn save_recipe(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .set_file_name(format!("phantom_seed_{}.json", self.recipe.seed()))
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

fn kernel_label(k: Kernel) -> &'static str {
    match k {
        Kernel::Soft => "Soft (σ 0.7 mm)",
        Kernel::Standard => "Standard (σ 0.5 mm)",
        Kernel::Bone => "Bone (σ 0.3 mm)",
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
            row(ui, "Neck radius", &mut p.neck_radius_mm, 40.0..=75.0, " mm");
            row(
                ui,
                "Lowest slice (z)",
                &mut p.fov_inferior_mm,
                -250.0..=-80.0,
                " mm",
            );
        });
}
