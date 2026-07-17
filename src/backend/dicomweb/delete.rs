//! Non-standard DICOMweb DELETE support (not part of PS3.18).
//!
//! Archives such as the DICOM Gateway implement `DELETE {base}/studies/{s}`,
//! `…/series/{r}` and `…/instances/{i}`, answering `200` + `{"deleted": n}`,
//! `404` when nothing matched and `405` when deletion is disabled or
//! unsupported. There is no capability advertisement, so the Delete command is
//! always offered and a 405 surfaces as a failure in the confirmation tab.
//!
//! Because some archives only accept study-level DELETE (e.g. dcm4chee-arc),
//! [`plan_delete_requests`] coalesces the checked instances into the fewest,
//! highest-level requests the selection allows.

use std::collections::HashMap;
use std::time::Duration;

use log::{debug, info, warn};

use super::DicomwebBackend;
use super::http::reqwest_error_chain;
use super::json::get_tag_str;
use crate::backend::delete::{
    CoverLevel, DeleteCapable, DeleteReport, DeleteScope, DeleteTarget, RemovalMode,
};
use crate::backend::{BackendError, DicomBackend, Series, StudyQuery};

/// Server-side deletion of a large study can far exceed the client's default
/// 30 s timeout.
const DELETE_TIMEOUT: Duration = Duration::from_secs(300);

/// Patient/study attributes shared by every target of one study; cosmetic for
/// the confirmation tree, so lookups degrade to empty strings.
#[derive(Default, Clone)]
struct StudyHeader {
    patient_id: String,
    patient_name: String,
    study_date: String,
    study_description: String,
}

impl DicomwebBackend {
    /// QIDO lookup of one study's display attributes.
    fn study_header(&self, study_uid: &str) -> StudyHeader {
        let params = vec![("StudyInstanceUID".to_owned(), study_uid.to_owned())];
        match self.send_json_query("studies", &params) {
            Ok(results) => results
                .first()
                .map(|ds| StudyHeader {
                    patient_id: get_tag_str(ds, "00100020"),
                    patient_name: get_tag_str(ds, "00100010"),
                    study_date: get_tag_str(ds, "00080020"),
                    study_description: get_tag_str(ds, "00081030"),
                })
                .unwrap_or_default(),
            Err(e) => {
                warn!("[DICOMWEB] delete: study lookup for {study_uid} failed: {e}");
                StudyHeader::default()
            }
        }
    }

    /// All instances of one series as delete targets.
    fn series_targets(
        &self,
        header: &StudyHeader,
        study_uid: &str,
        series: &Series,
    ) -> Result<Vec<DeleteTarget>, BackendError> {
        let instances =
            self.query_instances(study_uid, &series.series_instance_uid, &series.modality)?;
        Ok(instances
            .into_iter()
            .map(|inst| DeleteTarget {
                patient_id: header.patient_id.clone(),
                patient_name: header.patient_name.clone(),
                study_instance_uid: study_uid.to_owned(),
                study_date: header.study_date.clone(),
                study_description: header.study_description.clone(),
                series_instance_uid: series.series_instance_uid.clone(),
                modality: series.modality.clone(),
                series_description: series.series_description.clone(),
                sop_instance_uid: inst.sop_instance_uid,
                sop_class_uid: inst.sop_class_uid,
                instance_number: inst.instance_number,
                file_path: String::new(),
                shared: false,
            })
            .collect())
    }

    /// All instances of one study as delete targets.
    fn study_targets(
        &self,
        header: &StudyHeader,
        study_uid: &str,
    ) -> Result<Vec<DeleteTarget>, BackendError> {
        let mut out = Vec::new();
        for series in self.query_series(study_uid)? {
            out.extend(self.series_targets(header, study_uid, &series)?);
        }
        Ok(out)
    }

    /// Issue one DELETE. `Ok` means the covered instances are gone: `200`, or
    /// `404` = nothing matched (already absent, like a vanished local file).
    fn send_delete(&self, path: &str) -> Result<(), String> {
        let url = self.endpoint(path);
        debug!("DELETE {url}");
        let resp = self
            .client
            .delete(&url)
            .timeout(DELETE_TIMEOUT)
            .send()
            .map_err(|e| format!("request failed: {}", reqwest_error_chain(&e)))?;
        let status = resp.status();
        if status.is_success() || status == reqwest::StatusCode::NOT_FOUND {
            info!("[DICOMWEB] DELETE {url}: HTTP {status}");
            return Ok(());
        }
        if status == reqwest::StatusCode::METHOD_NOT_ALLOWED {
            return Err("deletion disabled or unsupported by the server (HTTP 405)".to_owned());
        }
        let body = resp.text().unwrap_or_default();
        Err(format!("HTTP {status} {}", body.trim()))
    }
}

impl DeleteCapable for DicomwebBackend {
    fn collect_reference_closure(&self, _sop_uid: &str) -> Result<Vec<DeleteTarget>, BackendError> {
        // Needs the local reference index; the UI never offers "Delete tree"
        // for DICOMweb backends.
        Err(BackendError(
            "Delete tree is not supported on DICOMweb backends".to_owned(),
        ))
    }

