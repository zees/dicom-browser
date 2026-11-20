use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};

use rusqlite::params;
use uuid::Uuid;

use crate::dicomhelper::raw_bytes::{RawInstance, RawOrigin};
use dicom_core::Tag;
use dicom_core::value::Value as DicomValue;
use dicom_object::DefaultDicomObject;

use log::{debug, error, info, warn};

use super::db::{
    NEWEST_COPY_FIRST, file_path_for_sop_in_root, finalize_db_connection, open_db,
    paths_for_series_in_root, root_scope_params, series_for_study_in_root,
};
use super::parser::{
    InstanceRecord, group_into_patients, instance_attributes_from_record, record_matches_query,
};
use super::scan::{
    FilesystemBackend, FsScanProgress, ScanSink, fs_series_read_workers, normalize_path_sep,
    open_series_object,
};
use crate::backend::{
    BackendError, DicomAttribute, DicomBackend, Instance, InstanceRef, LoadState, Patient,
    ProgressObserver, QueryCancel, RetrieveOutcome, Series, StudyQuery, StudyQueryObserver,
};
use crate::dicomhelper::store_layout::{MAX_STORE_PATH_LEN, PathParts, relative_dirs};

/// The records matching `query`, grouped into patients carrying study-level
/// data only — what `query_studies` returns, and what each partial carries.
fn studies_from_records(records: Vec<InstanceRecord>, query: &StudyQuery) -> Vec<Patient> {
    let filtered: Vec<InstanceRecord> = records
        .into_iter()
        .filter(|r| record_matches_query(r, query))
        .collect();
    let mut patients = group_into_patients(filtered);
    // Strip instances — only study-level data is requested here.
    for patient in &mut patients {
        for study in &mut patient.studies {
            study.series.clear();
            study.load_state = LoadState::NotLoaded;
        }
    }
    patients
}

/// Forwards a scan's progress and index rows to a top-level query observer.
struct ObserverSink<'a> {
    observer: &'a mut dyn StudyQueryObserver,
    query: &'a StudyQuery,
}

impl ScanSink for ObserverSink<'_> {
    fn progress(&mut self, p: FsScanProgress) {
        self.observer.progress(p.processed, p.total, p.parsed);
    }

    fn wants_records(&self) -> bool {
        self.observer.wants_partials()
    }

    fn records(&mut self, records: Vec<InstanceRecord>) {
        let patients = studies_from_records(records, self.query);
        if !patients.is_empty() {
            self.observer.partial(patients);
        }
    }
}

// ---------------------------------------------------------------------------
// DicomBackend implementation
// ---------------------------------------------------------------------------

impl DicomBackend for FilesystemBackend {
    fn name(&self) -> &str {
        "Filesystem"
    }

    fn shutdown(&self) -> Result<(), BackendError> {
        // Open/close once so SQLite can checkpoint and remove sidecar files.
        // This is the only place the WAL is checkpointed — per-call closes
        // deliberately skip it (see `close_db_connection`).
        let conn = open_db(&self.db_path)?;
        finalize_db_connection(conn)
    }

    fn query_studies(&self, query: &StudyQuery) -> Result<Vec<Patient>, BackendError> {
        self.query_studies_cancellable(query, &QueryCancel::none(), &mut ())
    }

    fn query_studies_with_progress(
        &self,
        query: &StudyQuery,
        on_progress: &mut dyn FnMut(usize, usize, usize),
    ) -> Result<Vec<Patient>, BackendError> {
        self.query_studies_cancellable(
            query,
            &QueryCancel::none(),
            &mut ProgressObserver(on_progress),
        )
    }

    fn query_studies_cancellable(
        &self,
        query: &StudyQuery,
        cancel: &QueryCancel,
        observer: &mut dyn StudyQueryObserver,
    ) -> Result<Vec<Patient>, BackendError> {
        debug!("FS query_studies: root={:?}", self.root_path);
        self.with_db_connection(|conn| {
            let mut sink = ObserverSink {
                observer: &mut *observer,
                query,
            };
            let records = self.scan_and_sync(conn, cancel, &mut sink)?;
            debug!("FS query_studies: {} records after scan", records.len());
            let patients = studies_from_records(records, query);
            info!("FS query_studies: {} patient(s) found", patients.len());
            Ok(patients)
        })
    }

    fn query_series(&self, study_instance_uid: &str) -> Result<Vec<Series>, BackendError> {
        // Scope to the active root so that Series indexed under a previously
        // opened location (shared cache DB, same study UID) don't leak into the
        // tree as phantom nodes that can't be expanded.
        let root = self.root_path_str();
        self.with_db_connection(|conn| {
            let series: Vec<Series> = series_for_study_in_root(conn, study_instance_uid, &root)?
                .into_iter()
                .map(|(uid, num, modality, desc, s_date, s_time)| Series {
                    series_instance_uid: uid.clone(),
                    series_number: num.clone(),
                    modality: modality.clone(),
                    series_description: desc.clone(),
                    series_date: s_date,
                    series_time: s_time,
                    instances: Vec::new(),
                    attributes: vec![
                        DicomAttribute::new("(0020,000E)", "SeriesInstanceUID", &uid),
                        DicomAttribute::new("(0020,0011)", "SeriesNumber", &num),
                        DicomAttribute::new("(0008,0060)", "Modality", &modality),
                        DicomAttribute::new("(0008,103E)", "SeriesDescription", &desc),
                    ],
                    number_of_series_related_instances: None,
                    load_state: LoadState::NotLoaded,
                })
                .collect();

            Ok(series)
        })
    }

