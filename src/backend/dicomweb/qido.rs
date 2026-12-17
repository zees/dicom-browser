//! QIDO-RS request plumbing and the study query.

use crate::backend::dicomweb::http::SendTraced as _;
use std::collections::{BTreeMap, HashSet};

use dicom_core::header::Header;
use dicom_core::value::Value as DicomValue;
use dicom_object::InMemDicomObject;
use log::{debug, error, info};
use serde_json::Value;

use super::DicomwebBackend;
use super::http::https_mismatch_hint;
use super::json::{collect_attributes, get_tag_str};
use crate::backend::{
    BackendError, DicomAttribute, LoadState, Patient, QueryCancel, Study, StudyQuery,
    StudyQueryObserver,
};

impl DicomwebBackend {
    /// Issue a QIDO-RS query. Each request is bounded by the HTTP client's own
    /// request timeout — not by the UI's query check-in interval, which only
    /// governs when the user is *asked* whether to keep waiting.
    pub(super) fn send_json_query(
        &self,
        suffix: &str,
        params: &[(String, String)],
    ) -> Result<Vec<Value>, BackendError> {
        let url = self.endpoint(suffix);
        let mut request_url = reqwest::Url::parse(&url)
            .map_err(|e| BackendError(format!("Invalid DICOMweb URL {url}: {e}")))?;
        {
            let mut query = request_url.query_pairs_mut();
            for (key, value) in params {
                query.append_pair(key, value);
            }
        }
        debug!("QIDO-RS GET {request_url}");
        let result = self.query_json(&url, &request_url);
        crate::audit::query(
            crate::audit::Peer::http(&self.base_url),
            crate::audit::QueryRecord::Http {
                url: request_url.to_string(),
            },
            result.is_ok(),
        );
        result
    }

    /// The request behind [`Self::send_json_query`]; `url` is the endpoint
    /// without the query string, for messages.
    fn query_json(
        &self,
        url: &str,
        request_url: &reqwest::Url,
    ) -> Result<Vec<Value>, BackendError> {
        let request = self.client.get(request_url.clone());
        let resp = request.send_traced("QIDO-RS").map_err(|e| {
            error!("QIDO-RS request failed for {request_url}: {e}");
            BackendError(format!(
                "DICOMweb request failed for {url}: {e}{}",
                https_mismatch_hint(url, &e)
            ))
        })?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().unwrap_or_default();
            error!("QIDO-RS HTTP {status} for {request_url}: {body}");
            return Err(BackendError(format!(
                "DICOMweb request failed for {url}: HTTP {status} {body}"
            )));
        }

