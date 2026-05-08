//! DIMSE backend — Study Root Query/Retrieve (C-FIND + C-GET + C-MOVE) over dicom-ul.

use std::collections::HashMap;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::Duration;

use dicom_core::{header::Header, DataDictionary, DataElement, Tag, VR};
use dicom_core::value::PrimitiveValue;
use dicom_dictionary_std::{tags, uids};
use dicom_encoding::TransferSyntaxIndex;
use dicom_object::{DefaultDicomObject, InMemDicomObject};
use dicom_object::FileMetaTableBuilder;
use dicom_transfer_syntax_registry::TransferSyntaxRegistry;
use dicom_ul::association::client::{ClientAssociation, ClientAssociationOptions, TlsStream};
use dicom_ul::association::server::{AcceptAny, ServerAssociation, ServerAssociationOptions};
use dicom_ul::pdu::{PDataValue, PDataValueType, PresentationContextNegotiated, Pdu};

use log::{debug, error, info, warn};

use super::{
    BackendError, DicomAttribute, DicomBackend, Instance, LoadState, Patient, Series, Study,
    StudyQuery, is_rtstruct, is_rtplan, is_rtdose, is_image_modality,
};
use crate::config::{DimseConfig, RetrieveMethod, RetrieveMode};
use crate::dicomhelper::private_attributes::lookup_private_name;
use crate::backend::tls;

// ── SOP class / transfer syntax UIDs ────────────────────────────────────────

const STUDY_ROOT_FIND: &str = uids::STUDY_ROOT_QUERY_RETRIEVE_INFORMATION_MODEL_FIND;
const STUDY_ROOT_GET: &str = uids::STUDY_ROOT_QUERY_RETRIEVE_INFORMATION_MODEL_GET;
const STUDY_ROOT_MOVE: &str = uids::STUDY_ROOT_QUERY_RETRIEVE_INFORMATION_MODEL_MOVE;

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
    "1.2.840.10008.5.1.4.1.1.481.5", // RT Plan Storage
    "1.2.840.10008.5.1.4.1.1.481.2", // RT Dose Storage
    "1.2.840.10008.5.1.4.1.1.481.3", // RT Structure Set Storage
    "1.2.840.10008.5.1.4.1.1.66",   // Raw Data Storage
    "1.2.840.10008.5.1.4.1.1.88.33", // Comprehensive SR Storage
    "1.2.840.10008.5.1.4.1.1.104.1", // Encapsulated PDF Storage
];

/// RT SOP classes that must only negotiate Implicit VR Little Endian.
/// Many clinical RT systems do not support Explicit VR for these objects.
const RT_IMPLICIT_ONLY: &[&str] = &[
    "1.2.840.10008.5.1.4.1.1.481.5", // RT Plan Storage
    "1.2.840.10008.5.1.4.1.1.481.2", // RT Dose Storage
    "1.2.840.10008.5.1.4.1.1.481.3", // RT Structure Set Storage
];

// ── DIMSE command field codes ────────────────────────────────────────────────

const CF_C_STORE_RQ: u16 = 0x0001;
const CF_C_FIND_RQ: u16 = 0x0020;
const CF_C_GET_RQ: u16 = 0x0010;
const CF_C_MOVE_RQ: u16 = 0x0021;
const CF_C_STORE_RSP: u16 = 0x8001;

/// CommandDataSetType value indicating no dataset follows.
const NO_DATASET: u16 = 0x0101;

/// Build a `ClientAssociationOptions` pre-loaded with the calling AE title and,
/// when configured, the JWT token for User Identity Negotiation (PS3.7 D.3.3.7 type 5).
fn base_assoc_opts(config: &DimseConfig) -> ClientAssociationOptions<'_> {
    let opts = ClientAssociationOptions::new()
        .calling_ae_title(config.calling_ae_title.as_str());
    match config.jwt_token.as_deref().filter(|t| !t.is_empty()) {
        Some(token) => opts.jwt(token),
        None => opts,
    }
}

/// Apply a read timeout to `ClientAssociationOptions` only when `secs > 0`.
/// Passing `Duration::ZERO` to `read_timeout` maps to
/// `TcpStream::set_read_timeout(Some(Duration::ZERO))`, which the OS rejects.
fn with_read_timeout(opts: ClientAssociationOptions, secs: u64) -> ClientAssociationOptions {
    if secs > 0 {
        opts.read_timeout(Duration::from_secs(secs))
    } else {
        opts
    }
}

enum DimseClientAssociation {
    Plain(ClientAssociation<std::net::TcpStream>),
    Tls(Box<ClientAssociation<TlsStream>>),
}

impl DimseClientAssociation {
    fn presentation_contexts(&self) -> &[PresentationContextNegotiated] {
        match self {
            DimseClientAssociation::Plain(a) => a.presentation_contexts(),
            DimseClientAssociation::Tls(a) => a.presentation_contexts(),
        }
    }

    fn send(&mut self, pdu: &Pdu) -> Result<(), String> {
        match self {
            DimseClientAssociation::Plain(a) => a.send(pdu).map_err(|e| e.to_string()),
            DimseClientAssociation::Tls(a) => a.send(pdu).map_err(|e| e.to_string()),
        }
    }

    fn receive(&mut self) -> Result<Pdu, String> {
        match self {
            DimseClientAssociation::Plain(a) => a.receive().map_err(|e| e.to_string()),
            DimseClientAssociation::Tls(a) => a.receive().map_err(|e| e.to_string()),
        }
    }

    fn release(self) -> Result<(), String> {
        match self {
            DimseClientAssociation::Plain(a) => a.release().map_err(|e| e.to_string()),
            DimseClientAssociation::Tls(a) => a.release().map_err(|e| e.to_string()),
        }
    }

    fn abort(self) -> Result<(), String> {
        match self {
            DimseClientAssociation::Plain(a) => a.abort().map_err(|e| e.to_string()),
            DimseClientAssociation::Tls(a) => a.abort().map_err(|e| e.to_string()),
        }
    }
}

fn is_dimse_tls_enabled(config: &DimseConfig) -> bool {
    config.use_tls || config.address.starts_with("dimses://")
}

fn dimse_server_name(config: &DimseConfig, connect_address: &str) -> Option<String> {
    config
        .tls_server_name
        .as_ref()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_owned())
        .or_else(|| {
            connect_address
                .split_once('@')
                .map(|(_, host_port)| host_port)
                .and_then(|host_port| host_port.rsplit_once(':').map(|(h, _)| h).or(Some(host_port)))
                .map(|host| host.trim_matches(['[', ']']))
                .filter(|host| !host.is_empty())
                .map(|host| host.to_owned())
        })
}

fn establish_dimse_assoc(
    opts: ClientAssociationOptions,
    config: &DimseConfig,
    operation: &str,
) -> Result<DimseClientAssociation, BackendError> {
    let connect_address = normalize_dimse_connect_address(&config.address);
    if is_dimse_tls_enabled(config) {
        let server_name = dimse_server_name(config, &connect_address)
            .ok_or_else(|| BackendError(format!("{operation}: missing TLS server name")))?;
        let tls_config = tls::build_rustls_client_config()
            .map_err(|e| BackendError(format!("{operation}: build TLS config: {e}")))?;
        let assoc = opts
            .tls_config(tls_config)
            .server_name(&server_name)
            .establish_with_tls(&connect_address)
            .map_err(|e| BackendError(format!("{operation} association failed: {e}")))?;
        Ok(DimseClientAssociation::Tls(Box::new(assoc)))
    } else {
        let assoc = opts
            .establish_with(&connect_address)
            .map_err(|e| {
                let hint = dimse_tls_mismatch_hint(&e.to_string());
                BackendError(format!("{operation} association failed: {e}{hint}"))
            })?;
        Ok(DimseClientAssociation::Plain(assoc))
    }
}

/// Returns a hint when a plain DIMSE connection receives what looks like TLS bytes.
/// "Incoming pdu was too large" is the DICOM PDU parser's reaction to a TLS ServerHello.
fn dimse_tls_mismatch_hint(error: &str) -> &'static str {
    if error.to_ascii_lowercase().contains("too large") {
        " — server may require TLS (enable 'Use TLS' in connection settings)"
    } else {
        ""
    }
}

// ── Backend struct ───────────────────────────────────────────────────────────

/// RAII guard that holds one permit from the association semaphore.
/// Releasing the guard returns the permit so another operation can proceed.
struct AssocPermit {
    sem: Arc<(Mutex<usize>, Condvar)>,
}

impl Drop for AssocPermit {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.sem;
        let mut available = lock.lock().unwrap();
        *available += 1;
        cvar.notify_one();
    }
}

