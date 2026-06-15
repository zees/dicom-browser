//! DIMSE backend — Study Root Query/Retrieve (C-FIND + C-GET + C-MOVE) over dicom-ul.

mod assoc;
mod attr;
mod cfind;
mod cget;
mod cmove;
mod cstore;
mod echo;
mod pdu;

use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::sync::atomic::AtomicU16;
use dicom_core::{DataElement, Tag, VR};
use dicom_core::value::PrimitiveValue;
use dicom_dictionary_std::tags;
use dicom_object::{DefaultDicomObject, InMemDicomObject};
use log::{error, warn};

use super::{
    BackendError, DicomAttribute, DicomBackend, Instance, LoadState, Patient, Series, Study,
    StudyQuery, is_rtstruct, is_rtplan, is_rtdose, is_image_modality,
};
use crate::config::{DimseConfig, RetrieveMethod, RetrieveMode};
use attr::{collect_attributes, get_str};
use cmove::{SharedCmoveScp, run_shared_cmove_scp};
use pdu::STUDY_ROOT_FIND;
use assoc::aet_implied_port;

pub use echo::echo;

// ── RAII semaphore permit ────────────────────────────────────────────────────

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

// ── Backend struct ───────────────────────────────────────────────────────────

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
                        channels: Mutex::new(std::collections::HashMap::new()),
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
        let _ = &mut elements; // suppress unused-mut warning

        let id_obj = InMemDicomObject::from_element_iter(elements);
        let datasets = self.do_cfind(STUDY_ROOT_FIND, id_obj)?;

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
            DataElement::new(tags::SERIES_DATE, VR::DA, ""),
            DataElement::new(tags::SERIES_TIME, VR::TM, ""),
            DataElement::new(tags::NUMBER_OF_SERIES_RELATED_INSTANCES, VR::IS, ""),
        ]);

        self.do_cfind_stream(STUDY_ROOT_FIND, id_obj, &mut |ds| {
            on_series(Series {
                series_instance_uid: get_str(&ds, tags::SERIES_INSTANCE_UID),
                series_number: get_str(&ds, tags::SERIES_NUMBER),
                modality: get_str(&ds, tags::MODALITY),
                series_description: get_str(&ds, tags::SERIES_DESCRIPTION),
                series_date: get_str(&ds, tags::SERIES_DATE),
                series_time: get_str(&ds, tags::SERIES_TIME),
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
                DataElement::new(tags::CONTENT_DATE, VR::DA, ""),
                DataElement::new(tags::CONTENT_TIME, VR::TM, ""),
                DataElement::new(Tag(0x3004, 0x0004), VR::CS, ""), // DoseType
                DataElement::new(Tag(0x3004, 0x0006), VR::LO, ""), // DoseComment
                DataElement::new(Tag(0x3004, 0x000A), VR::CS, ""), // DoseSummationType
            ]);
        }
        if is_image_modality(modality) {
            elems.extend([
                DataElement::new(tags::IMAGE_POSITION_PATIENT, VR::DS, ""),
                DataElement::new(tags::ROWS,    VR::US, PrimitiveValue::Empty),
                DataElement::new(tags::COLUMNS, VR::US, PrimitiveValue::Empty),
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

    fn as_cmove_push_capable(&self) -> Option<&dyn crate::backend::CMovePushCapable> {
        Some(self)
    }
}