    fn query_instances(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        modality: &str,
    ) -> Result<Vec<Instance>, BackendError> {
        // Scope to the active root so stale rows for the same study/series under
        // a previous location (shared cache DB) don't produce duplicate instances.
        //
        // Root scoping alone isn't enough: the table is keyed by `file_path`, so
        // a dataset holding two copies of the same SOP instance *under one root*
        // still yields two rows. They collapse to the one instance they
        // represent, drawn from the copy `NEWEST_COPY_FIRST` picks — the same
        // copy `paths_for_series_in_root` loads and `get_instance` opens
        // (plan-55 G4).
        let root_path_str = normalize_path_sep(self.root_path.to_string_lossy().into_owned());
        let (root_exact, root_prefix) = root_scope_params(&root_path_str);
        self.with_db_connection(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT sop_instance_uid, sop_class_uid, instance_number,
                        structure_set_label, structure_set_name, structure_set_date, structure_set_time,
                        rt_plan_label, rt_plan_name, rt_plan_description, rt_plan_date, rt_plan_time,
                        plan_intent, treatment_site,
                        content_date, content_time, dose_type, dose_comment, dose_summation_type,
                        image_position_patient, rows, columns
                 FROM (
                    SELECT *, ROW_NUMBER() OVER (
                        PARTITION BY sop_instance_uid ORDER BY {NEWEST_COPY_FIRST}) AS copy_rank
                    FROM instances
                    WHERE study_instance_uid = ?1 AND series_instance_uid = ?2
                      AND (file_path = ?3 OR file_path LIKE ?4)
                 )
                 WHERE copy_rank = 1",
            )).map_err(|e| BackendError(e.to_string()))?;

            let instances: Vec<Instance> = stmt
                .query_map(params![study_instance_uid, series_instance_uid, root_exact, root_prefix], |row| {
                    Ok(InstanceRecord {
                        file_path: String::new(),
                        patient_id: String::new(),
                        patient_name: String::new(),
                        patient_birth_date: String::new(),
                        patient_sex: String::new(),
                        study_instance_uid: String::new(),
                        study_date: String::new(),
                        study_description: String::new(),
                        accession_number: String::new(),
                        series_instance_uid: String::new(),
                        series_number: String::new(),
                        modality: String::new(),
                        series_description: String::new(),
                        sop_instance_uid: row.get(0)?,
                        sop_class_uid: row.get(1)?,
                        instance_number: row.get(2)?,
                        structure_set_label: row.get(3)?,
                        structure_set_name: row.get(4)?,
                        structure_set_date: row.get(5)?,
                        structure_set_time: row.get(6)?,
                        rt_plan_label: row.get(7)?,
                        rt_plan_name: row.get(8)?,
                        rt_plan_description: row.get(9)?,
                        rt_plan_date: row.get(10)?,
                        rt_plan_time: row.get(11)?,
                        plan_intent: row.get(12)?,
                        treatment_site: row.get(13)?,
                        content_date: row.get(14)?,
                        content_time: row.get(15)?,
                        dose_type: row.get(16)?,
                        dose_comment: row.get(17)?,
                        dose_summation_type: row.get(18)?,
                        image_position_patient: row.get(19)?,
                        rows: row.get(20)?,
                        columns: row.get(21)?,
                    })
                })
                .map_err(|e| BackendError(e.to_string()))?
                .filter_map(|r| r.ok())
                .map(|rec| Instance {
                    sop_instance_uid: rec.sop_instance_uid.clone(),
                    sop_class_uid: rec.sop_class_uid.clone(),
                    instance_number: rec.instance_number.clone(),
                    attributes: instance_attributes_from_record(&rec, modality),
                })
                .collect();

