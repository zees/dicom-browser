//! Query results into the browser (plan-83 phase 6): STUDY rows loaded into
//! a browser tab's tree, and any row revealed in it.
//!
//! A custom query never touches the archive tree cache (D6): the tree it
//! leaves behind is a filtered view, so the tab's snapshot key is cleared and
//! nothing is written back until the next unfiltered query.

use dicom_core::{DataElement, VR};
use dicom_dictionary_std::tags;
use log::{info, warn};

use super::DicomBrowserApp;
use super::spawn::spawn_task;
use super::tree_update::{TreeCursor, merge_patients};
use super::types::{PendingNavigation, TaskResult};
use crate::backend::dimse::patients_from_study_rows;
use crate::backend::{FindEvent, Patient, QueryCancel, RawFindRequest};
use crate::dicomhelper::qr_keys::{InfoModel, QrLevel, TemplateKind, template};

impl DicomBrowserApp {
    /// Put STUDY rows into browser tab `browser_id`'s tree: in place of it
    /// (as a search would show them) or merged into it. Shows the tab.
    pub(super) fn load_query_results_into_browser(
        &mut self,
        browser_id: u64,
        rows: &[dicom_object::InMemDicomObject],
        replace: bool,
    ) -> Result<String, String> {
        let bi = self
            .browser_idx_by_id(browser_id)
            .ok_or("The browser tab the query ran on was closed")?;
        let (patients, skipped) = patients_from_study_rows(rows);
        if patients.is_empty() {
            return Err("No row has a Study Instance UID: nothing to show in the tree".to_owned());
        }
        let tab = &mut self.browser_tabs[bi];
        if tab.loading_patients {
            return Err(
                "The browser tab is still loading its tree: wait for it, or stop it".to_owned(),
            );
        }
        let studies: usize = patients.iter().map(|p| p.studies.len()).sum();
        let n_patients = patients.len();
        // D6: what the tree shows now is not the archive's top-level answer.
        tab.snapshot_key = None;
        if replace {
            // As a new top-level query: in-flight loads of the old tree are
            // dropped by the generation.
            tab.query_generation += 1;
            tab.patients = Vec::new();
            tab.tree_state = crate::ui::tree_view::TreeViewState::from_patients(&tab.patients);
            tab.selection = crate::ui::tree_view::TreeSelection::default();
            tab.multi_selection.clear();
            tab.pending_navigation = None;
            tab.changed_patients.clear();
            tab.changed_studies.clear();
            tab.changed_series.clear();
            tab.browse_hint = super::types::BrowseHint::None;
        }
        let mut cursor = TreeCursor {
            patients: &mut tab.patients,
            state: &mut tab.tree_state,
            selection: &mut tab.selection,
        };
        let outcome = merge_patients(&mut cursor, patients);
        if replace || outcome.structural {
            tab.search_marks.clear();
        }
        let label = tab.label();
        info!(
            "query results {} browser tab: {studies} study(ies), {n_patients} patient(s), {skipped} row(s) skipped",
            if replace {
                "replace the tree of a"
            } else {
                "merged into a"
            }
        );
        self.show_browser = true;
        self.activate_browser_tab(bi);
        let mut message = format!(
            "{studies} study(ies) of {n_patients} patient(s) {} {label}",
            if replace { "now make up" } else { "added to" }
        );
        if skipped > 0 {
            message.push_str(&format!(
                "; {skipped} row(s) without a Study Instance UID skipped"
            ));
        }
        if replace {
            message.push_str(". ⟳ shows the whole archive again.");
        }
        self.status = message.clone();
        Ok(message)
    }

