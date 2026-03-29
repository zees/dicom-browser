use super::*;

pub struct DummyBackend;

impl DicomBackend for DummyBackend {
    fn name(&self) -> &str {
        "Dummy Backend"
    }

    fn query_patients(&self) -> Vec<Patient> {
        vec![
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
                            make_series(
                                "1.2.840.10008.5.1.4.1.1.999.1.1",
                                "1",
                                "CT",
                                "Axial 3mm",
                                3,
                                "1.2.840.10008.5.1.4.1.1.2", // CT Storage SOP Class
                            ),
                            make_series(
                                "1.2.840.10008.5.1.4.1.1.999.1.2",
                                "2",
                                "CT",
                                "Coronal MPR",
                                1,
                                "1.2.840.10008.5.1.4.1.1.2",
                            ),
                        ],
                    ),
                    make_study(
                        "1.2.840.10008.5.1.4.1.1.999.2",
                        "20231005",
                        "MR Brain",
                        "ACC-002",
                        vec![
                            make_series(
                                "1.2.840.10008.5.1.4.1.1.999.2.1",
                                "1",
                                "MR",
                                "T1 Axial",
                                20,
                                "1.2.840.10008.5.1.4.1.1.4", // MR Storage SOP Class
                            ),
                            make_series(
                                "1.2.840.10008.5.1.4.1.1.999.2.2",
                                "2",
                                "MR",
                                "T2 FLAIR",
                                20,
                                "1.2.840.10008.5.1.4.1.1.4",
                            ),
                            make_series(
                                "1.2.840.10008.5.1.4.1.1.999.2.3",
                                "3",
                                "MR",
                                "DWI",
                                5,
                                "1.2.840.10008.5.1.4.1.1.4",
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
                    vec![make_series(
                        "1.2.840.10008.5.1.4.1.1.999.3.1",
                        "1",
                        "CR",
                        "PA",
                        1,
                        "1.2.840.10008.5.1.4.1.1.1", // CR Storage
                    )],
                )],
            ),
            make_patient(
                "PAT003",
                "Müller^Klaus",
                "19510904",
                "M",
                vec![
                    make_study(
                        "1.2.840.10008.5.1.4.1.1.999.4",
                        "20240315",
                        "PT/CT Onkologie",
                        "ACC-004",
                        vec![
                            make_series(
                                "1.2.840.10008.5.1.4.1.1.999.4.1",
                                "1",
                                "PT",
                                "PET WB",
                                180,
                                "1.2.840.10008.5.1.4.1.1.128", // PET Storage
                            ),
                            make_series(
                                "1.2.840.10008.5.1.4.1.1.999.4.2",
                                "2",
                                "CT",
                                "CT Low Dose",
                                180,
                                "1.2.840.10008.5.1.4.1.1.2",
                            ),
                        ],
                    ),
                ],
            ),
        ]
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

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
    let num_instances: usize = series.iter().map(|s| s.instances.len()).sum();
    Study {
        study_instance_uid: uid.to_owned(),
        study_date: date.to_owned(),
        study_description: description.to_owned(),
        accession_number: accession.to_owned(),
        series,
        attributes: vec![
            DicomAttribute::new("(0020,000D)", "Study Instance UID", uid),
            DicomAttribute::new("(0008,0020)", "Study Date", date),
            DicomAttribute::new("(0008,0030)", "Study Time", "120000.000"),
            DicomAttribute::new("(0008,1030)", "Study Description", description),
            DicomAttribute::new("(0008,0050)", "Accession Number", accession),
            DicomAttribute::new("(0020,1206)", "Number of Study Related Series", &num_series.to_string()),
            DicomAttribute::new("(0020,1208)", "Number of Study Related Instances", &num_instances.to_string()),
            DicomAttribute::new("(0008,0061)", "Modalities in Study", "CT\\MR\\PT"),
            DicomAttribute::new("(0008,0090)", "Referring Physician", "Dr. Meier"),
        ],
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
            DicomAttribute::new("(0008,0021)", "Series Date", "20240110"),
            DicomAttribute::new("(0018,0050)", "Slice Thickness", "3.0"),
            DicomAttribute::new("(0018,5100)", "Patient Position", "HFS"),
            DicomAttribute::new("(0028,0030)", "Pixel Spacing", "0.7\\0.7"),
        ],
    }
}

fn make_instance(series_uid: &str, index: usize, sop_class: &str) -> Instance {
    let sop_uid = format!("{}.{}", series_uid, index);
    Instance {
        sop_instance_uid: sop_uid.clone(),
        sop_class_uid: sop_class.to_owned(),
        instance_number: index.to_string(),
        attributes: vec![
            DicomAttribute::new("(0008,0018)", "SOP Instance UID", &sop_uid),
            DicomAttribute::new("(0008,0016)", "SOP Class UID", sop_class),
            DicomAttribute::new("(0020,0013)", "Instance Number", &index.to_string()),
            DicomAttribute::new("(0020,0032)", "Image Position Patient", "0.0\\0.0\\0.0"),
            DicomAttribute::new("(0020,0037)", "Image Orientation Patient", "1\\0\\0\\0\\1\\0"),
            DicomAttribute::new("(0028,0010)", "Rows", "512"),
            DicomAttribute::new("(0028,0011)", "Columns", "512"),
            DicomAttribute::new("(0028,0100)", "Bits Allocated", "16"),
            DicomAttribute::new("(0028,1050)", "Window Center", "40"),
            DicomAttribute::new("(0028,1051)", "Window Width", "400"),
        ],
    }
}