    fn collect_scope(&self, scope: &DeleteScope) -> Result<Vec<DeleteTarget>, BackendError> {
        match scope {
            DeleteScope::Patient(patient_id) => {
                let query = StudyQuery {
                    patient_id: Some(patient_id.clone()),
                    ..Default::default()
                };
                let patients = self.query_studies(&query)?;
                let mut out = Vec::new();
                for p in patients
                    .iter()
                    .filter(|p| p.patient_id.trim() == patient_id.trim())
                {
                    for study in &p.studies {
                        let header = StudyHeader {
                            patient_id: p.patient_id.clone(),
                            patient_name: p.patient_name.clone(),
                            study_date: study.study_date.clone(),
                            study_description: study.study_description.clone(),
                        };
                        out.extend(self.study_targets(&header, &study.study_instance_uid)?);
                    }
                }
                Ok(out)
            }
            DeleteScope::Study { study_uid } => {
                let header = self.study_header(study_uid);
                self.study_targets(&header, study_uid)
            }
            DeleteScope::Series {
                study_uid,
                series_uid,
            } => {
                let header = self.study_header(study_uid);
                match self
                    .query_series(study_uid)?
                    .into_iter()
                    .find(|s| &s.series_instance_uid == series_uid)
                {
                    Some(series) => self.series_targets(&header, study_uid, &series),
                    None => Ok(Vec::new()),
                }
            }
            DeleteScope::Instance {
                study_uid,
                series_uid,
                sop_uid,
            } => {
                let header = self.study_header(study_uid);
                match self
                    .query_series(study_uid)?
                    .into_iter()
                    .find(|s| &s.series_instance_uid == series_uid)
                {
                    Some(series) => {
                        let mut targets = self.series_targets(&header, study_uid, &series)?;
                        targets.retain(|t| &t.sop_instance_uid == sop_uid);
                        Ok(targets)
                    }
                    None => Ok(Vec::new()),
                }
            }
        }
    }

    fn delete_instances(
        &self,
        checked: &[DeleteTarget],
        all: &[DeleteTarget],
        max_cover: CoverLevel,
        on_progress: &mut dyn FnMut(usize, usize),
    ) -> Result<DeleteReport, BackendError> {
        let requests = plan_delete_requests(checked, all, max_cover);
        let total = checked.len();
        let mut report = DeleteReport::default();
        let mut done = 0usize;
        for req in requests {
            match self.send_delete(&req.path) {
                Ok(()) => report.deleted.extend(req.sop_uids.iter().cloned()),
                Err(msg) => {
                    warn!("[DICOMWEB] DELETE {} failed: {msg}", req.path);
                    report
                        .failed
                        .extend(req.sop_uids.iter().map(|s| (s.clone(), msg.clone())));
                }
            }
            done += req.sop_uids.len();
            on_progress(done, total);
        }
        Ok(report)
    }

    fn removal_mode(&self) -> RemovalMode {
        RemovalMode::RemoteArchive
    }
}

// ---------------------------------------------------------------------------
// Cover planning
// ---------------------------------------------------------------------------

/// One planned DELETE request and the checked instances it covers.
#[derive(Debug, PartialEq, Eq)]
struct PlannedDelete {
    /// URL path relative to the service root, e.g. `studies/{uid}`.
    path: String,
    /// SOP Instance UIDs of the checked instances this request covers.
    sop_uids: Vec<String>,
}