    /// Select the node a result row names in browser tab `browser_id`,
    /// loading its study, series and instances on the way. A study the tree
    /// does not hold is asked for first and added.
    pub(super) fn reveal_query_row(
        &mut self,
        browser_id: u64,
        study_uid: String,
        series_uid: Option<String>,
        sop_uid: Option<String>,
    ) -> Result<String, String> {
        let bi = self
            .browser_idx_by_id(browser_id)
            .ok_or("The browser tab the query ran on was closed")?;
        let target = PendingNavigation::Remote {
            study_uid: Some(study_uid.clone()),
            series_uid,
            sop_uid,
        };
        self.show_browser = true;
        self.activate_browser_tab(bi);
        let tab = &mut self.browser_tabs[bi];
        let in_tree = tab
            .patients
            .iter()
            .any(|p| p.studies.iter().any(|s| s.study_instance_uid == study_uid));
        if in_tree || tab.loading_patients {
            // A loading tree may still bring it; navigation waits for it.
            tab.pending_navigation = Some(target);
            self.try_progress_pending_navigation(bi);
            return Ok("Revealed in the browser tab".to_owned());
        }
        let Some(backend) = tab.backend.clone() else {
            return Err("The browser tab is not connected".to_owned());
        };
        let query_gen = tab.query_generation;
        let charset = crate::config::AppSettings::load_or_default()
            .cfind_charset
            .dicom_code()
            .map(str::to_owned);
        let mut identifier = template(
            InfoModel::StudyRoot,
            QrLevel::Study,
            TemplateKind::AppDefault,
            charset.as_deref(),
        )
        .ok_or("no STUDY template")?;
        identifier.put(DataElement::new(
            tags::STUDY_INSTANCE_UID,
            VR::UI,
            study_uid.as_str(),
        ));
        self.status = "Looking up the study to reveal…".to_owned();
        spawn_task("query-reveal", self.worker(), move || {
            let request = RawFindRequest::new(InfoModel::StudyRoot, identifier);
            let mut rows = Vec::new();
            let mut failure = None;
            let result =
                backend.raw_find(&request, &QueryCancel::new(), &mut |event| match event {
                    FindEvent::Response {
                        identifier: Some(id),
                        ..
                    } => rows.push(id),
                    FindEvent::Done {
                        status,
                        error_comment,
                        ..
                    } if status & 0xF000 == 0xA000 || status & 0xF000 == 0xC000 => {
                        failure = Some(format!("status {status:04X} {error_comment}"));
                    }
                    FindEvent::HttpDone {
                        status, message, ..
                    } if status >= 300 => {
                        failure = Some(format!("HTTP {status} {message}"));
                    }
                    FindEvent::Rejected { reason, .. } | FindEvent::Aborted { reason, .. } => {
                        failure = Some(reason);
                    }
                    _ => {}
                });
            let result = match (result, failure) {
                (Err(e), _) => Err(e.0),
                (Ok(()), Some(f)) => Err(f),
                (Ok(()), None) => Ok(patients_from_study_rows(&rows).0),
            };
            TaskResult::QueryStudyFetched {
                browser_id,
                query_gen,
                result,
                target,
            }
        });
        Ok("Looking up the study in the archive…".to_owned())
    }

    /// The study a reveal asked for arrived: add it to the tree, then go on
    /// to the node.
    pub(super) fn on_query_study_fetched(
        &mut self,
        browser_id: u64,
        query_gen: u64,
        result: Result<Vec<Patient>, String>,
        target: PendingNavigation,
    ) {
        let Some(bi) = self.browser_idx_by_id(browser_id) else {
            return;
        };
        let tab = &mut self.browser_tabs[bi];
        if tab.query_generation != query_gen || tab.loading_patients {
            return; // the tree was replaced meanwhile
        }
        let patients = match result {
            Ok(p) if !p.is_empty() => p,
            Ok(_) => {
                self.status = "The archive does not know the study to reveal".to_owned();
                return;
            }
            Err(e) => {
                warn!("reveal: study lookup failed: {e}");
                self.status = format!("Could not look up the study to reveal: {e}");
                return;
            }
        };
        // D6: a study added by a custom query makes the tree a filtered view.
        tab.snapshot_key = None;
        let mut cursor = TreeCursor {
            patients: &mut tab.patients,
            state: &mut tab.tree_state,
            selection: &mut tab.selection,
        };
        if merge_patients(&mut cursor, patients).structural {
            tab.search_marks.clear();
        }
        tab.pending_navigation = Some(target);
        self.try_progress_pending_navigation(bi);
    }
}
