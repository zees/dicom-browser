use std::collections::HashSet;
use std::sync::Arc;

use crate::backend::{LoadState, Patient};
use crate::ui::tree_view::{MarkKey, MatchReason, SearchMarks, TreeSelection};

use super::DicomBrowserApp;
use super::tree_update::StudyKey;
use super::types::TaskResult;

#[derive(Default)]
pub(super) struct SearchUiState {
    /// Whether the search panel is shown in the sidebar.
    pub(super) active: bool,
    /// One-shot request to move keyboard focus into the search text field
    /// (set when the panel is opened via the context menu or Ctrl+F).
    pub(super) focus_request: bool,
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
    /// Number of pending series-list loads (studies whose series had not been
    /// queried yet when the search started).
    pub(super) pending_series: usize,
    /// Total C-FIND queries launched for the current search (for progress display).
    pub(super) total: usize,
    /// Text queued for the next search (if a search is triggered while one is running).
    pub(super) queued: Option<String>,
}

impl DicomBrowserApp {
    /// Launch background C-FIND queries for unloaded series in the search scope,
    /// then finalize immediately if everything is already loaded.
    pub(super) fn start_search_queries(&mut self, tab_idx: usize, ctx: &egui::Context) {
        let Some(_backend) = self.browser_tabs[tab_idx].backend.as_ref() else {
            return;
        };
        // The scope below is positional and held for the length of the search,
        // while a streaming top-level query keeps inserting patients above it
        // (plan-45 §2.4).
        if self.browser_tabs[tab_idx].loading_patients {
            self.status = "Search is available once the patient list has loaded.".to_owned();
            return;
        }

        // Re-derive the search scope from the current tree selection so a search
        // always matches what the panel displays, not the (possibly stale) scope
        // captured when the panel was first opened.
        let Some(pi) = self.browser_tabs[tab_idx].selection.patient_idx else {
            return; // nothing selected — nothing to search
        };
        self.browser_tabs[tab_idx].search.scope_pi = pi;
        self.browser_tabs[tab_idx].search.scope_si = self.browser_tabs[tab_idx].selection.study_idx;
        self.browser_tabs[tab_idx].search.scope_ri =
            self.browser_tabs[tab_idx].selection.series_idx;
        self.browser_tabs[tab_idx].search.scope_ii =
            self.browser_tabs[tab_idx].selection.instance_idx;

        self.browser_tabs[tab_idx].search.running = true;
        self.browser_tabs[tab_idx].search.generation += 1;
        self.browser_tabs[tab_idx].search.pending = 0;
        self.browser_tabs[tab_idx].search.pending_series = 0;
        self.browser_tabs[tab_idx].search.total = 0;
        self.browser_tabs[tab_idx].search_marks.clear();

        let generation = self.browser_tabs[tab_idx].search.generation;
        let pi = self.browser_tabs[tab_idx].search.scope_pi;
        let scope_si = self.browser_tabs[tab_idx].search.scope_si;
        let scope_ri = self.browser_tabs[tab_idx].search.scope_ri;
        let scope_ii = self.browser_tabs[tab_idx].search.scope_ii;
        let Some(patient) = self.browser_tabs[tab_idx]
            .has_node(pi, scope_si, scope_ri, scope_ii)
            .then(|| self.browser_tabs[tab_idx].patient(pi))
            .flatten()
        else {
            self.browser_tabs[tab_idx].search.running = false;
            self.status = "The search scope is no longer in the tree.".to_owned();
            return;
        };

        // Instance-level scope: instance already in tree, no C-FIND needed.
        if scope_ii.is_some() {
            self.browser_tabs[tab_idx].search.running = false;
            self.finalize_search(tab_idx);
            return;
        }

        // Collect (si, ri) pairs that need an instance-level C-FIND.
        let mut needs_load: Vec<(usize, usize)> = Vec::new();

        if let (Some(si), Some(ri)) = (scope_si, scope_ri) {
            // Series-level scope.
            let state = &patient.studies[si].series[ri].load_state;
            if *state != LoadState::Loaded && *state != LoadState::Loading {
                needs_load.push((si, ri));
            }
        } else {
            // Study-level or patient-level scope: iterate all visible series.
            let si_range: Vec<usize> = match scope_si {
                Some(si) => vec![si],
                None => (0..patient.studies.len()).collect(),
            };
            let mut series_loads = Vec::new();
            for si in si_range {
                let study = &patient.studies[si];
                match study.load_state {
                    LoadState::Loaded => {
                        for (ri, series) in study.series.iter().enumerate() {
                            let state = &series.load_state;
                            if *state != LoadState::Loaded && *state != LoadState::Loading {
                                needs_load.push((si, ri));
                            }
                        }
                    }
                    // A tree expansion is already streaming this study's series;
                    // its completion cannot be attributed to this search, so it
                    // stays out of scope (matching prior behavior).
                    LoadState::Loading => {}
                    // Series list not queried yet (the normal state for studies
                    // the user never expanded): load it as part of the search.
                    // The instance-level queries follow in
                    // `on_search_series_loaded` once the list arrives.
                    LoadState::NotLoaded | LoadState::Error(_) => series_loads.push(si),
                }
            }
            for si in series_loads {
                self.spawn_search_series_load(tab_idx, pi, si, ctx);
            }
        }

        self.browser_tabs[tab_idx].search.pending = needs_load.len();
        self.browser_tabs[tab_idx].search.total = needs_load.len();

        for (si, ri) in needs_load {
            self.spawn_search_instance_query(tab_idx, pi, si, ri, generation, ctx);
        }

        if self.browser_tabs[tab_idx].search.pending == 0
            && self.browser_tabs[tab_idx].search.pending_series == 0
        {
            // Everything was already loaded — finalize synchronously.
            self.browser_tabs[tab_idx].search.running = false;
            self.finalize_search(tab_idx);
        }
    }

