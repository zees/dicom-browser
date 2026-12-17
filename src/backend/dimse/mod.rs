//! DIMSE backend — Study Root Query/Retrieve (C-FIND + C-GET + C-MOVE) over dicom-ul.

mod assoc;
mod attr;
mod cfind;
mod cget;
mod cmove;
mod cstore;
mod echo;
mod pdu;

use dicom_core::value::PrimitiveValue;
use dicom_core::{DataElement, Tag, VR};
use dicom_dictionary_std::tags;
use dicom_object::{DefaultDicomObject, InMemDicomObject};
use log::{debug, error, info, warn};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU16};
use std::sync::{Arc, Condvar, Mutex};

use super::{
    BackendError, DicomAttribute, DicomBackend, FindEvent, Instance, InstanceRef, InstanceTransfer,
    LoadState, OnBatchResult, Patient, QueryCancel, RawFindRequest, RetrieveOutcome, Series, Study,
    StudyQuery, StudyQueryObserver, TransferMeter, is_image_modality, is_rtdose, is_rtplan,
    is_rtstruct, run_batch_with, write_scratch_file,
};
use crate::config::{DimseConfig, RetrieveMethod, RetrieveMode, RtMetadataQuery};
use crate::dicomhelper::qr_keys::{self, InfoModel, QrLevel, TemplateKind};
use crate::dicomhelper::raw_bytes::{RawInstance, Transport};
use assoc::aet_implied_port;
use attr::{collect_attributes, get_str};
use cmove::{ScpTls, SharedCmoveScp, run_shared_cmove_scp};
use pdu::STUDY_ROOT_FIND;

pub use echo::echo;

/// The browser's own Study Root C-FIND identifier at `level`: the plan-83
/// "App default" template, so what the query editor offers as the app's
/// query is what goes out, by construction, with `values` filled in (an empty
/// value stays universal matching).
///
/// SpecificCharacterSet (0008,0005) is set per the user-configured default,
/// and left out when the user selected the legacy "do not send" option.
/// dicom-rs' encoder switches its text codec right after writing (0008,0005),
/// and identifiers are always serialised in ascending tag order, so declaring
/// the set here makes every following PN/LO matching key encode accordingly
/// (and returned text keys decode correctly).
fn app_identifier(level: QrLevel, values: &[(Tag, &str)]) -> InMemDicomObject {
    let charset = crate::config::AppSettings::load_or_default().cfind_charset;
    let mut obj = qr_keys::template(
        InfoModel::StudyRoot,
        level,
        TemplateKind::AppDefault,
        charset.dicom_code(),
    )
    .expect("Study Root has an App default template at STUDY, SERIES and IMAGE");
    for &(tag, value) in values {
        if value.is_empty() {
            continue;
        }
        let vr = obj.get(tag).map_or(VR::UN, |e| e.vr());
        obj.put(DataElement::new(tag, vr, value));
    }
    obj
}

/// STUDY-level identifiers (raw query results, plan-83 phase 6) as the
/// patients and studies a browser tab shows, mapped as the browser's own
/// query maps them. A row without a Study Instance UID cannot be a tree node:
/// it is skipped and counted. A study answered twice is kept once.
pub fn patients_from_study_rows(rows: &[InMemDicomObject]) -> (Vec<Patient>, usize) {
    let mut patients: Vec<Patient> = Vec::new();
    let mut by_id: HashMap<String, usize> = HashMap::new();
    let mut seen = std::collections::HashSet::new();
    let mut skipped = 0;
    for ds in rows {
        let patient = patient_with_study(ds);
        let uid = &patient.studies[0].study_instance_uid;
        if uid.is_empty() {
            skipped += 1;
            continue;
        }
        if !seen.insert(uid.clone()) {
            continue;
        }
        match by_id.get(&patient.patient_id) {
            Some(&i) => patients[i].studies.extend(patient.studies),
            None => {
                by_id.insert(patient.patient_id.clone(), patients.len());
                patients.push(patient);
            }
        }
    }
    (patients, skipped)
}

