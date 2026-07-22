//! JSON → DICOM field mapping helpers for FHIR Patient/ImagingStudy/Series/
//! Instance resources.

use serde_json::Value;

use crate::backend::DicomAttribute;

pub(super) const DICOM_UID_SYSTEM: &str = "urn:dicom:uid";

pub(super) fn imaging_study_uid(study: &Value) -> Option<String> {
    let identifiers = study.get("identifier").and_then(Value::as_array)?;
    for ident in identifiers {
        let system = ident.get("system").and_then(Value::as_str).unwrap_or("");
        if !system.eq_ignore_ascii_case(DICOM_UID_SYSTEM) {
            continue;
        }
        let value = ident.get("value").and_then(Value::as_str)?;
        return Some(strip_dicom_uid_prefix(value));
    }
    // Fallback: first identifier value if no urn:dicom:uid system tag.
    identifiers
        .first()
        .and_then(|i| i.get("value").and_then(Value::as_str))
        .map(strip_dicom_uid_prefix)
}

pub(super) fn imaging_study_date(study: &Value) -> String {
    let started = study
        .get("started")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    // Convert FHIR datetime "YYYY-MM-DDThh:mm:ss..." → DICOM DA "YYYYMMDD".
    if started.len() >= 10 && started.as_bytes()[4] == b'-' && started.as_bytes()[7] == b'-' {
        let mut da = String::with_capacity(8);
        da.push_str(&started[0..4]);
        da.push_str(&started[5..7]);
        da.push_str(&started[8..10]);
        da
    } else {
        started
    }
}

