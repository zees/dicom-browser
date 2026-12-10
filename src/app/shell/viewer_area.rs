//! The Viewer area: patient tabs on top, the selected patient's instance tabs
//! (and the active tab's content) below.
//!
//! Drawn identically whether the Viewer is the right-hand panel or fills the
//! central panel, so both call sites share this one entry point.

use super::super::DicomBrowserApp;
use super::super::tabs::{
    PatientTabAction, ViewerGroup, area_title_tab, derive_groups, show_instance_tabs,
    show_patient_tab_strip,
};

impl DicomBrowserApp {
    /// Draw the whole Viewer area and apply everything the user did in it.
    pub(super) fn show_viewer_area(&mut self, ui: &mut egui::Ui) {
        // Nothing open: keep the plain title tab, whose ✕ hides the area.
        if self.instance_tabs.is_empty() {
            if area_title_tab(ui, "Viewer") {
                self.show_viewer = false;
            }
            let actions = show_instance_tabs(
                &mut self.instance_tabs,
                &mut self.active_tab,
                &[],
                self.tab_bar_position,
                &mut self.fhir_state,
                None,
                ui,
            );
            self.handle_tab_actions(actions, ui);
            return;
        }

        // The shown group is derived from the active tab, so that index must be
        // in range for the strip below to render the tab whose content it shows.
        self.active_tab = self.active_tab.min(self.instance_tabs.len() - 1);

        let mut groups = derive_groups(&self.instance_tabs);
        let mut active_group = self.active_group_idx(&groups);
        let actions = show_patient_tab_strip(ui, &groups, active_group);
        // Applied before the instance strip is drawn (deferred-mutation
        // convention): a group switch or close must not leave the strip below
        // rendering last frame's indices.
        if !actions.is_empty() {
            self.apply_patient_tab_actions(actions, &groups);
            groups = derive_groups(&self.instance_tabs);
            active_group = self.active_group_idx(&groups);
        }

        let visible = groups
            .get(active_group)
            .map(|g| g.tabs.clone())
            .unwrap_or_default();

        // The active query tab's connection list follows the browser tabs.
        self.refresh_query_tab_connections();

        // Resolved here as plain field accesses (not behind a `&self` method,
        // and not inside a closure that would need to capture `self` as a
        // whole) so the borrow of `self.browser_tabs` this needs can coexist
        // with the `&mut self.instance_tabs` handed to `show_instance_tabs`
        // right below — they are disjoint fields, but the borrow checker only
        // sees that when the field paths are written out directly.
        let mut overview_ctx = None;
        if let Some(tab) = self.instance_tabs.get(self.active_tab)
            && let super::super::types::TabContent::PatientOverview {
                browser_id,
                series_queue,
                stale,
                ..
            } = &tab.content
            && let Some(group_tag) = tab.group.patient()
        {
            let bi = self.browser_tabs.iter().position(|t| t.id == *browser_id);
            let (patients, has_delete_backend): (&[crate::backend::Patient], bool) = match bi {
                Some(bi) => (
                    self.browser_tabs[bi].patients.as_slice(),
                    self.browser_tabs[bi].delete_backend.is_some(),
                ),
                None => (&[], false),
            };
            let pi = patients.iter().position(|p| {
                super::super::types::PatientTag::from_patient(p).key() == group_tag.key()
            });
            overview_ctx = Some(crate::ui::patient_overview::PatientOverviewCtx {
                patients,
                pi,
                has_delete_backend,
                thumbs_running: series_queue.is_some(),
                stale: *stale,
            });
        }

        let actions = show_instance_tabs(
            &mut self.instance_tabs,
            &mut self.active_tab,
            &visible,
            self.tab_bar_position,
            &mut self.fhir_state,
            overview_ctx,
            ui,
        );
        // The strip closes tabs on the vector directly; drop what the app
        // still holds for them.
        self.forget_closed_tabs();
        // After the strip, which is where a tab click lands.
        self.remember_active_group_tab(&groups);
        self.handle_tab_actions(actions, ui);

        // Closing the last patient tab (or its last instance tab) closes the
        // whole Viewer area rather than leaving an empty one behind.
        if self.instance_tabs.is_empty() {
            self.show_viewer = false;
        }
    }

    /// Which patient tab is showing: the one holding the active viewer tab.
    /// Derived rather than stored, so the two can never drift — and so every
    /// `self.active_tab = idx` focus path elsewhere brings the right patient
    /// tab forward on its own.
    fn active_group_idx(&self, groups: &[ViewerGroup]) -> usize {
        groups
            .iter()
            .position(|g| g.tabs.contains(&self.active_tab))
            .unwrap_or(0)
    }

    fn apply_patient_tab_actions(
        &mut self,
        actions: Vec<PatientTabAction>,
        groups: &[ViewerGroup],
    ) {
        for action in actions {
            match action {
                PatientTabAction::Select(g) => {
                    let Some(group) = groups.get(g) else { continue };
                    // Return to the tab the user last had open in that patient,
                    // remembered as a position *within the group* so a closed
                    // tab elsewhere cannot shift it out of the group. Clamped,
                    // so it always resolves to one of this group's tabs.
                    let ordinal = self
                        .last_active_in_group
                        .get(&group.key())
                        .copied()
                        .unwrap_or(usize::MAX)
                        .min(group.tabs.len().saturating_sub(1));
                    if let Some(&idx) = group.tabs.get(ordinal) {
                        self.active_tab = idx;
                    }
                }
                PatientTabAction::CloseGroup(g) => {
                    let Some(group) = groups.get(g) else { continue };
                    for &i in group.tabs.iter().rev() {
                        self.remove_tab(i);
                    }
                    self.active_tab = self
                        .active_tab
                        .min(self.instance_tabs.len().saturating_sub(1));
                    self.last_active_in_group.remove(&group.key());
                }
                PatientTabAction::ExportGroup(g) => {
                    if let Some(tag) = groups.get(g).and_then(|group| group.tag.clone()) {
                        self.open_export_workspace_dialog(Some(tag));
                    }
                }
                PatientTabAction::HideViewer => self.show_viewer = false,
            }
        }
    }

    /// Remember where the active tab sits inside its patient group, so
    /// switching back to that patient returns to what the user was last looking
    /// at. Called once per frame, after the Viewer has been drawn.
    fn remember_active_group_tab(&mut self, groups: &[ViewerGroup]) {
        if let Some(group) = groups.iter().find(|g| g.tabs.contains(&self.active_tab))
            && let Some(ordinal) = group.tabs.iter().position(|&i| i == self.active_tab)
        {
            self.last_active_in_group.insert(group.key(), ordinal);
        }
    }
}
