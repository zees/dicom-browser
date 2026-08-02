//! In-pane tab that lists an RT Plan's dose references, the dose each receives
//! from the plan's beams, and (when a prescription is present) a comparison
//! against the Target Prescription Dose (300A,0026).
//!
//! When the plan authors Dose Value Purpose (300A,061D), the references are laid
//! out as a grid instead of a flat list: one column per purpose (Tracking, QA,
//! then N/A for everything else), and one row per
//! (Dose Reference Description, Dose Reference Type) — so the TRACKING and QA
//! variants of the same reference sit side by side.

use egui::{Color32, Grid, RichText, ScrollArea};

use crate::model::{DoseReferenceEntry, DoseReferenceOverview};

const TEXT_SECONDARY: Color32 = Color32::from_rgb(205, 205, 205);
const TEXT_MUTED: Color32 = Color32::from_rgb(150, 150, 150);
const OK_COLOR: Color32 = Color32::from_rgb(120, 210, 120);
const WARN_COLOR: Color32 = Color32::from_rgb(230, 180, 80);

/// A column of the purpose grid. Anything that is neither TRACKING nor QA —
/// including an absent purpose — folds into [`PurposeColumn::Unspecified`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PurposeColumn {
    Tracking,
    Qa,
    Unspecified,
}

/// Left-to-right column order.
const PURPOSE_ORDER: [PurposeColumn; 3] = [
    PurposeColumn::Tracking,
    PurposeColumn::Qa,
    PurposeColumn::Unspecified,
];

impl PurposeColumn {
    fn label(self) -> &'static str {
        match self {
            PurposeColumn::Tracking => "Tracking",
            PurposeColumn::Qa => "QA",
            PurposeColumn::Unspecified => "N/A",
        }
    }

    fn classify(purpose: &str) -> Self {
        let p = purpose.trim();
        if p.eq_ignore_ascii_case("TRACKING") {
            PurposeColumn::Tracking
        } else if p.eq_ignore_ascii_case("QA") {
            PurposeColumn::Qa
        } else {
            PurposeColumn::Unspecified
        }
    }
}

/// Grid of references: `columns` are the non-empty purposes in [`PURPOSE_ORDER`],
/// `rows[r][c]` indexes into `DoseReferenceOverview::references`.
struct PurposeLayout {
    columns: Vec<PurposeColumn>,
    rows: Vec<Vec<Option<usize>>>,
}

/// Builds the purpose grid, or `None` when no reference carries a TRACKING/QA
/// purpose — in that case the caller keeps the flat single-column list.
fn build_layout(refs: &[DoseReferenceEntry]) -> Option<PurposeLayout> {
    let columns: Vec<PurposeColumn> = PURPOSE_ORDER
        .iter()
        .copied()
        .filter(|col| {
            refs.iter()
                .any(|e| PurposeColumn::classify(&e.dose_value_purpose) == *col)
        })
        .collect();
    if !columns
        .iter()
        .any(|c| matches!(c, PurposeColumn::Tracking | PurposeColumn::Qa))
    {
        return None;
    }

    /// Row key (description, type) paired with the row's cells.
    type KeyedRow = ((String, String), Vec<Option<usize>>);

    // Row key: description + type, compared leniently (trimmed, case-insensitive).
    let mut rows: Vec<KeyedRow> = Vec::new();
    for (i, entry) in refs.iter().enumerate() {
        let col = columns
            .iter()
            .position(|c| *c == PurposeColumn::classify(&entry.dose_value_purpose))
            .expect("every classified purpose has a column");
        let key = (
            entry.description.trim().to_ascii_uppercase(),
            entry.ref_type.trim().to_ascii_uppercase(),
        );
        // Reuse a matching row only if its slot for this purpose is still free;
        // a genuine duplicate (same description + type + purpose) starts a new row.
        match rows
            .iter_mut()
            .find(|(k, cells)| *k == key && cells[col].is_none())
        {
            Some((_, cells)) => cells[col] = Some(i),
            None => {
                let mut cells = vec![None; columns.len()];
                cells[col] = Some(i);
                rows.push((key, cells));
            }
        }
    }

    Some(PurposeLayout {
        columns,
        rows: rows.into_iter().map(|(_, cells)| cells).collect(),
    })
}

