use std::sync::Arc;

use crate::backend::LoadState;

use super::DicomBrowserApp;
use super::types::TaskResult;

#[derive(Default)]
pub(super) struct SearchUiState {
    /// Whether the search panel is shown in the sidebar.
    pub(super) active: bool,
    /// Scope (indices into patients/studies/series, set when user opens search).
    pub(super) scope_pi: usize,
    pub(super) scope_si: Option<usize>,
    pub(super) scope_ri: Option<usize>,
    pub(super) scope_ii: Option<usize>,
    /// Text field buffer shared between the sidebar and the running search.
    pub(super) text: String,
    /// True while background C-FIND queries are in flight.
    pub(super) running: bool,
    /// Generation counter – incremented on each new search to ignore stale results.
    pub(super) generation: u64,
    /// Number of pending C-FIND queries.
    pub(super) pending: usize,
    /// Total C-FIND queries launched for the current search (for progress display).
    pub(super) total: usize,
    /// Text queued for the next search (if a search is triggered while one is running).
    pub(super) queued: Option<String>,
}

impl DicomBrowserApp {
    /// Launch background C-FIND queries for unloaded series in the search scope,
    /// then finalize immediately if everything is already loaded.
    pub(super) fn start_search_queries(&mut self, ctx: &egui::Context) {
        let Some(_backend) = self.backend.as_ref() else {
            return;
        };

        // Re-derive the search scope from the current tree selection so a search
        // always matches what the panel displays, not the (possibly stale) scope
        // captured when the panel was first opened.
        let Some(pi) = self.selection.patient_idx else {
            return; // nothing selected — nothing to search
        };
        self.search.scope_pi = pi;
        self.search.scope_si = self.selection.study_idx;
        self.search.scope_ri = self.selection.series_idx;
        self.search.scope_ii = self.selection.instance_idx;

        self.search.running = true;
        self.search.generation += 1;
        self.search.pending = 0;
        self.search.total = 0;
        self.search_marks.clear();

        let generation = self.search.generation;
        let pi = self.search.scope_pi;
        let scope_si = self.search.scope_si;
        let scope_ri = self.search.scope_ri;
        let scope_ii = self.search.scope_ii;

        // Instance-level scope: instance already in tree, no C-FIND needed.
        if scope_ii.is_some() {
            self.search.running = false;
            self.finalize_search();
            return;
        }

        // Collect (si, ri) pairs that need an instance-level C-FIND.
        let mut needs_load: Vec<(usize, usize)> = Vec::new();

        if let (Some(si), Some(ri)) = (scope_si, scope_ri) {
            // Series-level scope.
            if self.patients[pi].studies[si].series[ri].load_state != LoadState::Loaded
                && self.patients[pi].studies[si].series[ri].load_state != LoadState::Loading
            {
                needs_load.push((si, ri));
            }
        } else {
            // Study-level or patient-level scope: iterate all visible series.
            let si_range: Vec<usize> = match scope_si {
                Some(si) => vec![si],
                None => (0..self.patients[pi].studies.len()).collect(),
            };
            for si in si_range {
                let study = &self.patients[pi].studies[si];
                // Skip studies whose series list hasn't been loaded yet.
                if study.load_state != LoadState::Loaded {
                    continue;
                }
                for ri in 0..study.series.len() {
                    let state = &self.patients[pi].studies[si].series[ri].load_state;
                    if *state != LoadState::Loaded && *state != LoadState::Loading {
                        needs_load.push((si, ri));
                    }
                }
            }
        }

        self.search.pending = needs_load.len();
        self.search.total = needs_load.len();

        for (si, ri) in needs_load {
            self.patients[pi].studies[si].series[ri].load_state = LoadState::Loading;
            let study_uid = self.patients[pi].studies[si].study_instance_uid.clone();
            let series_uid = self.patients[pi].studies[si].series[ri]
                .series_instance_uid
                .clone();
            let modality = self.patients[pi].studies[si].series[ri].modality.clone();
            let tx = self.task_tx.clone();
            let ctx_clone = ctx.clone();
            let backend = Arc::clone(self.backend.as_ref().unwrap());
            std::thread::spawn(move || {
                let result = backend.query_instances(&study_uid, &series_uid, &modality);
                let _ = tx.send(TaskResult::InstancesLoaded {
                    pi,
                    si,
                    ri,
                    search_gen: Some(generation),
                    result,
                });
                ctx_clone.request_repaint();
            });
        }

        if self.search.pending == 0 {
            // Everything was already loaded — finalize synchronously.
            self.search.running = false;
            self.finalize_search();
        }
    }

    /// Scan all loaded attributes in the search scope and populate `search_marks`.
    pub(super) fn finalize_search(&mut self) {
        let needle = self.search.text.to_lowercase();
        self.search_marks.clear();
        if needle.is_empty() {
            return;
        }

        self.search_marks.active = true;
        let pi = self.search.scope_pi;
        let scope_si = self.search.scope_si;
        let scope_ri = self.search.scope_ri;
        let scope_ii = self.search.scope_ii;

        let attrs_match = |attrs: &[crate::backend::DicomAttribute]| -> bool {
            attrs.iter().any(|a| {
                a.tag.to_lowercase().contains(&needle)
                    || a.name.to_lowercase().contains(&needle)
                    || a.value.to_lowercase().contains(&needle)
            })
        };

        // Patient-level attributes only live on the patient node for backends
        // that don't repeat them in every study response (e.g. filesystem).
        if attrs_match(&self.patients[pi].attributes) {
            self.search_marks.patients.insert(pi);
        }

        let si_range: Vec<usize> = match scope_si {
            Some(si) => vec![si],
            None => (0..self.patients[pi].studies.len()).collect(),
        };

        for si in si_range {
            let study = &self.patients[pi].studies[si];
            let mut study_hit = attrs_match(&study.attributes);

            let ri_range: Vec<usize> = match (scope_si, scope_ri) {
                (Some(_), Some(ri)) => vec![ri],
                _ => (0..study.series.len()).collect(),
            };

            for ri in ri_range {
                let series = &self.patients[pi].studies[si].series[ri];
                let mut series_hit = attrs_match(&series.attributes);

                let ii_range: Vec<usize> = match (scope_si, scope_ri, scope_ii) {
                    (Some(_), Some(_), Some(ii)) => vec![ii],
                    _ => (0..series.instances.len()).collect(),
                };

                for ii in ii_range {
                    let instance = &series.instances[ii];
                    if attrs_match(&instance.attributes) {
                        self.search_marks.instances.insert((pi, si, ri, ii));
                        series_hit = true;
                    }
                }

                if series_hit {
                    self.search_marks.series.insert((pi, si, ri));
                    study_hit = true;
                }
            }

            if study_hit {
                self.search_marks.studies.insert((pi, si));
                self.search_marks.patients.insert(pi);
            }
        }

        let total = self.search_marks.instances.len()
            + self.search_marks.series.len()
            + self.search_marks.studies.len()
            + self.search_marks.patients.len();
        self.status = format!(
            "Search complete: {} node(s) matched \"{}\"",
            total, self.search.text
        );
    }
}