    /// Query the series list of a study on a background thread, reusing the
    /// tree-expansion streaming messages so the tree fills in as a side effect.
    fn spawn_search_series_load(
        &mut self,
        tab_idx: usize,
        pi: usize,
        si: usize,
        ctx: &egui::Context,
    ) {
        let Some(study) = StudyKey::of(&self.browser_tabs[tab_idx].patients, pi, si) else {
            return;
        };
        let Some(node) = self.browser_tabs[tab_idx].study_mut(pi, si) else {
            return;
        };
        node.load_state = LoadState::Loading;
        node.series.clear();
        let uid = node.study_instance_uid.clone();
        self.browser_tabs[tab_idx].search.pending_series += 1;
        self.browser_tabs[tab_idx].tree_state.series_open[pi][si].clear();
        let browser_id = self.browser_tabs[tab_idx].id;
        let query_gen = self.browser_tabs[tab_idx].query_generation;
        let tx = self.task_tx.clone();
        let ctx_clone = ctx.clone();
        let backend = Arc::clone(self.browser_tabs[tab_idx].backend.as_ref().unwrap());
        std::thread::spawn(move || {
            let tx_item = tx.clone();
            let ctx_item = ctx_clone.clone();
            let result = backend.query_series_stream(&uid, &mut |series| {
                let _ = tx_item.send(TaskResult::SeriesStreamItem {
                    browser_id,
                    query_gen,
                    study: study.clone(),
                    series,
                });
                ctx_item.request_repaint();
            });
            let _ = tx.send(TaskResult::SeriesStreamDone {
                browser_id,
                query_gen,
                study,
                result,
            });
            ctx_clone.request_repaint();
        });
    }

    fn spawn_search_instance_query(
        &mut self,
        tab_idx: usize,
        pi: usize,
        si: usize,
        ri: usize,
        generation: u64,
        ctx: &egui::Context,
    ) {
        let Some(study) = StudyKey::of(&self.browser_tabs[tab_idx].patients, pi, si) else {
            return;
        };
        let Some(node) = self.browser_tabs[tab_idx].study_mut(pi, si) else {
            return;
        };
        let study_uid = node.study_instance_uid.clone();
        let Some(series) = node.series.get_mut(ri) else {
            return;
        };
        series.load_state = LoadState::Loading;
        let series_uid = series.series_instance_uid.clone();
        let modality = series.modality.clone();
        let browser_id = self.browser_tabs[tab_idx].id;
        let query_gen = self.browser_tabs[tab_idx].query_generation;
        let tx = self.task_tx.clone();
        let ctx_clone = ctx.clone();
        let backend = Arc::clone(self.browser_tabs[tab_idx].backend.as_ref().unwrap());
        std::thread::spawn(move || {
            let result = backend.query_instances(&study_uid, &series_uid, &modality);
            let _ = tx.send(TaskResult::InstancesLoaded {
                browser_id,
                query_gen,
                study,
                series_uid,
                search_gen: Some(generation),
                result,
            });
            ctx_clone.request_repaint();
        });
    }