#[derive(Default)]
pub struct DoseRefViewer {
    pub overview: Option<DoseReferenceOverview>,
    /// Per-row card height of the purpose grid, measured on the previous frame so
    /// every card in a row can be padded to the tallest one. Immediate mode gives
    /// us no other way to know a sibling's height before laying it out.
    row_heights: Vec<f32>,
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

                match build_layout(&overview.references) {
                    Some(layout) => draw_purpose_grid(ui, overview, &layout, &mut self.row_heights),
                    None => {
                        for (i, entry) in overview.references.iter().enumerate() {
                            draw_reference(ui, i, entry, true, 0.0);
                            ui.add_space(8.0);
                        }
                    }
                }
            });
    }
}

fn draw_purpose_grid(
    ui: &mut egui::Ui,
    overview: &DoseReferenceOverview,
    layout: &PurposeLayout,
    row_heights: &mut Vec<f32>,
) {
    let n = layout.columns.len();
    if row_heights.len() != layout.rows.len() {
        row_heights.clear();
        row_heights.resize(layout.rows.len(), 0.0);
    }

    ui.columns(n, |cols| {
        for (ci, col) in layout.columns.iter().enumerate() {
            cols[ci].label(RichText::new(col.label()).strong().color(TEXT_SECONDARY));
            cols[ci].separator();
        }
    });

    for (ri, row) in layout.rows.iter().enumerate() {
        // Cards are padded to the row's height as measured on the previous frame;
        // `natural` re-measures the unpadded height so a card that shrinks (e.g.
        // the contributions table collapsing again) lets the row shrink with it.
        let target = row_heights[ri];
        let mut natural: f32 = 0.0;
        ui.columns(n, |cols| {
            for (ci, cell) in row.iter().enumerate() {
                if let Some(idx) = *cell {
                    // Purpose is already the column header — don't repeat it per card.
                    let h = draw_reference(
                        &mut cols[ci],
                        idx,
                        &overview.references[idx],
                        false,
                        target,
                    );
                    natural = natural.max(h);
                }
            }
        });
        if (natural - target).abs() > 0.5 {
            row_heights[ri] = natural;
            ui.ctx().request_repaint();
        }
        ui.add_space(8.0);
    }
}

/// Draws one reference card and returns the height its content occupied *before*
/// being padded out to `min_content_height` (0.0 = no padding).
fn draw_reference(
    ui: &mut egui::Ui,
    idx: usize,
    entry: &DoseReferenceEntry,
    show_purpose: bool,
    min_content_height: f32,
) -> f32 {
    egui::Frame::group(ui.style())
        .stroke(egui::Stroke::new(1.0, Color32::from_gray(80)))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());

            // ── Title: the description alone, so cards sharing a row read as one ─
            if !entry.description.is_empty() {
                ui.label(RichText::new(&entry.description).strong().size(15.0));
            }

            // ── Tags row (number / type / structure / purpose / interpretation) ─
            let mut tags: Vec<String> = vec![format!("Dose Reference {}", entry.number)];
            if !entry.ref_type.is_empty() {
                tags.push(entry.ref_type.clone());
            }
            if !entry.structure_type.is_empty() {
                tags.push(entry.structure_type.clone());
            }
            if show_purpose && !entry.dose_value_purpose.is_empty() {
                tags.push(format!("Purpose: {}", entry.dose_value_purpose));
            }
            if !entry.dose_value_interpretation.is_empty() {
                tags.push(format!(
                    "Interpretation: {}",
                    entry.dose_value_interpretation
                ));
            }
            ui.label(
                RichText::new(tags.join("   ·   "))
                    .small()
                    .color(TEXT_SECONDARY),
            );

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

            // Measure before padding, so the caller learns the unpadded height.
            let natural = ui.min_rect().height();
            if natural < min_content_height {
                ui.add_space(min_content_height - natural);
            }
            natural
        })
        .inner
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
    // The card can be as narrow as a third of the pane in purpose-grid mode, so
    // let the six-column table scroll rather than clip.
    ScrollArea::horizontal()
        .id_salt(("dose_ref_contrib_scroll", idx))
        .show(ui, |ui| {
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
        });
}

