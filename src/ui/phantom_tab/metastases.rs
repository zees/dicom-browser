//! The *Brain metastases* section of the phantom form (plan-60 §6).
//!
//! Placement runs on a worker thread whenever the anatomy or the lesion
//! settings change, one at a time: the form shows how many lesions fit and
//! the warnings before a preview, and "Convert to defined" copies what was
//! placed.

use std::sync::mpsc::{Receiver, TryRecvError};

use phantom::PhantomParams;
use phantom::anatomy::metastases::{DEFINED_DIAMETER_MM, MAX_COUNT, RANDOM_DIAMETER_MM};
use phantom::anatomy::{Lesion, Metastasis, MetastasisMode, place_lesions};

/// What placement made of one set of parameters.
struct Placement {
    params: PhantomParams,
    lesions: Vec<Lesion>,
    warnings: Vec<String>,
}

#[derive(Default)]
pub(super) struct MetastasisForm {
    /// The latest finished placement.
    placed: Option<Placement>,
    /// A placement under way.
    pending: Option<Receiver<Placement>>,
}

/// A change to apply once the widgets have let go of the parameters.
enum Action {
    Reroll,
    Convert,
    Add,
    Remove(usize),
}

impl MetastasisForm {
    /// Collect a finished placement and start one for `params` when the
    /// latest is for other parameters.
    pub(super) fn poll(&mut self, params: &PhantomParams, ctx: &egui::Context) {
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(p) => {
                    self.placed = Some(p);
                    self.pending = None;
                }
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => self.pending = None,
            }
        }
        if params.metastases.mode == MetastasisMode::None || self.is_current(params) {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let params = params.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let (lesions, warnings) = place_lesions(&params);
            let _ = tx.send(Placement {
                params,
                lesions,
                warnings,
            });
            ctx.request_repaint();
        });
        self.pending = Some(rx);
    }

    fn is_current(&self, params: &PhantomParams) -> bool {
        self.placed.as_ref().is_some_and(|p| p.params == *params)
    }

    /// The placement for `params`, if it is done.
    fn current(&self, params: &PhantomParams) -> Option<&Placement> {
        self.placed.as_ref().filter(|p| p.params == *params)
    }

    pub(super) fn show(&mut self, ui: &mut egui::Ui, p: &mut PhantomParams) {
        let mut action = None;
        let placed = self.current(p).is_some();
        let m = &mut p.metastases;
        ui.horizontal(|ui| {
            ui.radio_value(&mut m.mode, MetastasisMode::None, "None");
            ui.radio_value(&mut m.mode, MetastasisMode::Random, "Random");
            ui.radio_value(&mut m.mode, MetastasisMode::Defined, "Defined");
        });
        if m.mode == MetastasisMode::None {
            return;
        }
        egui::Grid::new("phantom_mets_common")
            .num_columns(2)
            .spacing([12.0, 4.0])
            .show(ui, |ui| {
                ui.label("Oedema");
                ui.add(
                    egui::DragValue::new(&mut m.edema_scale)
                        .range(0.0..=3.0)
                        .speed(0.01)
                        .max_decimals(2)
                        .suffix(" ×"),
                )
                .on_hover_text("Scales every lesion's oedema margin; 0 = no oedema");
                ui.end_row();
            });
        match m.mode {
            MetastasisMode::None => {}
            MetastasisMode::Random => {
                let r = &mut m.random;
                egui::Grid::new("phantom_mets_random")
                    .num_columns(2)
                    .spacing([12.0, 4.0])
                    .show(ui, |ui| {
                        ui.label("Count");
                        ui.add(egui::DragValue::new(&mut r.count).range(0..=MAX_COUNT));
                        ui.end_row();
                        ui.label("Diameter");
                        ui.horizontal(|ui| {
                            let max = r.max_diameter_mm;
                            ui.add(
                                egui::DragValue::new(&mut r.min_diameter_mm)
                                    .range(RANDOM_DIAMETER_MM.0..=max)
                                    .speed(0.1)
                                    .max_decimals(1),
                            );
                            ui.label("–");
                            let min = r.min_diameter_mm;
                            ui.add(
                                egui::DragValue::new(&mut r.max_diameter_mm)
                                    .range(min..=RANDOM_DIAMETER_MM.1)
                                    .speed(0.1)
                                    .max_decimals(1)
                                    .suffix(" mm"),
                            );
                        });
                        ui.end_row();
                    });
                ui.horizontal(|ui| {
                    if ui
                        .button("🎲 Reroll")
                        .on_hover_text("New positions and sizes; the anatomy stays")
                        .clicked()
                    {
                        action = Some(Action::Reroll);
                    }
                    if ui
                        .add_enabled(placed, egui::Button::new("Convert to defined"))
                        .on_hover_text(
                            "Copy the placed lesions into the defined list to adjust them",
                        )
                        .clicked()
                    {
                        action = Some(Action::Convert);
                    }
                });
            }
            MetastasisMode::Defined => {
                defined_table(ui, &mut m.defined, &mut action);
                if ui
                    .button("➕ Add lesion")
                    .on_hover_text("A 10 mm lesion in the left frontal white matter")
                    .clicked()
                {
                    action = Some(Action::Add);
                }
            }
        }
        match action {
            Some(Action::Reroll) => p.metastases.random.seed = super::random_seed(),
            Some(Action::Convert) => {
                if let Some(placed) = self.current(p) {
                    let defined = placed.lesions.iter().map(Lesion::to_defined).collect();
                    p.metastases.defined = defined;
                    p.metastases.mode = MetastasisMode::Defined;
                }
            }
            Some(Action::Add) => p.metastases.defined.push(Metastasis::default()),
            Some(Action::Remove(i)) => {
                p.metastases.defined.remove(i);
            }
            None => {}
        }
        self.status(ui, p);
    }

    /// "Placed 5 of 5" and the warnings, or that placement is under way.
    fn status(&self, ui: &mut egui::Ui, p: &PhantomParams) {
        let Some(placed) = self.current(p) else {
            ui.weak("Placing…");
            return;
        };
        // A shortfall comes as a warning of its own.
        if p.metastases.mode == MetastasisMode::Random && placed.warnings.is_empty() {
            ui.weak(format!(
                "Placed {} of {}",
                placed.lesions.len(),
                p.metastases.random.count
            ));
        }
        for w in &placed.warnings {
            ui.colored_label(ui.visuals().warn_fg_color, w);
        }
    }
}

