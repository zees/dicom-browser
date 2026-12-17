//! Applying a finished attribute save to everything that depends on the file
//! (plan-55 §7.3): the edited tab, every browser tree on that folder, the
//! persistent caches, and the other open tabs.

use crate::app::spawn::spawn_detached;
use std::collections::HashSet;

use crate::app::instance_title::instance_title;
use crate::app::tab_ids::tab_mut;
use crate::app::tree_update::StudyKey;
use crate::app::types::{PatientTag, SavedInstance, TabContent, TabGroup, TabId};
use crate::backend::LoadState;

use super::super::DicomBrowserApp;
use dicom_dictionary_std::tags;

fn sop_instance_uid(obj: &dicom_object::DefaultDicomObject) -> String {
    obj.element(tags::SOP_INSTANCE_UID)
        .ok()
        .and_then(|e| {
            e.to_str()
                .ok()
                .map(|s| s.trim_end_matches('\0').trim().to_owned())
        })
        .unwrap_or_default()
}

impl DicomBrowserApp {
    pub(super) fn on_attribute_saved(
        &mut self,
        tab_id: TabId,
        result: Result<Box<SavedInstance>, String>,
    ) {
        let saved = match result {
            Ok(saved) => saved,
            Err(e) => {
                if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id)
                    && let TabContent::Attribute { viewer, .. } = &mut tab.content
                {
                    viewer.finish_save(Err(e.clone()), String::new());
                }
                self.status = format!("Save failed: {e}");
                return;
            }
        };
        let SavedInstance {
            path,
            obj,
            stamp,
            save_as,
            reloaded,
            updates,
            touched,
            indexed,
        } = *saved;