    /// Continuation of a running search after one of its series-list loads
    /// finished (`SeriesStreamDone` arrived for a study the search requested):
    /// query the study's instances, and finalize when this was the last
    /// outstanding load.
    pub(super) fn on_search_series_loaded(
        &mut self,
        tab_idx: usize,
        pi: usize,
        si: usize,
        ctx: &egui::Context,
    ) {
        if !self.browser_tabs[tab_idx].search.running
            || self.browser_tabs[tab_idx].search.pending_series == 0
        {
            return;
        }
        if pi != self.browser_tabs[tab_idx].search.scope_pi
            || self.browser_tabs[tab_idx]
                .search
                .scope_si
                .is_some_and(|s| s != si)
        {
            return;
        }
        self.browser_tabs[tab_idx].search.pending_series -= 1;

        let generation = self.browser_tabs[tab_idx].search.generation;
        let mut needs_load: Vec<usize> = Vec::new();
        if let Some(study) = self.browser_tabs[tab_idx].study(pi, si) {
            for (ri, series) in study.series.iter().enumerate() {
                let state = &series.load_state;
                if *state != LoadState::Loaded && *state != LoadState::Loading {
                    needs_load.push(ri);
                }
            }
        }
        self.browser_tabs[tab_idx].search.pending += needs_load.len();
        self.browser_tabs[tab_idx].search.total += needs_load.len();
        for ri in needs_load {
            self.spawn_search_instance_query(tab_idx, pi, si, ri, generation, ctx);
        }

        if self.browser_tabs[tab_idx].search.pending == 0
            && self.browser_tabs[tab_idx].search.pending_series == 0
        {
            self.browser_tabs[tab_idx].search.running = false;
            self.finalize_search(tab_idx);
            if let Some(queued_text) = self.browser_tabs[tab_idx].search.queued.take() {
                self.browser_tabs[tab_idx].search.text = queued_text;
                self.start_search_queries(tab_idx, ctx);
            }
        }
    }

    /// Stop a running search whose scope no longer exists — a node it was
    /// waiting on left the tree. Its positional scope cannot be trusted, so it
    /// is dropped rather than finalized over whatever now sits at those indices.
    pub(super) fn abandon_search(&mut self, tab_idx: usize) {
        let tab = &mut self.browser_tabs[tab_idx];
        if !tab.search.running {
            return;
        }
        tab.search.running = false;
        tab.search.pending = 0;
        tab.search.pending_series = 0;
        tab.search.queued = None;
        tab.search_marks.clear();
        self.status = "Search stopped: the tree changed while it ran.".to_owned();
    }

    /// Scan all loaded attributes in the search scope and populate `search_marks`.
    pub(super) fn finalize_search(&mut self, tab_idx: usize) {
        let tab = &mut self.browser_tabs[tab_idx];
        let needle = tab.search.text.to_lowercase();
        tab.search_marks.clear();
        if needle.is_empty() {
            return;
        }
        // The scope is positional; if the tree shrank under it, there is
        // nothing trustworthy to mark.
        let (pi, si, ri, ii) = (
            tab.search.scope_pi,
            tab.search.scope_si,
            tab.search.scope_ri,
            tab.search.scope_ii,
        );
        if !tab.has_node(pi, si, ri, ii) {
            return;
        }

        tab.search_marks.active = true;
        tab.search_marks.needle = tab.search.text.clone();
        let pi = tab.search.scope_pi;
        let scope_si = tab.search.scope_si;
        let scope_ri = tab.search.scope_ri;
        let scope_ii = tab.search.scope_ii;

        let first_match = |attrs: &[crate::backend::DicomAttribute]| -> Option<MatchReason> {
            attrs
                .iter()
                .find(|a| {
                    a.tag.to_lowercase().contains(&needle)
                        || a.name.to_lowercase().contains(&needle)
                        || a.value.to_lowercase().contains(&needle)
                })
                .map(|a| MatchReason {
                    tag: a.tag.clone(),
                    name: a.name.clone(),
                    value: a.value.clone(),
                })
        };
        let marks = &mut tab.search_marks;
        // Record the node's own match; true when there was one.
        let mut hit = |key: MarkKey, attrs: &[crate::backend::DicomAttribute]| -> bool {
            match first_match(attrs) {
                Some(reason) => {
                    marks.reasons.insert(key, reason);
                    true
                }
                None => false,
            }
        };

        let mut patient_hits = HashSet::new();
        let mut study_hits = HashSet::new();
        let mut series_hits = HashSet::new();
        let mut instance_hits = HashSet::new();

        // Patient-level attributes only live on the patient node for backends
        // that don't repeat them in every study response (e.g. filesystem).
        // Checked above with `has_node`; the positions below stay inside it.
        // Field-level: `hit` holds `search_marks` mutably.
        let Some(patient) = tab.patients.get(pi) else {
            return;
        };
        if hit((pi, None, None, None), &patient.attributes) {
            patient_hits.insert(pi);
        }

        let si_range: Vec<usize> = match scope_si {
            Some(si) => vec![si],
            None => (0..patient.studies.len()).collect(),
        };

        for si in si_range {
            let study = &patient.studies[si];
            let mut study_hit = hit((pi, Some(si), None, None), &study.attributes);

            let ri_range: Vec<usize> = match (scope_si, scope_ri) {
                (Some(_), Some(ri)) => vec![ri],
                _ => (0..study.series.len()).collect(),
            };

            for ri in ri_range {
                let series = &study.series[ri];
                let mut series_hit = hit((pi, Some(si), Some(ri), None), &series.attributes);

                let ii_range: Vec<usize> = match (scope_si, scope_ri, scope_ii) {
                    (Some(_), Some(_), Some(ii)) => vec![ii],
                    _ => (0..series.instances.len()).collect(),
                };

                for ii in ii_range {
                    let instance = &series.instances[ii];
                    if hit((pi, Some(si), Some(ri), Some(ii)), &instance.attributes) {
                        instance_hits.insert((pi, si, ri, ii));
                        series_hit = true;
                    }
                }

                if series_hit {
                    series_hits.insert((pi, si, ri));
                    study_hit = true;
                }
            }

            if study_hit {
                study_hits.insert((pi, si));
                patient_hits.insert(pi);
            }
        }
        marks.patients = patient_hits;
        marks.studies = study_hits;
        marks.series = series_hits;
        marks.instances = instance_hits;

        let total = tab.search_marks.instances.len()
            + tab.search_marks.series.len()
            + tab.search_marks.studies.len()
            + tab.search_marks.patients.len();
        self.status = format!(
            "Search complete: {} node(s) matched \"{}\"",
            total, self.browser_tabs[tab_idx].search.text
        );
    }