            Ok(instances)
        })
    }

    fn get_instance(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
        _sop_class_uid: &str,
    ) -> Result<PathBuf, BackendError> {
        debug!("FS get_instance: sop={sop_instance_uid}");
        // Scope the lookup to the active root: the shared cache DB may hold a
        // stale row for this SOP under a previous location (e.g. after the
        // dataset was moved), and an unscoped query could return that dead path.
        // The study/series the caller came from picks between copies of one
        // SOP instance that sit in different series (plan-55 G4).
        let root_path_str = normalize_path_sep(self.root_path.to_string_lossy().into_owned());
        let prefer = Some((study_instance_uid, series_instance_uid));
        self.with_db_connection(|conn| {
            let path_str =
                file_path_for_sop_in_root(conn, sop_instance_uid, &root_path_str, prefer)?
                    .ok_or_else(|| {
                        BackendError(format!("Instance not found in cache: {sop_instance_uid}"))
                    })?;

            let path = PathBuf::from(&path_str);
            if !path.exists() {
                error!("FS get_instance: file no longer exists: {path_str}");
                return Err(BackendError(format!("File no longer exists: {path_str}")));
            }

            Ok(path)
        })
    }

    /// The file itself: mapped by the viewer once its hex pane needs it.
    fn get_instance_object_raw(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
        sop_class_uid: &str,
    ) -> Result<(DefaultDicomObject, Option<RawInstance>), BackendError> {
        let path = self.get_instance(
            study_instance_uid,
            series_instance_uid,
            sop_instance_uid,
            sop_class_uid,
        )?;
        let obj = crate::dicomhelper::open::open_lenient(&path).map_err(BackendError)?;
        let raw = RawInstance::file(path, RawOrigin::File, obj.meta().transfer_syntax());
        Ok((obj, Some(raw)))
    }

    fn get_instance_object_until(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
        sop_class_uid: &str,
        stop_tag: dicom_core::Tag,
    ) -> Result<DefaultDicomObject, BackendError> {
        // Resolve the on-disk path exactly as the full read does, then parse only up
        // to `stop_tag`. Reading from local disk we can genuinely stop early and never
        // touch the trailing payload (e.g. RT Dose pixel data), so this is where the
        // partial read pays off the most. The shared lenient opener tolerates
        // dumped-message encodings (preamble-less meta group, headerless data set),
        // matching the filesystem indexer's `open_until`.
        let path = self.get_instance(
            study_instance_uid,
            series_instance_uid,
            sop_instance_uid,
            sop_class_uid,
        )?;
        crate::dicomhelper::open::open_lenient_until(&path, stop_tag).map_err(BackendError)
    }

    /// A local file is read only up to the stop tag.
    fn stop_tag_bounds_transfer(&self) -> bool {
        true
    }

    /// The retrieval pool is the disk reader pool: `get_instance_objects` reads
    /// and parses files across the same worker count `get_series_objects` uses.
    fn retrieve_parallelism(&self) -> usize {
        fs_series_read_workers()
    }

    fn get_instance_objects(
        &self,
        items: &[InstanceRef],
        stop_tag: Option<dicom_core::Tag>,
        on_instance: &mut dyn FnMut(RetrieveOutcome),
    ) -> Result<(), BackendError> {
        crate::backend::run_batch(
            items,
            self.retrieve_parallelism(),
            |item| match stop_tag {
                Some(tag) => self.get_instance_object_until(
                    &item.study_uid,
                    &item.series_uid,
                    &item.sop_uid,
                    &item.sop_class_uid,
                    tag,
                ),
                None => self.get_instance_object(
                    &item.study_uid,
                    &item.series_uid,
                    &item.sop_uid,
                    &item.sop_class_uid,
                ),
            },
            on_instance,
        );
        Ok(())
    }

    fn get_series_objects_with_total(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        on_total: &mut dyn FnMut(usize),
        on_instance: &mut dyn FnMut(DefaultDicomObject),
    ) -> Result<(), BackendError> {
        // Resolve every instance's on-disk path in a single DB round-trip, then
        // read and parse the files across a small worker pool. The default trait
        // implementation retrieves one instance at a time — a fresh DB connection
        // plus a full sequential parse per file — which is the dominant cost when
        // loading a large image series from disk. Parsed objects stream back to
        // `on_instance` as soon as each file is ready, so the caller's decode
        // pipeline overlaps with the reads still in flight.
        let root = self.root_path_str();
        let entries = self.with_db_connection(|conn| {
            paths_for_series_in_root(conn, study_instance_uid, series_instance_uid, &root)
        })?;
        debug!(
            "FS get_series_objects: series={series_instance_uid}, {} instance(s)",
            entries.len()
        );
        on_total(entries.len());
        if entries.is_empty() {
            return Ok(());
        }

        // Work queue of file paths, drained by the reader threads.
        let (work_tx, work_rx) = mpsc::channel::<String>();
        for (_sop, path) in entries {
            let _ = work_tx.send(path);
        }
        drop(work_tx);
        let work_rx = Arc::new(Mutex::new(work_rx));

        // Parsed objects flow back here in completion order.
        let (obj_tx, obj_rx) = mpsc::channel::<DefaultDicomObject>();

        for _ in 0..fs_series_read_workers() {
            let work_rx = Arc::clone(&work_rx);
            let obj_tx = obj_tx.clone();
            std::thread::spawn(move || {
                loop {
                    let path = {
                        let guard = work_rx.lock().unwrap();
                        guard.recv()
                    };
                    let Ok(path) = path else { return };
                    if let Some(obj) = open_series_object(std::path::Path::new(&path)) {
                        // Consumer gone (caller stopped early) → stop working.
                        if obj_tx.send(obj).is_err() {
                            return;
                        }
                    }
                }
            });
        }
        drop(obj_tx);

        // Forward to the caller on this thread as objects arrive. The loop ends
        // once every worker has finished and dropped its sender.
        for obj in obj_rx {
            on_instance(obj);
        }
        Ok(())
    }

    fn local_series_paths(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
    ) -> Option<Vec<(String, PathBuf)>> {
        let root = self.root_path_str();
        match self.with_db_connection(|conn| {
            paths_for_series_in_root(conn, study_instance_uid, series_instance_uid, &root)
        }) {
            Ok(entries) => Some(
                entries
                    .into_iter()
                    .map(|(sop, path)| (sop, PathBuf::from(path)))
                    .collect(),
            ),
            Err(e) => {
                warn!(
                    "FS local_series_paths: {e}; falling back to per-instance retrieval \
                     for series {series_instance_uid}"
                );
                None
            }
        }
    }

    fn store_instance(&self, file_path: &std::path::Path) -> Result<(), BackendError> {
        info!("FS store_instance: {}", file_path.display());
        // Opened once for both the SOP UID and the folder names. A file we
        // cannot read still gets stored — under its own name, in the root.
        let obj = dicom_object::open_file(file_path).ok();
        let dest_name = obj
            .as_ref()
            .and_then(|obj| {
                let uid = obj
                    .meta()
                    .media_storage_sop_instance_uid()
                    .trim()
                    .to_owned();
                if uid.is_empty() {
                    None
                } else {
                    Some(format!("{uid}.dcm"))
                }
            })
            .or_else(|| {
                file_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| format!("{}.dcm", Uuid::new_v4()));

        let parts = obj.as_ref().map(LayoutParts::from_object);
        let dest = self.store_dir(parts.as_ref(), &dest_name).join(&dest_name);
        std::fs::copy(file_path, &dest).map_err(|e| {
            error!("FS store_instance: copy to {} failed: {e}", dest.display());
            BackendError(format!("FS store: copy to {}: {e}", dest.display()))
        })?;
        info!("FS store_instance: copied to {}", dest.display());
        Ok(())
    }

    fn store_instance_object(&self, obj: &DefaultDicomObject) -> Result<(), BackendError> {
        let uid = obj
            .meta()
            .media_storage_sop_instance_uid()
            .trim()
            .to_owned();
        let dest_name = if uid.is_empty() {
            format!("{}.dcm", Uuid::new_v4())
        } else {
            format!("{uid}.dcm")
        };
        let parts = LayoutParts::from_object(obj);
        let dest = self.store_dir(Some(&parts), &dest_name).join(&dest_name);
        info!("FS store_instance_object: sop={uid} → {}", dest.display());
        obj.write_to_file(&dest).map_err(|e| {
            error!(
                "FS store_instance_object: write to {} failed: {e}",
                dest.display()
            );
            BackendError(format!("FS store: write to {}: {e}", dest.display()))
        })?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Store folder layout (plan-34)
// ---------------------------------------------------------------------------

const TAG_PATIENT_NAME: Tag = Tag(0x0010, 0x0010);
const TAG_PATIENT_ID: Tag = Tag(0x0010, 0x0020);
const TAG_STUDY_DATE: Tag = Tag(0x0008, 0x0020);
const TAG_STUDY_DESCRIPTION: Tag = Tag(0x0008, 0x1030);
const TAG_STUDY_INSTANCE_UID: Tag = Tag(0x0020, 0x000D);
const TAG_MODALITY: Tag = Tag(0x0008, 0x0060);
const TAG_SERIES_DESCRIPTION: Tag = Tag(0x0008, 0x103E);
const TAG_SERIES_INSTANCE_UID: Tag = Tag(0x0020, 0x000E);

fn prim_str(obj: &DefaultDicomObject, tag: Tag) -> String {
    obj.element(tag)
        .ok()
        .and_then(|e| match e.value() {
            DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
            _ => None,
        })
        .unwrap_or_default()
}

/// Owned counterpart of [`PathParts`], which borrows. Missing attributes come
/// back empty and `relative_dirs` falls back to the UID (or `patient`), so a
/// sparsely-populated object still gets a usable folder.
struct LayoutParts {
    patient_id: String,
    patient_name: String,
    study_date: String,
    study_description: String,
    study_uid: String,
    modality: String,
    series_description: String,
    series_uid: String,
}

impl LayoutParts {
    fn from_object(obj: &DefaultDicomObject) -> Self {
        Self {
            patient_id: prim_str(obj, TAG_PATIENT_ID),
            patient_name: prim_str(obj, TAG_PATIENT_NAME),
            study_date: prim_str(obj, TAG_STUDY_DATE),
            study_description: prim_str(obj, TAG_STUDY_DESCRIPTION),
            study_uid: prim_str(obj, TAG_STUDY_INSTANCE_UID),
            modality: prim_str(obj, TAG_MODALITY),
            series_description: prim_str(obj, TAG_SERIES_DESCRIPTION),
            series_uid: prim_str(obj, TAG_SERIES_INSTANCE_UID),
        }
    }

    fn as_parts(&self) -> PathParts<'_> {
        PathParts {
            patient_id: &self.patient_id,
            patient_name: &self.patient_name,
            study_date: &self.study_date,
            study_description: &self.study_description,
            study_uid: &self.study_uid,
            modality: &self.modality,
            series_description: &self.series_description,
            series_uid: &self.series_uid,
        }
    }
}

impl FilesystemBackend {
    /// Directory an instance named `file_name` should be written to.
    ///
    /// Degrades to the archive root — never fails — when there is no readable
    /// object, when the layout is `Flat`, when the path would exceed the
    /// platform limit, or when the directory cannot be created. A store must
    /// not fail because of where we wanted to put it, and a root holding both
    /// flat and nested files indexes correctly either way.
    fn store_dir(&self, parts: Option<&LayoutParts>, file_name: &str) -> PathBuf {
        let Some(parts) = parts else {
            return self.root_path.clone();
        };
        let dirs = relative_dirs(self.store_layout, &parts.as_parts());
        if dirs.is_empty() {
            return self.root_path.clone();
        }
        let dest_dir = dirs
            .iter()
            .fold(self.root_path.clone(), |acc, c| acc.join(c));

        let full_len = dest_dir.join(file_name).as_os_str().len();
        if full_len > MAX_STORE_PATH_LEN {
            warn!(
                "FS store: {} chars exceeds the {MAX_STORE_PATH_LEN}-char limit; \
                 storing in the archive root instead",
                full_len
            );
            return self.root_path.clone();
        }

        if let Err(e) = std::fs::create_dir_all(&dest_dir) {
            warn!(
                "FS store: cannot create {}: {e}; storing in the archive root instead",
                dest_dir.display()
            );
            return self.root_path.clone();
        }
        dest_dir
    }
}

#[cfg(test)]
mod streaming_tests {
    //! Partial results while the scan runs (plan-45 §3.5).
    use super::store_layout_tests::{backend, object, temp_env};
    use super::*;
    use crate::config::StoreLayout;

    #[derive(Debug, PartialEq)]
    enum Event {
        Progress { total: usize },
        Partial { studies: usize },
    }

    #[derive(Default)]
    struct Recorder(Vec<Event>);

    impl StudyQueryObserver for Recorder {
        fn progress(&mut self, _processed: usize, total: usize, _parsed: usize) {
            self.0.push(Event::Progress { total });
        }
        fn partial(&mut self, patients: Vec<Patient>) {
            let studies = patients.iter().map(|p| p.studies.len()).sum();
            self.0.push(Event::Partial { studies });
        }
        fn wants_partials(&self) -> bool {
            true
        }
    }

    #[test]
    fn a_warm_index_is_shown_before_the_folder_is_listed() {
        let (dir, db) = temp_env();
        let be = backend(&dir, &db, StoreLayout::Flat);
        be.store_instance_object(&object("1.2.826.0.1.3680043.9.7777.100"))
            .unwrap();
        // First query indexes the folder.
        be.query_studies(&StudyQuery::default()).unwrap();

        let mut rec = Recorder::default();
        let patients = be
            .query_studies_cancellable(&StudyQuery::default(), &QueryCancel::none(), &mut rec)
            .unwrap();

        assert_eq!(patients.len(), 1);
        assert_eq!(
            rec.0.first(),
            Some(&Event::Partial { studies: 1 }),
            "the snapshot must come before any scan progress: {:?}",
            rec.0
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_cold_scan_reports_committed_chunks_as_it_goes() {
        let (dir, db) = temp_env();
        let be = backend(&dir, &db, StoreLayout::Flat);
        // More than one `SCAN_TXN_CHUNK` (512) of files, written straight to
        // disk so the index has never seen them.
        for i in 0..600 {
            let sop = format!("1.2.826.0.1.3680043.9.7777.2.{i}");
            object(&sop)
                .write_to_file(dir.join(format!("{sop}.dcm")))
                .unwrap();
        }

        let mut rec = Recorder::default();
        let patients = be
            .query_studies_cancellable(&StudyQuery::default(), &QueryCancel::none(), &mut rec)
            .unwrap();

        assert_eq!(patients.len(), 1);
        let partials = rec
            .0
            .iter()
            .filter(|e| matches!(e, Event::Partial { .. }))
            .count();
        assert!(
            partials >= 1,
            "no partial before the scan finished: {:?}",
            rec.0.len()
        );
        // Each partial follows the progress report of the file that completed
        // its chunk, i.e. it arrives while the scan is still running.
        let first_partial = rec
            .0
            .iter()
            .position(|e| matches!(e, Event::Partial { .. }));
        let last_progress = rec
            .0
            .iter()
            .rposition(|e| matches!(e, Event::Progress { .. }));
        assert!(
            first_partial < last_progress,
            "partials only arrived at the end"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_query_without_a_partial_consumer_emits_none() {
        struct ProgressOnly(usize);
        impl StudyQueryObserver for ProgressOnly {
            fn partial(&mut self, _patients: Vec<Patient>) {
                self.0 += 1;
            }
        }

        let (dir, db) = temp_env();
        let be = backend(&dir, &db, StoreLayout::Flat);
        be.store_instance_object(&object("1.2.826.0.1.3680043.9.7777.300"))
            .unwrap();
        be.query_studies(&StudyQuery::default()).unwrap();

        let mut obs = ProgressOnly(0);
        be.query_studies_cancellable(&StudyQuery::default(), &QueryCancel::none(), &mut obs)
            .unwrap();

        assert_eq!(
            obs.0, 0,
            "no snapshot read for a caller that does not want partials"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod store_layout_tests {
    use super::*;
    use crate::backend::filesystem::db::open_db;
    use crate::config::{FileSystemConfig, StoreLayout};
    use dicom_core::{DataElement, VR};
    use dicom_object::{FileMetaTableBuilder, InMemDicomObject};

    const EXPLICIT_VR_LE: &str = "1.2.840.10008.1.2.1";
    const CT: &str = "1.2.840.10008.5.1.4.1.1.2";

    pub(super) fn temp_env() -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("dcmb-store-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("cache.db");
        (dir, db)
    }

    pub(super) fn backend(
        root: &std::path::Path,
        db: &std::path::Path,
        layout: StoreLayout,
    ) -> FilesystemBackend {
        FilesystemBackend::new(
            FileSystemConfig {
                name: None,
                address: root.to_string_lossy().into_owned(),
                query_on_connect: true,
                default_query: None,
                send_only: false,
                store_layout: layout,
                watch: crate::config::WatchMode::default(),
            },
            db.to_owned(),
        )
    }

    pub(super) fn object(sop_uid: &str) -> DefaultDicomObject {
        object_with(sop_uid, "1.2.3.4", "1.2.3.4.5")
    }

    /// Same patient, same study date/description and series modality/description
    /// — only the UIDs differ. That is the collision case.
    fn object_with(sop_uid: &str, study_uid: &str, series_uid: &str) -> DefaultDicomObject {
        let obj = InMemDicomObject::from_element_iter(vec![
            DataElement::new(dicom_dictionary_std::tags::SOP_CLASS_UID, VR::UI, CT),
            DataElement::new(
                dicom_dictionary_std::tags::SOP_INSTANCE_UID,
                VR::UI,
                sop_uid,
            ),
            DataElement::new(dicom_dictionary_std::tags::PATIENT_ID, VR::LO, "PAT001"),
            DataElement::new(dicom_dictionary_std::tags::PATIENT_NAME, VR::PN, "Doe^John"),
            DataElement::new(dicom_dictionary_std::tags::STUDY_DATE, VR::DA, "20260902"),
            DataElement::new(
                dicom_dictionary_std::tags::STUDY_DESCRIPTION,
                VR::LO,
                "Head",
            ),
            DataElement::new(
                dicom_dictionary_std::tags::STUDY_INSTANCE_UID,
                VR::UI,
                study_uid,
            ),
            DataElement::new(dicom_dictionary_std::tags::MODALITY, VR::CS, "CT"),
            DataElement::new(
                dicom_dictionary_std::tags::SERIES_DESCRIPTION,
                VR::LO,
                "Axial",
            ),
            DataElement::new(
                dicom_dictionary_std::tags::SERIES_INSTANCE_UID,
                VR::UI,
                series_uid,
            ),
            DataElement::new(dicom_dictionary_std::tags::SERIES_NUMBER, VR::IS, "1"),
            DataElement::new(dicom_dictionary_std::tags::INSTANCE_NUMBER, VR::IS, "1"),
        ]);
        let meta = FileMetaTableBuilder::new()
            .media_storage_sop_class_uid(CT)
            .media_storage_sop_instance_uid(sop_uid)
            .transfer_syntax(EXPLICIT_VR_LE)
            .build()
            .unwrap();
        obj.with_exact_meta(meta)
    }

    /// The expected nested location for `object()`. Built from the same
    /// `relative_dirs` the backend uses, because the study and series folders
    /// carry a UID digest that keeps same-labelled objects apart.
    fn nested(root: &std::path::Path, sop: &str) -> PathBuf {
        let dirs = relative_dirs(
            StoreLayout::PatientStudySeries,
            &PathParts {
                patient_id: "PAT001",
                patient_name: "Doe^John",
                study_date: "20260902",
                study_description: "Head",
                study_uid: "1.2.3.4",
                modality: "CT",
                series_description: "Axial",
                series_uid: "1.2.3.4.5",
            },
        );
        // Shape check: readable prefixes, patient folder undigested.
        assert_eq!(dirs[0], "PAT001_Doe^John");
        assert!(dirs[1].starts_with("20260902_Head_"), "{}", dirs[1]);
        assert!(dirs[2].starts_with("CT_Axial_"), "{}", dirs[2]);
        dirs.iter()
            .fold(root.to_path_buf(), |acc, d| acc.join(d))
            .join(format!("{sop}.dcm"))
    }

    /// Rows straight from the DB, **without** triggering a scan — otherwise a
    /// `sync_paths` test would be satisfied by the full rescan that
    /// `query_studies` performs.
    pub(super) fn db_rows(be: &FilesystemBackend) -> Vec<String> {
        let conn = open_db(&be.db_path).unwrap();
        let mut stmt = conn.prepare("SELECT file_path FROM instances").unwrap();
        let rows: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        rows
    }

    fn indexed_paths(be: &FilesystemBackend) -> Vec<String> {
        let patients = be.query_studies(&StudyQuery::default()).unwrap();
        assert!(!patients.is_empty(), "expected at least one patient");
        let conn = open_db(&be.db_path).unwrap();
        let mut stmt = conn.prepare("SELECT file_path FROM instances").unwrap();
        let rows: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        rows
    }

    #[test]
    fn hierarchy_lands_at_expected_path_and_indexes() {
        let (dir, db) = temp_env();
        let be = backend(&dir, &db, StoreLayout::PatientStudySeries);
        let sop = "1.2.826.0.1.3680043.9.7777.1";
        be.store_instance_object(&object(sop)).unwrap();

        assert!(
            nested(&dir, sop).is_file(),
            "not written to the nested path"
        );

        let patients = be.query_studies(&StudyQuery::default()).unwrap();
        assert_eq!(patients.len(), 1);
        assert_eq!(patients[0].patient_id, "PAT001");
        assert_eq!(patients[0].studies.len(), 1);
        assert_eq!(patients[0].studies[0].study_instance_uid, "1.2.3.4");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn flat_layout_still_writes_into_the_root() {
        let (dir, db) = temp_env();
        let be = backend(&dir, &db, StoreLayout::Flat);
        let sop = "1.2.826.0.1.3680043.9.7777.2";
        be.store_instance_object(&object(sop)).unwrap();

        assert!(dir.join(format!("{sop}.dcm")).is_file());
        assert!(!nested(&dir, sop).exists());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn storing_twice_overwrites_in_place() {
        let (dir, db) = temp_env();
        let be = backend(&dir, &db, StoreLayout::PatientStudySeries);
        let sop = "1.2.826.0.1.3680043.9.7777.3";
        be.store_instance_object(&object(sop)).unwrap();
        be.store_instance_object(&object(sop)).unwrap();

        assert_eq!(indexed_paths(&be).len(), 1, "duplicate row for one SOP");

        let _ = std::fs::remove_dir_all(dir);
    }

    /// The upgrade scenario: a root that already holds flat files gains nested
    /// ones. Both must index, because every row is keyed by its own full path.
    #[test]
    fn mixed_flat_and_nested_root_indexes_both() {
        let (dir, db) = temp_env();
        let flat_sop = "1.2.826.0.1.3680043.9.7777.4";
        let nested_sop = "1.2.826.0.1.3680043.9.7777.5";

        let flat = backend(&dir, &db, StoreLayout::Flat);
        flat.store_instance_object(&object(flat_sop)).unwrap();

        let hier = backend(&dir, &db, StoreLayout::PatientStudySeries);
        hier.store_instance_object(&object(nested_sop)).unwrap();

        let paths = indexed_paths(&hier);
        assert_eq!(paths.len(), 2, "expected both files indexed: {paths:?}");
        assert!(paths.iter().any(|p| p.contains(flat_sop)));
        assert!(paths.iter().any(|p| p.contains(nested_sop)));
        assert!(dir.join(format!("{flat_sop}.dcm")).is_file());
        assert!(nested(&dir, nested_sop).is_file());

        let _ = std::fs::remove_dir_all(dir);
    }

    /// Two studies of one patient with the same date and description, and two
    /// series with the same modality and description, must not share a folder.
    #[test]
    fn same_labelled_studies_and_series_do_not_share_a_folder() {
        let (dir, db) = temp_env();
        let be = backend(&dir, &db, StoreLayout::PatientStudySeries);
        be.store_instance_object(&object_with(
            "1.2.826.0.1.3680043.9.7777.7",
            "1.2.3.4",
            "1.2.3.4.5",
        ))
        .unwrap();
        be.store_instance_object(&object_with(
            "1.2.826.0.1.3680043.9.7777.8",
            "1.2.3.9",
            "1.2.3.9.5",
        ))
        .unwrap();

        let paths = indexed_paths(&be);
        assert_eq!(paths.len(), 2, "{paths:?}");
        let parents: std::collections::HashSet<PathBuf> = paths
            .iter()
            .map(|p| std::path::Path::new(p).parent().unwrap().to_path_buf())
            .collect();
        assert_eq!(
            parents.len(),
            2,
            "distinct studies shared a folder: {paths:?}"
        );

        // Both studies still sit under the one patient folder.
        let patient_dirs: std::collections::HashSet<PathBuf> = parents
            .iter()
            .map(|p| p.parent().unwrap().parent().unwrap().to_path_buf())
            .collect();
        assert_eq!(patient_dirs.len(), 1, "patient folder was split");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn store_instance_from_file_uses_the_layout() {
        let (dir, db) = temp_env();
        let src_dir = dir.join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        let sop = "1.2.826.0.1.3680043.9.7777.6";
        let src = src_dir.join("input.dcm");
        object(sop).write_to_file(&src).unwrap();

        // Store into a *separate* root so the source copy is not itself indexed.
        let root = dir.join("archive");
        std::fs::create_dir_all(&root).unwrap();
        let be = backend(&root, &db, StoreLayout::PatientStudySeries);
        be.store_instance(&src).unwrap();

        assert!(nested(&root, sop).is_file());

        let _ = std::fs::remove_dir_all(dir);
    }
}

// ---------------------------------------------------------------------------
// Incremental watch sync (plan-35)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod watch_sync_tests {
    use super::store_layout_tests::*;
    use crate::backend::filesystem::FilesystemBackend;
    use crate::backend::watch::WatchableRoot;
    use crate::config::StoreLayout;

    #[test]
    fn sync_paths_indexes_a_new_file() {
        let (dir, db) = temp_env();
        let be = backend(&dir, &db, StoreLayout::Flat);
        let sop = "1.2.826.0.1.3680043.9.6666.1";
        let path = dir.join(format!("{sop}.dcm"));
        object(sop).write_to_file(&path).unwrap();

        assert!(db_rows(&be).is_empty(), "nothing should be indexed yet");
        assert!(
            !be.sync_paths(std::slice::from_ref(&path))
                .unwrap()
                .is_empty(),
            "expected a change"
        );

        let rows = db_rows(&be);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(rows[0].contains(sop));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sync_paths_is_idempotent_when_nothing_changed() {
        let (dir, db) = temp_env();
        let be = backend(&dir, &db, StoreLayout::Flat);
        let sop = "1.2.826.0.1.3680043.9.6666.2";
        let path = dir.join(format!("{sop}.dcm"));
        object(sop).write_to_file(&path).unwrap();

        assert!(
            !be.sync_paths(std::slice::from_ref(&path))
                .unwrap()
                .is_empty()
        );
        // Second call sees the same mtime: no work, and the caller is told so
        // it can skip a pointless UI refresh.
        assert!(
            be.sync_paths(&[path]).unwrap().is_empty(),
            "expected no change"
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sync_paths_removes_a_vanished_file() {
        let (dir, db) = temp_env();
        let be = backend(&dir, &db, StoreLayout::Flat);
        let sop = "1.2.826.0.1.3680043.9.6666.3";
        let path = dir.join(format!("{sop}.dcm"));
        object(sop).write_to_file(&path).unwrap();
        be.sync_paths(std::slice::from_ref(&path)).unwrap();
        assert_eq!(db_rows(&be).len(), 1);

        std::fs::remove_file(&path).unwrap();
        assert!(
            !be.sync_paths(&[path]).unwrap().is_empty(),
            "expected a change"
        );
        assert!(db_rows(&be).is_empty(), "row survived the file");

        let _ = std::fs::remove_dir_all(dir);
    }

    /// A directory event must reconcile the whole subtree, not be ignored —
    /// this is how a newly created patient folder full of files arrives, and it
    /// closes the inotify race where per-file events for a brand-new directory
    /// are never delivered.
    #[test]
    fn sync_paths_walks_a_new_directory() {
        let (dir, db) = temp_env();
        let be = backend(&dir, &db, StoreLayout::Flat);
        let sub = dir.join("PAT001").join("study").join("series");
        std::fs::create_dir_all(&sub).unwrap();
        for n in 0..3 {
            let sop = format!("1.2.826.0.1.3680043.9.6666.4{n}");
            object(&sop)
                .write_to_file(sub.join(format!("{sop}.dcm")))
                .unwrap();
        }

        // Only the top folder is named, as a recursive create event would.
        assert!(!be.sync_paths(&[dir.join("PAT001")]).unwrap().is_empty());
        assert_eq!(db_rows(&be).len(), 3, "subtree not walked");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sync_paths_removes_every_row_under_a_deleted_directory() {
        let (dir, db) = temp_env();
        let be = backend(&dir, &db, StoreLayout::Flat);
        let sub = dir.join("PAT001");
        std::fs::create_dir_all(&sub).unwrap();
        for n in 0..3 {
            let sop = format!("1.2.826.0.1.3680043.9.6666.5{n}");
            object(&sop)
                .write_to_file(sub.join(format!("{sop}.dcm")))
                .unwrap();
        }
        be.sync_paths(std::slice::from_ref(&sub)).unwrap();
        assert_eq!(db_rows(&be).len(), 3);

        std::fs::remove_dir_all(&sub).unwrap();
        assert!(!be.sync_paths(&[sub]).unwrap().is_empty());
        assert!(db_rows(&be).is_empty(), "rows survived the folder");

        let _ = std::fs::remove_dir_all(dir);
    }

    /// Events can name paths outside the root we asked about. Indexing those
    /// would attribute another archive's files to this one.
    #[test]
    fn sync_paths_ignores_paths_outside_the_root() {
        let (dir, db) = temp_env();
        let root = dir.join("archive");
        let outside = dir.join("elsewhere");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let sop = "1.2.826.0.1.3680043.9.6666.6";
        let stray = outside.join(format!("{sop}.dcm"));
        object(sop).write_to_file(&stray).unwrap();

        let be = backend(&root, &db, StoreLayout::Flat);
        assert!(
            be.sync_paths(&[stray]).unwrap().is_empty(),
            "outside path was accepted"
        );
        assert!(db_rows(&be).is_empty());

        let _ = std::fs::remove_dir_all(dir);
    }
    /// A vanished root (unmounted share, disconnected drive) must not be read
    /// as "every file was deleted" — that would wipe an index which is
    /// expensive to rebuild and still describes what was there.
    #[test]
    fn sync_paths_leaves_the_index_alone_when_the_root_vanishes() {
        let (dir, db) = temp_env();
        let root = dir.join("archive");
        std::fs::create_dir_all(&root).unwrap();
        let be = backend(&root, &db, StoreLayout::Flat);

        let sop = "1.2.826.0.1.3680043.9.6666.7";
        let path = root.join(format!("{sop}.dcm"));
        object(sop).write_to_file(&path).unwrap();
        be.sync_paths(std::slice::from_ref(&path)).unwrap();
        assert_eq!(db_rows(&be).len(), 1);

        // The whole root disappears, and the watcher reports it.
        std::fs::remove_dir_all(&root).unwrap();
        assert!(
            be.sync_paths(std::slice::from_ref(&root))
                .unwrap()
                .is_empty(),
            "expected no change"
        );
        assert_eq!(
            db_rows(&be).len(),
            1,
            "index was wiped by an unreachable root"
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    // -- patient_paths (plan-47 §4.6) ------------------------------------

    /// The fixture is a directory tree, not a clinical dataset: what is under
    /// test is the narrowing, not the parsing.
    fn indexed_tree(
        dir: &std::path::Path,
        db: &std::path::Path,
        rel: &[&str],
    ) -> FilesystemBackend {
        let be = backend(dir, db, StoreLayout::Flat);
        for (n, sub) in rel.iter().enumerate() {
            let target = dir.join(sub);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            object(&format!("1.2.826.0.1.3680043.9.4747.{n}"))
                .write_to_file(&target)
                .unwrap();
        }
        be.sync_paths(&[dir.to_path_buf()]).unwrap();
        be
    }

    #[test]
    fn patient_paths_yields_the_patient_directory_for_a_nested_layout() {
        let (dir, db) = temp_env();
        let be = indexed_tree(
            &dir,
            &db,
            &["PAT001/studyA/series1/a.dcm", "PAT001/studyB/series1/b.dcm"],
        );

        let paths = be.patient_paths("PAT001").unwrap().unwrap();

        // One entry, the patient folder: reconciling it picks up a *new* study
        // subfolder too, which is the whole reason it is not the series dir.
        assert_eq!(paths, vec![dir.join("PAT001")], "{paths:?}");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn patient_paths_is_none_for_a_flat_root() {
        let (dir, db) = temp_env();
        let be = indexed_tree(&dir, &db, &["a.dcm"]);

        assert!(be.patient_paths("PAT001").unwrap().is_none());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn patient_paths_is_none_for_a_patient_with_no_indexed_file() {
        let (dir, db) = temp_env();
        let be = indexed_tree(&dir, &db, &["PAT001/studyA/series1/a.dcm"]);

        assert!(be.patient_paths("NOBODY").unwrap().is_none());
        // An empty Patient ID is not a query key at all.
        assert!(be.patient_paths("").unwrap().is_none());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_patient_split_across_two_top_level_folders_yields_both() {
        let (dir, db) = temp_env();
        let be = indexed_tree(
            &dir,
            &db,
            &["incoming/PAT001/a.dcm", "archive/PAT001/b.dcm"],
        );

        let mut paths = be.patient_paths("PAT001").unwrap().unwrap();
        paths.sort();
        assert_eq!(paths, vec![dir.join("archive"), dir.join("incoming")]);

        let _ = std::fs::remove_dir_all(dir);
    }
}
