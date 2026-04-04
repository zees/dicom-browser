use std::collections::HashSet;

use egui::{Color32, RichText, Ui};
use crate::backend::{LoadState, Patient};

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
// Search marks (highlights tree nodes that contain a search hit)
// ---------------------------------------------------------------------------

const SEARCH_HIT_COLOR: Color32 = Color32::from_rgb(255, 180, 0);

#[derive(Default, Clone)]
pub struct SearchMarks {
    pub active: bool,
    pub patients: HashSet<usize>,
    pub studies: HashSet<(usize, usize)>,
    pub series: HashSet<(usize, usize, usize)>,
    pub instances: HashSet<(usize, usize, usize, usize)>,
}

impl SearchMarks {
    pub fn clear(&mut self) {
        self.active = false;
        self.patients.clear();
        self.studies.clear();
        self.series.clear();
        self.instances.clear();
    }
}

// ---------------------------------------------------------------------------
// Tree actions (signalled back to the caller for lazy loading)
// ---------------------------------------------------------------------------

pub enum TreeAction {
    /// User double-clicked an instance – open attribute viewer.
    InstanceActivated(usize, usize, usize, usize),
    /// User selected this instance as file A for a later diff.
    SelectDiffBase(usize, usize, usize, usize),
    /// User requested diff against the currently selected base instance.
    CompareWithDiffBase(usize, usize, usize, usize),
    /// User requested diff against one of the currently open attribute tabs.
    CompareWithOpenFile(usize, usize, usize, usize, String),
    /// Study node opened for the first time – caller should fetch series.
    LoadSeries(usize, usize),
    /// Series node opened for the first time – caller should fetch instances.
    LoadInstances(usize, usize, usize),
    /// User selected "View Series" from the series context menu.
    ViewSeries(usize, usize, usize),
    /// User selected "Trans-Move…" – open the Trans-Move dialog for this scope.
    /// Indices: (patient, study?, series?, instance?)
    OpenTransMove {
        pi: usize,
        si: Option<usize>,
        ri: Option<usize>,
        ii: Option<usize>,
    },
    /// User selected "Search…" – open search panel in the sidebar.
    /// ii: Some(ii) for instance-level scope (already loaded, no C-FIND needed).
    OpenSearch {
        pi: usize,
        si: Option<usize>,
        ri: Option<usize>,
        ii: Option<usize>,
    },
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

/// Returns the list of actions the caller should handle (lazy loads + instance activation).
pub fn show_tree(
    ui: &mut Ui,
    patients: &[Patient],
    state: &mut TreeViewState,
    selection: &mut TreeSelection,
    open_attribute_files: &[(String, String)],
    search_marks: &SearchMarks,
) -> Vec<TreeAction> {
    let mut actions: Vec<TreeAction> = Vec::new();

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
                    if search_marks.active && search_marks.patients.contains(&pi) {
                        ui.label(RichText::new("●").color(SEARCH_HIT_COLOR).small());
                    }
                    let resp = ui.selectable_label(patient_selected, &patient_label);
                    if resp.clicked() {
                        *selection = TreeSelection { patient_idx: Some(pi), ..Default::default() };
                    }
                    if resp.double_clicked() {
                        state.patients_open[pi] = !state.patients_open[pi];
                    }
                    resp.context_menu(|ui| {
                        if ui.button("Search…").clicked() {
                            actions.push(TreeAction::OpenSearch {
                                pi,
                                si: None,
                                ri: None,
                                ii: None,
                            });
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("Trans-Move…").clicked() {
                            actions.push(TreeAction::OpenTransMove {
                                pi,
                                si: None,
                                ri: None,
                                ii: None,
                            });
                            ui.close();
                        }
                    });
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
                            let expand_clicked = ui.add(egui::Button::selectable(false, if stu_open { "▾" } else { "▸" })).clicked();
                            if search_marks.active && search_marks.studies.contains(&(pi, si)) {
                                ui.label(RichText::new("●").color(SEARCH_HIT_COLOR).small());
                            }
                            let resp = ui.selectable_label(study_selected, &study_label);
                            // Spinner shown while series are loading
                            if study.load_state == LoadState::Loading {
                                ui.add(egui::Spinner::new().size(14.0));
                            }
                            if resp.clicked() {
                                *selection = TreeSelection {
                                    patient_idx: Some(pi),
                                    study_idx: Some(si),
                                    series_idx: None,
                                    instance_idx: None,
                                };
                            }
                            resp.context_menu(|ui| {
                                if ui.button("Search…").clicked() {
                                    actions.push(TreeAction::OpenSearch {
                                        pi,
                                        si: Some(si),
                                        ri: None,
                                        ii: None,
                                    });
                                    ui.close();
                                }
                                ui.separator();
                                if ui.button("Trans-Move…").clicked() {
                                    actions.push(TreeAction::OpenTransMove {
                                        pi,
                                        si: Some(si),
                                        ri: None,
                                        ii: None,
                                    });
                                    ui.close();
                                }
                            });

                            let mut will_open = state.studies_open[pi][si];
                            if expand_clicked {
                                will_open = !will_open;
                            }
                            if resp.clicked() {
                                // Single-click should behave like opening/selecting this node.
                                will_open = true;
                            }
                            if resp.double_clicked() {
                                will_open = !will_open;
                            }

                            if will_open != state.studies_open[pi][si] {
                                state.studies_open[pi][si] = will_open;
                            }
                            if will_open && study.load_state == LoadState::NotLoaded {
                                actions.push(TreeAction::LoadSeries(pi, si));
                            }                        });
                        if !state.studies_open[pi][si] {
                            return;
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
                                    let expand_clicked = ui.add(egui::Button::selectable(false, if ser_open { "▾" } else { "▸" })).clicked();
                                    if search_marks.active && search_marks.series.contains(&(pi, si, ri)) {
                                        ui.label(RichText::new("●").color(SEARCH_HIT_COLOR).small());
                                    }
                                    let resp = ui.selectable_label(ser_selected, &series_label);
                                    // Spinner shown while instances are loading
                                    if series.load_state == LoadState::Loading {
                                        ui.add(egui::Spinner::new().size(14.0));
                                    }
                                    if resp.clicked() {
                                        *selection = TreeSelection {
                                            patient_idx: Some(pi),
                                            study_idx: Some(si),
                                            series_idx: Some(ri),
                                            instance_idx: None,
                                        };
                                    }
                                    resp.context_menu(|ui| {
                                        if ui.button("View Series").clicked() {
                                            actions.push(TreeAction::ViewSeries(pi, si, ri));
                                            ui.close();
                                        }
                                        if ui.button("Search…").clicked() {
                                            actions.push(TreeAction::OpenSearch {
                                                pi,
                                                si: Some(si),
                                                ri: Some(ri),
                                                ii: None,
                                            });
                                            ui.close();
                                        }
                                        ui.separator();
                                        if ui.button("Trans-Move…").clicked() {
                                            actions.push(TreeAction::OpenTransMove {
                                                pi,
                                                si: Some(si),
                                                ri: Some(ri),
                                                ii: None,
                                            });
                                            ui.close();
                                        }
                                    });

                                    let mut will_open = state.series_open[pi][si][ri];
                                    if expand_clicked {
                                        will_open = !will_open;
                                    }
                                    if resp.clicked() {
                                        // Single-click should behave like opening/selecting this node.
                                        will_open = true;
                                    }
                                    if resp.double_clicked() {
                                        will_open = !will_open;
                                    }

                                    if will_open != state.series_open[pi][si][ri] {
                                        state.series_open[pi][si][ri] = will_open;
                                    }
                                    if will_open && series.load_state == LoadState::NotLoaded {
                                        actions.push(TreeAction::LoadInstances(pi, si, ri));
                                    }                                });

                                if !state.series_open[pi][si][ri] {
                                    return;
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
                                        let resp = ui.horizontal(|ui| {
                                            if search_marks.active && search_marks.instances.contains(&(pi, si, ri, ii)) {
                                                ui.label(RichText::new("●").color(SEARCH_HIT_COLOR).small());
                                            }
                                            ui.selectable_label(inst_selected, &inst_label)
                                        }).inner;
                                        resp.context_menu(|ui| {
                                            if ui.button("Search…").clicked() {
                                                actions.push(TreeAction::OpenSearch {
                                                    pi,
                                                    si: Some(si),
                                                    ri: Some(ri),
                                                    ii: Some(ii),
                                                });
                                                ui.close();
                                            }
                                            ui.separator();
                                            if ui.button("Trans-Move…").clicked() {
                                                actions.push(TreeAction::OpenTransMove {
                                                    pi,
                                                    si: Some(si),
                                                    ri: Some(ri),
                                                    ii: Some(ii),
                                                });
                                                ui.close();
                                            }
                                            ui.separator();
                                            if ui.button("Set as Diff File A").clicked() {
                                                actions.push(TreeAction::SelectDiffBase(pi, si, ri, ii));
                                                ui.close();
                                            }
                                            if ui.button("Compare with Diff File A").clicked() {
                                                actions.push(TreeAction::CompareWithDiffBase(pi, si, ri, ii));
                                                ui.close();
                                            }
                                            if !open_attribute_files.is_empty() {
                                                ui.separator();
                                                ui.menu_button("Diff against open file", |ui| {
                                                    for (open_uid, open_label) in open_attribute_files {
                                                        if ui.button(open_label).clicked() {
                                                            actions.push(TreeAction::CompareWithOpenFile(
                                                                pi,
                                                                si,
                                                                ri,
                                                                ii,
                                                                open_uid.clone(),
                                                            ));
                                                            ui.close();
                                                        }
                                                    }
                                                });
                                            }
                                        });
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
                                            actions.push(TreeAction::InstanceActivated(pi, si, ri, ii));
                                        }
                                    });
                                }
                            });
                        }
                    });
                }
            }
        });

    actions
}