/// One STUDY-level C-FIND response as a patient holding that one study.
fn patient_with_study(ds: &InMemDicomObject) -> Patient {
    let patient_name = get_str(ds, tags::PATIENT_NAME);
    let patient_id = get_str(ds, tags::PATIENT_ID);
    let birth_date = get_str(ds, tags::PATIENT_BIRTH_DATE);
    let sex = get_str(ds, tags::PATIENT_SEX);
    let study = Study {
        study_instance_uid: get_str(ds, tags::STUDY_INSTANCE_UID),
        study_date: get_str(ds, tags::STUDY_DATE),
        study_description: get_str(ds, tags::STUDY_DESCRIPTION),
        accession_number: get_str(ds, tags::ACCESSION_NUMBER),
        series: Vec::new(),
        attributes: collect_attributes(ds),
        load_state: LoadState::NotLoaded,
    };
    Patient {
        attributes: vec![
            DicomAttribute::new("(0010,0010)", "Patient Name", &patient_name),
            DicomAttribute::new("(0010,0020)", "Patient ID", &patient_id),
            DicomAttribute::new("(0010,0030)", "Patient Birth Date", &birth_date),
            DicomAttribute::new("(0010,0040)", "Patient Sex", &sex),
        ],
        patient_id,
        patient_name,
        birth_date,
        sex,
        studies: vec![study],
    }
}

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
    /// Set once an IMAGE-level C-MOVE delivered nothing but the SERIES-level
    /// retry did: the archive does not serve IMAGE level, so stop asking.
    image_level_move_unsupported: AtomicBool,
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
        let move_port = config
            .move_port
            .unwrap_or_else(|| aet_implied_port(&move_aet).unwrap_or(11112));

        let (cmove_scp, cmove_stop_tx) = if matches!(config.retrieve_method, RetrieveMethod::CMove)
        {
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
                    // A TLS connection's listener also takes TLS associations
                    // (plan-70 step 5), presenting the connection's certificate.
                    let tls = ScpTls::for_connection(&config).transpose().map(|t| {
                        if let Err(e) = &t {
                            warn!("[C-MOVE SCP] port {move_port} cannot offer TLS: {e}");
                        }
                        Arc::new(t)
                    });
                    std::thread::spawn(move || {
                        run_shared_cmove_scp(listener, aet, max_pdu, scp_thread, tls, stop_rx);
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
            image_level_move_unsupported: AtomicBool::new(false),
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
        AssocPermit {
            sem: Arc::clone(&self.assoc_sem),
        }
    }

    /// NumberOfSeriesRelatedInstances (0020,1209) for one series, via a
    /// SERIES-level C-FIND. Used to seed a determinate progress bar before a
    /// series-level C-GET starts streaming (plan-32 §3.6). Returns `None` when
    /// the archive does not supply the attribute — the caller then keeps the
    /// indeterminate spinner rather than guessing.
    fn series_instance_count(&self, study_uid: &str, series_uid: &str) -> Option<usize> {
        let id_obj = InMemDicomObject::from_element_iter([
            DataElement::new(tags::QUERY_RETRIEVE_LEVEL, VR::CS, "SERIES"),
            DataElement::new(tags::STUDY_INSTANCE_UID, VR::UI, study_uid),
            DataElement::new(tags::SERIES_INSTANCE_UID, VR::UI, series_uid),
            DataElement::new(tags::NUMBER_OF_SERIES_RELATED_INSTANCES, VR::IS, ""),
        ]);
        let datasets = self.do_cfind(STUDY_ROOT_FIND, id_obj).ok()?;
        datasets.iter().find_map(|ds| {
            get_str(ds, tags::NUMBER_OF_SERIES_RELATED_INSTANCES)
                .trim()
                .parse::<usize>()
                .ok()
                .filter(|n| *n > 0)
        })
    }

    /// Name of the configured retrieve operation, for log lines.
    fn retrieve_op(&self) -> &'static str {
        match self.config.retrieve_method {
            RetrieveMethod::CGet => "C-GET",
            RetrieveMethod::CMove => "C-MOVE",
        }
    }

    /// Retrieve one instance with the configured `retrieve_method`. C-GET
    /// reads up to `stop_tag` and feeds `transfer` (`do_cget`); C-MOVE takes
    /// neither and receives the instance whole.
    fn retrieve_one(
        &self,
        item: &InstanceRef,
        stop_tag: Option<dicom_core::Tag>,
        transfer: Option<&InstanceTransfer>,
    ) -> Result<DefaultDicomObject, BackendError> {
        match self.config.retrieve_method {
            RetrieveMethod::CGet => self.do_cget(
                &item.study_uid,
                &item.series_uid,
                &item.sop_uid,
                &item.sop_class_uid,
                stop_tag,
                transfer,
            ),
            RetrieveMethod::CMove => {
                self.do_cmove_instance(&item.study_uid, &item.series_uid, &item.sop_uid)
            }
        }
    }

    /// Retrieve an arbitrary set of instances over a bounded pool of parallel
    /// IMAGE-level retrievals (plan-32 §3.4), each one through
    /// [`retrieve_one`](Self::retrieve_one) — i.e. with the configured
    /// `retrieve_method`, up to `stop_tag`, fed to `meter`.
    ///
    /// The pool is sized by `retrieve_parallelism()` and workers drain a
    /// shared index queue, so a 500-instance batch spawns `parallelism`
    /// threads rather than 500. The association semaphore inside
    /// `do_cget`/`do_cmove` remains the single authority on concurrent
    /// associations; the pool never exceeds it.
    ///
    /// `label` only tags the log lines with the calling path.
    fn do_retrieve_batch(
        &self,
        items: &[InstanceRef],
        label: &str,
        stop_tag: Option<dicom_core::Tag>,
        meter: Option<&TransferMeter>,
        on_instance: &mut dyn FnMut(RetrieveOutcome),
    ) -> Result<(), BackendError> {
        if items.is_empty() {
            return Ok(());
        }
        let op = self.retrieve_op();
        let t_total = std::time::Instant::now();
        let total = items.len();
        let workers = self.retrieve_parallelism().clamp(1, total);
        debug!("{op} {label}: {total} instance(s), {workers} parallel association(s)");

        let mut received = 0usize;
        let mut failed = 0usize;
        let mut t_first: Option<std::time::Duration> = None;

        crate::backend::run_batch(
            items,
            workers,
            |item| {
                // Counts as finished when it drops, at the end of this call.
                let transfer = meter.map(TransferMeter::start);
                self.retrieve_one(item, stop_tag, transfer.as_ref())
            },
            &mut |out| {
                let elapsed = t_total.elapsed();
                t_first.get_or_insert(elapsed);
                match &out.object {
                    Ok(_) => received += 1,
                    Err(_) => failed += 1,
                }
                debug!(
                    "{op} {label}: {:>3}/{total} (idx {}) at {:.0}ms{}",
                    received + failed,
                    out.index,
                    elapsed.as_secs_f64() * 1000.0,
                    if out.object.is_err() { " FAILED" } else { "" },
                );
                on_instance(out);
            },
        );

        let total_ms = t_total.elapsed().as_secs_f64() * 1000.0;
        let first_ms = t_first
            .map(|d| d.as_secs_f64() * 1000.0)
            .unwrap_or(f64::NAN);
        info!(
            "{op} {label} DONE: {received}/{total} instances ({failed} failed), \
             {workers} parallel, first={first_ms:.0}ms, total={total_ms:.0}ms, avg={:.0}ms/instance",
            if received > 0 {
                total_ms / received as f64
            } else {
                f64::NAN
            },
        );
        Ok(())
    }

    /// Retrieve a whole series as parallel IMAGE-level retrievals (up to
    /// `retrieve_parallelism()` concurrent), with the configured method.
    /// `on_total` reports the instance count once the C-FIND has resolved it,
    /// before the first instance arrives.
    fn do_parallel_instance_series(
        &self,
        study_uid: &str,
        series_uid: &str,
        on_total: &mut dyn FnMut(usize),
        on_instance: &mut dyn FnMut(DefaultDicomObject),
    ) -> Result<(), BackendError> {
        let op = self.retrieve_op();
        let t_total = std::time::Instant::now();

        // C-FIND to discover all instance UIDs first.
        let instances = self.query_instances(study_uid, series_uid, "")?;
        debug!(
            "{op} parallel-instance C-FIND: {} instances in {:.0}ms",
            instances.len(),
            t_total.elapsed().as_secs_f64() * 1000.0,
        );
        if instances.is_empty() {
            return Ok(());
        }

        let items: Vec<InstanceRef> = instances
            .into_iter()
            .map(|inst| {
                InstanceRef::new(
                    study_uid,
                    series_uid,
                    inst.sop_instance_uid,
                    inst.sop_class_uid,
                )
            })
            .collect();
        on_total(items.len());

        self.do_retrieve_batch(
            &items,
            "parallel-instance",
            None,
            None,
            &mut |out| match out.object {
                Ok(obj) => on_instance(obj),
                Err(e) => error!("{op} parallel-instance error: {e}"),
            },
        )?;

        debug!(
            "{op} parallel-instance: {} instances in {:.0}ms (incl. C-FIND)",
            items.len(),
            t_total.elapsed().as_secs_f64() * 1000.0,
        );
        Ok(())
    }

    /// Shared Study-Root C-FIND body for both the plain and cancellable
    /// `query_studies` entry points.
    fn query_studies_impl(
        &self,
        query: &StudyQuery,
        cancel: &QueryCancel,
        observer: &mut dyn StudyQueryObserver,
    ) -> Result<Vec<Patient>, BackendError> {
        let date_range = query.date_range();
        let opt = |v: &Option<String>| v.as_deref().unwrap_or("").to_owned();
        let id_obj = app_identifier(
            QrLevel::Study,
            &[
                (tags::STUDY_DATE, date_range.as_deref().unwrap_or("")),
                (tags::STUDY_DESCRIPTION, &opt(&query.study_description)),
                (tags::ACCESSION_NUMBER, &opt(&query.accession_number)),
                (tags::PATIENT_NAME, &opt(&query.patient_name)),
                (tags::PATIENT_ID, &opt(&query.patient_id)),
                (tags::MODALITIES_IN_STUDY, &opt(&query.modality)),
            ],
        );

        // Every Pending response is a complete study, so each one goes to the
        // observer as it arrives (plan-45 §3.6); the UI batches them. The
        // grouped `patients` below stay the authoritative result.
        let mut patients: Vec<Patient> = Vec::new();
        let mut by_id: HashMap<String, usize> = HashMap::new();
        self.do_cfind_stream_cancellable(STUDY_ROOT_FIND, id_obj, cancel, &mut |ds| {
            let patient = patient_with_study(&ds);
            observer.partial(vec![patient.clone()]);
            match by_id.get(&patient.patient_id) {
                Some(&i) => patients[i].studies.extend(patient.studies),
                None => {
                    by_id.insert(patient.patient_id.clone(), patients.len());
                    patients.push(patient);
                }
            }
        })?;
        Ok(patients)
    }
}

