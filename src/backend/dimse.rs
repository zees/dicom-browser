//! DIMSE backend — Study Root Query/Retrieve (C-FIND + C-GET) over dicom-ul.

use std::io::Cursor;
use std::path::PathBuf;
use std::time::Duration;

use dicom_core::{header::Header, DataDictionary, DataElement, Tag, VR};
use dicom_dictionary_std::{tags, uids};
use dicom_encoding::TransferSyntaxIndex;
use dicom_object::InMemDicomObject;
use dicom_transfer_syntax_registry::TransferSyntaxRegistry;
use dicom_ul::association::client::{ClientAssociation, ClientAssociationOptions};
use dicom_ul::pdu::{PDataValue, PDataValueType, PresentationContextResult, Pdu};

use super::{
    BackendError, DicomAttribute, DicomBackend, Instance, LoadState, Patient, Series, Study,
    StudyQuery,
};
use crate::config::DimseConfig;
use crate::private_attributes::lookup_private_name;

// ── SOP class / transfer syntax UIDs ────────────────────────────────────────

const STUDY_ROOT_FIND: &str = uids::STUDY_ROOT_QUERY_RETRIEVE_INFORMATION_MODEL_FIND;
const STUDY_ROOT_GET: &str = uids::STUDY_ROOT_QUERY_RETRIEVE_INFORMATION_MODEL_GET;

/// Transfer syntaxes offered in every negotiation.
const IMPLICIT_VR_LE: &str = "1.2.840.10008.1.2";

/// Common storage SOP classes proposed when acting as storage SCU during C-GET.
const STORAGE_CLASSES: &[&str] = &[
    "1.2.840.10008.5.1.4.1.1.2",    // CT Image Storage
    "1.2.840.10008.5.1.4.1.1.2.1",  // Enhanced CT Image Storage
    "1.2.840.10008.5.1.4.1.1.4",    // MR Image Storage
    "1.2.840.10008.5.1.4.1.1.4.1",  // Enhanced MR Image Storage
    "1.2.840.10008.5.1.4.1.1.128",  // Positron Emission Tomography Image Storage
    "1.2.840.10008.5.1.4.1.1.1",    // Computed Radiography Image Storage
    "1.2.840.10008.5.1.4.1.1.1.1",  // Digital X-Ray Image Storage
    "1.2.840.10008.5.1.4.1.1.7",    // Secondary Capture Image Storage
    "1.2.840.10008.5.1.4.1.1.481.2", // RT Dose Storage
    "1.2.840.10008.5.1.4.1.1.481.3", // RT Structure Set Storage
    "1.2.840.10008.5.1.4.1.1.66",   // Raw Data Storage
    "1.2.840.10008.5.1.4.1.1.88.33", // Comprehensive SR Storage
    "1.2.840.10008.5.1.4.1.1.104.1", // Encapsulated PDF Storage
];

// ── DIMSE command field codes ────────────────────────────────────────────────

const CF_C_STORE_RQ: u16 = 0x0001;
const CF_C_FIND_RQ: u16 = 0x0020;
const CF_C_GET_RQ: u16 = 0x0010;
const CF_C_STORE_RSP: u16 = 0x8001;

/// CommandDataSetType value indicating no dataset follows.
const NO_DATASET: u16 = 0x0101;

// ── Backend struct ───────────────────────────────────────────────────────────

/// DIMSE backend that talks to a remote DICOM node (SCP) at `AET@host:port`.
pub struct DimseBackend {
    address: String,
    config: DimseConfig,
}

impl DimseBackend {
    pub fn new(address: impl Into<String>, config: DimseConfig) -> Self {
        Self {
            address: address.into(),
            config,
        }
    }
}

// ── DicomBackend implementation ──────────────────────────────────────────────

impl DicomBackend for DimseBackend {
    fn name(&self) -> &str {
        &self.address
    }

