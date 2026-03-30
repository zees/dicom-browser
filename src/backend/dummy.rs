use super::*;

pub struct DummyBackend;

impl DicomBackend for DummyBackend {
    fn name(&self) -> &str {
        "Dummy Backend"
    }

    fn query_studies(&self, _query: &StudyQuery) -> Result<Vec<Patient>, BackendError> {
        Ok(vec![
            make_patient(
                "PAT001",
                "Mustermann^Max",
                "19680315",
                "M",
                vec![
                    make_study(
                        "1.2.840.10008.5.1.4.1.1.999.1",
                        "20240110",
                        "CT Thorax",
                        "ACC-001",
                        vec![
                            make_series_stub(
                                "1.2.840.10008.5.1.4.1.1.999.1.1",
                                "1",
                                "CT",
                                "Axial 3mm",
                            ),
                            make_series_stub(
                                "1.2.840.10008.5.1.4.1.1.999.1.2",
                                "2",
                                "CT",
                                "Coronal MPR",
                            ),
                        ],
                    ),
                    make_study(
                        "1.2.840.10008.5.1.4.1.1.999.2",
                        "20231005",
                        "MR Brain",
                        "ACC-002",
                        vec![
                            make_series_stub(
                                "1.2.840.10008.5.1.4.1.1.999.2.1",
                                "1",
                                "MR",
                                "T1 Axial",
                            ),
                            make_series_stub(
                                "1.2.840.10008.5.1.4.1.1.999.2.2",
                                "2",
                                "MR",
                                "T2 FLAIR",
                            ),
                            make_series_stub(
                                "1.2.840.10008.5.1.4.1.1.999.2.3",
                                "3",
                                "MR",
                                "DWI",
                            ),
                        ],
                    ),
                ],
            ),
            make_patient(
                "PAT002",
                "Schmidt^Anna",
                "19850722",
                "F",
                vec![make_study(
                    "1.2.840.10008.5.1.4.1.1.999.3",
                    "20240201",
                    "XR Chest PA",
                    "ACC-003",
                    vec![make_series_stub(
                        "1.2.840.10008.5.1.4.1.1.999.3.1",
                        "1",
                        "CR",
                        "PA",
                    )],
                )],
            ),
            make_patient(
                "PAT003",
                "Müller^Klaus",
                "19510904",
                "M",
                vec![make_study(
                    "1.2.840.10008.5.1.4.1.1.999.4",
                    "20240315",
                    "PT/CT Onkologie",
                    "ACC-004",
                    vec![
                        make_series_stub(
                            "1.2.840.10008.5.1.4.1.1.999.4.1",
                            "1",
                            "PT",
                            "PET WB",
                        ),
                        make_series_stub(
                            "1.2.840.10008.5.1.4.1.1.999.4.2",
                            "2",
                            "CT",
                            "CT Low Dose",
                        ),
                    ],
                )],
            ),
        ])
    }

    fn query_series(&self, study_instance_uid: &str) -> Result<Vec<Series>, BackendError> {
        // Return stub series with pre-populated instances for the dummy backend.
        let series = match study_instance_uid {
            "1.2.840.10008.5.1.4.1.1.999.1" => vec![
                make_series("1.2.840.10008.5.1.4.1.1.999.1.1", "1", "CT", "Axial 3mm", 3, "1.2.840.10008.5.1.4.1.1.2"),
                make_series("1.2.840.10008.5.1.4.1.1.999.1.2", "2", "CT", "Coronal MPR", 1, "1.2.840.10008.5.1.4.1.1.2"),
            ],
            "1.2.840.10008.5.1.4.1.1.999.2" => vec![
                make_series("1.2.840.10008.5.1.4.1.1.999.2.1", "1", "MR", "T1 Axial", 20, "1.2.840.10008.5.1.4.1.1.4"),
                make_series("1.2.840.10008.5.1.4.1.1.999.2.2", "2", "MR", "T2 FLAIR", 20, "1.2.840.10008.5.1.4.1.1.4"),
                make_series("1.2.840.10008.5.1.4.1.1.999.2.3", "3", "MR", "DWI", 5, "1.2.840.10008.5.1.4.1.1.4"),
            ],
            "1.2.840.10008.5.1.4.1.1.999.3" => vec![
                make_series("1.2.840.10008.5.1.4.1.1.999.3.1", "1", "CR", "PA", 1, "1.2.840.10008.5.1.4.1.1.1"),
            ],
            "1.2.840.10008.5.1.4.1.1.999.4" => vec![
                make_series("1.2.840.10008.5.1.4.1.1.999.4.1", "1", "PT", "PET WB", 180, "1.2.840.10008.5.1.4.1.1.128"),
                make_series("1.2.840.10008.5.1.4.1.1.999.4.2", "2", "CT", "CT Low Dose", 180, "1.2.840.10008.5.1.4.1.1.2"),
            ],
            _ => vec![],
        };
        Ok(series)
    }