        // ── The edited tab ──────────────────────────────────────────────
        let new_sop = sop_instance_uid(&obj);
        let mut old_sop = String::new();
        let message = if reloaded {
            format!("Reloaded {} from disk; edits discarded.", path.display())
        } else if !indexed {
            format!("Saved to {} (not in an open folder).", path.display())
        } else if save_as {
            format!("Saved a copy to {}.", path.display())
        } else {
            format!("Saved {}.", path.display())
        };
        let title = instance_title(&obj);
        let group = TabGroup::of(PatientTag::from_object(&obj));
        let uid_of = |tag| {
            obj.element(tag)
                .ok()
                .and_then(|e| {
                    e.to_str()
                        .ok()
                        .map(|s| s.trim_end_matches('\0').trim().to_owned())
                })
                .unwrap_or_default()
        };
        let new_study = uid_of(tags::STUDY_INSTANCE_UID);
        let new_series = uid_of(tags::SERIES_INSTANCE_UID);
        if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id) {
            tab.label = title.label;
            tab.detail = title.detail;
            tab.group = group.clone();
            tab.source_changed = false;
            if let TabContent::Attribute {
                viewer,
                edit,
                path: tab_path,
                sop_uid,
                diff_source,
                ..
            } = &mut tab.content
            {
                old_sop = std::mem::replace(sop_uid, new_sop.clone());
                *tab_path = path.clone();
                // Diffs and workspace recipes fetch this instance by its UIDs:
                // follow an edit of them.
                if let crate::app::types::DiffSource::Remote {
                    selection,
                    group: source_group,
                    ..
                } = diff_source
                {
                    selection.instance.sop_uid = new_sop.clone();
                    selection.instance.study_uid = new_study;
                    selection.instance.series_uid = new_series;
                    *source_group = group;
                }
                if let Some(target) = edit {
                    target.opened = stamp;
                }
                viewer.finish_save(Ok((path.clone(), obj)), message.clone());
            }
        }
        self.status = message;
        if reloaded {
            return;
        }

        let changed_sops: HashSet<String> = [old_sop, new_sop]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect();
        let marked = self.apply_rewrite(updates, &touched, &changed_sops, Some(tab_id));
        if marked > 0 {
            self.status.push_str(&format!(
                " {marked} other tab(s) show data from before the change."
            ));
        }
    }

    /// Bring everything that depends on rewritten files up to date (plan-55
    /// §7.3, plan-56 §2): every browser tree on the folder, the instance rows
    /// of its loaded series, the persistent caches of the archive, and the
    /// other open tabs. Returns how many tabs were marked as showing old data.
    ///
    /// `touched` names every series a rewrite affected — where the instances
    /// were as well as where they are now; `changed_sops` the SOP Instance
    /// UIDs, old and new. `skip_tab` is the tab that did the writing.
    pub(super) fn apply_rewrite(
        &mut self,
        updates: Vec<(u64, crate::app::types::FolderUpdate)>,
        touched: &[crate::backend::watch::TouchedSeries],
        changed_sops: &HashSet<String>,
        skip_tab: Option<TabId>,
    ) -> usize {
        let touched_studies: Vec<String> = {
            let mut v: Vec<String> = touched
                .iter()
                .map(|t| t.study_instance_uid.clone())
                .collect();
            v.sort();
            v.dedup();
            v
        };
        let touched_series: HashSet<&str> = touched
            .iter()
            .map(|t| t.series_instance_uid.as_str())
            .collect();
        let touched_patients: HashSet<&str> =
            touched.iter().map(|t| t.patient_id.as_str()).collect();

        for (browser_id, update) in updates {
            self.on_folder_synced(&[browser_id], update);
            // `on_folder_synced` refreshes study and series *lists*; the
            // instance rows of loaded series (InstanceNumber, the instance
            // that moved) need the deep re-read (plan-47's worker).
            let Some(bi) = self.browser_idx_by_id(browser_id) else {
                continue;
            };
            let tab = &self.browser_tabs[bi];
            let Some(backend) = tab.backend.clone() else {
                continue;
            };
            let mut jobs: Vec<(StudyKey, Vec<String>)> = Vec::new();
            for patient in &tab.patients {
                for study in &patient.studies {
                    if !touched_studies.contains(&study.study_instance_uid)
                        || study.load_state != LoadState::Loaded
                        || study
                            .series
                            .iter()
                            .any(|s| s.load_state == LoadState::Loading)
                    {
                        continue;
                    }
                    let loaded_series = study
                        .series
                        .iter()
                        .filter(|s| s.load_state == LoadState::Loaded)
                        .map(|s| s.series_instance_uid.clone())
                        .collect();
                    jobs.push((
                        StudyKey {
                            patient_id: patient.patient_id.clone(),
                            study_uid: study.study_instance_uid.clone(),
                        },
                        loaded_series,
                    ));
                }
            }
            if !jobs.is_empty() {
                self.spawn_study_reread(tab.id, tab.query_generation, backend, jobs);
            }

            // ── Persistent caches of this archive ───────────────────────
            if let Some(conn) = self.browser_tabs[bi].connection.as_ref() {
                let archive_key = crate::sqlite_cache::archive_key(conn);
                let studies = touched_studies.clone();
                let per_patient: Vec<(String, Vec<String>)> = touched_patients
                    .iter()
                    .map(|pid| {
                        let studies = touched
                            .iter()
                            .filter(|t| t.patient_id == *pid)
                            .map(|t| t.study_instance_uid.clone())
                            .collect();
                        ((*pid).to_owned(), studies)
                    })
                    .collect();
                spawn_detached("cache-forget-studies", move || {
                    crate::rt_bundle_cache::RtBundleCache::open_default()
                        .forget_studies(&archive_key, &studies);
                    let previews = crate::preview_cache::PreviewCache::open_default();
                    for (pid, studies) in per_patient {
                        previews.forget_studies(&archive_key, &pid, &studies);
                    }
                });
            }
        }

        // ── Other open tabs ─────────────────────────────────────────────
        let hit = |sop: &str| !sop.is_empty() && changed_sops.contains(sop);
        let mut stale_overviews: Vec<TabId> = Vec::new();
        let mut marked = 0usize;
        for tab in &mut self.instance_tabs {
            if Some(tab.id) == skip_tab {
                continue;
            }
            let affected = match &tab.content {
                TabContent::Mpr { series_uid, .. }
                | TabContent::Radial { series_uid, .. }
                | TabContent::RtImages { series_uid, .. } => {
                    touched_series.contains(series_uid.as_str())
                }
                TabContent::Attribute { sop_uid, .. }
                | TabContent::StructuredReport { sop_uid, .. }
                | TabContent::EncapsulatedPdf { sop_uid, .. }
                | TabContent::MlcLeaves { sop_uid, .. }
                | TabContent::DoseReference { sop_uid, .. } => hit(sop_uid),
                TabContent::Diff {
                    left_sop_uid,
                    right_sop_uid,
                    ..
                } => hit(left_sop_uid) || hit(right_sop_uid),
                TabContent::PatientOverview { .. } => {
                    if tab
                        .group
                        .patient()
                        .is_some_and(|p| touched_patients.contains(p.key().0))
                    {
                        stale_overviews.push(tab.id);
                    }
                    false
                }
                _ => false,
            };
            if affected && !tab.source_changed {
                tab.source_changed = true;
                marked += 1;
            }
        }
        for id in stale_overviews {
            self.flag_overview_stale(id);
            marked += 1;
        }
        marked
    }
}