/// One row per defined lesion: centre, diameter, haemorrhage, oedema.
fn defined_table(ui: &mut egui::Ui, defined: &mut [Metastasis], action: &mut Option<Action>) {
    if defined.is_empty() {
        ui.weak("No lesions yet.");
        return;
    }
    fn mm(v: &mut f32) -> egui::DragValue<'_> {
        egui::DragValue::new(v).speed(0.2).max_decimals(1)
    }
    egui::Grid::new("phantom_mets_defined")
        .num_columns(8)
        .spacing([6.0, 4.0])
        .striped(true)
        .show(ui, |ui| {
            for h in [
                "",
                "x (mm)",
                "y (mm)",
                "z (mm)",
                "Ø (mm)",
                "Haem.",
                "Oedema (mm)",
                "",
            ] {
                ui.weak(h);
            }
            ui.end_row();
            for (i, m) in defined.iter_mut().enumerate() {
                ui.label(format!("GTV{}", i + 1));
                for v in &mut m.center_mm {
                    ui.add(mm(v));
                }
                ui.add(mm(&mut m.diameter_mm).range(DEFINED_DIAMETER_MM.0..=DEFINED_DIAMETER_MM.1));
                ui.checkbox(&mut m.hemorrhagic, "")
                    .on_hover_text("Haemorrhagic: denser than tumour");
                ui.horizontal(|ui| {
                    let mut auto = m.edema_mm.is_none();
                    if ui
                        .checkbox(&mut auto, "auto")
                        .on_hover_text("Drawn as in random mode")
                        .changed()
                    {
                        m.edema_mm = if auto {
                            None
                        } else {
                            Some(m.diameter_mm / 2.0)
                        };
                    }
                    if let Some(e) = &mut m.edema_mm {
                        ui.add(mm(e).range(0.0..=60.0));
                    }
                });
                if ui.small_button("×").on_hover_text("Remove").clicked() {
                    *action = Some(Action::Remove(i));
                }
                ui.end_row();
            }
        });
}
