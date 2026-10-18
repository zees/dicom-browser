//! Applying what the archive tree cache and its delta probes produced
//! (plan-46 §4.3, §4.5).
//!
//! Two arrivals, and neither introduces a merge of its own:
//!
//! - a **stored snapshot**, which while a query runs is an unusually early
//!   *partial* and rides plan-45's inbox, so the final result reconciles rather
//!   than rebuilds without a `seeded_from_cache` flag existing anywhere;
//! - a **probe answer**, whose scoped half goes through plan-47's
//!   `reconcile_scopes` — the same verb the *Reload patient* menu action and
//!   the change feed already drive.
//!
//! What is genuinely new here is the bookkeeping that makes a probe answer
//! *end* a connect: a `UpToDate` or `Scoped` outcome replaces the top-level
//! query, so this is where `loading_patients` is cleared and where the
//! deep-link, bundle-restore and overview-reload continuations that
//! `on_patients_loaded` runs have to run too.

use std::time::SystemTime;

use crate::archive_tree_cache::SnapshotOrigin;
use crate::backend::Patient;
use crate::backend::watch::ChangedScope;

use super::super::DicomBrowserApp;
use super::super::types::BrowseHint;

impl DicomBrowserApp {
    /// Paint this archive's stored patient/study snapshot (plan-46 §4.3).
    pub(super) fn on_cached_tree_loaded(
        &mut self,
        browser_id: u64,
        query_gen: u64,
        patients: Vec<Patient>,
        fetched_at: SystemTime,
        complete: bool,
    ) {
        let Some(bi) = self.browser_idx_by_id(browser_id) else {
            return; // tab closed
        };
        let tab = &mut self.browser_tabs[bi];
        // The snapshot is read after the generation is bumped, so a stale one
        // can only mean the user connected somewhere else in between — in which
        // case it belongs to an archive this tab is no longer looking at.
        if query_gen != tab.query_generation {
            return;
        }
        tab.browse_hint = BrowseHint::Cached {
            fetched_at,
            complete,
            failure: None,
        };
        if patients.is_empty() {
            return;
        }
        if tab.loading_patients {
            // Exactly what a backend's own partial does: additive, merged by
            // identity, and `flush_partial_patients` sets `partial_applied_at`
            // so the query's result reconciles into this tree instead of
            // replacing it. Two partials describing the same patient are
            // harmless by construction, which is why a warm filesystem index
            // and a snapshot need no special case for each other.
            tab.partial_inbox.extend(patients);
        } else {
            // *Show last known view*: no query is running, so there is no
            // partial pipeline to ride.
            let mut cursor = crate::app::tree_update::TreeCursor {
                patients: &mut tab.patients,
                state: &mut tab.tree_state,
                selection: &mut tab.selection,
            };
            crate::app::tree_update::merge_patients(&mut cursor, patients);
            tab.search_marks.clear();
            self.status = format!(
                "{}Showing the last known view — press ⟳ to update it",
                self.tab_status_prefix(bi)
            );
        }
    }

    /// Finish a connect that a delta probe answered instead of a full query
    /// (plan-46 §4.4).
    pub(super) fn on_archive_delta_applied(
        &mut self,
        browser_id: u64,
        query_gen: u64,
        summary: &str,
        scopes: &[ChangedScope],
        fresh: Vec<Patient>,
        ui: &mut egui::Ui,
    ) {
        let Some(bi) = self.browser_idx_by_id(browser_id) else {
            return; // tab closed
        };
        if query_gen != self.browser_tabs[bi].query_generation
            || !self.browser_tabs[bi].loading_patients
        {
            return; // superseded or stopped
        }
        // The snapshot may still be sitting in the inbox: the probe can answer
        // faster than the next frame's merge. Flush before the loading flag
        // goes down, or the tree it was meant to paint is dropped.
        self.flush_partial_patients(bi);

        let tab = &mut self.browser_tabs[bi];
        tab.loading_patients = false;
        tab.patients_load_progress = None;
        tab.query_checkin = None;
        tab.query_cancel = None;
        tab.partial_inbox.clear();
        tab.partial_applied_at = None;
        // The tree is as current as the probe can make it, so it is no longer a
        // view of the past.
        tab.browse_hint = BrowseHint::None;

        if !scopes.is_empty() {
            let mut cursor = crate::app::tree_update::TreeCursor {
                patients: &mut tab.patients,
                state: &mut tab.tree_state,
                selection: &mut tab.selection,
            };
            let outcome = crate::app::tree_update::reconcile_scopes(&mut cursor, scopes, fresh);
            if outcome.structural {
                tab.search_marks.clear();
            }
            // Mark what the update brought, so the difference is visible rather
            // than a silent reflow (plan-46 §5). A removal marks nothing: there
            // is no row left to point at.
            for (patient_id, study_uid) in outcome.added.iter().chain(outcome.updated.iter()) {
                tab.changed_studies.insert(study_uid.clone());
                tab.changed_patients.insert(patient_id.clone());
            }
        }

        // The reconciled tree is the archive's current state as far as anything
        // here knows, so it is what the next connect should paint. As a
        // *delta*: the clock the scheduled full sweep is measured against
        // belongs to the last sweep, or an archive that keeps answering its
        // probe would postpone that sweep for ever (plan-46 §4.6).
        if !scopes.is_empty() {
            self.store_archive_snapshot(bi, true, SnapshotOrigin::Delta);
        }

        let n = self.browser_tabs[bi].patients.len();
        self.status = format!(
            "{}Connected: {} ({n} patients, {summary})",
            self.tab_status_prefix(bi),
            self.browser_tabs[bi].address
        );
        log::info!("[archive_cache] connect answered by delta probe: {summary}");

        // The same three continuations `on_patients_loaded` runs: a deep link
        // can now resolve, a `.dwz` restore was waiting on a tree, and a Patient
        // Overview asked to be rebuilt from one.
        self.try_progress_pending_navigation(bi, ui.ctx());
        self.try_finish_bundle_restore(browser_id, ui.ctx());
        self.try_finish_overview_reload(bi, ui.ctx());
    }
}