/// The IMAGE-level C-FIND identifier `query_instances` sends: the usual return
/// keys plus the modality's optional ones.
fn instance_identifier(
    study_instance_uid: &str,
    series_instance_uid: &str,
    modality: &str,
) -> InMemDicomObject {
    let mut obj = app_identifier(
        QrLevel::Image,
        &[
            (tags::STUDY_INSTANCE_UID, study_instance_uid),
            (tags::SERIES_INSTANCE_UID, series_instance_uid),
        ],
    );
    let mut elems: Vec<DataElement<InMemDicomObject>> = Vec::new();
    if is_rtstruct(modality) {
        elems.extend([
            DataElement::new(tags::STRUCTURE_SET_LABEL, VR::LO, ""), // StructureSetLabel
            DataElement::new(tags::STRUCTURE_SET_NAME, VR::LO, ""),  // StructureSetName
            DataElement::new(tags::STRUCTURE_SET_DATE, VR::DA, ""),  // StructureSetDate
            DataElement::new(tags::STRUCTURE_SET_TIME, VR::TM, ""),  // StructureSetTime
        ]);
    }
    if is_rtplan(modality) {
        elems.extend([
            DataElement::new(tags::RT_PLAN_LABEL, VR::SH, ""), // RTPlanLabel
            DataElement::new(tags::RT_PLAN_NAME, VR::LO, ""),  // RTPlanName
            DataElement::new(tags::RT_PLAN_DESCRIPTION, VR::ST, ""), // RTPlanDescription
            DataElement::new(tags::RT_PLAN_DATE, VR::DA, ""),  // RTPlanDate
            DataElement::new(tags::RT_PLAN_TIME, VR::TM, ""),  // RTPlanTime
            DataElement::new(tags::PLAN_INTENT, VR::CS, ""),   // PlanIntent
            DataElement::new(tags::TREATMENT_SITE, VR::LO, ""), // TreatmentSite
        ]);
    }
    if is_rtdose(modality) {
        elems.extend([
            DataElement::new(tags::CONTENT_DATE, VR::DA, ""),
            DataElement::new(tags::CONTENT_TIME, VR::TM, ""),
            DataElement::new(tags::DOSE_TYPE, VR::CS, ""), // DoseType
            DataElement::new(tags::DOSE_COMMENT, VR::LO, ""), // DoseComment
            DataElement::new(tags::DOSE_SUMMATION_TYPE, VR::CS, ""), // DoseSummationType
        ]);
    }
    if is_image_modality(modality) {
        elems.extend([
            DataElement::new(tags::IMAGE_POSITION_PATIENT, VR::DS, ""),
            DataElement::new(tags::ROWS, VR::US, PrimitiveValue::Empty),
            DataElement::new(tags::COLUMNS, VR::US, PrimitiveValue::Empty),
        ]);
    }
    for e in elems {
        obj.put(e);
    }
    obj
}