/// Coalesce the checked instances into the fewest DELETE requests: a study is
/// covered when every enumerated (`all`) instance of that study is checked, a
/// series when every enumerated instance of that series is checked; anything
/// partial falls back to per-instance requests. `max_cover` caps the claim at
/// the level the enumeration was complete for — an instance-scope enumeration
/// holds one instance and must not be mistaken for a whole series.
fn plan_delete_requests(
    checked: &[DeleteTarget],
    all: &[DeleteTarget],
    max_cover: CoverLevel,
) -> Vec<PlannedDelete> {
    let mut study_total: HashMap<&str, usize> = HashMap::new();
    let mut series_total: HashMap<(&str, &str), usize> = HashMap::new();
    for t in all {
        *study_total
            .entry(t.study_instance_uid.as_str())
            .or_insert(0) += 1;
        *series_total
            .entry((
                t.study_instance_uid.as_str(),
                t.series_instance_uid.as_str(),
            ))
            .or_insert(0) += 1;
    }

    // Group checked instances by study → series, preserving encounter order.
    struct SeriesGroup<'a> {
        series_uid: &'a str,
        sop_uids: Vec<String>,
    }
    struct StudyGroup<'a> {
        study_uid: &'a str,
        series: Vec<SeriesGroup<'a>>,
    }
    let mut studies: Vec<StudyGroup<'_>> = Vec::new();
    for t in checked {
        let sg = match studies
            .iter_mut()
            .find(|s| s.study_uid == t.study_instance_uid)
        {
            Some(sg) => sg,
            None => {
                studies.push(StudyGroup {
                    study_uid: &t.study_instance_uid,
                    series: Vec::new(),
                });
                studies.last_mut().unwrap()
            }
        };
        let ser = match sg
            .series
            .iter_mut()
            .find(|s| s.series_uid == t.series_instance_uid)
        {
            Some(ser) => ser,
            None => {
                sg.series.push(SeriesGroup {
                    series_uid: &t.series_instance_uid,
                    sop_uids: Vec::new(),
                });
                sg.series.last_mut().unwrap()
            }
        };
        ser.sop_uids.push(t.sop_instance_uid.clone());
    }

    let mut out = Vec::new();
    for sg in studies {
        let checked_in_study: usize = sg.series.iter().map(|s| s.sop_uids.len()).sum();
        if max_cover >= CoverLevel::Study
            && study_total.get(sg.study_uid) == Some(&checked_in_study)
        {
            out.push(PlannedDelete {
                path: format!("studies/{}", sg.study_uid),
                sop_uids: sg.series.into_iter().flat_map(|s| s.sop_uids).collect(),
            });
            continue;
        }
        for ser in sg.series {
            if max_cover >= CoverLevel::Series
                && series_total.get(&(sg.study_uid, ser.series_uid)) == Some(&ser.sop_uids.len())
            {
                out.push(PlannedDelete {
                    path: format!("studies/{}/series/{}", sg.study_uid, ser.series_uid),
                    sop_uids: ser.sop_uids,
                });
            } else {
                for sop in ser.sop_uids {
                    out.push(PlannedDelete {
                        path: format!(
                            "studies/{}/series/{}/instances/{sop}",
                            sg.study_uid, ser.series_uid
                        ),
                        sop_uids: vec![sop],
                    });
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(study: &str, series: &str, sop: &str) -> DeleteTarget {
        DeleteTarget {
            patient_id: "p".into(),
            patient_name: "n".into(),
            study_instance_uid: study.into(),
            study_date: String::new(),
            study_description: String::new(),
            series_instance_uid: series.into(),
            modality: "CT".into(),
            series_description: String::new(),
            sop_instance_uid: sop.into(),
            sop_class_uid: String::new(),
            instance_number: String::new(),
            file_path: String::new(),
            shared: false,
        }
    }

    fn paths(plans: &[PlannedDelete]) -> Vec<&str> {
        plans.iter().map(|p| p.path.as_str()).collect()
    }

    #[test]
    fn full_study_becomes_one_study_delete() {
        let all = vec![
            target("st1", "se1", "a"),
            target("st1", "se1", "b"),
            target("st1", "se2", "c"),
        ];
        let plans = plan_delete_requests(&all, &all, CoverLevel::Study);
        assert_eq!(paths(&plans), vec!["studies/st1"]);
        assert_eq!(plans[0].sop_uids, vec!["a", "b", "c"]);
    }

    #[test]
    fn partial_study_becomes_series_and_instance_deletes() {
        let all = vec![
            target("st1", "se1", "a"),
            target("st1", "se1", "b"),
            target("st1", "se2", "c"),
            target("st1", "se2", "d"),
        ];
        // se1 fully checked, se2 only partially.
        let checked = vec![
            target("st1", "se1", "a"),
            target("st1", "se1", "b"),
            target("st1", "se2", "c"),
        ];
        let plans = plan_delete_requests(&checked, &all, CoverLevel::Study);
        assert_eq!(
            paths(&plans),
            vec![
                "studies/st1/series/se1",
                "studies/st1/series/se2/instances/c",
            ]
        );
    }

    #[test]
    fn series_scope_never_claims_study_cover() {
        // Enumerated under a series scope: `all` holds exactly that series, so
        // a fully-checked set must emit a series DELETE, not a study DELETE.
        let all = vec![target("st1", "se1", "a"), target("st1", "se1", "b")];
        let plans = plan_delete_requests(&all, &all, CoverLevel::Series);
        assert_eq!(paths(&plans), vec!["studies/st1/series/se1"]);
    }

    #[test]
    fn instance_scope_never_claims_series_cover() {
        let all = vec![target("st1", "se1", "a")];
        let plans = plan_delete_requests(&all, &all, CoverLevel::Instance);
        assert_eq!(paths(&plans), vec!["studies/st1/series/se1/instances/a"]);
    }

    #[test]
    fn patient_scope_spans_multiple_studies() {
        let all = vec![
            target("st1", "se1", "a"),
            target("st2", "se2", "b"),
            target("st2", "se2", "c"),
        ];
        // st1 fully checked, st2 partially.
        let checked = vec![target("st1", "se1", "a"), target("st2", "se2", "b")];
        let plans = plan_delete_requests(&checked, &all, CoverLevel::Study);
        assert_eq!(
            paths(&plans),
            vec!["studies/st1", "studies/st2/series/se2/instances/b"]
        );
    }

    #[test]
    fn nothing_checked_plans_nothing() {
        let all = vec![target("st1", "se1", "a")];
        let plans = plan_delete_requests(&[], &all, CoverLevel::Study);
        assert!(plans.is_empty());
    }
}