/// Shared state for the persistent C-MOVE SCP listener.
/// Maps `MoveOriginatorMessageID → result sender` so each concurrent
/// `do_cmove` call receives only its own C-STORE sub-operations.
struct SharedCmoveScp {
    channels: Mutex<HashMap<u16, std::sync::mpsc::Sender<Result<DefaultDicomObject, String>>>>,
}

/// DIMSE backend that talks to a remote DICOM node (SCP) at `AET@host:port`.
pub struct DimseBackend {
    config: DimseConfig,
    /// Resolved C-MOVE AET (Option unwrapped with fallback to calling AE title).
    move_aet: String,
    /// Resolved C-MOVE port (Option unwrapped with fallback).
    #[allow(dead_code)]
    move_port: u16,
    /// Counting semaphore — limits concurrent associations to `config.max_associations`.
    assoc_sem: Arc<(Mutex<usize>, Condvar)>,
    /// Monotonic counter for unique C-MOVE-RQ MessageIDs.
    move_msg_counter: AtomicU16,
    /// Shared SCP state; `None` if the port could not be bound at startup.
    cmove_scp: Option<Arc<SharedCmoveScp>>,
    /// Dropping this signals the persistent SCP thread to exit.
    _cmove_stop_tx: Option<std::sync::mpsc::SyncSender<()>>,
}

impl DimseBackend {
    pub fn new(config: DimseConfig) -> Self {
        let slots = config.max_associations.max(1);
        let default_aet = config.calling_ae_title.clone();
        let move_aet = config.move_aet.clone().unwrap_or(default_aet);
        let move_port = config.move_port
            .unwrap_or_else(|| aet_implied_port(&move_aet).unwrap_or(11112));

        let (cmove_scp, cmove_stop_tx) = if matches!(config.retrieve_method, RetrieveMethod::CMove) {
            match std::net::TcpListener::bind(format!("0.0.0.0:{move_port}")) {
                Ok(listener) => {
                    listener.set_nonblocking(true).ok();
                    let scp = Arc::new(SharedCmoveScp {
                        channels: Mutex::new(HashMap::new()),
                    });
                    let (stop_tx, stop_rx) = std::sync::mpsc::sync_channel::<()>(0);
                    let scp_thread = Arc::clone(&scp);
                    let aet = move_aet.clone();
                    let max_pdu = config.effective_transfer_pdu_length();
                    std::thread::spawn(move || {
                        run_shared_cmove_scp(listener, aet, max_pdu, scp_thread, stop_rx);
                    });
                    (Some(scp), Some(stop_tx))
                }
                Err(e) => {
                    error!("[C-MOVE SCP] failed to bind port {move_port}: {e}");
                    (None, None)
                }
            }
        } else {
            (None, None)
        };

        Self {
            assoc_sem: Arc::new((Mutex::new(slots), Condvar::new())),
            move_msg_counter: AtomicU16::new(1),
            cmove_scp,
            _cmove_stop_tx: cmove_stop_tx,
            move_aet,
            move_port,
            config,
        }
    }

    /// Block until an association slot is available, then return a guard that
    /// releases the slot on drop.
    fn acquire_assoc_permit(&self) -> AssocPermit {
        let (lock, cvar) = &*self.assoc_sem;
        let mut available = lock.lock().unwrap();
        while *available == 0 {
            available = cvar.wait(available).unwrap();
        }
        *available -= 1;
        AssocPermit { sem: Arc::clone(&self.assoc_sem) }
    }
}

// ── DicomBackend implementation ──────────────────────────────────────────────