    fn query_instances(
        &self,
        _study_instance_uid: &str,
        series_instance_uid: &str,
    ) -> Result<Vec<Instance>, BackendError> {
        // Infer instance count from the series UID suffix in the dummy data.
        let count = if series_instance_uid.ends_with(".1.1") || series_instance_uid.ends_with(".3.1") {
            3
        } else if series_instance_uid.ends_with(".2.1") {
            1
        } else if series_instance_uid.ends_with(".2.3") {
            5
        } else {
            20
        };
        let sop_class = "1.2.840.10008.5.1.4.1.1.2"; // CT as default
        Ok((1..=count)
            .map(|i| make_instance(series_instance_uid, i, sop_class))
            .collect())
    }

    fn get_instance(
        &self,
        _study_instance_uid: &str,
        _series_instance_uid: &str,
        _sop_instance_uid: &str,
        _sop_class_uid: &str,
    ) -> Result<std::path::PathBuf, BackendError> {
        Err(BackendError(
            "get_instance not supported by DummyBackend".to_owned(),
        ))
    }
}

// ── Helpers ──────────────────────────────────────────────────────────────────

fn make_patient(
    id: &str,
    name: &str,
    birth_date: &str,
    sex: &str,
    studies: Vec<Study>,
) -> Patient {
    Patient {
        patient_id: id.to_owned(),
        patient_name: name.to_owned(),
        birth_date: birth_date.to_owned(),
        sex: sex.to_owned(),
        studies,
        attributes: vec![
            DicomAttribute::new("(0010,0010)", "Patient Name", name),
            DicomAttribute::new("(0010,0020)", "Patient ID", id),
            DicomAttribute::new("(0010,0030)", "Birth Date", birth_date),
            DicomAttribute::new("(0010,0040)", "Patient Sex", sex),
            DicomAttribute::new("(0008,0005)", "Specific Character Set", "ISO_IR 192"),
        ],
    }
}

fn make_study(
    uid: &str,
    date: &str,
    description: &str,
    accession: &str,
    series: Vec<Series>,
) -> Study {
    let num_series = series.len();
    Study {
        study_instance_uid: uid.to_owned(),
        study_date: date.to_owned(),
        study_description: description.to_owned(),
        accession_number: accession.to_owned(),
        series,
        attributes: vec![
            DicomAttribute::new("(0020,000D)", "Study Instance UID", uid),
            DicomAttribute::new("(0008,0020)", "Study Date", date),
            DicomAttribute::new("(0008,1030)", "Study Description", description),
            DicomAttribute::new("(0008,0050)", "Accession Number", accession),
            DicomAttribute::new(
                "(0020,1206)",
                "Number of Study Related Series",
                &num_series.to_string(),
            ),
        ],
        load_state: LoadState::Loaded,
    }
}

/// Stub series for `query_studies` results (instances loaded on demand).
fn make_series_stub(uid: &str, number: &str, modality: &str, description: &str) -> Series {
    Series {
        series_instance_uid: uid.to_owned(),
        series_number: number.to_owned(),
        modality: modality.to_owned(),
        series_description: description.to_owned(),
        instances: Vec::new(),
        attributes: vec![
            DicomAttribute::new("(0020,000E)", "Series Instance UID", uid),
            DicomAttribute::new("(0020,0011)", "Series Number", number),
            DicomAttribute::new("(0008,0060)", "Modality", modality),
            DicomAttribute::new("(0008,103E)", "Series Description", description),
        ],
        load_state: LoadState::NotLoaded,
    }
}

fn make_series(
    uid: &str,
    number: &str,
    modality: &str,
    description: &str,
    num_instances: usize,
    sop_class: &str,
) -> Series {
    let instances = (1..=num_instances)
        .map(|i| make_instance(uid, i, sop_class))
        .collect();
    Series {
        series_instance_uid: uid.to_owned(),
        series_number: number.to_owned(),
        modality: modality.to_owned(),
        series_description: description.to_owned(),
        instances,
        attributes: vec![
            DicomAttribute::new("(0020,000E)", "Series Instance UID", uid),
            DicomAttribute::new("(0020,0011)", "Series Number", number),
            DicomAttribute::new("(0008,0060)", "Modality", modality),
            DicomAttribute::new("(0008,103E)", "Series Description", description),
        ],
        load_state: LoadState::Loaded,
    }
}

fn make_instance(series_uid: &str, index: usize, sop_class: &str) -> Instance {
    let sop_uid = format!("{series_uid}.{index}");
    Instance {
        sop_instance_uid: sop_uid.clone(),
        sop_class_uid: sop_class.to_owned(),
        instance_number: index.to_string(),
        attributes: vec![
            DicomAttribute::new("(0008,0018)", "SOP Instance UID", &sop_uid),
            DicomAttribute::new("(0008,0016)", "SOP Class UID", sop_class),
            DicomAttribute::new("(0020,0013)", "Instance Number", &index.to_string()),
            DicomAttribute::new("(0028,0010)", "Rows", "512"),
            DicomAttribute::new("(0028,0011)", "Columns", "512"),
            DicomAttribute::new("(0028,0100)", "Bits Allocated", "16"),
        ],
    }
}