    /// Step the tree selection to the next (or previous, when `backwards`)
    /// search match: select the node, expand its ancestors so it is visible,
    /// and request a scroll to it on the next render.
    pub(super) fn goto_search_match(&mut self, tab_idx: usize, backwards: bool) {
        let tab = &self.browser_tabs[tab_idx];
        let targets = search_match_targets(&tab.patients, &tab.search_marks);
        if targets.is_empty() {
            return;
        }
        let tab = &mut self.browser_tabs[tab_idx];
        let next_idx = match targets.iter().position(|t| *t == tab.selection) {
            Some(i) if backwards => (i + targets.len() - 1) % targets.len(),
            Some(i) => (i + 1) % targets.len(),
            None if backwards => targets.len() - 1,
            None => 0,
        };
        let target = targets[next_idx].clone();

        // Expand only the ancestors needed to render the target row.
        let pi = target.patient_idx.unwrap();
        tab.tree_state.patients_open[pi] = true;
        if let (Some(si), Some(_)) = (target.study_idx, target.series_idx) {
            tab.tree_state.studies_open[pi][si] = true;
        }
        if let (Some(si), Some(ri), Some(_)) =
            (target.study_idx, target.series_idx, target.instance_idx)
        {
            tab.tree_state.series_open[pi][si][ri] = true;
        }

        tab.selection = target;
        tab.tree_state.scroll_to_selection = crate::ui::tree_view::PendingScroll::Center;
        self.status = format!("Match {}/{}", next_idx + 1, targets.len());
    }
}

/// Ordered list of search-match navigation targets (the most-specific
/// matched node at each hit), in tree display order. A node is a target
/// only when it has no matched descendant, so a single deep hit is one
/// stop rather than one per ancestor level.
pub(super) fn search_match_targets(
    patients: &[Patient],
    marks: &SearchMarks,
) -> Vec<TreeSelection> {
    if !marks.active {
        return Vec::new();
    }
    let mut targets = Vec::new();
    for (pi, patient) in patients.iter().enumerate() {
        if !marks.patients.contains(&pi) {
            continue;
        }
        let mut any_study = false;
        for (si, study) in patient.studies.iter().enumerate() {
            if !marks.studies.contains(&(pi, si)) {
                continue;
            }
            any_study = true;
            let mut any_series = false;
            for (ri, series) in study.series.iter().enumerate() {
                if !marks.series.contains(&(pi, si, ri)) {
                    continue;
                }
                any_series = true;
                let mut any_inst = false;
                for ii in 0..series.instances.len() {
                    if marks.instances.contains(&(pi, si, ri, ii)) {
                        any_inst = true;
                        targets.push(TreeSelection {
                            patient_idx: Some(pi),
                            study_idx: Some(si),
                            series_idx: Some(ri),
                            instance_idx: Some(ii),
                        });
                    }
                }
                if !any_inst {
                    targets.push(TreeSelection {
                        patient_idx: Some(pi),
                        study_idx: Some(si),
                        series_idx: Some(ri),
                        instance_idx: None,
                    });
                }
            }
            if !any_series {
                targets.push(TreeSelection {
                    patient_idx: Some(pi),
                    study_idx: Some(si),
                    series_idx: None,
                    instance_idx: None,
                });
            }
        }
        if !any_study {
            targets.push(TreeSelection {
                patient_idx: Some(pi),
                study_idx: None,
                series_idx: None,
                instance_idx: None,
            });
        }
    }
    targets
}