    fn query_studies(&self, query: &StudyQuery) -> Result<Vec<Patient>, BackendError> {
        // Always request these return keys (empty value = "return this attribute").
        let mut elements = vec![
            DataElement::new(tags::QUERY_RETRIEVE_LEVEL, VR::CS, "STUDY"),
            DataElement::new(tags::STUDY_INSTANCE_UID, VR::UI, ""),
            DataElement::new(
                tags::STUDY_DATE,
                VR::DA,
                query.date_range().as_deref().unwrap_or(""),
            ),
            DataElement::new(
                tags::STUDY_DESCRIPTION,
                VR::LO,
                query.study_description.as_deref().unwrap_or(""),
            ),
            DataElement::new(
                tags::ACCESSION_NUMBER,
                VR::SH,
                query.accession_number.as_deref().unwrap_or(""),
            ),
            DataElement::new(
                tags::PATIENT_NAME,
                VR::PN,
                query.patient_name.as_deref().unwrap_or(""),
            ),
            DataElement::new(
                tags::PATIENT_ID,
                VR::LO,
                query.patient_id.as_deref().unwrap_or(""),
            ),
            DataElement::new(tags::PATIENT_BIRTH_DATE, VR::DA, ""),
            DataElement::new(tags::PATIENT_SEX, VR::CS, ""),
            DataElement::new(
                tags::MODALITIES_IN_STUDY,
                VR::CS,
                query.modality.as_deref().unwrap_or(""),
            ),
            DataElement::new(tags::NUMBER_OF_STUDY_RELATED_SERIES, VR::IS, ""),
            DataElement::new(tags::NUMBER_OF_STUDY_RELATED_INSTANCES, VR::IS, ""),
        ];
        // Remove zero-length filter elements that are pure return keys to avoid
        // empty-string matches being interpreted as wildcards by strict SCPs.
        // (Keep them; DICOM mandates the SCP to return all matching studies when
        // the key is present with no value.)
        let _ = &mut elements; // suppress unused-mut warning

        let id_obj = InMemDicomObject::from_element_iter(elements);
        let datasets = self.do_cfind(STUDY_ROOT_FIND, id_obj)?;

        // Group results by patient ID.
        let mut patients: Vec<Patient> = Vec::new();
        for ds in datasets {
            let study_uid = get_str(&ds, tags::STUDY_INSTANCE_UID);
            let study_date = get_str(&ds, tags::STUDY_DATE);
            let study_desc = get_str(&ds, tags::STUDY_DESCRIPTION);
            let accession = get_str(&ds, tags::ACCESSION_NUMBER);
            let patient_name = get_str(&ds, tags::PATIENT_NAME);
            let patient_id = get_str(&ds, tags::PATIENT_ID);
            let birth_date = get_str(&ds, tags::PATIENT_BIRTH_DATE);
            let sex = get_str(&ds, tags::PATIENT_SEX);

            let study = Study {
                study_instance_uid: study_uid,
                study_date,
                study_description: study_desc,
                accession_number: accession,
                series: Vec::new(),
                attributes: collect_attributes(&ds),
                load_state: LoadState::NotLoaded,
            };

            if let Some(pat) = patients.iter_mut().find(|p| p.patient_id == patient_id) {
                pat.studies.push(study);
            } else {
                patients.push(Patient {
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
        }
        Ok(patients)
    }

    fn query_series(&self, study_instance_uid: &str) -> Result<Vec<Series>, BackendError> {
        let mut series: Vec<Series> = Vec::new();
        self.query_series_stream(study_instance_uid, &mut |s| series.push(s))?;
        Ok(series)
    }

    fn query_series_stream(
        &self,
        study_instance_uid: &str,
        on_series: &mut dyn FnMut(Series),
    ) -> Result<(), BackendError> {
        let id_obj = InMemDicomObject::from_element_iter([
            DataElement::new(tags::QUERY_RETRIEVE_LEVEL, VR::CS, "SERIES"),
            DataElement::new(tags::STUDY_INSTANCE_UID, VR::UI, study_instance_uid),
            DataElement::new(tags::SERIES_INSTANCE_UID, VR::UI, ""),
            DataElement::new(tags::SERIES_NUMBER, VR::IS, ""),
            DataElement::new(tags::MODALITY, VR::CS, ""),
            DataElement::new(tags::SERIES_DESCRIPTION, VR::LO, ""),
            DataElement::new(tags::NUMBER_OF_SERIES_RELATED_INSTANCES, VR::IS, ""),
        ]);

        self.do_cfind_stream(STUDY_ROOT_FIND, id_obj, &mut |ds| {
            on_series(Series {
                series_instance_uid: get_str(&ds, tags::SERIES_INSTANCE_UID),
                series_number: get_str(&ds, tags::SERIES_NUMBER),
                modality: get_str(&ds, tags::MODALITY),
                series_description: get_str(&ds, tags::SERIES_DESCRIPTION),
                instances: Vec::new(),
                attributes: collect_attributes(&ds),
                load_state: LoadState::NotLoaded,
            });
        })
    }

    fn query_instances(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
    ) -> Result<Vec<Instance>, BackendError> {
        let id_obj = InMemDicomObject::from_element_iter([
            DataElement::new(tags::QUERY_RETRIEVE_LEVEL, VR::CS, "IMAGE"),
            DataElement::new(tags::STUDY_INSTANCE_UID, VR::UI, study_instance_uid),
            DataElement::new(tags::SERIES_INSTANCE_UID, VR::UI, series_instance_uid),
            DataElement::new(tags::SOP_INSTANCE_UID, VR::UI, ""),
            DataElement::new(tags::SOP_CLASS_UID, VR::UI, ""),
            DataElement::new(tags::INSTANCE_NUMBER, VR::IS, ""),
        ]);

        let datasets = self.do_cfind(STUDY_ROOT_FIND, id_obj)?;
        let instances = datasets
            .into_iter()
            .map(|ds| Instance {
                sop_instance_uid: get_str(&ds, tags::SOP_INSTANCE_UID),
                sop_class_uid: get_str(&ds, tags::SOP_CLASS_UID),
                instance_number: get_str(&ds, tags::INSTANCE_NUMBER),
                attributes: collect_attributes(&ds),
            })
            .collect();
        Ok(instances)
    }

    fn get_instance(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
        sop_class_uid: &str,
    ) -> Result<PathBuf, BackendError> {
        self.do_cget(
            study_instance_uid,
            series_instance_uid,
            sop_instance_uid,
            sop_class_uid,
        )
    }
}

// ── Private methods ──────────────────────────────────────────────────────────

impl DimseBackend {
    /// Establish an association and run a C-FIND query.
    fn do_cfind(
        &self,
        sop_class_uid: &str,
        identifier: InMemDicomObject,
    ) -> Result<Vec<InMemDicomObject>, BackendError> {
        let mut results = Vec::new();
        self.do_cfind_stream(sop_class_uid, identifier, &mut |obj| results.push(obj))?;
        Ok(results)
    }

    /// Establish an association and run a C-FIND query, streaming each Pending
    /// identifier dataset immediately to `on_dataset`.
    fn do_cfind_stream(
        &self,
        sop_class_uid: &str,
        identifier: InMemDicomObject,
        on_dataset: &mut dyn FnMut(InMemDicomObject),
    ) -> Result<(), BackendError> {
        let timeout = Duration::from_secs(self.config.response_timeout_secs);
        let connect_address = normalize_dimse_connect_address(&self.address);
        let mut assoc = ClientAssociationOptions::new()
            .calling_ae_title(self.config.calling_ae_title.as_str())
            .with_abstract_syntax(sop_class_uid)
            .max_pdu_length(self.config.max_pdu_length)
            .read_timeout(timeout)
            .write_timeout(Duration::from_secs(self.config.connection_timeout_secs))
            .establish_with(&connect_address)
            .map_err(|e| BackendError(format!("C-FIND association failed: {e}")))?;

        let pc = assoc
            .presentation_contexts()
            .first()
            .cloned()
            .ok_or_else(|| BackendError("No accepted presentation contexts".to_owned()))?;

        // Encode the query identifier in the negotiated transfer syntax.
        let id_bytes = encode_dataset(&identifier, &pc.transfer_syntax)?;
        // Send C-FIND-RQ command + identifier in a single P-DATA-TF PDU
        // so they go out in one TCP write and avoid a Nagle algorithm delay.
        assoc
            .send(&Pdu::PData {
                data: vec![
                    PDataValue {
                        presentation_context_id: pc.id,
                        value_type: PDataValueType::Command,
                        is_last: true,
                        data: build_cfind_rq(sop_class_uid, 1),
                    },
                    PDataValue {
                        presentation_context_id: pc.id,
                        value_type: PDataValueType::Data,
                        is_last: true,
                        data: id_bytes,
                    },
                ],
            })
            .map_err(|e| BackendError(format!("Send C-FIND-RQ: {e}")))?;

        'recv: loop {
            match assoc.receive().map_err(|e| BackendError(format!("Receive: {e}")))? {
                Pdu::PData { data } => {
                    let (cmd_pdv, data_pdv) = split_command_data(data);
                    if let Some((_, cmd_bytes)) = cmd_pdv {
                        let (status, has_dataset) = parse_status(&cmd_bytes)?;
                        match status {
                            0x0000 => break 'recv,
                            0xFF00 | 0xFF01 => {
                                // Pending — the identifier follows.
                                let id_data = match data_pdv {
                                    Some((_, d)) => d,
                                    None if has_dataset => collect_data_pdus(&mut assoc)?,
                                    None => continue 'recv,
                                };
                                match decode_dataset(&id_data, &pc.transfer_syntax) {
                                    Ok(obj) => on_dataset(obj),
                                    Err(e) => {
                                        eprintln!("Warning: C-FIND result parse error: {e}");
                                    }
                                }
                            }
                            s => {
                                eprintln!("C-FIND status: 0x{s:04X}");
                                if s & 0xF000 != 0 {
                                    break 'recv; // failure
                                }
                            }
                        }
                    }
                }
                _ => break 'recv,
            }
        }

        let _ = assoc.release();
        Ok(())
    }

    /// Perform a C-GET to retrieve one SOP instance. Returns a temp DICOM file path.
    fn do_cget(
        &self,
        study_uid: &str,
        series_uid: &str,
        sop_uid: &str,
        sop_class_uid: &str,
    ) -> Result<PathBuf, BackendError> {
        let timeout = Duration::from_secs(self.config.response_timeout_secs);
        let connect_address = normalize_dimse_connect_address(&self.address);

        // Propose Study Root C-GET + common storage SOP classes for sub-ops.
        let mut opts = ClientAssociationOptions::new()
            .calling_ae_title(self.config.calling_ae_title.as_str())
            .max_pdu_length(self.config.max_pdu_length)
            .read_timeout(timeout)
            .write_timeout(Duration::from_secs(self.config.connection_timeout_secs))
            .with_abstract_syntax(STUDY_ROOT_GET);

        for &sc in STORAGE_CLASSES {
            opts = opts.with_abstract_syntax(sc);
        }
        if !STORAGE_CLASSES.contains(&sop_class_uid) {
            opts = opts.with_abstract_syntax(sop_class_uid);
        }

        let mut assoc = opts
            .establish_with(&connect_address)
            .map_err(|e| BackendError(format!("C-GET association failed: {e}")))?;

        // Find the presentation context for the C-GET service.
        let get_pc = assoc
            .presentation_contexts()
            .iter()
            // STUDY_ROOT_GET is offered first and gets context ID 1.
            .find(|pc| pc.id == 1)
            .or_else(|| assoc.presentation_contexts().first())
            .cloned()
            .ok_or_else(|| BackendError("No C-GET presentation context accepted".to_owned()))?;

        // Build and send the C-GET-RQ identifier at IMAGE level.
        let id_obj = InMemDicomObject::from_element_iter([
            DataElement::new(tags::QUERY_RETRIEVE_LEVEL, VR::CS, "IMAGE"),
            DataElement::new(tags::STUDY_INSTANCE_UID, VR::UI, study_uid),
            DataElement::new(tags::SERIES_INSTANCE_UID, VR::UI, series_uid),
            DataElement::new(tags::SOP_INSTANCE_UID, VR::UI, sop_uid),
        ]);
        let id_bytes = encode_dataset(&id_obj, &get_pc.transfer_syntax)?;

        // Send C-GET-RQ command + identifier in a single P-DATA-TF PDU
        // so they go out in one TCP write and avoid a Nagle algorithm delay.
        assoc
            .send(&Pdu::PData {
                data: vec![
                    PDataValue {
                        presentation_context_id: get_pc.id,
                        value_type: PDataValueType::Command,
                        is_last: true,
                        data: build_cget_rq(STUDY_ROOT_GET, 1),
                    },
                    PDataValue {
                        presentation_context_id: get_pc.id,
                        value_type: PDataValueType::Data,
                        is_last: true,
                        data: id_bytes,
                    },
                ],
            })
            .map_err(|e| BackendError(format!("Send C-GET-RQ: {e}")))?;

        // Process interleaved C-STORE-RQ sub-ops and C-GET-RSP.
        let mut temp_path: Option<PathBuf> = None;

        'recv: loop {
            match assoc.receive().map_err(|e| BackendError(format!("Receive: {e}")))? {
                Pdu::PData { data } => {
                    let (cmd_pdv, data_pdv) = split_command_data(data);
                    if let Some((cmd_pc_id, cmd_bytes)) = cmd_pdv {
                        let (command_field, status, has_dataset) =
                            parse_command_field_status(&cmd_bytes)?;

                        match command_field {
                            CF_C_STORE_RQ => {
                                // Parse the C-STORE-RQ command to get meta.
                                let cmd_obj = decode_implicit_le(&cmd_bytes)?;
                                let store_sop_class =
                                    get_str(&cmd_obj, tags::AFFECTED_SOP_CLASS_UID);
                                let store_sop_instance =
                                    get_str(&cmd_obj, tags::AFFECTED_SOP_INSTANCE_UID);
                                let msg_id = get_u16(&cmd_obj, tags::MESSAGE_ID);

                                // Receive the dataset.
                                let store_data = match data_pdv {
                                    Some((_, d)) => d,
                                    None if has_dataset => collect_data_pdus(&mut assoc)?,
                                    None => Vec::new(),
                                };

                                // Find the storage PC's transfer syntax.
                                let store_ts = find_pc_ts(
                                    assoc.presentation_contexts(),
                                    cmd_pc_id,
                                )
                                .unwrap_or_else(|| IMPLICIT_VR_LE.to_owned());

                                // Save only the first received instance.
                                if temp_path.is_none() {
                                    match save_temp_dcm(
                                        &store_data,
                                        &store_ts,
                                        &store_sop_class,
                                        &store_sop_instance,
                                    ) {
                                        Ok(p) => temp_path = Some(p),
                                        Err(e) => {
                                            eprintln!("Warning: C-GET save error: {e}");
                                        }
                                    }
                                }

                                // Respond with C-STORE-RSP success.
                                let rsp = build_cstore_rsp(
                                    &store_sop_class,
                                    &store_sop_instance,
                                    msg_id,
                                    2,
                                );
                                // Best effort — if this fails, the SCP will abort.
                                let _ = assoc.send(&Pdu::PData {
                                    data: vec![PDataValue {
                                        presentation_context_id: cmd_pc_id,
                                        value_type: PDataValueType::Command,
                                        is_last: true,
                                        data: rsp,
                                    }],
                                });
                            }
                            _cf_c_get_rsp => {
                                match status {
                                    0x0000 => break 'recv, // C-GET complete
                                    0xFF00 => {}           // pending, continue
                                    s => {
                                        eprintln!("C-GET status: 0x{s:04X}");
                                        if s & 0xF000 != 0 {
                                            break 'recv; // failure
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                _ => break 'recv,
            }
        }

        // Abort rather than gracefully release: the server initiates its own
        // A-RELEASE-RQ immediately after the final C-GET-RSP (simultaneous
        // release), which leaves an unread A-RELEASE-RP in the TCP receive
        // buffer. Calling shutdown() with buffered unread data causes a ~2 s
        // OS-level TCP delay on Windows. Sending A-ABORT avoids that entirely.
        let _ = assoc.abort();
        temp_path.ok_or_else(|| BackendError("C-GET: no instance received".to_owned()))
    }
}

fn normalize_dimse_connect_address(addr: &str) -> String {
    let Some((aet, host_port)) = addr.split_once('@') else {
        return addr.to_owned();
    };

    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (host_port, None),
    };

    if host.eq_ignore_ascii_case("localhost") {
        match port {
            Some(p) if !p.is_empty() => format!("{aet}@127.0.0.1:{p}"),
            _ => format!("{aet}@127.0.0.1"),
        }
    } else {
        addr.to_owned()
    }
}

// ── Command building (Implicit VR LE binary encoding) ───────────────────────

/// Build a C-FIND-RQ command dataset as raw Implicit VR LE bytes.
fn build_cfind_rq(sop_class_uid: &str, message_id: u16) -> Vec<u8> {
    build_command(&[
        (tags::AFFECTED_SOP_CLASS_UID, VR::UI, encode_ui(sop_class_uid)),
        (tags::COMMAND_FIELD, VR::US, encode_u16(CF_C_FIND_RQ)),
        (tags::MESSAGE_ID, VR::US, encode_u16(message_id)),
        (tags::PRIORITY, VR::US, encode_u16(0x0000)),
        (tags::COMMAND_DATA_SET_TYPE, VR::US, encode_u16(0x0001)), // has dataset
    ])
}

/// Build a C-GET-RQ command dataset as raw Implicit VR LE bytes.
fn build_cget_rq(sop_class_uid: &str, message_id: u16) -> Vec<u8> {
    build_command(&[
        (tags::AFFECTED_SOP_CLASS_UID, VR::UI, encode_ui(sop_class_uid)),
        (tags::COMMAND_FIELD, VR::US, encode_u16(CF_C_GET_RQ)),
        (tags::MESSAGE_ID, VR::US, encode_u16(message_id)),
        (tags::PRIORITY, VR::US, encode_u16(0x0000)),
        (tags::COMMAND_DATA_SET_TYPE, VR::US, encode_u16(0x0001)), // has dataset
    ])
}

/// Build a C-STORE-RSP command dataset as raw Implicit VR LE bytes.
fn build_cstore_rsp(
    sop_class_uid: &str,
    sop_instance_uid: &str,
    msg_id_responded_to: u16,
    message_id: u16,
) -> Vec<u8> {
    build_command(&[
        (tags::AFFECTED_SOP_CLASS_UID, VR::UI, encode_ui(sop_class_uid)),
        (tags::COMMAND_FIELD, VR::US, encode_u16(CF_C_STORE_RSP)),
        (tags::MESSAGE_ID, VR::US, encode_u16(message_id)),
        (
            tags::MESSAGE_ID_BEING_RESPONDED_TO,
            VR::US,
            encode_u16(msg_id_responded_to),
        ),
        (tags::COMMAND_DATA_SET_TYPE, VR::US, encode_u16(NO_DATASET)),
        (tags::STATUS, VR::US, encode_u16(0x0000)), // success
        (
            tags::AFFECTED_SOP_INSTANCE_UID,
            VR::UI,
            encode_ui(sop_instance_uid),
        ),
    ])
}

/// Build a raw DICOM command set (group 0000, Implicit VR LE) with
/// the CommandGroupLength element (0000,0000) prepended.
fn build_command(elements: &[(Tag, VR, Vec<u8>)]) -> Vec<u8> {
    let mut body: Vec<u8> = Vec::new();
    for (tag, _vr, value) in elements {
        let padded_len = (value.len() + 1) & !1usize; // round up to even
        body.extend_from_slice(&tag.0.to_le_bytes());
        body.extend_from_slice(&tag.1.to_le_bytes());
        body.extend_from_slice(&(padded_len as u32).to_le_bytes());
        body.extend_from_slice(value);
        if value.len() % 2 != 0 {
            body.push(0x00); // zero-pad to even length
        }
    }

    let cgl = body.len() as u32;
    let mut result = Vec::with_capacity(12 + body.len());
    // (0000,0000) CommandGroupLength UL
    result.extend_from_slice(&0x0000u16.to_le_bytes());
    result.extend_from_slice(&0x0000u16.to_le_bytes());
    result.extend_from_slice(&4u32.to_le_bytes());
    result.extend_from_slice(&cgl.to_le_bytes());
    result.extend_from_slice(&body);
    result
}

fn encode_u16(v: u16) -> Vec<u8> {
    v.to_le_bytes().to_vec()
}

fn encode_ui(uid: &str) -> Vec<u8> {
    // UI padding is null (0x00).
    let bytes = uid.as_bytes();
    if bytes.len() % 2 == 0 {
        bytes.to_vec()
    } else {
        let mut v = bytes.to_vec();
        v.push(0x00);
        v
    }
}

// ── Dataset encode / decode ──────────────────────────────────────────────────

fn encode_dataset(
    obj: &InMemDicomObject,
    ts_uid: &str,
) -> Result<Vec<u8>, BackendError> {
    let ts = TransferSyntaxRegistry
        .get(ts_uid)
        .ok_or_else(|| BackendError(format!("Unknown transfer syntax: {ts_uid}")))?;
    let mut buf = Vec::new();
    obj.write_dataset_with_ts(&mut buf, ts)
        .map_err(|e| BackendError(format!("Encode dataset: {e}")))?;
    Ok(buf)
}

fn decode_dataset(bytes: &[u8], ts_uid: &str) -> Result<InMemDicomObject, BackendError> {
    let ts = TransferSyntaxRegistry
        .get(ts_uid)
        .ok_or_else(|| BackendError(format!("Unknown transfer syntax: {ts_uid}")))?;
    InMemDicomObject::read_dataset_with_ts(Cursor::new(bytes), ts)
        .map_err(|e| BackendError(format!("Decode dataset: {e}")))
}

fn decode_implicit_le(bytes: &[u8]) -> Result<InMemDicomObject, BackendError> {
    decode_dataset(bytes, IMPLICIT_VR_LE)
}

// ── Command parsing ──────────────────────────────────────────────────────────

/// Return `(status, has_dataset)` from a raw command PDV byte slice.
fn parse_status(bytes: &[u8]) -> Result<(u16, bool), BackendError> {
    let (_, status, has_dataset) = parse_command_field_status(bytes)?;
    Ok((status, has_dataset))
}

/// Return `(CommandField, Status, HasDataset)` from a raw command PDV byte slice.
fn parse_command_field_status(bytes: &[u8]) -> Result<(u16, u16, bool), BackendError> {
    let obj = decode_implicit_le(bytes)?;
    let command_field = get_u16(&obj, tags::COMMAND_FIELD);
    let status = get_u16(&obj, tags::STATUS);
    let cdst = obj
        .element(tags::COMMAND_DATA_SET_TYPE)
        .ok()
        .and_then(|e| e.value().to_int::<u16>().ok())
        .unwrap_or(NO_DATASET);
    Ok((command_field, status, cdst != NO_DATASET))
}

// ── P-DATA helpers ───────────────────────────────────────────────────────────

/// Separate a list of `PDataValue`s into (command_bytes, data_bytes).
fn split_command_data(pdvs: Vec<PDataValue>) -> (Option<(u8, Vec<u8>)>, Option<(u8, Vec<u8>)>) {
    let mut cmd: Option<(u8, Vec<u8>)> = None;
    let mut dat: Option<(u8, Vec<u8>)> = None;
    for pdv in pdvs {
        match pdv.value_type {
            PDataValueType::Command => cmd = Some((pdv.presentation_context_id, pdv.data)),
            PDataValueType::Data => dat = Some((pdv.presentation_context_id, pdv.data)),
        }
    }
    (cmd, dat)
}

/// Receive P-DATA PDUs and accumulate data bytes until `is_last = true`.
fn collect_data_pdus(assoc: &mut ClientAssociation) -> Result<Vec<u8>, BackendError> {
    let mut all: Vec<u8> = Vec::new();
    loop {
        match assoc
            .receive()
            .map_err(|e| BackendError(format!("Receive data PDU: {e}")))?
        {
            Pdu::PData { data } => {
                for pdv in data {
                    if pdv.value_type == PDataValueType::Data {
                        all.extend_from_slice(&pdv.data);
                        if pdv.is_last {
                            return Ok(all);
                        }
                    }
                }
            }
            _ => return Err(BackendError("Expected P-DATA for dataset fragment".to_owned())),
        }
    }
}

// ── Attribute helpers ────────────────────────────────────────────────────────

fn get_str(obj: &InMemDicomObject, tag: Tag) -> String {
    obj.element(tag)
        .ok()
        .and_then(|e| e.value().to_str().ok())
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

fn get_u16(obj: &InMemDicomObject, tag: Tag) -> u16 {
    obj.element(tag)
        .ok()
        .and_then(|e| e.value().to_int::<u16>().ok())
        .unwrap_or(0)
}

/// Convert all elements of a result dataset into `DicomAttribute` values.
fn collect_attributes(obj: &InMemDicomObject) -> Vec<DicomAttribute> {
    obj.iter()
        .map(|elem| {
            let tag = elem.tag();
            let tag_str = format!("({:04X},{:04X})", tag.0, tag.1);
            let name = dicom_dictionary_std::StandardDataDictionary
                .by_tag(tag)
                .map(|e| e.alias.to_owned())
                .or_else(|| lookup_private_name(tag))
                .unwrap_or_else(|| tag_str.clone());
            let value = elem
                .value()
                .to_str()
                .map(|s| s.into_owned())
                .unwrap_or_default();
            DicomAttribute::new(&tag_str, &name, &value)
        })
        .collect()
}

// ── C-GET helpers ────────────────────────────────────────────────────────────

/// Find the transfer syntax for a given presentation context ID.
fn find_pc_ts(pcs: &[PresentationContextResult], _pc_id: u8) -> Option<String> {
    pcs.iter()
        .find(|pc| pc.id == _pc_id)
        .map(|pc| pc.transfer_syntax.clone())
}

/// Write a DICOM Part-10 file to a temp path from raw received dataset bytes.
///
/// The dataset bytes are already encoded in `ts_uid`; we just wrap them in a
/// minimal File Meta Information block so `dicom_object::open_file` can read them.
fn save_temp_dcm(
    dataset_bytes: &[u8],
    ts_uid: &str,
    sop_class_uid: &str,
    sop_instance_uid: &str,
) -> Result<PathBuf, BackendError> {
    let mut file: Vec<u8> = vec![0u8; 128]; // 128-byte preamble
    file.extend_from_slice(b"DICM"); // magic bytes

    let fme = build_file_meta(ts_uid, sop_class_uid, sop_instance_uid);
    file.extend_from_slice(&fme);
    file.extend_from_slice(dataset_bytes);

    let path = std::env::temp_dir()
        .join(format!("{}.dcm", uuid::Uuid::new_v4()));
    std::fs::write(&path, &file)
        .map_err(|e| BackendError(format!("Write temp DICOM file: {e}")))?;
    Ok(path)
}

/// Build minimal File Meta Information (group 0002) in Explicit VR LE.
///
/// Produces the raw bytes for:
///   (0002,0000) UL FileMetaInformationGroupLength
///   (0002,0002) UI MediaStorageSOPClassUID
///   (0002,0003) UI MediaStorageSOPInstanceUID
///   (0002,0010) UI TransferSyntaxUID
fn build_file_meta(ts_uid: &str, sop_class: &str, sop_instance: &str) -> Vec<u8> {
    // Encode three UI elements in Explicit VR LE (2-byte length field for UI).
    let mut body: Vec<u8> = Vec::new();
    for (group, element, uid) in [
        (0x0002u16, 0x0002u16, sop_class),
        (0x0002u16, 0x0003u16, sop_instance),
        (0x0002u16, 0x0010u16, ts_uid),
    ] {
        let uid_bytes = uid.as_bytes();
        let padded = if uid_bytes.len() % 2 == 0 {
            uid_bytes.len()
        } else {
            uid_bytes.len() + 1
        };
        body.extend_from_slice(&group.to_le_bytes());
        body.extend_from_slice(&element.to_le_bytes());
        body.extend_from_slice(b"UI");
        body.extend_from_slice(&(padded as u16).to_le_bytes()); // 2-byte length for UI
        body.extend_from_slice(uid_bytes);
        if uid_bytes.len() % 2 != 0 {
            body.push(0x00); // null-pad
        }
    }

    // Prepend (0002,0000) UL FileMetaInformationGroupLength.
    let fme_len = body.len() as u32;
    let mut result: Vec<u8> = Vec::new();
    result.extend_from_slice(&0x0002u16.to_le_bytes());
    result.extend_from_slice(&0x0000u16.to_le_bytes());
    result.extend_from_slice(b"UL");
    result.extend_from_slice(&4u16.to_le_bytes()); // 2-byte length for UL
    result.extend_from_slice(&fme_len.to_le_bytes());
    result.extend_from_slice(&body);
    result
}