pub(super) fn imaging_study_accession(study: &Value) -> String {
    let Some(identifiers) = study.get("identifier").and_then(Value::as_array) else {
        return String::new();
    };
    for ident in identifiers {
        let code = ident
            .get("type")
            .and_then(|t| t.get("coding"))
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(|c| c.get("code"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if code.eq_ignore_ascii_case("ACSN") {
            return ident
                .get("value")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
        }
    }
    String::new()
}

pub(super) fn imaging_study_attributes(study: &Value) -> Vec<DicomAttribute> {
    let mut attrs = Vec::new();
    let uid = imaging_study_uid(study).unwrap_or_default();
    attrs.push(DicomAttribute::new(
        "(0020,000D)",
        "Study Instance UID",
        &uid,
    ));
    attrs.push(DicomAttribute::new(
        "(0008,0020)",
        "Study Date",
        &imaging_study_date(study),
    ));
    let desc = study
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    attrs.push(DicomAttribute::new(
        "(0008,1030)",
        "Study Description",
        &desc,
    ));
    attrs.push(DicomAttribute::new(
        "(0008,0050)",
        "Accession Number",
        &imaging_study_accession(study),
    ));
    if let Some(num) = study.get("numberOfSeries").and_then(Value::as_u64) {
        attrs.push(DicomAttribute::new(
            "(0020,1206)",
            "Number of Study Related Series",
            &num.to_string(),
        ));
    }
    if let Some(num) = study.get("numberOfInstances").and_then(Value::as_u64) {
        attrs.push(DicomAttribute::new(
            "(0020,1208)",
            "Number of Study Related Instances",
            &num.to_string(),
        ));
    }
    attrs
}

pub(super) fn series_modality(series: &Value) -> String {
    // R4: series.modality is a Coding; R5: a CodeableConcept (object with coding[]).
    let modality = series.get("modality");
    if let Some(code) = modality.and_then(|m| m.get("code")).and_then(Value::as_str) {
        return code.to_owned();
    }
    if let Some(code) = modality
        .and_then(|m| m.get("coding"))
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|c| c.get("code"))
        .and_then(Value::as_str)
    {
        return code.to_owned();
    }
    String::new()
}

pub(super) fn series_attributes(series: &Value) -> Vec<DicomAttribute> {
    let mut attrs = Vec::new();
    let uid = series.get("uid").and_then(Value::as_str).unwrap_or("");
    attrs.push(DicomAttribute::new(
        "(0020,000E)",
        "Series Instance UID",
        uid,
    ));
    attrs.push(DicomAttribute::new(
        "(0008,0060)",
        "Modality",
        &series_modality(series),
    ));
    if let Some(num) = series.get("number").and_then(Value::as_u64) {
        attrs.push(DicomAttribute::new(
            "(0020,0011)",
            "Series Number",
            &num.to_string(),
        ));
    }
    let desc = series
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("");
    attrs.push(DicomAttribute::new(
        "(0008,103E)",
        "Series Description",
        desc,
    ));
    if let Some(num) = series.get("numberOfInstances").and_then(Value::as_u64) {
        attrs.push(DicomAttribute::new(
            "(0020,1209)",
            "Number of Series Related Instances",
            &num.to_string(),
        ));
    }
    if let Some(body_site) = series
        .get("bodySite")
        .and_then(|b| b.get("display"))
        .and_then(Value::as_str)
    {
        attrs.push(DicomAttribute::new(
            "(0018,0015)",
            "Body Part Examined",
            body_site,
        ));
    }
    attrs
}

pub(super) fn instance_attributes(inst: &Value) -> Vec<DicomAttribute> {
    let mut attrs = Vec::new();
    let uid = inst.get("uid").and_then(Value::as_str).unwrap_or("");
    attrs.push(DicomAttribute::new("(0008,0018)", "SOP Instance UID", uid));
    let sop_class = inst
        .get("sopClass")
        .and_then(|c| c.get("code"))
        .and_then(Value::as_str)
        .map(strip_dicom_uid_prefix)
        .unwrap_or_default();
    attrs.push(DicomAttribute::new(
        "(0008,0016)",
        "SOP Class UID",
        &sop_class,
    ));
    if let Some(num) = inst.get("number").and_then(Value::as_u64) {
        attrs.push(DicomAttribute::new(
            "(0020,0013)",
            "Instance Number",
            &num.to_string(),
        ));
    }
    if let Some(title) = inst.get("title").and_then(Value::as_str) {
        attrs.push(DicomAttribute::new("(0008,0008)", "Image Type", title));
    }
    attrs
}

pub(super) fn patient_demographics(patient: Option<&Value>) -> (String, String, String, String) {
    let Some(p) = patient else {
        return (String::new(), String::new(), String::new(), String::new());
    };
    let patient_id = p
        .get("identifier")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|i| i.get("value"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let patient_name = p
        .get("name")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .map(format_human_name)
        .unwrap_or_default();
    let birth_date = p
        .get("birthDate")
        .and_then(Value::as_str)
        .map(fhir_date_to_da)
        .unwrap_or_default();
    let sex = p
        .get("gender")
        .and_then(Value::as_str)
        .map(|g| match g.to_ascii_lowercase().as_str() {
            "male" => "M".to_owned(),
            "female" => "F".to_owned(),
            "other" => "O".to_owned(),
            _ => String::new(),
        })
        .unwrap_or_default();
    (patient_id, patient_name, birth_date, sex)
}

fn format_human_name(name: &Value) -> String {
    let family = name.get("family").and_then(Value::as_str).unwrap_or("");
    let given = name
        .get("given")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<&str>>()
                .join(" ")
        })
        .unwrap_or_default();
    if family.is_empty() && given.is_empty() {
        name.get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    } else if given.is_empty() {
        family.to_owned()
    } else {
        format!("{family}^{given}")
    }
}

fn fhir_date_to_da(d: &str) -> String {
    if d.len() >= 10 && d.as_bytes().get(4) == Some(&b'-') && d.as_bytes().get(7) == Some(&b'-') {
        format!("{}{}{}", &d[0..4], &d[5..7], &d[8..10])
    } else {
        d.to_owned()
    }
}

pub(super) fn fhir_date(d: &str) -> Option<String> {
    let d = d.trim();
    if d.len() == 8 && d.chars().all(|c| c.is_ascii_digit()) {
        Some(format!("{}-{}-{}", &d[0..4], &d[4..6], &d[6..8]))
    } else if !d.is_empty() {
        Some(d.to_owned())
    } else {
        None
    }
}

pub(super) fn strip_dicom_uid_prefix(s: &str) -> String {
    s.strip_prefix("urn:oid:")
        .or_else(|| s.strip_prefix("urn:dicom:uid:"))
        .unwrap_or(s)
        .to_owned()
}