fn instance_from_identifier(ds: &InMemDicomObject) -> Instance {
    Instance {
        sop_instance_uid: get_str(ds, tags::SOP_INSTANCE_UID),
        sop_class_uid: get_str(ds, tags::SOP_CLASS_UID),
        instance_number: get_str(ds, tags::INSTANCE_NUMBER),
        attributes: collect_attributes(ds),
    }
}

// ── DicomBackend implementation ──────────────────────────────────────────────

impl DicomBackend for DimseBackend {
    fn name(&self) -> &str {
        &self.config.address
    }

    fn query_studies(&self, query: &StudyQuery) -> Result<Vec<Patient>, BackendError> {
        self.query_studies_impl(query, &QueryCancel::none(), &mut ())
    }

    fn query_studies_cancellable(
        &self,
        query: &StudyQuery,
        cancel: &QueryCancel,
        observer: &mut dyn StudyQueryObserver,
    ) -> Result<Vec<Patient>, BackendError> {
        self.query_studies_impl(query, cancel, observer)
    }

    fn raw_find(
        &self,
        req: &RawFindRequest,
        cancel: &QueryCancel,
        on_event: &mut dyn FnMut(FindEvent),
    ) -> Result<(), BackendError> {
        self.raw_find_with_grace(req, cancel, cfind::CANCEL_GRACE, on_event)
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
        let id_obj = app_identifier(
            QrLevel::Series,
            &[(tags::STUDY_INSTANCE_UID, study_instance_uid)],
        );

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
                number_of_series_related_instances: get_str(
                    &ds,
                    tags::NUMBER_OF_SERIES_RELATED_INSTANCES,
                )
                .trim()
                .parse::<usize>()
                .ok(),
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
        let id_obj = instance_identifier(study_instance_uid, series_instance_uid, modality);
        let datasets = self.do_cfind(STUDY_ROOT_FIND, id_obj)?;
        Ok(datasets.iter().map(instance_from_identifier).collect())
    }