impl DicomBackend for DimseBackend {
    fn name(&self) -> &str {
        &self.config.address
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
        modality: &str,
    ) -> Result<Vec<Instance>, BackendError> {
        let mut elems: Vec<DataElement<InMemDicomObject>> = vec![
            DataElement::new(tags::QUERY_RETRIEVE_LEVEL, VR::CS, "IMAGE"),
            DataElement::new(tags::STUDY_INSTANCE_UID, VR::UI, study_instance_uid),
            DataElement::new(tags::SERIES_INSTANCE_UID, VR::UI, series_instance_uid),
            DataElement::new(tags::SOP_INSTANCE_UID, VR::UI, ""),
            DataElement::new(tags::SOP_CLASS_UID, VR::UI, ""),
            DataElement::new(tags::INSTANCE_NUMBER, VR::IS, ""),
        ];
        if is_rtstruct(modality) {
            elems.extend([
                DataElement::new(Tag(0x3006, 0x0002), VR::LO, ""), // StructureSetLabel
                DataElement::new(Tag(0x3006, 0x0004), VR::LO, ""), // StructureSetName
                DataElement::new(Tag(0x3006, 0x0008), VR::DA, ""), // StructureSetDate
                DataElement::new(Tag(0x3006, 0x0009), VR::TM, ""), // StructureSetTime
            ]);
        }
        if is_rtplan(modality) {
            elems.extend([
                DataElement::new(Tag(0x300A, 0x0002), VR::SH, ""), // RTPlanLabel
                DataElement::new(Tag(0x300A, 0x0003), VR::LO, ""), // RTPlanName
                DataElement::new(Tag(0x300A, 0x0004), VR::ST, ""), // RTPlanDescription
                DataElement::new(Tag(0x300A, 0x0006), VR::DA, ""), // RTPlanDate
                DataElement::new(Tag(0x300A, 0x0007), VR::TM, ""), // RTPlanTime
                DataElement::new(Tag(0x300A, 0x000A), VR::CS, ""), // PlanIntent
                DataElement::new(Tag(0x3010, 0x0077), VR::LO, ""), // TreatmentSite
            ]);
        }
        if is_rtdose(modality) {
            elems.extend([
                DataElement::new(tags::CONTENT_DATE, VR::DA, ""),  // (0008,0023)
                DataElement::new(tags::CONTENT_TIME, VR::TM, ""),  // (0008,0033)
                DataElement::new(Tag(0x3004, 0x0004), VR::CS, ""), // DoseType
                DataElement::new(Tag(0x3004, 0x0006), VR::LO, ""), // DoseComment
                DataElement::new(Tag(0x3004, 0x000A), VR::CS, ""), // DoseSummationType
            ]);
        }
        if is_image_modality(modality) {
            elems.extend([
                DataElement::new(tags::IMAGE_POSITION_PATIENT, VR::DS, ""),    // (0020,0032)
                DataElement::new(tags::ROWS,    VR::US, PrimitiveValue::Empty), // (0028,0010)
                DataElement::new(tags::COLUMNS, VR::US, PrimitiveValue::Empty), // (0028,0011)
            ]);
        }
        let id_obj = InMemDicomObject::from_element_iter(elems);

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

    fn get_instance_object(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
        sop_class_uid: &str,
    ) -> Result<DefaultDicomObject, BackendError> {
        match self.config.retrieve_method {
            RetrieveMethod::CGet => self.do_cget(
                study_instance_uid,
                series_instance_uid,
                sop_instance_uid,
                sop_class_uid,
            ),
            RetrieveMethod::CMove => {
                self.do_cmove_instance(study_instance_uid, series_instance_uid, sop_instance_uid)
            }
        }
    }

    fn get_series(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        on_instance: &mut dyn FnMut(PathBuf),
    ) -> Result<(), BackendError> {
        let write_temp = |obj: DefaultDicomObject| -> Option<PathBuf> {
            let path = std::env::temp_dir().join(format!("{}.dcm", uuid::Uuid::new_v4()));
            obj.write_to_file(&path)
                .map_err(|e| warn!("C-GET write_temp error: {e}"))
                .ok()?;
            Some(path)
        };
        match self.config.retrieve_mode {
            RetrieveMode::SeriesGet =>
                self.do_cget_series(study_instance_uid, series_instance_uid, &mut |obj| {
                    if let Some(p) = write_temp(obj) { on_instance(p); }
                }),
            RetrieveMode::ParallelInstanceGet =>
                self.do_cget_parallel_instances(study_instance_uid, series_instance_uid, &mut |obj| {
                    if let Some(p) = write_temp(obj) { on_instance(p); }
                }),
        }
    }

    fn get_series_objects(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        on_instance: &mut dyn FnMut(DefaultDicomObject),
    ) -> Result<(), BackendError> {
        match self.config.retrieve_method {
            RetrieveMethod::CGet => match self.config.retrieve_mode {
                RetrieveMode::SeriesGet =>
                    self.do_cget_series(study_instance_uid, series_instance_uid, on_instance),
                RetrieveMode::ParallelInstanceGet =>
                    self.do_cget_parallel_instances(study_instance_uid, series_instance_uid, on_instance),
            },
            RetrieveMethod::CMove => {
                self.do_cmove_series(study_instance_uid, series_instance_uid, on_instance)
            }
        }
    }

    fn store_instance(&self, file_path: &std::path::Path) -> Result<(), BackendError> {
        self.do_cstore(file_path)
    }

    fn store_instance_object(&self, obj: &DefaultDicomObject) -> Result<(), BackendError> {
        self.do_cstore_object(obj)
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
        let _permit = self.acquire_assoc_permit();
        let mut assoc = establish_dimse_assoc(
            with_read_timeout(
            base_assoc_opts(&self.config)
                .with_abstract_syntax(sop_class_uid)
                .max_pdu_length(self.config.max_pdu_length)
                .write_timeout(Duration::from_secs(self.config.connection_timeout_secs)),
                self.config.response_timeout_secs,
            ),
            &self.config,
            "C-FIND",
        )?;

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
                                    Some((_, d, true)) => d,
                                    Some((_, initial, false)) => collect_data_pdus(&mut assoc, initial)?,
                                    None if has_dataset => collect_data_pdus(&mut assoc, Vec::new())?,
                                    None => continue 'recv,
                                };
                                match decode_dataset(&id_data, &pc.transfer_syntax) {
                                    Ok(obj) => on_dataset(obj),
                                    Err(e) => {
                                        warn!("C-FIND result parse error: {e}");
                                    }
                                }
                            }
                            s => {
                                if s & 0xF000 != 0 {
                                    error!("C-FIND error status: 0x{s:04X}");
                                    break 'recv; // failure
                                } else {
                                    warn!("C-FIND warning status: 0x{s:04X}");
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

    /// Perform a C-GET to retrieve one SOP instance. Returns an in-memory DICOM object.
    fn do_cget(
        &self,
        study_uid: &str,
        series_uid: &str,
        sop_uid: &str,
        sop_class_uid: &str,
    ) -> Result<DefaultDicomObject, BackendError> {
        let _permit = self.acquire_assoc_permit();

        // Propose Study Root C-GET + common storage SOP classes for sub-ops.
        let mut opts = with_read_timeout(
            base_assoc_opts(&self.config)
                .max_pdu_length(self.config.effective_transfer_pdu_length())
                .write_timeout(Duration::from_secs(self.config.connection_timeout_secs))
                .with_abstract_syntax(STUDY_ROOT_GET),
            self.config.response_timeout_secs,
        );

        for &sc in STORAGE_CLASSES {
            opts = if RT_IMPLICIT_ONLY.contains(&sc) {
                opts.with_presentation_context(sc, vec![IMPLICIT_VR_LE])
            } else {
                opts.with_abstract_syntax(sc)
            };
        }
        if !STORAGE_CLASSES.contains(&sop_class_uid) {
            opts = if RT_IMPLICIT_ONLY.contains(&sop_class_uid) {
                opts.with_presentation_context(sop_class_uid, vec![IMPLICIT_VR_LE])
            } else {
                opts.with_abstract_syntax(sop_class_uid)
            };
        }

        let mut assoc = establish_dimse_assoc(opts, &self.config, "C-GET")?;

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
        let mut result: Option<DefaultDicomObject> = None;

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

                                debug!(
                                    "C-GET sub-op C-STORE-RQ: sop_class={store_sop_class} \
                                     sop_instance={store_sop_instance} pc_id={cmd_pc_id}"
                                );

                                // Receive the dataset.
                                let store_data = match data_pdv {
                                    Some((_, d, true)) => d,
                                    Some((_, initial, false)) => collect_data_pdus(&mut assoc, initial)?,
                                    None if has_dataset => collect_data_pdus(&mut assoc, Vec::new())?,
                                    None => Vec::new(),
                                };

                                debug!("C-GET sub-op dataset: {} bytes", store_data.len());

                                // Find the storage PC's transfer syntax.
                                let ts_from_pc = find_pc_ts(
                                    assoc.presentation_contexts(),
                                    cmd_pc_id,
                                );
                                let store_ts = ts_from_pc
                                    .as_deref()
                                    .unwrap_or_else(|| {
                                        warn!(
                                            "C-GET sub-op: no negotiated TS for pc_id={cmd_pc_id}, \
                                             falling back to Implicit VR LE"
                                        );
                                        IMPLICIT_VR_LE
                                    })
                                    .to_owned();

                                debug!(
                                    "C-GET sub-op transfer syntax: {store_ts} \
                                     (leading bytes: {:02X?})",
                                    store_data.get(..store_data.len().min(8)).unwrap_or(&[])
                                );

                                // Parse only the first received instance into memory.
                                if result.is_none() {
                                    match parse_as_dcm_object(
                                        &store_data,
                                        &store_ts,
                                        &store_sop_class,
                                        &store_sop_instance,
                                    ) {
                                        Ok(obj) => result = Some(obj),
                                        Err(e) => {
                                            let tail_offset = store_data.len().saturating_sub(32);
                                            warn!(
                                                "C-GET parse error: {e}\n  \
                                                 sop_class={store_sop_class}\n  \
                                                 sop_instance={store_sop_instance}\n  \
                                                 ts={store_ts}\n  \
                                                 total_bytes={}\n  \
                                                 leading={:02X?}\n  \
                                                 trailing (last 32)={:02X?}",
                                                store_data.len(),
                                                store_data.get(..store_data.len().min(32)).unwrap_or(&[]),
                                                store_data.get(tail_offset..).unwrap_or(&[]),
                                            );
                                            debug!("C-GET parse error — streaming element dump:");
                                            log_dataset_elements_until_error(&store_data, &store_ts);
                                        }
                                    }
                                } else {
                                    debug!(
                                        "C-GET sub-op: ignoring duplicate C-STORE for \
                                         sop_instance={store_sop_instance} (result already set)"
                                    );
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
                                    0x0000 => {
                                        debug!("C-GET complete (status 0x0000)");
                                        break 'recv;
                                    }
                                    0xFF00 => {} // pending, continue
                                    s => {
                                        if s & 0xF000 != 0 {
                                            error!("C-GET error status: 0x{s:04X}");
                                            break 'recv; // failure
                                        } else {
                                            warn!("C-GET warning status: 0x{s:04X}");
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                Pdu::ReleaseRQ => {
                    // Server initiated A-RELEASE simultaneously after the final
                    // C-GET-RSP. Respond so it can free the association slot.
                    let _ = assoc.send(&Pdu::ReleaseRP);
                    debug!("C-GET: server released association (ReleaseRQ)");
                    break 'recv;
                }
                Pdu::ReleaseRP | Pdu::AbortRQ { .. } => {
                    debug!("C-GET: association closed by peer");
                    break 'recv;
                }
                pdu => {
                    warn!("C-GET: unexpected PDU type, breaking: {:?}", std::mem::discriminant(&pdu));
                    break 'recv;
                }
            }
        }

        let _ = assoc.release();
        // Yield before releasing the semaphore permit so the OS network stack
        // has a chance to flush the TCP teardown. Without this, the server
        // briefly sees N+1 simultaneous associations (the old one still closing
        // and the new one already opening) and rejects with "local limit exceeded".
        std::thread::yield_now();
        result.ok_or_else(|| BackendError("C-GET: no instance received".to_owned()))
    }

    /// Perform a SERIES-level C-GET, receiving all instances in one association.
    /// Calls `on_instance` for each received temp file as it arrives, enabling
    /// the caller to start decoding in parallel while retrieval is still in progress.
    fn do_cget_series(
        &self,
        study_uid: &str,
        series_uid: &str,
        on_instance: &mut dyn FnMut(DefaultDicomObject),
    ) -> Result<(), BackendError> {
        let t_total = std::time::Instant::now();
        let _permit = self.acquire_assoc_permit();
        let t_assoc_start = std::time::Instant::now();

        let mut opts = with_read_timeout(
            base_assoc_opts(&self.config)
                .max_pdu_length(self.config.effective_transfer_pdu_length())
                .write_timeout(Duration::from_secs(self.config.connection_timeout_secs))
                .with_abstract_syntax(STUDY_ROOT_GET),
            self.config.response_timeout_secs,
        );

        for &sc in STORAGE_CLASSES {
            opts = if RT_IMPLICIT_ONLY.contains(&sc) {
                opts.with_presentation_context(sc, vec![IMPLICIT_VR_LE])
            } else {
                opts.with_abstract_syntax(sc)
            };
        }

        let mut assoc = establish_dimse_assoc(opts, &self.config, "C-GET series")?;

        debug!(
            "C-GET series-get: association established in {:.0}ms",
            t_assoc_start.elapsed().as_secs_f64() * 1000.0,
        );

        let get_pc = assoc
            .presentation_contexts()
            .iter()
            .find(|pc| pc.id == 1)
            .or_else(|| assoc.presentation_contexts().first())
            .cloned()
            .ok_or_else(|| BackendError("No C-GET presentation context accepted".to_owned()))?;

        // SERIES-level identifier — no SOP Instance UID required.
        let id_obj = InMemDicomObject::from_element_iter([
            DataElement::new(tags::QUERY_RETRIEVE_LEVEL, VR::CS, "SERIES"),
            DataElement::new(tags::STUDY_INSTANCE_UID, VR::UI, study_uid),
            DataElement::new(tags::SERIES_INSTANCE_UID, VR::UI, series_uid),
        ]);
        let id_bytes = encode_dataset(&id_obj, &get_pc.transfer_syntax)?;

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
            .map_err(|e| BackendError(format!("Send C-GET-RQ (series): {e}")))?;

        let mut instance_count = 0usize;
        let mut t_first: Option<std::time::Duration> = None;

        'recv: loop {
            match assoc.receive().map_err(|e| BackendError(format!("Receive: {e}")))? {
                Pdu::PData { data } => {
                    let (cmd_pdv, data_pdv) = split_command_data(data);
                    if let Some((cmd_pc_id, cmd_bytes)) = cmd_pdv {
                        let (command_field, status, has_dataset) =
                            parse_command_field_status(&cmd_bytes)?;

                        match command_field {
                            CF_C_STORE_RQ => {
                                let t_sub = std::time::Instant::now();

                                let cmd_obj = decode_implicit_le(&cmd_bytes)?;
                                let store_sop_class =
                                    get_str(&cmd_obj, tags::AFFECTED_SOP_CLASS_UID);
                                let store_sop_instance =
                                    get_str(&cmd_obj, tags::AFFECTED_SOP_INSTANCE_UID);
                                let msg_id = get_u16(&cmd_obj, tags::MESSAGE_ID);

                                let store_data = match data_pdv {
                                    Some((_, d, true)) => d,
                                    Some((_, initial, false)) => collect_data_pdus(&mut assoc, initial)?,
                                    None if has_dataset => collect_data_pdus(&mut assoc, Vec::new())?,
                                    None => Vec::new(),
                                };

                                let store_ts = find_pc_ts(
                                    assoc.presentation_contexts(),
                                    cmd_pc_id,
                                )
                                .unwrap_or_else(|| IMPLICIT_VR_LE.to_owned());

                                match parse_as_dcm_object(
                                    &store_data,
                                    &store_ts,
                                    &store_sop_class,
                                    &store_sop_instance,
                                ) {
                                    Ok(obj) => {
                                        instance_count += 1;
                                        let elapsed = t_total.elapsed();
                                        if t_first.is_none() {
                                            t_first = Some(elapsed);
                                        }
                                        debug!(
                                            "C-GET series-get: instance {:>3} at {:.0}ms (sub-op {:.0}ms, {} bytes)",
                                            instance_count,
                                            elapsed.as_secs_f64() * 1000.0,
                                            t_sub.elapsed().as_secs_f64() * 1000.0,
                                            store_data.len(),
                                        );
                                        on_instance(obj);
                                    }
                                    Err(e) => warn!("C-GET series parse error: {e}"),
                                }

                                // Always respond with C-STORE-RSP success so the SCP
                                // continues sending remaining sub-operations.
                                let rsp = build_cstore_rsp(
                                    &store_sop_class,
                                    &store_sop_instance,
                                    msg_id,
                                    2,
                                );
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
                                        if s & 0xF000 != 0 {
                                            error!("C-GET series error status: 0x{s:04X}");
                                            break 'recv; // failure
                                        } else {
                                            warn!("C-GET series warning status: 0x{s:04X}");
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                Pdu::ReleaseRQ => {
                    let _ = assoc.send(&Pdu::ReleaseRP);
                    break 'recv;
                }
                Pdu::ReleaseRP | Pdu::AbortRQ { .. } => break 'recv,
                _ => break 'recv,
            }
        }

        let _ = assoc.release();
        std::thread::yield_now();

        let total_ms = t_total.elapsed().as_secs_f64() * 1000.0;
        let first_ms = t_first.map(|d| d.as_secs_f64() * 1000.0).unwrap_or(f64::NAN);
        info!(
            "C-GET series-get DONE: {instance_count} instances, first={first_ms:.0}ms, total={total_ms:.0}ms, avg={:.0}ms/instance",
            if instance_count > 0 { total_ms / instance_count as f64 } else { f64::NAN },
        );

        Ok(())
    }

    /// Retrieve all instances via parallel IMAGE-level C-GET associations
    /// (one association per instance, up to `max_associations` concurrent).
    fn do_cget_parallel_instances(
        &self,
        study_uid: &str,
        series_uid: &str,
        on_instance: &mut dyn FnMut(DefaultDicomObject),
    ) -> Result<(), BackendError> {
        let t_total = std::time::Instant::now();

        // C-FIND to discover all instance UIDs first.
        let t_find = std::time::Instant::now();
        let instances = self.query_instances(study_uid, series_uid, "")?;
        debug!(
            "C-GET parallel-get C-FIND: {} instances in {:.0}ms",
            instances.len(),
            t_find.elapsed().as_secs_f64() * 1000.0,
        );

        if instances.is_empty() {
            return Ok(());
        }

        let total = instances.len();

        // Spawn one thread per instance. The association semaphore inside
        // `do_cget` limits actual concurrent associations to `max_associations`.
        let (result_tx, result_rx) = std::sync::mpsc::channel::<
            Result<(usize, DefaultDicomObject, std::time::Duration), String>,
        >();

        for (idx, inst) in instances.into_iter().enumerate() {
            let result_tx = result_tx.clone();
            // SAFETY: `self` outlives all spawned threads — this function
            // blocks on result_rx until all `total` results are received.
            let backend_ptr = self as *const DimseBackend as usize;
            let study_uid = study_uid.to_owned();
            let series_uid = series_uid.to_owned();
            std::thread::spawn(move || {
                let backend = unsafe { &*(backend_ptr as *const DimseBackend) };
                let t_inst = std::time::Instant::now();
                let out = backend
                    .do_cget(
                        &study_uid,
                        &series_uid,
                        &inst.sop_instance_uid,
                        &inst.sop_class_uid,
                    )
                    .map(|p| (idx, p, t_inst.elapsed()))
                    .map_err(|e| e.0);
                let _ = result_tx.send(out);
            });
        }
        drop(result_tx); // close so result_rx terminates after `total` items

        let mut received = 0usize;
        let mut t_first: Option<std::time::Duration> = None;

        for result in result_rx {
            match result {
                Ok((idx, obj, inst_elapsed)) => {
                    received += 1;
                    let elapsed = t_total.elapsed();
                    if t_first.is_none() {
                        t_first = Some(elapsed);
                    }
                    debug!(
                        "C-GET parallel-get: instance {:>3}/{total} (idx {idx}) at {:.0}ms (assoc+transfer {:.0}ms)",
                        received,
                        elapsed.as_secs_f64() * 1000.0,
                        inst_elapsed.as_secs_f64() * 1000.0,
                    );
                    on_instance(obj);
                }
                Err(e) => error!("C-GET parallel-get instance error: {e}"),
            }
        }

        let total_ms = t_total.elapsed().as_secs_f64() * 1000.0;
        let first_ms = t_first.map(|d| d.as_secs_f64() * 1000.0).unwrap_or(f64::NAN);
        info!(
            "C-GET parallel-get DONE: {received}/{total} instances, first={first_ms:.0}ms, total={total_ms:.0}ms, avg={:.0}ms/instance",
            if received > 0 { total_ms / received as f64 } else { f64::NAN },
        );

        Ok(())
    }
}

impl DimseBackend {
    /// C-MOVE: retrieve a single IMAGE-level instance into memory (no temp file).
    fn do_cmove_instance(
        &self,
        study_uid: &str,
        series_uid: &str,
        sop_uid: &str,
    ) -> Result<DefaultDicomObject, BackendError> {
        let mut result: Option<DefaultDicomObject> = None;
        self.do_cmove(
            study_uid,
            series_uid,
            Some(sop_uid),
            &mut |obj| { result.get_or_insert(obj); },
        )?;
        result.ok_or_else(|| BackendError("C-MOVE: no instance received".to_owned()))
    }

    /// C-MOVE: retrieve all instances in a series into memory (no temp files).
    fn do_cmove_series(
        &self,
        study_uid: &str,
        series_uid: &str,
        on_instance: &mut dyn FnMut(DefaultDicomObject),
    ) -> Result<(), BackendError> {
        self.do_cmove(study_uid, series_uid, None, on_instance)
    }

    /// Core C-MOVE implementation.
    ///
    /// Registers a per-call result channel with the shared SCP, sends a
    /// C-MOVE-RQ (with a unique MessageID), and delivers each received
    /// DICOM object in-memory to `on_instance` — nothing is written to disk.
    ///
    /// `sop_uid = Some(...)` → IMAGE-level retrieval; `None` → SERIES-level.
    fn do_cmove(
        &self,
        study_uid: &str,
        series_uid: &str,
        sop_uid: Option<&str>,
        on_instance: &mut dyn FnMut(DefaultDicomObject),
    ) -> Result<(), BackendError> {
        // Unique MessageID lets the shared SCP route incoming C-STORE sub-ops
        // back to this specific call.
        let msg_id = self.move_msg_counter.fetch_add(1, Ordering::Relaxed);

        let scp = self.cmove_scp.as_ref()
            .ok_or_else(|| BackendError("C-MOVE SCP not available (port bind failed at startup)".to_owned()))?;
        let (result_tx, result_rx) = std::sync::mpsc::channel::<Result<DefaultDicomObject, String>>();
        scp.channels.lock().unwrap().insert(msg_id, result_tx);

        // Run the SCU side inside a closure so we can always clean up the
        // channel registration regardless of how (or whether) it returns.
        let scu_result: Result<(), BackendError> = (|| {
            let _permit = self.acquire_assoc_permit();

            let mut assoc = establish_dimse_assoc(
                with_read_timeout(
                base_assoc_opts(&self.config)
                    .max_pdu_length(self.config.max_pdu_length)
                    .write_timeout(Duration::from_secs(self.config.connection_timeout_secs))
                    .with_abstract_syntax(STUDY_ROOT_MOVE),
                    self.config.response_timeout_secs,
                ),
                &self.config,
                "C-MOVE",
            )?;

            let move_pc = assoc
                .presentation_contexts()
                .first()
                .cloned()
                .ok_or_else(|| BackendError("C-MOVE: no presentation context accepted".to_owned()))?;

            let level = if sop_uid.is_some() { "IMAGE" } else { "SERIES" };
            let mut elems: Vec<DataElement<InMemDicomObject>> = vec![
                DataElement::new(tags::QUERY_RETRIEVE_LEVEL, VR::CS, level),
                DataElement::new(tags::STUDY_INSTANCE_UID, VR::UI, study_uid),
                DataElement::new(tags::SERIES_INSTANCE_UID, VR::UI, series_uid),
            ];
            if let Some(sop) = sop_uid {
                elems.push(DataElement::new(tags::SOP_INSTANCE_UID, VR::UI, sop));
            }
            let id_obj = InMemDicomObject::from_element_iter(elems);
            let id_bytes = encode_dataset(&id_obj, &move_pc.transfer_syntax)?;

            assoc
                .send(&Pdu::PData {
                    data: vec![
                        PDataValue {
                            presentation_context_id: move_pc.id,
                            value_type: PDataValueType::Command,
                            is_last: true,
                            data: build_cmove_rq(STUDY_ROOT_MOVE, &self.move_aet, msg_id),
                        },
                        PDataValue {
                            presentation_context_id: move_pc.id,
                            value_type: PDataValueType::Data,
                            is_last: true,
                            data: id_bytes,
                        },
                    ],
                })
                .map_err(|e| BackendError(format!("C-MOVE: send RQ: {e}")))?;

            // Process C-MOVE-RSP messages until final status.
            'recv: loop {
                match assoc.receive() {
                    Ok(Pdu::PData { data }) => {
                        let (cmd_pdv, _) = split_command_data(data);
                        if let Some((_, cmd_bytes)) = cmd_pdv {
                            let (_, status, _) = parse_command_field_status(&cmd_bytes)?;
                            match status {
                                0x0000 => break 'recv,  // complete
                                0xFF00 => {}            // pending, continue
                                s => {
                                    if s & 0xF000 != 0 {
                                        error!("C-MOVE error status: 0x{s:04X}");
                                        break 'recv; // failure
                                    } else {
                                        warn!("C-MOVE warning status: 0x{s:04X}");
                                    }
                                }
                            }
                        }
                    }
                    Ok(Pdu::ReleaseRQ) => {
                        let _ = assoc.send(&Pdu::ReleaseRP);
                        break 'recv;
                    }
                    Ok(Pdu::ReleaseRP) | Ok(Pdu::AbortRQ { .. }) | Err(_) => break 'recv,
                    Ok(_) => {}
                }
            }
            let _ = assoc.release();
            Ok(())
        })();

        // Deregister channel (drops result_tx from map), then drain received objects.
        scp.channels.lock().unwrap().remove(&msg_id);
        for received in result_rx {
            match received {
                Ok(obj) => on_instance(obj),
                Err(e) => error!("C-MOVE SCP instance error: {e}"),
            }
        }
        scu_result
    }
}

impl DimseBackend {
    #[allow(dead_code)]
    fn do_cstore(&self, file_path: &std::path::Path) -> Result<(), BackendError> {
        use dicom_object::open_file as dicom_open_file;

        let _permit = self.acquire_assoc_permit();
        // Read file meta to get SOP class, instance UID, and transfer syntax.
        let obj = dicom_open_file(file_path)
            .map_err(|e| BackendError(format!("C-STORE: parse DICOM file: {e}")))?;
        let meta = obj.meta();
        let sop_class_uid = meta.media_storage_sop_class_uid().trim().to_owned();
        let sop_instance_uid = meta.media_storage_sop_instance_uid().trim().to_owned();
        let file_ts_uid = meta.transfer_syntax().trim().to_owned();

        info!(
            "C-STORE start: sop_instance={sop_instance_uid} sop_class={sop_class_uid} \
             file_ts={file_ts_uid} addr={}",
            self.config.address
        );

        // Establish association, proposing the file's SOP class and transfer syntax.
        let mut assoc = establish_dimse_assoc(
            with_read_timeout(
            base_assoc_opts(&self.config)
                .max_pdu_length(self.config.max_pdu_length)
                .write_timeout(Duration::from_secs(self.config.connection_timeout_secs))
                .with_presentation_context(&sop_class_uid, vec![&file_ts_uid]),
                self.config.response_timeout_secs,
            ),
            &self.config,
            "C-STORE",
        )?;

        let pc = assoc
            .presentation_contexts()
            .first()
            .cloned()
            .ok_or_else(|| BackendError("C-STORE: no accepted presentation context".to_owned()))?;

        // Re-encode the dataset in the negotiated transfer syntax.
        // Must use the accepted TS from the presentation context, not the file's TS,
        // because the SCP may have accepted a different TS than what the file uses.
        let accepted_ts_uid = pc.transfer_syntax.trim().to_owned();
        debug!("C-STORE association established: accepted_ts={accepted_ts_uid} pc_id={}", pc.id);
        let ts = dicom_transfer_syntax_registry::TransferSyntaxRegistry
            .get(&accepted_ts_uid)
            .ok_or_else(|| BackendError(format!("C-STORE: unknown transfer syntax {accepted_ts_uid}")))?;
        let mut dataset_buf: Vec<u8> = Vec::new();
        obj.write_dataset_with_ts(&mut dataset_buf, ts)
            .map_err(|e| BackendError(format!("C-STORE: re-encode dataset: {e}")))?;

        // Send C-STORE-RQ command.
        let msg_id = 1u16;
        let chunk_size = (self.config.max_pdu_length as usize).saturating_sub(6).max(512);
        debug!(
            "C-STORE dataset encoded: {} bytes, chunk_size={chunk_size}",
            dataset_buf.len()
        );
        let cmd = build_cstore_rq(&sop_class_uid, &sop_instance_uid, msg_id);
        assoc
            .send(&Pdu::PData {
                data: vec![PDataValue {
                    presentation_context_id: pc.id,
                    value_type: PDataValueType::Command,
                    is_last: true,
                    data: cmd,
                }],
            })
            .map_err(|e| BackendError(format!("C-STORE: send command: {e}")))?;

        // Send dataset in chunks respecting max PDU size.
        // max_pdu_length excludes the 6-byte PDU header; subtract only the 6-byte PDV header.
        let data = &dataset_buf;
        if data.is_empty() {
            assoc
                .send(&Pdu::PData {
                    data: vec![PDataValue {
                        presentation_context_id: pc.id,
                        value_type: PDataValueType::Data,
                        is_last: true,
                        data: Vec::new(),
                    }],
                })
                .map_err(|e| BackendError(format!("C-STORE: send dataset: {e}")))?;
        } else {
            let mut offset = 0;
            while offset < data.len() {
                let end = (offset + chunk_size).min(data.len());
                let is_last = end == data.len();
                assoc
                    .send(&Pdu::PData {
                        data: vec![PDataValue {
                            presentation_context_id: pc.id,
                            value_type: PDataValueType::Data,
                            is_last,
                            data: data[offset..end].to_vec(),
                        }],
                    })
                    .map_err(|e| {
                        error!(
                            "C-STORE send chunk failed: offset={offset} end={end} \
                             sop_instance={sop_instance_uid} addr={}: {e}",
                            self.config.address
                        );
                        BackendError(format!("C-STORE: send dataset chunk: {e}"))
                    })?;
                offset = end;
            }
        }

        // Receive C-STORE-RSP.
        'recv: loop {
            match assoc.receive().map_err(|e| BackendError(format!("C-STORE: receive: {e}")))? {
                Pdu::PData { data } => {
                    let (cmd_pdv, _) = split_command_data(data);
                    if let Some((_, cmd_bytes)) = cmd_pdv {
                        let obj = decode_implicit_le(&cmd_bytes)?;
                        let status = get_u16(&obj, tags::STATUS);
                        if status == 0x0000 {
                            break 'recv; // success
                        } else if status & 0xF000 != 0 {
                            error!("C-STORE failed: sop_instance={sop_instance_uid} status=0x{status:04X}");
                            return Err(BackendError(format!(
                                "C-STORE failed with status 0x{status:04X}"
                            )));
                        }
                        warn!("C-STORE warning status: sop_instance={sop_instance_uid} status=0x{status:04X}");
                        break 'recv; // warning status — treat as success
                    }
                }
                _ => break 'recv,
            }
        }

        info!("C-STORE complete: sop_instance={sop_instance_uid}");
        let _ = assoc.abort();
        Ok(())
    }

    /// C-STORE SCU: send an in-memory DICOM object to the remote SCP (no disk I/O).
    fn do_cstore_object(&self, obj: &DefaultDicomObject) -> Result<(), BackendError> {
        let _permit = self.acquire_assoc_permit();
        let meta = obj.meta();
        let sop_class_uid = meta.media_storage_sop_class_uid().trim().to_owned();
        let sop_instance_uid = meta.media_storage_sop_instance_uid().trim().to_owned();
        let file_ts_uid = meta.transfer_syntax().trim().to_owned();

        info!(
            "C-STORE (object) start: sop_instance={sop_instance_uid} sop_class={sop_class_uid} \
             file_ts={file_ts_uid} addr={}",
            self.config.address
        );

        let mut assoc = establish_dimse_assoc(
            with_read_timeout(
            base_assoc_opts(&self.config)
                .max_pdu_length(self.config.max_pdu_length)
                .write_timeout(Duration::from_secs(self.config.connection_timeout_secs))
                .with_presentation_context(&sop_class_uid, vec![&file_ts_uid]),
                self.config.response_timeout_secs,
            ),
            &self.config,
            "C-STORE",
        )?;

        let pc = assoc
            .presentation_contexts()
            .first()
            .cloned()
            .ok_or_else(|| BackendError("C-STORE: no accepted presentation context".to_owned()))?;

        let accepted_ts_uid = pc.transfer_syntax.trim().to_owned();
        debug!("C-STORE (object) association established: accepted_ts={accepted_ts_uid} pc_id={}", pc.id);
        let ts = dicom_transfer_syntax_registry::TransferSyntaxRegistry
            .get(&accepted_ts_uid)
            .ok_or_else(|| BackendError(format!("C-STORE: unknown transfer syntax {accepted_ts_uid}")))?;
        let mut dataset_buf: Vec<u8> = Vec::new();
        obj.write_dataset_with_ts(&mut dataset_buf, ts)
            .map_err(|e| BackendError(format!("C-STORE: re-encode dataset: {e}")))?;

        let msg_id = 1u16;
        let chunk_size = (self.config.max_pdu_length as usize).saturating_sub(32).max(512);
        debug!(
            "C-STORE (object) dataset encoded: {} bytes, chunk_size={chunk_size}",
            dataset_buf.len()
        );
        let cmd = build_cstore_rq(&sop_class_uid, &sop_instance_uid, msg_id);
        assoc
            .send(&Pdu::PData {
                data: vec![PDataValue {
                    presentation_context_id: pc.id,
                    value_type: PDataValueType::Command,
                    is_last: true,
                    data: cmd,
                }],
            })
            .map_err(|e| BackendError(format!("C-STORE: send command: {e}")))?;

        let data = &dataset_buf;
        if data.is_empty() {
            assoc
                .send(&Pdu::PData {
                    data: vec![PDataValue {
                        presentation_context_id: pc.id,
                        value_type: PDataValueType::Data,
                        is_last: true,
                        data: Vec::new(),
                    }],
                })
                .map_err(|e| BackendError(format!("C-STORE: send dataset: {e}")))?;
        } else {
            let mut offset = 0;
            while offset < data.len() {
                let end = (offset + chunk_size).min(data.len());
                let is_last = end == data.len();
                assoc
                    .send(&Pdu::PData {
                        data: vec![PDataValue {
                            presentation_context_id: pc.id,
                            value_type: PDataValueType::Data,
                            is_last,
                            data: data[offset..end].to_vec(),
                        }],
                    })
                    .map_err(|e| {
                        error!(
                            "C-STORE (object) send chunk failed: offset={offset} end={end} \
                             sop_instance={sop_instance_uid} addr={}: {e}",
                            self.config.address
                        );
                        BackendError(format!("C-STORE: send dataset chunk: {e}"))
                    })?;
                offset = end;
            }
        }

        'recv: loop {
            match assoc.receive().map_err(|e| BackendError(format!("C-STORE: receive: {e}")))? {
                Pdu::PData { data } => {
                    let (cmd_pdv, _) = split_command_data(data);
                    if let Some((_, cmd_bytes)) = cmd_pdv {
                        let obj = decode_implicit_le(&cmd_bytes)?;
                        let status = get_u16(&obj, tags::STATUS);
                        if status == 0x0000 {
                            break 'recv;
                        } else if status & 0xF000 != 0 {
                            error!("C-STORE (object) failed: sop_instance={sop_instance_uid} status=0x{status:04X}");
                            return Err(BackendError(format!(
                                "C-STORE failed with status 0x{status:04X}"
                            )));
                        }
                        warn!("C-STORE (object) warning status: sop_instance={sop_instance_uid} status=0x{status:04X}");
                        break 'recv;
                    }
                }
                _ => break 'recv,
            }
        }

        info!("C-STORE (object) complete: sop_instance={sop_instance_uid}");
        let _ = assoc.abort();
        Ok(())
    }
}

/// If an AE title follows the `RET<number>` convention (e.g. `RET1234`),
/// return the embedded number as the implied C-MOVE listener port.
/// Returns `None` for any other AE title.
fn aet_implied_port(aet: &str) -> Option<u16> {
    let digits = aet.trim().strip_prefix("RET")?;
    if digits.is_empty() { return None; }
    digits.parse::<u16>().ok()
}

fn normalize_dimse_connect_address(addr: &str) -> String {
    let addr = addr
        .strip_prefix("dimse://")
        .or_else(|| addr.strip_prefix("dimses://"))
        .unwrap_or(addr);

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

// ── C-ECHO ───────────────────────────────────────────────────────────────────

const CF_C_ECHO_RQ: u16 = 0x0030;
const CF_C_ECHO_RSP: u16 = 0x8030;

/// Perform a C-ECHO (Verification) to the remote SCP described by `config`.
/// Returns `Ok(())` on success or `Err(message)` on failure.
pub fn echo(config: &DimseConfig) -> Result<(), String> {
    let mut assoc = establish_dimse_assoc(
        with_read_timeout(
            base_assoc_opts(config)
                .with_abstract_syntax(uids::VERIFICATION)
                .max_pdu_length(config.max_pdu_length)
                .write_timeout(Duration::from_secs(config.connection_timeout_secs)),
            config.response_timeout_secs,
        ),
        config,
        "C-ECHO",
    )
    .map_err(|e| e.0)?;

    let pc = assoc
        .presentation_contexts()
        .first()
        .cloned()
        .ok_or_else(|| "No presentation context accepted".to_owned())?;

    let echo_rq = build_command(&[
        (tags::AFFECTED_SOP_CLASS_UID, VR::UI, encode_ui(uids::VERIFICATION)),
        (tags::COMMAND_FIELD, VR::US, encode_u16(CF_C_ECHO_RQ)),
        (tags::MESSAGE_ID, VR::US, encode_u16(1)),
        (tags::COMMAND_DATA_SET_TYPE, VR::US, encode_u16(NO_DATASET)),
    ]);

    assoc
        .send(&Pdu::PData {
            data: vec![PDataValue {
                presentation_context_id: pc.id,
                value_type: PDataValueType::Command,
                is_last: true,
                data: echo_rq,
            }],
        })
        .map_err(|e| format!("Send C-ECHO-RQ: {e}"))?;

    match assoc.receive().map_err(|e| format!("Receive: {e}"))? {
        Pdu::PData { data } => {
            if let Some((_, cmd_bytes)) = split_command_data(data).0 {
                let (cf, status, _) = parse_command_field_status(&cmd_bytes)
                    .map_err(|e| format!("Parse response: {e}"))?;
                if cf != CF_C_ECHO_RSP {
                    return Err(format!("Unexpected command field: 0x{cf:04X}"));
                }
                if status != 0x0000 {
                    return Err(format!("C-ECHO-RSP status 0x{status:04X}"));
                }
            }
        }
        other => return Err(format!("Unexpected PDU: {other:?}")),
    }

    let _ = assoc.release();
    Ok(())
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

/// Build a C-MOVE-RQ command dataset as raw Implicit VR LE bytes.
fn build_cmove_rq(sop_class_uid: &str, move_destination: &str, message_id: u16) -> Vec<u8> {
    // Elements must be in ascending tag order (DICOM PS3.7).
    // (0000,0002) (0000,0100) (0000,0110) (0000,0600) (0000,0700) (0000,0800)
    build_command(&[
        (tags::AFFECTED_SOP_CLASS_UID, VR::UI, encode_ui(sop_class_uid)),
        (tags::COMMAND_FIELD, VR::US, encode_u16(CF_C_MOVE_RQ)),
        (tags::MESSAGE_ID, VR::US, encode_u16(message_id)),
        (tags::MOVE_DESTINATION, VR::AE, encode_ae(move_destination)),
        (tags::PRIORITY, VR::US, encode_u16(0x0000)),
        (tags::COMMAND_DATA_SET_TYPE, VR::US, encode_u16(0x0001)), // has dataset
    ])
}

/// Build a C-STORE-RQ command dataset as raw Implicit VR LE bytes.
fn build_cstore_rq(
    sop_class_uid: &str,
    sop_instance_uid: &str,
    message_id: u16,
) -> Vec<u8> {
    build_command(&[
        (tags::AFFECTED_SOP_CLASS_UID, VR::UI, encode_ui(sop_class_uid)),
        (tags::COMMAND_FIELD, VR::US, encode_u16(CF_C_STORE_RQ)),
        (tags::MESSAGE_ID, VR::US, encode_u16(message_id)),
        (tags::PRIORITY, VR::US, encode_u16(0x0000)),
        (tags::AFFECTED_SOP_INSTANCE_UID, VR::UI, encode_ui(sop_instance_uid)),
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
    if bytes.len().is_multiple_of(2) {
        bytes.to_vec()
    } else {
        let mut v = bytes.to_vec();
        v.push(0x00);
        v
    }
}

fn encode_ae(ae: &str) -> Vec<u8> {
    // AE padding is space (0x20); trim to 16 chars per DICOM standard.
    let trimmed = ae.trim();
    let truncated = if trimmed.len() > 16 { &trimmed[..16] } else { trimmed };
    let bytes = truncated.as_bytes();
    if bytes.len() % 2 == 0 {
        bytes.to_vec()
    } else {
        let mut v = bytes.to_vec();
        v.push(0x20); // space-pad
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
        .map_err(|e| BackendError(format!("Decode dataset: {}", error_chain(&e))))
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

type PDataParts = (Option<(u8, Vec<u8>)>, Option<(u8, Vec<u8>, bool)>);

/// Separate a list of `PDataValue`s into (command_bytes, data_bytes).
fn split_command_data(pdvs: Vec<PDataValue>) -> PDataParts {
    let mut cmd: Option<(u8, Vec<u8>)> = None;
    let mut dat: Option<(u8, Vec<u8>, bool)> = None;
    for pdv in pdvs {
        match pdv.value_type {
            PDataValueType::Command => cmd = Some((pdv.presentation_context_id, pdv.data)),
            PDataValueType::Data => dat = Some((pdv.presentation_context_id, pdv.data, pdv.is_last)),
        }
    }
    (cmd, dat)
}

/// Receive P-DATA PDUs and accumulate data bytes until `is_last = true`.
/// `initial` holds bytes already extracted from the first PDU (non-final Data PDV).
fn collect_data_pdus(assoc: &mut DimseClientAssociation, initial: Vec<u8>) -> Result<Vec<u8>, BackendError> {
    let mut all: Vec<u8> = initial;
    loop {
        match assoc
            .receive()
            .map_err(|e| BackendError(format!("Receive data PDU: {e}")))?
        {
            Pdu::PData { data } => {
                let mut done = false;
                for pdv in data {
                    if pdv.value_type == PDataValueType::Data {
                        all.extend_from_slice(&pdv.data);
                        if pdv.is_last {
                            done = true;
                        }
                    }
                }
                if done {
                    return Ok(all);
                }
            }
            _ => return Err(BackendError("Expected P-DATA for dataset fragment".to_owned())),
        }
    }
}

// ── Error helpers ─────────────────────────────────────────────────────────────

/// Walk the full `std::error::Error` source chain and return all messages
/// joined by " → " so that inner errors with byte-position info are visible.
fn error_chain(e: &dyn std::error::Error) -> String {
    let mut parts = vec![e.to_string()];
    let mut src = e.source();
    while let Some(s) = src {
        parts.push(s.to_string());
        src = s.source();
    }
    parts.join(" → ")
}

/// Stream through a raw dataset byte buffer and log every parsed element until
/// the parser fails. Used to diagnose which attribute precedes a parse error.
fn log_dataset_elements_until_error(bytes: &[u8], ts_uid: &str) {
    use std::io::BufReader;
    use dicom_encoding::text::SpecificCharacterSet;
    use dicom_encoding::transfer_syntax::Codec;
    use dicom_parser::DataSetReader;
    use dicom_parser::dataset::DataToken;
    use dicom_parser::dataset::read::Error as ReadError;

    let ts = match TransferSyntaxRegistry.get(ts_uid) {
        Some(t) => t,
        None => {
            warn!("log_dataset_elements: unknown TS {ts_uid}");
            return;
        }
    };

    fn drain<I: Iterator<Item = Result<DataToken, ReadError>>>(iter: I) {
        let mut depth: usize = 0;
        for token_result in iter {
            match token_result {
                Ok(DataToken::ElementHeader(hdr)) => {
                    debug!(
                        "{}({:04X},{:04X}) {:?} len={:?}",
                        "  ".repeat(depth), hdr.tag.0, hdr.tag.1, hdr.vr, hdr.len
                    );
                }
                Ok(DataToken::SequenceStart { tag, len }) => {
                    debug!(
                        "{}({:04X},{:04X}) SQ len={:?} {{",
                        "  ".repeat(depth), tag.0, tag.1, len
                    );
                    depth += 1;
                }
                Ok(DataToken::SequenceEnd) => {
                    depth = depth.saturating_sub(1);
                    debug!("{}}}", "  ".repeat(depth));
                }
                Ok(DataToken::ItemStart { len }) => {
                    debug!("{}Item len={:?} {{", "  ".repeat(depth), len);
                    depth += 1;
                }
                Ok(DataToken::ItemEnd) => {
                    depth = depth.saturating_sub(1);
                    debug!("{}}} // ItemEnd", "  ".repeat(depth));
                }
                Ok(DataToken::PixelSequenceStart) => {
                    debug!("{}(7FE0,0010) PixelSequenceStart — stopping", "  ".repeat(depth));
                    break;
                }
                Ok(_) => {} // PrimitiveValue, ItemValue, OffsetTable — skip
                Err(e) => {
                    warn!("log_dataset_elements: parse stopped: {e}");
                    break;
                }
            }
        }
    }

    match ts.codec() {
        Codec::Dataset(Some(adp)) => {
            let adapted = adp.adapt_reader(Box::new(BufReader::new(Cursor::new(bytes))));
            match DataSetReader::new_with_ts_cs(adapted, ts, SpecificCharacterSet::default()) {
                Ok(r) => drain(r),
                Err(e) => warn!("log_dataset_elements: could not create parser: {e}"),
            }
        }
        Codec::None | Codec::EncapsulatedPixelData(..) | Codec::Dataset(None) => {
            match DataSetReader::new_with_ts_cs(
                BufReader::new(Cursor::new(bytes)), ts, SpecificCharacterSet::default(),
            ) {
                Ok(r) => drain(r),
                Err(e) => warn!("log_dataset_elements: could not create parser: {e}"),
            }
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
fn find_pc_ts(pcs: &[PresentationContextNegotiated], _pc_id: u8) -> Option<String> {
    let result = pcs.iter()
        .find(|pc| pc.id == _pc_id)
        .map(|pc| pc.transfer_syntax.clone());
    debug!("find_pc_ts: pc_id={_pc_id} → {result:?}");
    debug!("find_pc_ts: all negotiated PCs: {:?}",
        pcs.iter().map(|pc| (pc.id, &pc.transfer_syntax)).collect::<Vec<_>>());
    result
}


// ── C-MOVE SCP helpers ───────────────────────────────────────────────────────

/// Decode raw dataset bytes (from a C-STORE-RQ) into a `DefaultDicomObject`
/// without any disk I/O or fake Part-10 serialisation round-trip.
/// Decodes directly to `InMemDicomObject` then attaches minimal file meta.
fn parse_as_dcm_object(
    dataset_bytes: &[u8],
    ts_uid: &str,
    sop_class_uid: &str,
    sop_instance_uid: &str,
) -> Result<DefaultDicomObject, BackendError> {
    let dataset = decode_dataset(dataset_bytes, ts_uid)?;
    let meta = FileMetaTableBuilder::new()
        .media_storage_sop_class_uid(sop_class_uid)
        .media_storage_sop_instance_uid(sop_instance_uid)
        .transfer_syntax(ts_uid)
        .build()
        .map_err(|e| BackendError(format!("C-MOVE: build file meta: {e}")))?;
    Ok(dataset.with_exact_meta(meta))
}

/// Receive data PDVs from a `ServerAssociation` until `is_last = true`.
/// `initial` holds bytes already extracted from the first PDU (non-final Data PDV).
fn collect_scp_data_pdus(
    assoc: &mut ServerAssociation<std::net::TcpStream>,
    initial: Vec<u8>,
) -> Result<Vec<u8>, BackendError> {
    let mut all: Vec<u8> = initial;
    loop {
        match assoc.receive().map_err(|e| BackendError(format!("SCP receive data PDU: {e}")))? {
            Pdu::PData { data } => {
                let mut done = false;
                for pdv in data {
                    if pdv.value_type == PDataValueType::Data {
                        all.extend_from_slice(&pdv.data);
                        if pdv.is_last {
                            done = true;
                        }
                    }
                }
                if done {
                    return Ok(all);
                }
            }
            _ => return Err(BackendError("SCP: expected P-DATA for dataset fragment".to_owned())),
        }
    }
}

/// Persistent C-MOVE SCP thread.  Accepts incoming connections and spawns a
/// handler thread per connection.  Exits when `stop_rx` is disconnected
/// (i.e. when `DimseBackend` is dropped).
fn run_shared_cmove_scp(
    listener: std::net::TcpListener,
    move_aet: String,
    max_pdu: u32,
    scp: Arc<SharedCmoveScp>,
    stop_rx: std::sync::mpsc::Receiver<()>,
) {
    loop {
        match listener.accept() {
            Ok((stream, addr)) => {
                info!("[C-MOVE SCP] accepted connection from {addr}");
                if let Err(e) = stream.set_nonblocking(false) {
                    warn!("[C-MOVE SCP] set_blocking failed: {e}");
                    continue;
                }
                let scp = Arc::clone(&scp);
                let aet = move_aet.clone();
                std::thread::spawn(move || {
                    handle_cmove_scp_connection(stream, aet, max_pdu, scp);
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                match stop_rx.try_recv() {
                    Ok(_) | Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
                    Err(std::sync::mpsc::TryRecvError::Empty) => {}
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                error!("[C-MOVE SCP] accept error: {e}");
                return;
            }
        }
    }
}

/// Handle one incoming C-STORE connection from a remote SCU executing a C-MOVE.
/// Routes each C-STORE-RQ to the correct `do_cmove` caller via
/// `MoveOriginatorMessageID` (0000,1031).
fn handle_cmove_scp_connection(
    stream: std::net::TcpStream,
    move_aet: String,
    max_pdu: u32,
    scp: Arc<SharedCmoveScp>,
) {
    let mut scp_opts: ServerAssociationOptions<AcceptAny> =
        ServerAssociationOptions::new()
            .ae_title(move_aet.as_str())
            .accept_any()
            .promiscuous(true)
            .max_pdu_length(max_pdu);
    for &sc in STORAGE_CLASSES {
        scp_opts = scp_opts.with_abstract_syntax(sc);
    }

    let mut scp_assoc = match scp_opts.establish(stream) {
        Ok(a) => a,
        Err(e) => {
            error!("[C-MOVE SCP] establish failed: {e}");
            return;
        }
    };

    'conn: loop {
        match scp_assoc.receive() {
            Ok(Pdu::PData { data }) => {
                let (cmd_pdv, data_pdv) = split_command_data(data);
                let Some((cmd_pc_id, cmd_bytes)) = cmd_pdv else {
                    continue 'conn;
                };

                let cmd_obj = match decode_implicit_le(&cmd_bytes) {
                    Ok(o) => o,
                    Err(e) => {
                        error!("[C-MOVE SCP] command parse error: {e}");
                        continue 'conn;
                    }
                };

                if get_u16(&cmd_obj, tags::COMMAND_FIELD) != CF_C_STORE_RQ {
                    continue 'conn;
                }

                let move_orig_msg_id = get_u16(&cmd_obj, Tag(0x0000, 0x1031));
                let sop_class    = get_str(&cmd_obj, tags::AFFECTED_SOP_CLASS_UID);
                let sop_instance = get_str(&cmd_obj, tags::AFFECTED_SOP_INSTANCE_UID);
                let store_msg_id = get_u16(&cmd_obj, tags::MESSAGE_ID);
                let has_dataset = cmd_obj
                    .element(tags::COMMAND_DATA_SET_TYPE)
                    .ok()
                    .and_then(|e| e.value().to_int::<u16>().ok())
                    .unwrap_or(NO_DATASET) != NO_DATASET;

                let store_data = match data_pdv {
                    Some((_, d, true)) => d,
                    Some((_, initial, false)) => {
                        match collect_scp_data_pdus(&mut scp_assoc, initial) {
                            Ok(d) => d,
                            Err(e) => {
                                error!("[C-MOVE SCP] data collect error: {e}");
                                continue 'conn;
                            }
                        }
                    }
                    None if has_dataset => {
                        match collect_scp_data_pdus(&mut scp_assoc, Vec::new()) {
                            Ok(d) => d,
                            Err(e) => {
                                error!("[C-MOVE SCP] data collect error: {e}");
                                continue 'conn;
                            }
                        }
                    }
                    None => Vec::new(),
                };

                let store_ts = find_pc_ts(scp_assoc.presentation_contexts(), cmd_pc_id)
                    .unwrap_or_else(|| IMPLICIT_VR_LE.to_owned());

                let parsed = parse_as_dcm_object(&store_data, &store_ts, &sop_class, &sop_instance)
                    .map_err(|e| e.0);

                // Route to the waiting do_cmove call by MoveOriginatorMessageID.
                // Clone the sender while holding the lock, then send without it.
                let tx_opt = scp.channels.lock().unwrap().get(&move_orig_msg_id).cloned();
                match tx_opt {
                    Some(tx) => { let _ = tx.send(parsed); }
                    None => warn!("[C-MOVE SCP] no channel for MoveOriginatorMessageID={move_orig_msg_id}"),
                }

                // Always respond success so the remote SCU continues.
                let rsp = build_cstore_rsp(&sop_class, &sop_instance, store_msg_id, 2);
                let _ = scp_assoc.send(&Pdu::PData {
                    data: vec![PDataValue {
                        presentation_context_id: cmd_pc_id,
                        value_type: PDataValueType::Command,
                        is_last: true,
                        data: rsp,
                    }],
                });
            }
            Ok(Pdu::ReleaseRQ) => {
                let _ = scp_assoc.send(&Pdu::ReleaseRP);
                break 'conn;
            }
            Ok(Pdu::ReleaseRP) | Ok(Pdu::AbortRQ { .. }) | Err(_) => break 'conn,
            Ok(_) => {}
        }
    }
}
