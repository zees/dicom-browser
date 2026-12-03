use super::super::DicomBrowserApp;
use super::super::types::{TabContent, TabGroup, TabId, TaskResult, ViewerTabInit};
use crate::app::spawn::spawn_task;

impl DicomBrowserApp {
    /// The `FhirConfig` of the active browser tab, if it is a FHIR connection.
    /// Used both to gate the "Create Notification" menu item and to resolve the
    /// target server for the created subscription.
    pub(in crate::app) fn active_fhir_config(&self) -> Option<crate::config::FhirConfig> {
        self.fhir_config_of(self.active_browser)
    }

    /// [`active_fhir_config`](Self::active_fhir_config) for browser tab `bi` —
    /// for a pane of the split Tree View that is not focused (plan-81 §3.2).
    pub(in crate::app) fn fhir_config_of(&self, bi: usize) -> Option<crate::config::FhirConfig> {
        let tab = self.browser_tabs.get(bi)?;
        // Only when a backend is actually connected.
        tab.backend.as_ref()?;
        match tab.connection.as_ref() {
            Some(crate::config::Connection::Fhir(cfg)) => Some(cfg.clone()),
            _ => None,
        }
    }

    /// Create a FHIR Subscription scoped to a specific patient (`si == None`) or
    /// a specific study (`si == Some`), reusing the webhook base/port/client-id
    /// defaults held in `fhir_state` (the same ones the FHIR Subscriptions
    /// dialog uses). Targets by DICOM identifier because tree nodes carry the
    /// DICOM PatientID / Study Instance UID, not the FHIR logical id.
    pub(super) fn handle_create_notification(&mut self, pi: usize, si: Option<usize>) {
        let Some(cfg) = self.active_fhir_config() else {
            self.status = "Create Notification requires an active FHIR connection.".to_owned();
            return;
        };
        let Some(patient) = self.browser().patients.get(pi) else {
            return;
        };

        let (criteria, scope) = match si {
            None => {
                let pid = patient.patient_id.trim();
                if pid.is_empty() {
                    self.status = "Cannot subscribe: patient has no identifier.".to_owned();
                    return;
                }
                (
                    format!("Patient?identifier={pid}"),
                    format!("Patient {pid}"),
                )
            }
            Some(si) => {
                let Some(study) = patient.studies.get(si) else {
                    return;
                };
                let uid = study.study_instance_uid.trim();
                if uid.is_empty() {
                    self.status = "Cannot subscribe: study has no Study Instance UID.".to_owned();
                    return;
                }
                // FHIR token search `system|value`; mirrors how the FHIR backend
                // already queries ImagingStudy by DICOM UID.
                (
                    format!("ImagingStudy?identifier=urn:dicom:uid|{uid}"),
                    format!("Study {uid}"),
                )
            }
        };

        self.fhir_state.create(&cfg, &criteria);
        // Surface the create result (from fhir_state.status) in the main status bar.
        self.status = format!("{} [{scope}]", self.fhir_state.status);
    }

    /// Open (or focus) the FHIR notifications tree tab. Singleton — its data
    /// lives in the shared `fhir_state`, so the tab only carries view state.
    pub(in crate::app) fn open_fhir_notifications(&mut self) {
        if let Some(idx) = self
            .instance_tabs
            .iter()
            .position(|t| matches!(&t.content, TabContent::FhirNotifications { .. }))
        {
            self.active_tab = idx;
            self.show_viewer = true;
            return;
        }
        let (tab_idx, _) = self.push_tab(ViewerTabInit {
            origin_address: self.active_origin_address(),
            // Not a patient's object: the notifications view is a singleton fed
            // by the shared FHIR state.
            group: TabGroup::Misc,
            label: "FHIR".to_owned(),
            detail: None,
            content: TabContent::FhirNotifications {
                viewer: Box::new(
                    crate::ui::fhir_notifications_view::FhirNotificationsView::default(),
                ),
            },
        });
        self.active_tab = tab_idx;
        self.show_viewer = true;
    }

