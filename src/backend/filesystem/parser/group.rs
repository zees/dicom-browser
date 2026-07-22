use std::collections::HashMap;

use crate::backend::{
    DicomAttribute, Instance, LoadState, Patient, Series, Study, is_image_modality, is_rtdose,
    is_rtplan, is_rtstruct,
};

use super::record::InstanceRecord;

// ---------------------------------------------------------------------------
// Build instance attributes from a record
// ---------------------------------------------------------------------------

/// Reachable from `backend_impl.rs` (`query_instances`), outside the `parser`
/// module, as well as from `group_into_patients` below.
pub(in crate::backend::filesystem) fn instance_attributes_from_record(
    rec: &InstanceRecord,
    modality: &str,
) -> Vec<DicomAttribute> {
    let mut attrs = vec![
        DicomAttribute::new("(0008,0018)", "SOPInstanceUID", &rec.sop_instance_uid),
        DicomAttribute::new("(0008,0016)", "SOPClassUID", &rec.sop_class_uid),
        DicomAttribute::new("(0020,0013)", "InstanceNumber", &rec.instance_number),
    ];
    if is_rtstruct(modality) {
        attrs.extend([
            DicomAttribute::new("(3006,0002)", "StructureSetLabel", &rec.structure_set_label),
            DicomAttribute::new("(3006,0004)", "StructureSetName", &rec.structure_set_name),
            DicomAttribute::new("(3006,0008)", "StructureSetDate", &rec.structure_set_date),
            DicomAttribute::new("(3006,0009)", "StructureSetTime", &rec.structure_set_time),
        ]);
    }
    if is_rtplan(modality) {
        attrs.extend([
            DicomAttribute::new("(300A,0002)", "RTPlanLabel", &rec.rt_plan_label),
            DicomAttribute::new("(300A,0003)", "RTPlanName", &rec.rt_plan_name),
            DicomAttribute::new("(300A,0004)", "RTPlanDescription", &rec.rt_plan_description),
            DicomAttribute::new("(300A,0006)", "RTPlanDate", &rec.rt_plan_date),
            DicomAttribute::new("(300A,0007)", "RTPlanTime", &rec.rt_plan_time),
            DicomAttribute::new("(300A,000A)", "PlanIntent", &rec.plan_intent),
            DicomAttribute::new("(3010,0077)", "TreatmentSite", &rec.treatment_site),
        ]);
    }
    if is_rtdose(modality) {
        attrs.extend([
            DicomAttribute::new("(0008,0023)", "ContentDate", &rec.content_date),
            DicomAttribute::new("(0008,0033)", "ContentTime", &rec.content_time),
            DicomAttribute::new("(3004,0004)", "DoseType", &rec.dose_type),
            DicomAttribute::new("(3004,0006)", "DoseComment", &rec.dose_comment),
            DicomAttribute::new("(3004,000A)", "DoseSummationType", &rec.dose_summation_type),
        ]);
    }
    if is_image_modality(modality) {
        attrs.extend([
            DicomAttribute::new(
                "(0020,0032)",
                "ImagePositionPatient",
                &rec.image_position_patient,
            ),
            DicomAttribute::new("(0028,0010)", "Rows", &rec.rows),
            DicomAttribute::new("(0028,0011)", "Columns", &rec.columns),
        ]);
    }
    attrs.retain(|a| !a.value.is_empty());
    attrs
}

// ---------------------------------------------------------------------------
// Group flat records into Patient/Study/Series/Instance hierarchy
// ---------------------------------------------------------------------------

/// Reachable from `backend_impl.rs` (`query_studies` / `query_studies_with_progress`),
/// outside the `parser` module.
pub(in crate::backend::filesystem) fn group_into_patients(
    records: Vec<InstanceRecord>,
) -> Vec<Patient> {
    let mut patient_map: HashMap<String, (Patient, HashMap<String, usize>)> = HashMap::new();

    for rec in records {
        let (patient, study_map) = patient_map
            .entry(rec.patient_id.clone())
            .or_insert_with(|| {
                let p = Patient {
                    patient_id: rec.patient_id.clone(),
                    patient_name: rec.patient_name.clone(),
                    birth_date: rec.patient_birth_date.clone(),
                    sex: rec.patient_sex.clone(),
                    studies: Vec::new(),
                    attributes: vec![
                        DicomAttribute::new("(0010,0010)", "PatientName", &rec.patient_name),
                        DicomAttribute::new("(0010,0020)", "PatientID", &rec.patient_id),
                        DicomAttribute::new(
                            "(0010,0030)",
                            "PatientBirthDate",
                            &rec.patient_birth_date,
                        ),
                        DicomAttribute::new("(0010,0040)", "PatientSex", &rec.patient_sex),
                    ],
                };
                (p, HashMap::new())
            });

        let study_idx = *study_map
            .entry(rec.study_instance_uid.clone())
            .or_insert_with(|| {
                let idx = patient.studies.len();
                patient.studies.push(Study {
                    study_instance_uid: rec.study_instance_uid.clone(),
                    study_date: rec.study_date.clone(),
                    study_description: rec.study_description.clone(),
                    accession_number: rec.accession_number.clone(),
                    series: Vec::new(),
                    attributes: vec![
                        DicomAttribute::new(
                            "(0020,000D)",
                            "StudyInstanceUID",
                            &rec.study_instance_uid,
                        ),
                        DicomAttribute::new("(0008,0020)", "StudyDate", &rec.study_date),
                        DicomAttribute::new(
                            "(0008,1030)",
                            "StudyDescription",
                            &rec.study_description,
                        ),
                        DicomAttribute::new(
                            "(0008,0050)",
                            "AccessionNumber",
                            &rec.accession_number,
                        ),
                    ],
                    load_state: LoadState::NotLoaded,
                });
                idx
            });

        let study = &mut patient.studies[study_idx];

        let series_pos = study
            .series
            .iter()
            .position(|s| s.series_instance_uid == rec.series_instance_uid);
        let series_idx = series_pos.unwrap_or_else(|| {
            let idx = study.series.len();
            study.series.push(Series {
                series_instance_uid: rec.series_instance_uid.clone(),
                series_number: rec.series_number.clone(),
                modality: rec.modality.clone(),
                series_description: rec.series_description.clone(),
                series_date: rec.content_date.clone(),
                series_time: rec.content_time.clone(),
                instances: Vec::new(),
                attributes: vec![
                    DicomAttribute::new(
                        "(0020,000E)",
                        "SeriesInstanceUID",
                        &rec.series_instance_uid,
                    ),
                    DicomAttribute::new("(0020,0011)", "SeriesNumber", &rec.series_number),
                    DicomAttribute::new("(0008,0060)", "Modality", &rec.modality),
                    DicomAttribute::new(
                        "(0008,103E)",
                        "SeriesDescription",
                        &rec.series_description,
                    ),
                ],
                number_of_series_related_instances: None,
                load_state: LoadState::NotLoaded,
            });
            idx
        });

        study.series[series_idx].instances.push(Instance {
            sop_instance_uid: rec.sop_instance_uid.clone(),
            sop_class_uid: rec.sop_class_uid.clone(),
            instance_number: rec.instance_number.clone(),
            attributes: instance_attributes_from_record(&rec, &rec.modality),
        });
    }

    patient_map.into_values().map(|(p, _)| p).collect()
}