    fn query_instances_with_keys(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        modality: &str,
        keys: &InMemDicomObject,
    ) -> Result<Option<Vec<(Instance, InMemDicomObject)>>, BackendError> {
        if self.config.rt_metadata_query == RtMetadataQuery::Off {
            return Ok(None);
        }
        // The template is already a C-FIND identifier fragment: merged as is,
        // a sequence key with its item of nested keys included.
        let mut id_obj = instance_identifier(study_instance_uid, series_instance_uid, modality);
        for elem in keys.iter() {
            id_obj.put(elem.clone());
        }
        let datasets = self.do_cfind(STUDY_ROOT_FIND, id_obj)?;
        Ok(Some(
            datasets
                .into_iter()
                .map(|ds| (instance_from_identifier(&ds), ds))
                .collect(),
        ))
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
                None,
                None,
            ),
            RetrieveMethod::CMove => {
                self.do_cmove_instance(study_instance_uid, series_instance_uid, sop_instance_uid)
            }
        }
    }

    /// The data set as received, behind a locally built file meta group
    /// (DIMSE carries none).
    fn get_instance_object_raw(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
        sop_class_uid: &str,
    ) -> Result<(DefaultDicomObject, Option<RawInstance>), BackendError> {
        let (obj, bytes, via) = match self.config.retrieve_method {
            RetrieveMethod::CGet => {
                let (obj, bytes) = self.do_cget_with(
                    study_instance_uid,
                    series_instance_uid,
                    sop_instance_uid,
                    sop_class_uid,
                    None,
                    None,
                    true,
                )?;
                (obj, bytes, Transport::DimseCGet)
            }
            RetrieveMethod::CMove => {
                let (obj, bytes) = self.do_cmove_instance_with(
                    study_instance_uid,
                    series_instance_uid,
                    sop_instance_uid,
                    true,
                )?;
                (obj, bytes, Transport::DimseCMove)
            }
        };
        let raw = bytes.map(|b| RawInstance::received(b, via, obj.meta().transfer_syntax()));
        Ok((obj, raw))
    }

    /// C-GET parses the object off the wire up to `stop_tag` (and skips an
    /// RT Dose grid outright, see `do_cget`); C-MOVE receives it whole.
    fn get_instance_object_until(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
        sop_class_uid: &str,
        stop_tag: dicom_core::Tag,
    ) -> Result<DefaultDicomObject, BackendError> {
        self.retrieve_one(
            &InstanceRef::new(
                study_instance_uid,
                series_instance_uid,
                sop_instance_uid,
                sop_class_uid,
            ),
            Some(stop_tag),
            None,
        )
    }

    fn get_series_objects_with_total(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        on_total: &mut dyn FnMut(usize),
        on_instance: &mut dyn FnMut(DefaultDicomObject),
    ) -> Result<(), BackendError> {
        match (&self.config.retrieve_method, &self.config.retrieve_mode) {
            (RetrieveMethod::CGet, RetrieveMode::SeriesGet) => {
                // A series-level C-GET streams without knowing the count up
                // front. NumberOfSeriesRelatedInstances is the only count
                // available before the first instance arrives; when the
                // archive omits it, report nothing and the UI keeps its
                // indeterminate spinner (plan-32 §3.6).
                if let Some(n) = self.series_instance_count(study_instance_uid, series_instance_uid)
                {
                    on_total(n);
                }
                self.do_cget_series(study_instance_uid, series_instance_uid, on_instance)
            }
            (RetrieveMethod::CGet, RetrieveMode::ParallelInstanceGet) => self
                .do_parallel_instance_series(
                    study_instance_uid,
                    series_instance_uid,
                    on_total,
                    on_instance,
                ),
            // Instance by instance only while the archive serves IMAGE level;
            // otherwise that would be one SERIES-level move per instance.
            (RetrieveMethod::CMove, RetrieveMode::ParallelInstanceGet)
                if !self.skips_image_level_move() =>
            {
                self.do_parallel_instance_series(
                    study_instance_uid,
                    series_instance_uid,
                    on_total,
                    on_instance,
                )
            }
            // The count comes from the archive's Pending C-MOVE-RSPs.
            (RetrieveMethod::CMove, _) => self.do_cmove_series(
                study_instance_uid,
                series_instance_uid,
                on_total,
                on_instance,
            ),
        }
    }

    fn get_instance_objects(
        &self,
        items: &[InstanceRef],
        // C-MOVE receives the whole instance; C-GET honours it (`do_cget`).
        stop_tag: Option<dicom_core::Tag>,
        on_instance: &mut dyn FnMut(RetrieveOutcome),
    ) -> Result<(), BackendError> {
        match self.config.retrieve_method {
            RetrieveMethod::CGet => {
                self.do_retrieve_batch(items, "batch", stop_tag, None, on_instance)
            }
            RetrieveMethod::CMove => self.do_cmove_batch(items, on_instance),
        }
    }

    fn get_instance_objects_metered(
        &self,
        items: &[InstanceRef],
        stop_tag: Option<dicom_core::Tag>,
        meter: &TransferMeter,
        on_instance: &mut dyn FnMut(RetrieveOutcome),
    ) -> Result<(), BackendError> {
        match self.config.retrieve_method {
            RetrieveMethod::CGet => {
                self.do_retrieve_batch(items, "batch", stop_tag, Some(meter), on_instance)
            }
            RetrieveMethod::CMove => self.do_cmove_batch(items, on_instance),
        }
    }

    /// Only C-GET reads its own sub-operation and can stop it (`do_cget`); a
    /// C-MOVE arrives on the archive's association to our SCP, in full.
    fn stop_tag_bounds_transfer(&self) -> bool {
        matches!(self.config.retrieve_method, RetrieveMethod::CGet)
    }

    /// C-MOVE goes through the planned batch, so a series the batch covers
    /// completely is one SERIES-level move; each object is then written to a
    /// scratch file. C-GET keeps the trait's per-instance pool.
    fn get_instance_files(
        &self,
        items: &[InstanceRef],
        on_file: &mut OnBatchResult<'_, std::path::PathBuf>,
    ) {
        match self.config.retrieve_method {
            RetrieveMethod::CGet => run_batch_with(
                items,
                self.retrieve_parallelism(),
                |item| {
                    self.get_instance(
                        &item.study_uid,
                        &item.series_uid,
                        &item.sop_uid,
                        &item.sop_class_uid,
                    )
                },
                on_file,
            ),
            RetrieveMethod::CMove => {
                let batch = self.do_cmove_batch(items, &mut |out| {
                    let path = out.object.and_then(|obj| write_scratch_file(&obj));
                    on_file(out.index, out.item, path);
                });
                if let Err(e) = batch {
                    error!("C-MOVE file batch: {e}");
                }
            }
        }
    }

    fn prefers_series_batches(&self) -> bool {
        matches!(self.config.retrieve_method, RetrieveMethod::CMove)
            && (matches!(self.config.retrieve_mode, RetrieveMode::SeriesGet)
                || self.skips_image_level_move())
    }

    /// The association budget is the single limit shared by the retrieval pool
    /// and the association semaphore (plan-32 §3.3). Under C-GET, `SeriesGet`
    /// is the user asking for single-association behaviour, so batches honour
    /// that too. Under C-MOVE, `retrieve_mode` picks the retrieval *level*,
    /// not the width: series moves and instance moves alike run up to
    /// `max_associations` at once.
    fn retrieve_parallelism(&self) -> usize {
        match (&self.config.retrieve_method, &self.config.retrieve_mode) {
            (RetrieveMethod::CGet, RetrieveMode::SeriesGet) => 1,
            (RetrieveMethod::CGet, RetrieveMode::ParallelInstanceGet)
            | (RetrieveMethod::CMove, _) => self.config.max_associations.max(1),
        }
    }

    fn store_instance(&self, file_path: &std::path::Path) -> Result<(), BackendError> {
        self.do_cstore(file_path)
    }

    fn store_instance_object(&self, obj: &DefaultDicomObject) -> Result<(), BackendError> {
        self.do_cstore_object(obj)
    }

    fn store_shard(
        &self,
        sop_class_uid: &str,
        proposed_ts: &[String],
        items: &mut dyn Iterator<Item = crate::backend::StoreItem>,
        on_result: &mut dyn FnMut(crate::backend::StoreOutcome),
    ) -> Result<(), crate::backend::StoreShardError> {
        self.do_cstore_shard(sop_class_uid, proposed_ts, items, on_result)
    }

    fn store_parallelism(&self) -> usize {
        // One shard = one association, so the pool and the association
        // semaphore share `max_associations` as the single limit.
        self.config.max_associations.max(1)
    }

    fn store_chunk_size(&self) -> usize {
        self.config.cstore_chunk_size.max(1)
    }

    fn as_cmove_push_capable(&self) -> Option<&dyn crate::backend::CMovePushCapable> {
        Some(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CFindCharacterSet;
    use dicom_encoding::TransferSyntaxIndex;
    use dicom_transfer_syntax_registry::TransferSyntaxRegistry;

    /// The per-modality keys the browser adds on top of the App default
    /// IMAGE template are still a clean query (plan-83 §3).
    #[test]
    fn instance_identifiers_lint_clean_for_every_modality() {
        let ctx = qr_keys::LintContext::new(InfoModel::StudyRoot, None);
        for modality in ["CT", "MR", "RTSTRUCT", "RTPLAN", "RTDOSE", "SR", ""] {
            let id = instance_identifier("1.2.3", "1.2.3.4", modality);
            let lints = qr_keys::lint(&ctx, &id);
            assert!(lints.is_empty(), "{modality}: {lints:#?}");
        }
    }

    /// The whole feature rests on dicom-rs switching its text codec after it
    /// writes SpecificCharacterSet, so a following PN matching key must encode
    /// in the declared set. Guard that contract.
    #[test]
    fn charset_element_makes_pn_encode_as_utf8() {
        let ts = TransferSyntaxRegistry
            .get("1.2.840.10008.1.2.1") // Explicit VR Little Endian
            .unwrap();
        let obj = InMemDicomObject::from_element_iter([
            DataElement::new(
                tags::SPECIFIC_CHARACTER_SET,
                VR::CS,
                CFindCharacterSet::IsoIr192.dicom_code().unwrap(),
            ),
            DataElement::new(tags::PATIENT_NAME, VR::PN, "Müller"),
        ]);
        let mut buf = Vec::new();
        obj.write_dataset_with_ts(&mut buf, ts).unwrap();
        // "ü" as UTF-8 is 0xC3 0xBC; Latin-1 would be the single byte 0xFC.
        assert!(
            buf.windows(2).any(|w| w == [0xC3, 0xBC]),
            "PatientName was not UTF-8 encoded after ISO_IR 192 was declared"
        );
    }

    #[test]
    fn none_variant_omits_charset() {
        assert_eq!(CFindCharacterSet::None.dicom_code(), None);
        assert_eq!(CFindCharacterSet::IsoIr192.dicom_code(), Some("ISO_IR 192"));
    }

    #[test]
    fn study_rows_group_by_patient_and_skip_rows_without_a_study() {
        let row = |pid: &str, uid: &str| {
            InMemDicomObject::from_element_iter([
                DataElement::new(tags::PATIENT_ID, VR::LO, pid),
                DataElement::new(tags::STUDY_INSTANCE_UID, VR::UI, uid),
            ])
        };
        let (patients, skipped) = patients_from_study_rows(&[
            row("P1", "1.1"),
            row("P2", "2.1"),
            row("P1", "1.2"),
            row("P1", "1.1"),
            row("P3", ""),
        ]);
        assert_eq!(skipped, 1);
        assert_eq!(patients.len(), 2);
        let uids: Vec<&str> = patients[0]
            .studies
            .iter()
            .map(|s| s.study_instance_uid.as_str())
            .collect();
        assert_eq!(uids, ["1.1", "1.2"]);
    }

    /// Each C-FIND response is streamed to the tree on its own (plan-45), so
    /// it must already be a complete patient-with-study node.
    #[test]
    fn a_study_response_is_a_patient_with_one_unloaded_study() {
        let ds = InMemDicomObject::from_element_iter([
            DataElement::new(tags::PATIENT_ID, VR::LO, "PAT1"),
            DataElement::new(tags::PATIENT_NAME, VR::PN, "Doe^Jane"),
            DataElement::new(tags::STUDY_INSTANCE_UID, VR::UI, "1.2.3"),
            DataElement::new(tags::STUDY_DESCRIPTION, VR::LO, "CT Head"),
        ]);

        let patient = patient_with_study(&ds);

        assert_eq!(patient.patient_id, "PAT1");
        assert_eq!(patient.patient_name, "Doe^Jane");
        assert_eq!(patient.studies.len(), 1);
        let study = &patient.studies[0];
        assert_eq!(study.study_instance_uid, "1.2.3");
        assert_eq!(study.study_description, "CT Head");
        assert!(study.series.is_empty());
        assert_eq!(study.load_state, LoadState::NotLoaded);
    }
}
