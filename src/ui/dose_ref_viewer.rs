//! In-pane tab that lists an RT Plan's dose references, the dose each receives
//! from the plan's beams, and (when a prescription is present) a comparison
//! against the Target Prescription Dose (300A,0026).

use egui::{Color32, Grid, RichText, ScrollArea};

use crate::model::{DoseReferenceEntry, DoseReferenceOverview};

const TEXT_SECONDARY: Color32 = Color32::from_rgb(205, 205, 205);
const TEXT_MUTED: Color32 = Color32::from_rgb(150, 150, 150);
const OK_COLOR: Color32 = Color32::from_rgb(120, 210, 120);
const WARN_COLOR: Color32 = Color32::from_rgb(230, 180, 80);

#[derive(Default)]
pub struct DoseRefViewer {
    pub overview: Option<DoseReferenceOverview>,
}

impl DoseRefViewer {
    pub fn show(&mut self, ui: &mut egui::Ui) {
        let Some(overview) = &self.overview else {
            ui.centered_and_justified(|ui| {
                ui.label(RichText::new("Loading…").italics().color(TEXT_MUTED));
            });
            return;
        };

        if overview.references.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.label(
                    RichText::new("No Dose References in this RT Plan.")
                        .italics()
                        .color(TEXT_MUTED),
                );
            });
            return;
        }

        ScrollArea::vertical()
            .id_salt("dose_ref_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_space(4.0);
                ui.heading(&overview.plan_label);
                ui.label(
                    RichText::new(format!("{} dose reference(s)", overview.references.len()))
                        .small()
                        .color(TEXT_MUTED),
                );
                ui.add_space(6.0);

                for (i, entry) in overview.references.iter().enumerate() {
                    draw_reference(ui, i, entry);
                    ui.add_space(8.0);
                }
            });
    }
}

fn draw_reference(ui: &mut egui::Ui, idx: usize, entry: &DoseReferenceEntry) {
    egui::Frame::group(ui.style())
        .stroke(egui::Stroke::new(1.0, Color32::from_gray(80)))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());

            // ── Title ──────────────────────────────────────────────────────────
            let title = if entry.description.is_empty() {
                format!("Dose Reference {}", entry.number)
            } else {
                format!("Dose Reference {} — {}", entry.number, entry.description)
            };
            ui.label(RichText::new(title).strong().size(15.0));

            // ── Tags row (type / structure / purpose / interpretation) ─────────
            let mut tags: Vec<String> = Vec::new();
            if !entry.ref_type.is_empty() {
                tags.push(entry.ref_type.clone());
            }
            if !entry.structure_type.is_empty() {
                tags.push(entry.structure_type.clone());
            }
            if !entry.dose_value_purpose.is_empty() {
                tags.push(format!("Purpose: {}", entry.dose_value_purpose));
            }
            if !entry.dose_value_interpretation.is_empty() {
                tags.push(format!(
                    "Interpretation: {}",
                    entry.dose_value_interpretation
                ));
            }
            if !tags.is_empty() {
                ui.label(
                    RichText::new(tags.join("   ·   "))
                        .small()
                        .color(TEXT_SECONDARY),
                );
            }

            // ── Identity / authored detail ─────────────────────────────────────
            if let Some(roi) = entry.referenced_roi_number {
                ui.label(
                    RichText::new(format!("Referenced ROI #{roi}"))
                        .small()
                        .color(TEXT_MUTED),
                );
            }
            if let Some([x, y, z]) = entry.point_coordinates {
                ui.label(
                    RichText::new(format!("Point: ({x:.2}, {y:.2}, {z:.2}) mm"))
                        .small()
                        .color(TEXT_MUTED),
                );
            }

            ui.add_space(4.0);

            // ── Calculated dose + prescription comparison ──────────────────────
            draw_dose_summary(ui, entry);

            // ── Per-beam breakdown ─────────────────────────────────────────────
            if !entry.contributions.is_empty() {
                ui.add_space(2.0);
                egui::CollapsingHeader::new(format!(
                    "Per-beam contributions ({})",
                    entry.contributions.len()
                ))
                .id_salt(("dose_ref_contrib", idx))
                .show(ui, |ui| draw_contributions(ui, idx, entry));
            }
        });
}