/// Relative slack on the bound comparisons. The value being tested is not read
/// from the plan but accumulated as an f32 sum of `fractions × BeamDose × CDRC`
/// over a dose reference's beams, so a plan that delivers exactly its authored
/// maximum can still land a few ULPs above it (25 × 2.4 Gy over 4 beams at
/// coefficient 0.25 sums to 60.000004, not 60.0). This tolerance sits far below
/// clinical significance and well above that accumulation noise.
const DOSE_BOUND_REL_TOL: f32 = 1e-5;

/// `Some(true/false)` when both bounds (or one of them) are present; `None` when
/// no bounds are authored.
fn within_bounds(value: f32, min: Option<f32>, max: Option<f32>) -> Option<bool> {
    if min.is_none() && max.is_none() {
        return None;
    }
    let slack = |bound: f32| bound.abs() * DOSE_BOUND_REL_TOL;
    let lo_ok = min.is_none_or(|m| value >= m - slack(m));
    let hi_ok = max.is_none_or(|m| value <= m + slack(m));
    Some(lo_ok && hi_ok)
}

fn fmt_dose(v: Option<f32>) -> String {
    v.map(fmt_gy).unwrap_or_else(|| "—".to_owned())
}

fn fmt_gy(v: f32) -> String {
    format!("{v:.2} Gy")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(number: i32, description: &str, ref_type: &str, purpose: &str) -> DoseReferenceEntry {
        DoseReferenceEntry {
            number,
            uid: String::new(),
            structure_type: String::new(),
            description: description.to_owned(),
            referenced_roi_number: None,
            point_coordinates: None,
            ref_type: ref_type.to_owned(),
            target_prescription_dose: None,
            target_min_dose: None,
            target_max_dose: None,
            delivery_maximum_dose: None,
            dose_value_purpose: purpose.to_owned(),
            dose_value_interpretation: String::new(),
            calculated_dose: None,
            contributions: Vec::new(),
        }
    }

    #[test]
    fn no_purpose_keeps_flat_list() {
        let refs = vec![entry(1, "PTV", "TARGET", ""), entry(2, "Cord", "OAR", "")];
        assert!(build_layout(&refs).is_none());
    }

    #[test]
    fn unknown_purpose_alone_keeps_flat_list() {
        let refs = vec![entry(1, "PTV", "TARGET", "VERIFICATION")];
        assert!(build_layout(&refs).is_none());
    }

    #[test]
    fn only_non_empty_columns_are_kept() {
        let refs = vec![entry(1, "PTV", "TARGET", "QA"), entry(2, "Cord", "OAR", "")];
        let layout = build_layout(&refs).expect("QA present");
        assert_eq!(
            layout.columns,
            vec![PurposeColumn::Qa, PurposeColumn::Unspecified]
        );
    }

    #[test]
    fn same_description_and_type_share_a_row() {
        let refs = vec![
            entry(1, "PTV", "TARGET", "TRACKING"),
            entry(2, "PTV", "TARGET", "QA"),
            entry(3, "Cord", "ORGAN_AT_RISK", "TRACKING"),
        ];
        let layout = build_layout(&refs).expect("purposes present");
        assert_eq!(
            layout.columns,
            vec![PurposeColumn::Tracking, PurposeColumn::Qa]
        );
        assert_eq!(
            layout.rows,
            vec![vec![Some(0), Some(1)], vec![Some(2), None]]
        );
    }

    #[test]
    fn differing_type_or_description_splits_rows() {
        let refs = vec![
            entry(1, "PTV", "TARGET", "TRACKING"),
            entry(2, "PTV", "ORGAN_AT_RISK", "QA"),
            entry(3, "PTV_2", "TARGET", "QA"),
        ];
        let layout = build_layout(&refs).expect("purposes present");
        assert_eq!(
            layout.rows,
            vec![
                vec![Some(0), None],
                vec![None, Some(1)],
                vec![None, Some(2)],
            ]
        );
    }

    #[test]
    fn duplicate_purpose_in_a_group_starts_a_new_row() {
        let refs = vec![
            entry(1, "PTV", "TARGET", "TRACKING"),
            entry(2, "PTV", "TARGET", "TRACKING"),
            entry(3, "PTV", "TARGET", "QA"),
        ];
        let layout = build_layout(&refs).expect("purposes present");
        assert_eq!(
            layout.rows,
            vec![vec![Some(0), Some(2)], vec![Some(1), None]]
        );
    }

    #[test]
    fn grouping_and_classification_are_lenient() {
        let refs = vec![
            entry(1, " PTV ", "target", "tracking"),
            entry(2, "PTV", "TARGET", " QA "),
        ];
        let layout = build_layout(&refs).expect("purposes present");
        assert_eq!(layout.rows, vec![vec![Some(0), Some(1)]]);
    }

    #[test]
    fn unknown_purpose_folds_into_na_column() {
        let refs = vec![
            entry(1, "PTV", "TARGET", "TRACKING"),
            entry(2, "PTV", "TARGET", "VERIFICATION"),
            entry(3, "PTV", "TARGET", ""),
        ];
        let layout = build_layout(&refs).expect("purposes present");
        assert_eq!(
            layout.columns,
            vec![PurposeColumn::Tracking, PurposeColumn::Unspecified]
        );
        // Both non-TRACKING entries land in N/A, so the second one gets its own row.
        assert_eq!(
            layout.rows,
            vec![vec![Some(0), Some(1)], vec![None, Some(2)]]
        );
    }

    /// Reproduces the calculated dose the way the parser does: a running f32 sum
    /// of `fractions × BeamDose × CDRC` over a dose reference's beams.
    fn accumulate(fractions: i32, beams: &[(f32, f32)]) -> f32 {
        beams
            .iter()
            .map(|(dose, coeff)| fractions as f32 * dose * coeff)
            .sum()
    }

    #[test]
    fn no_authored_bounds_yields_no_verdict() {
        assert_eq!(within_bounds(50.0, None, None), None);
    }

    #[test]
    fn a_missing_bound_cannot_be_violated() {
        assert_eq!(within_bounds(1000.0, Some(40.0), None), Some(true));
        assert_eq!(within_bounds(0.0, None, Some(60.0)), Some(true));
    }

    #[test]
    fn doses_outside_the_bounds_are_still_rejected() {
        assert_eq!(within_bounds(61.0, None, Some(60.0)), Some(false));
        assert_eq!(within_bounds(39.0, Some(40.0), None), Some(false));
        assert_eq!(within_bounds(50.0, Some(40.0), Some(60.0)), Some(true));
    }

    /// A plan delivering exactly its authored maximum must not be flagged just
    /// because the f32 accumulation landed a few ULPs on the wrong side.
    #[test]
    fn accumulation_noise_at_a_bound_does_not_flag_the_plan() {
        let calculated = accumulate(25, &[(2.4, 0.25); 4]);
        assert!(
            calculated > 60.0,
            "test needs a sum that overshoots, got {calculated}"
        );
        assert_eq!(format!("{calculated:.2}"), "60.00");
        assert_eq!(within_bounds(calculated, None, Some(60.0)), Some(true));

        // The same slack applies to the lower bound.
        let under = accumulate(33, &[(1.8, 0.5); 2]);
        assert!(
            under < 59.4,
            "test needs a sum that undershoots, got {under}"
        );
        assert_eq!(within_bounds(under, Some(59.4), None), Some(true));
    }

    /// The slack is negligible next to any real dose discrepancy.
    #[test]
    fn the_bound_tolerance_stays_clinically_insignificant() {
        // 1 cGy over a 60 Gy maximum is still a violation.
        assert_eq!(within_bounds(60.01, None, Some(60.0)), Some(false));
    }
}