        let status = resp.status();
        let body = resp.bytes().map_err(|e| {
            error!("QIDO-RS reading body from {request_url} failed: {e}");
            BackendError(format!("DICOMweb request failed for {url}: {e}"))
        })?;
        let results = parse_qido_body(status, &body).map_err(|e| {
            error!("QIDO-RS invalid JSON from {request_url}: {e}");
            BackendError(format!("Invalid DICOMweb JSON response for {url}: {e}"))
        })?;
        debug!("QIDO-RS {request_url} → {} results", results.len());
        Ok(results)
    }

    /// Shared QIDO-RS study query for both the plain and cancellable entry
    /// points. The cancel flag is checked before every request so a query the
    /// user stopped unwinds at the next page boundary.
    pub(super) fn query_studies_impl(
        &self,
        query: &StudyQuery,
        cancel: &QueryCancel,
        observer: &mut dyn StudyQueryObserver,
    ) -> Result<Vec<Patient>, BackendError> {
        debug!("QIDO-RS query_studies: {}", self.base_url);
        let mut common_params: Vec<(String, String)> = Vec::new();
        if let Some(v) = query.date_range() {
            common_params.push(("StudyDate".to_owned(), v));
        }
        if let Some(v) = &query.modality {
            common_params.push(("ModalitiesInStudy".to_owned(), v.clone()));
        }
        if let Some(v) = &query.accession_number {
            common_params.push(("AccessionNumber".to_owned(), v.clone()));
        }
        if let Some(v) = &query.study_description {
            common_params.push(("StudyDescription".to_owned(), v.clone()));
        }

        let name_term = query
            .patient_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let id_term = query
            .patient_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        // Some servers do not support combining PatientName and PatientID as
        // an AND query for broad searches, so run them as separate calls.
        let query_terms: Vec<(String, String)> = match (name_term, id_term) {
            (Some(name), Some(id)) => vec![
                ("PatientName".to_owned(), name),
                ("PatientID".to_owned(), id),
            ],
            (Some(term), None) => vec![
                ("PatientName".to_owned(), term.clone()),
                ("PatientID".to_owned(), term),
            ],
            (None, Some(id)) => vec![("PatientID".to_owned(), id)],
            (None, None) => Vec::new(),
        };

        let mut datasets: Vec<Value> = Vec::new();
        let mut seen_study_uids: HashSet<String> = HashSet::new();

        if query_terms.is_empty() {
            cancel.check()?;
            datasets = self.send_json_query("studies", &common_params)?;
        } else {
            for (key, value) in query_terms {
                cancel.check()?;
                let mut params = common_params.clone();
                params.push((key, value));

                let first_new = datasets.len();
                for ds in self.send_json_query("studies", &params)? {
                    let study_uid = get_tag_str(&ds, "0020000D");
                    if study_uid.is_empty() || seen_study_uids.insert(study_uid) {
                        datasets.push(ds);
                    }
                }
                // A name+ID search is two requests; show the first one's
                // answer while the second runs (plan-45 §3.7).
                observer.partial(group_study_datasets(&datasets[first_new..]));
            }
        }

        let patients = group_study_datasets(&datasets);
        info!("QIDO-RS query_studies: {} patient(s) found", patients.len());
        Ok(patients)
    }
}

/// The `includefield` values that ask for a C-FIND-style key template: one
/// dotted path per leaf (`300C0002.300C0020.300C0004.300C0006`), never a bare
/// top-level sequence tag — that returns the whole element, and for a
/// structure set's (3006,0010) that is far more than the leaves wanted. A
/// sequence key without nested keys is asked for whole.
pub(super) fn includefield_paths(template: &InMemDicomObject) -> Vec<String> {
    fn walk(obj: &InMemDicomObject, prefix: &str, out: &mut Vec<String>) {
        for elem in obj.iter() {
            let tag = elem.tag();
            let path = format!("{prefix}{:04X}{:04X}", tag.group(), tag.element());
            match elem.value() {
                DicomValue::Sequence(seq)
                    if seq
                        .items()
                        .first()
                        .is_some_and(|i| i.iter().next().is_some()) =>
                {
                    walk(&seq.items()[0], &format!("{path}."), out);
                }
                _ => out.push(path),
            }
        }
    }
    let mut out = Vec::new();
    walk(template, "", &mut out);
    out
}

/// Group STUDY-level QIDO-RS results into patients — by Patient ID, or by name
/// when the ID is empty.
/// Decode a successful QIDO-RS response body.
///
/// PS3.18 lets an origin server answer "no matches" with
/// `204 No Content`, and some answer `200` with an empty body; both mean an
/// empty result, not malformed JSON.
fn parse_qido_body(
    status: reqwest::StatusCode,
    body: &[u8],
) -> Result<Vec<Value>, serde_json::Error> {
    if status == reqwest::StatusCode::NO_CONTENT || body.trim_ascii().is_empty() {
        return Ok(Vec::new());
    }
    serde_json::from_slice(body)
}