fn draw_dose_summary(ui: &mut egui::Ui, entry: &DoseReferenceEntry) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("Calculated dose:").color(TEXT_SECONDARY));
        ui.label(RichText::new(fmt_dose(entry.calculated_dose)).strong());
    });

    let is_target = entry.ref_type.eq_ignore_ascii_case("TARGET");
    match (
        is_target,
        entry.target_prescription_dose,
        entry.calculated_dose,
    ) {
        (true, Some(presc), Some(calc)) => {
            let delta = calc - presc;
            let pct = if presc != 0.0 {
                calc / presc * 100.0
            } else {
                0.0
            };
            // "Within prescription" when min/max bounds are present and satisfied;
            // otherwise fall back to a ±5 % tolerance around the prescription.
            let ok = within_bounds(calc, entry.target_min_dose, entry.target_max_dose)
                .unwrap_or((delta.abs() / presc.max(f32::EPSILON)) <= 0.05);
            let color = if ok { OK_COLOR } else { WARN_COLOR };
            ui.horizontal(|ui| {
                ui.label(RichText::new("Prescribed:").color(TEXT_SECONDARY));
                ui.label(RichText::new(fmt_gy(presc)).strong());
                ui.label(
                    RichText::new(format!("(Δ {:+.2} Gy · {:.1} %)", delta, pct)).color(color),
                );
            });
        }
        (true, Some(presc), None) => {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Prescribed:").color(TEXT_SECONDARY));
                ui.label(RichText::new(fmt_gy(presc)).strong());
            });
        }
        _ => {}
    }

    // Authored constraint values worth surfacing regardless of comparison.
    let mut extra: Vec<String> = Vec::new();
    if let Some(d) = entry.delivery_maximum_dose {
        extra.push(format!("Delivery max: {}", fmt_gy(d)));
    }
    if let Some(d) = entry.target_min_dose {
        extra.push(format!("Target min: {}", fmt_gy(d)));
    }
    if let Some(d) = entry.target_max_dose {
        extra.push(format!("Target max: {}", fmt_gy(d)));
    }
    if !extra.is_empty() {
        ui.label(
            RichText::new(extra.join("   ·   "))
                .small()
                .color(TEXT_MUTED),
        );
    }
}

fn draw_contributions(ui: &mut egui::Ui, idx: usize, entry: &DoseReferenceEntry) {
    Grid::new(("dose_ref_grid", idx))
        .striped(true)
        .num_columns(6)
        .spacing([14.0, 4.0])
        .show(ui, |ui| {
            for h in ["Beam", "Frac. group", "Fx", "Dose/fx", "Coeff", "Total"] {
                ui.label(RichText::new(h).small().strong().color(TEXT_SECONDARY));
            }
            ui.end_row();

            for c in &entry.contributions {
                let beam = if c.beam_name.is_empty() {
                    format!("#{}", c.beam_number)
                } else {
                    format!("{} (#{})", c.beam_name, c.beam_number)
                };
                ui.label(beam);
                ui.label(format!("#{}", c.fraction_group_number));
                ui.label(format!("{}", c.fractions));
                ui.label(fmt_gy(c.beam_dose_per_fraction));
                ui.label(format!("{:.3}", c.coefficient));
                ui.label(RichText::new(fmt_gy(c.dose_total)).strong());
                ui.end_row();
            }
        });
}

/// `Some(true/false)` when both bounds (or one of them) are present; `None` when
/// no bounds are authored.
fn within_bounds(value: f32, min: Option<f32>, max: Option<f32>) -> Option<bool> {
    if min.is_none() && max.is_none() {
        return None;
    }
    let lo_ok = min.is_none_or(|m| value >= m);
    let hi_ok = max.is_none_or(|m| value <= m);
    Some(lo_ok && hi_ok)
}

fn fmt_dose(v: Option<f32>) -> String {
    v.map(fmt_gy).unwrap_or_else(|| "—".to_owned())
}

fn fmt_gy(v: f32) -> String {
    format!("{v:.2} Gy")
}