    /// Open (or focus) a tab showing the FHIR `ImagingStudy` resource for
    /// `study_uid`. Uses the resource already cached by the FHIR backend when the
    /// tree was listed (no network, works on any server); only falls back to a
    /// per-study query if it isn't cached.
    pub(in crate::app) fn open_fhir_imaging_study(
        &mut self,
        study_uid: String,
        group: TabGroup,
    ) -> Option<TabId> {
        if let Some(idx) = self.instance_tabs.iter().position(|t| {
            matches!(&t.content, TabContent::FhirResource { study_uid: u, .. } if *u == study_uid)
        }) {
            self.active_tab = idx;
            self.show_viewer = true;
            return Some(self.instance_tabs[idx].id);
        }

        // Preferred path: the raw ImagingStudy is already cached in the backend
        // from when the study tree was populated. Open the tab fully loaded.
        if let Some(resource) = self
            .browser()
            .backend
            .as_ref()
            .and_then(|b| b.fhir_imaging_study(&study_uid))
        {
            let mut viewer = crate::ui::fhir_resource_view::FhirResourceView::default();
            viewer.set_resource(resource);
            let label = viewer
                .tab_label()
                .unwrap_or_else(|| "ImagingStudy".to_owned());
            let (tab_idx, tab_id) = self.push_tab(ViewerTabInit {
                origin_address: self.active_origin_address(),
                group,
                label,
                detail: None,
                content: TabContent::FhirResource {
                    study_uid,
                    viewer: Box::new(viewer),
                    loading: false,
                },
            });
            self.active_tab = tab_idx;
            self.show_viewer = true;
            return Some(tab_id);
        }

        // Fallback: not cached — fetch it from the active FHIR connection async.
        let Some(cfg) = self.active_fhir_config() else {
            self.status =
                "View ImagingStudy: study not cached and no active FHIR connection.".to_owned();
            return None;
        };

        let (tab_idx, tab_id) = self.push_tab(ViewerTabInit {
            origin_address: self.active_origin_address(),
            group,
            label: "ImagingStudy".to_owned(),
            detail: None,
            content: TabContent::FhirResource {
                study_uid: study_uid.clone(),
                viewer: Box::new(crate::ui::fhir_resource_view::FhirResourceView::default()),
                loading: true,
            },
        });
        self.active_tab = tab_idx;
        self.show_viewer = true;

        let base = cfg.address.trim_end_matches('/').to_owned();
        let auth = crate::backend::dicomweb::http::HttpAuth::from(&cfg);
        spawn_task("fhir-imaging-study", self.worker(), move || {
            let url = format!("{base}/ImagingStudy?identifier=urn:dicom:uid|{study_uid}");
            let result = crate::backend::fhir::updates::get_fhir_json(&url, &auth)
                .and_then(|bundle| extract_imaging_study(&bundle, &study_uid));
            TaskResult::FhirResourceReady { tab_id, result }
        });
        Some(tab_id)
    }
}

/// Pull the `ImagingStudy` resource matching `uid` out of a search-result
/// `Bundle`; prefer an exact StudyInstanceUID match, else fall back to the first
/// ImagingStudy in the bundle.
fn extract_imaging_study(
    bundle: &serde_json::Value,
    uid: &str,
) -> Result<serde_json::Value, String> {
    use serde_json::Value;
    let Some(entries) = bundle.get("entry").and_then(Value::as_array) else {
        return Err(format!("ImagingStudy {uid} not found (empty response)."));
    };
    let mut first: Option<Value> = None;
    for e in entries {
        let Some(res) = e.get("resource") else {
            continue;
        };
        if res.get("resourceType").and_then(Value::as_str) != Some("ImagingStudy") {
            continue;
        }
        if crate::backend::fhir::updates::imaging_study_uid(res).as_deref() == Some(uid) {
            return Ok(res.clone());
        }
        if first.is_none() {
            first = Some(res.clone());
        }
    }
    first.ok_or_else(|| format!("ImagingStudy with StudyInstanceUID {uid} not found."))
}

impl DicomBrowserApp {
    pub(super) fn view_imaging_study(&mut self, pi: usize, si: usize) {
        if let Some(uid) = self
            .browser()
            .patients
            .get(pi)
            .and_then(|p| p.studies.get(si))
            .map(|s| s.study_instance_uid.clone())
            .filter(|u| !u.is_empty())
        {
            self.open_fhir_imaging_study(uid, self.patient_group(pi));
        } else {
            self.status = "Study has no Study Instance UID.".to_owned();
        }
    }
}
