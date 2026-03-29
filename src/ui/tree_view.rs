use egui::Ui;
use crate::backend::Patient;

// ---------------------------------------------------------------------------
// Selection
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Default)]
pub struct TreeSelection {
    pub patient_idx: Option<usize>,
    pub study_idx: Option<usize>,
    pub series_idx: Option<usize>,
    pub instance_idx: Option<usize>,
}

impl TreeSelection {
    pub fn level(&self) -> SelectionLevel {
        if self.instance_idx.is_some() {
            SelectionLevel::Instance
        } else if self.series_idx.is_some() {
            SelectionLevel::Series
        } else if self.study_idx.is_some() {
            SelectionLevel::Study
        } else if self.patient_idx.is_some() {
            SelectionLevel::Patient
        } else {
            SelectionLevel::None
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SelectionLevel {
    None,
    Patient,
    Study,
    Series,
    Instance,
}

// ---------------------------------------------------------------------------
// Tree state (open/closed nodes)
// ---------------------------------------------------------------------------

pub struct TreeViewState {
    pub patients_open: Vec<bool>,
    pub studies_open: Vec<Vec<bool>>,
    pub series_open: Vec<Vec<Vec<bool>>>,
}

impl TreeViewState {
    pub fn from_patients(patients: &[Patient]) -> Self {
        Self {
            patients_open: vec![false; patients.len()],
            studies_open: patients
                .iter()
                .map(|p| vec![false; p.studies.len()])
                .collect(),
            series_open: patients
                .iter()
                .map(|p| {
                    p.studies
                        .iter()
                        .map(|s| vec![false; s.series.len()])
                        .collect()
                })
                .collect(),
        }
    }
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

/// Returns Some((pi, si, ri, ii)) on double-click of an instance.
pub fn show_tree(
    ui: &mut Ui,
    patients: &[Patient],
    state: &mut TreeViewState,
    selection: &mut TreeSelection,
) -> Option<(usize, usize, usize, usize)> {
    let mut dbl_click: Option<(usize, usize, usize, usize)> = None;

    egui::ScrollArea::vertical()
        .id_salt("tree_scroll")
        .show(ui, |ui| {
            for (pi, patient) in patients.iter().enumerate() {
                // ── Patient row ──────────────────────────────────────────
                let patient_label = format!("👤 {} [{}]", patient.patient_name, patient.patient_id);
                let patient_selected = selection.patient_idx == Some(pi)
                    && selection.study_idx.is_none();

                let pat_open = state.patients_open[pi];
                ui.horizontal(|ui| {
                    if ui.add(egui::Button::selectable(false, if pat_open { "▾" } else { "▸" })).clicked() {
                        state.patients_open[pi] = !state.patients_open[pi];
                    }
                    let resp = ui.selectable_label(patient_selected, &patient_label);
                    if resp.clicked() {
                        *selection = TreeSelection { patient_idx: Some(pi), ..Default::default() };
                    }
                    if resp.double_clicked() {
                        state.patients_open[pi] = !state.patients_open[pi];
                    }
                });

                if !state.patients_open[pi] {
                    continue;
                }

                // ── Studies ──────────────────────────────────────────────
                let study_count = patient.studies.len();
                for si in 0..study_count {
                    let study = &patient.studies[si];
                    let study_label = format!(
                        "📋 {} – {} ({})",
                        study.study_date, study.study_description, study.accession_number
                    );
                    let study_selected = selection.patient_idx == Some(pi)
                        && selection.study_idx == Some(si)
                        && selection.series_idx.is_none();

                    let stu_open = state.studies_open[pi][si];
                    ui.indent(format!("pat{pi}"), |ui| {
                        ui.horizontal(|ui| {
                            if ui.add(egui::Button::selectable(false, if stu_open { "▾" } else { "▸" })).clicked() {
                                state.studies_open[pi][si] = !state.studies_open[pi][si];
                            }
                            let resp = ui.selectable_label(study_selected, &study_label);
                            if resp.clicked() {
                                *selection = TreeSelection {
                                    patient_idx: Some(pi),
                                    study_idx: Some(si),
                                    series_idx: None,
                                    instance_idx: None,
                                };
                            }
                            if resp.double_clicked() {
                                state.studies_open[pi][si] = !state.studies_open[pi][si];
                            }
                        });
                    });

                    if !state.studies_open[pi][si] {
                        continue;
                    }

                    // ── Series ───────────────────────────────────────────
                    let series_count = study.series.len();
                    for ri in 0..series_count {
                        let series = &patient.studies[si].series[ri];
                        let series_label = format!(
                            "🗂 [{}] {} – {} ({} img)",
                            series.modality, series.series_number,
                            series.series_description, series.instances.len()
                        );
                        let ser_selected = selection.patient_idx == Some(pi)
                            && selection.study_idx == Some(si)
                            && selection.series_idx == Some(ri)
                            && selection.instance_idx.is_none();

                        let ser_open = state.series_open[pi][si][ri];
                        ui.indent(format!("stu{pi}{si}"), |ui| {
                            ui.horizontal(|ui| {
                                if ui.add(egui::Button::selectable(false, if ser_open { "▾" } else { "▸" })).clicked() {
                                    state.series_open[pi][si][ri] = !state.series_open[pi][si][ri];
                                }
                                let resp = ui.selectable_label(ser_selected, &series_label);
                                if resp.clicked() {
                                    *selection = TreeSelection {
                                        patient_idx: Some(pi),
                                        study_idx: Some(si),
                                        series_idx: Some(ri),
                                        instance_idx: None,
                                    };
                                }
                                if resp.double_clicked() {
                                    state.series_open[pi][si][ri] = !state.series_open[pi][si][ri];
                                }
                            });
                        });

                        if !state.series_open[pi][si][ri] {
                            continue;
                        }

                        // ── Instances ────────────────────────────────────
                        let inst_count = patient.studies[si].series[ri].instances.len();
                        for ii in 0..inst_count {
                            let instance = &patient.studies[si].series[ri].instances[ii];
                            let uid_tail = {
                                let u = &instance.sop_instance_uid;
                                &u[u.len().saturating_sub(8)..]
                            };
                            let inst_label = format!(
                                "🖼 Instance #{} […{}]",
                                instance.instance_number, uid_tail
                            );
                            let inst_selected = selection.patient_idx == Some(pi)
                                && selection.study_idx == Some(si)
                                && selection.series_idx == Some(ri)
                                && selection.instance_idx == Some(ii);

                            ui.indent(format!("ser{pi}{si}{ri}"), |ui| {
                                let resp = ui.selectable_label(inst_selected, &inst_label);
                                if resp.clicked() {
                                    *selection = TreeSelection {
                                        patient_idx: Some(pi),
                                        study_idx: Some(si),
                                        series_idx: Some(ri),
                                        instance_idx: Some(ii),
                                    };
                                }
                                if resp.double_clicked() {
                                    *selection = TreeSelection {
                                        patient_idx: Some(pi),
                                        study_idx: Some(si),
                                        series_idx: Some(ri),
                                        instance_idx: Some(ii),
                                    };
                                    dbl_click = Some((pi, si, ri, ii));
                                }
                            });
                        }
                    }
                }
            }
        });

    dbl_click
}