fn group_study_datasets(datasets: &[Value]) -> Vec<Patient> {
    let mut grouped: BTreeMap<String, Patient> = BTreeMap::new();

    for ds in datasets {
        let patient_id = get_tag_str(ds, "00100020");
        let patient_name = get_tag_str(ds, "00100010");
        let birth_date = get_tag_str(ds, "00100030");
        let sex = get_tag_str(ds, "00100040");

        let study = Study {
            study_instance_uid: get_tag_str(ds, "0020000D"),
            study_date: get_tag_str(ds, "00080020"),
            study_description: get_tag_str(ds, "00081030"),
            accession_number: get_tag_str(ds, "00080050"),
            series: Vec::new(),
            attributes: collect_attributes(ds),
            load_state: LoadState::NotLoaded,
        };

        let key = if patient_id.is_empty() {
            patient_name.clone()
        } else {
            patient_id.clone()
        };

        grouped
            .entry(key)
            .and_modify(|p| p.studies.push(study.clone()))
            .or_insert_with(|| Patient {
                patient_id: patient_id.clone(),
                patient_name: patient_name.clone(),
                birth_date: birth_date.clone(),
                sex: sex.clone(),
                studies: vec![study],
                attributes: vec![
                    DicomAttribute::new("(0010,0010)", "Patient Name", &patient_name),
                    DicomAttribute::new("(0010,0020)", "Patient ID", &patient_id),
                    DicomAttribute::new("(0010,0030)", "Patient Birth Date", &birth_date),
                    DicomAttribute::new("(0010,0040)", "Patient Sex", &sex),
                ],
            });
    }

    grouped.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::{includefield_paths, parse_qido_body};
    use dicom_core::value::{DataSetSequence, Value as DicomValue};
    use dicom_core::{DataElement, PrimitiveValue, Tag, VR};
    use dicom_dictionary_std::tags;
    use dicom_object::InMemDicomObject;
    use reqwest::StatusCode;

    fn key(tag: Tag, vr: VR) -> DataElement<InMemDicomObject> {
        DataElement::new(tag, vr, PrimitiveValue::Empty)
    }

    fn seq_key(
        tag: Tag,
        nested: Vec<DataElement<InMemDicomObject>>,
    ) -> DataElement<InMemDicomObject> {
        DataElement::new(
            tag,
            VR::SQ,
            DicomValue::Sequence(DataSetSequence::from(vec![
                InMemDicomObject::from_element_iter(nested),
            ])),
        )
    }

    /// One dotted path per leaf, sharing prefixes rather than naming the
    /// sequence itself; a top-level key stays a bare tag. Tag order.
    #[test]
    fn a_template_becomes_one_path_per_leaf() {
        let template = InMemDicomObject::from_element_iter(vec![
            key(tags::DOSE_TYPE, VR::CS),
            seq_key(
                tags::REFERENCED_RT_PLAN_SEQUENCE,
                vec![
                    key(tags::REFERENCED_SOP_INSTANCE_UID, VR::UI),
                    seq_key(
                        tags::REFERENCED_FRACTION_GROUP_SEQUENCE,
                        vec![seq_key(
                            tags::REFERENCED_BEAM_SEQUENCE,
                            vec![key(tags::REFERENCED_BEAM_NUMBER, VR::IS)],
                        )],
                    ),
                ],
            ),
            DataElement::new(
                tags::STRUCTURE_SET_ROI_SEQUENCE,
                VR::SQ,
                DicomValue::Sequence(DataSetSequence::from(Vec::<InMemDicomObject>::new())),
            ),
        ]);
        assert_eq!(
            includefield_paths(&template),
            [
                "30040004",
                "30060020",
                "300C0002.00081155",
                "300C0002.300C0020.300C0004.300C0006",
            ]
        );
    }

    #[test]
    fn no_content_is_an_empty_result() {
        assert!(
            parse_qido_body(StatusCode::NO_CONTENT, b"")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn an_empty_ok_body_is_an_empty_result() {
        assert!(
            parse_qido_body(StatusCode::OK, b" \r\n")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_json_array_is_parsed() {
        let got = parse_qido_body(StatusCode::OK, br#"[{"0020000D":{"vr":"UI"}}]"#).unwrap();
        assert_eq!(got.len(), 1);
    }

    #[test]
    fn malformed_json_is_still_an_error() {
        assert!(parse_qido_body(StatusCode::OK, b"<html>").is_err());
    }
}
