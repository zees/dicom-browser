//! The *Cranial* section of the phantom form: seed, head parameters and
//! brain metastases (plan-58 §6.1, plan-60 §6).

use phantom::PhantomParams;

use super::metastases::MetastasisForm;
use super::random_seed;

/// The cranial form's own state: the metastasis placement.
#[derive(Default)]
pub(super) struct CranialForm {
    metastases: MetastasisForm,
}

impl CranialForm {
    pub(super) fn poll(&mut self, p: &PhantomParams, ctx: &egui::Context) {
        self.metastases.poll(p, ctx);
    }

    /// Seed row, parameters and metastases. Returns the seed the user
    /// switched to, for the tab to apply (it also moves the patient
    /// defaults).
    pub(super) fn show(&mut self, ui: &mut egui::Ui, p: &mut PhantomParams) -> Option<u64> {
        let seed = seed_row(ui, p);
        ui.add_space(4.0);
        egui::CollapsingHeader::new("Anatomy parameters")
            .id_salt("phantom_anatomy")
            .default_open(false)
            .show(ui, |ui| anatomy_grid(ui, p));
        egui::CollapsingHeader::new("Brain metastases")
            .id_salt("phantom_metastases")
            .default_open(false)
            .show(ui, |ui| self.metastases.show(ui, p));
        seed
    }
}

/// The seed's anatomy with the metastases of `current`: they are not drawn
/// from the seed.
pub(super) fn from_seed_keeping_metastases(seed: u64, current: &PhantomParams) -> PhantomParams {
    PhantomParams {
        metastases: current.metastases.clone(),
        ..PhantomParams::from_seed(seed)
    }
}

/// Seed, dice and *Reset parameters*. Returns a new seed.
fn seed_row(ui: &mut egui::Ui, p: &mut PhantomParams) -> Option<u64> {
    let mut new_seed = None;
    ui.horizontal(|ui| {
        ui.label("Seed");
        let mut seed = p.seed;
        let changed = ui
            .add(egui::DragValue::new(&mut seed).speed(1.0))
            .on_hover_text("Every value of the anatomy is drawn from this seed")
            .changed();
        let rolled = ui.button("🎲").on_hover_text("New random seed").clicked();
        if rolled {
            seed = random_seed();
        }
        if changed || rolled {
            new_seed = Some(seed);
        }
        let pristine = *p == from_seed_keeping_metastases(p.seed, p);
        if ui
            .add_enabled(!pristine, egui::Button::new("Reset parameters"))
            .on_hover_text("Discard edited parameters and use the seed's values")
            .clicked()
        {
            *p = from_seed_keeping_metastases(p.seed, p);
        }
        if !pristine {
            ui.weak("(parameters edited)");
        }
    });
    new_seed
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
