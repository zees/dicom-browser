use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};

use rusqlite::params;
use uuid::Uuid;

use dicom_object::DefaultDicomObject;

use log::{debug, error, info, warn};

use super::db::{
    file_path_for_sop_in_root, finalize_db_connection, open_db, paths_for_series_in_root,
    root_scope_params, series_for_study_in_root,
};
use super::parser::{
    InstanceRecord, group_into_patients, instance_attributes_from_record, record_matches_query,
};
use super::scan::{
    FilesystemBackend, fs_series_read_workers, normalize_path_sep, open_series_object,
};
use crate::backend::{
    BackendError, DicomAttribute, DicomBackend, Instance, LoadState, Patient, QueryCancel,
    RetrieveOutcome, RetrieveRef, Series, StudyQuery,
};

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
        debug!("FS query_studies: root={:?}", self.root_path);
        self.with_db_connection(|conn| {
            let records = self.scan_and_sync(conn, &QueryCancel::none(), &mut |_| {})?;
            debug!("FS query_studies: {} records after scan", records.len());

            let filtered: Vec<InstanceRecord> = records
                .into_iter()
                .filter(|r| record_matches_query(r, query))
                .collect();
            debug!("FS query_studies: {} records after filter", filtered.len());

            let mut patients = group_into_patients(filtered);
            info!("FS query_studies: {} patient(s) found", patients.len());

            // Strip instances — only study-level data is requested here.
            for patient in &mut patients {
                for study in &mut patient.studies {
                    study.series.clear();
                    study.load_state = LoadState::NotLoaded;
                }
            }

            Ok(patients)
        })
    }

    fn query_studies_with_progress(
        &self,
        query: &StudyQuery,
        on_progress: &mut dyn FnMut(usize, usize, usize),
    ) -> Result<Vec<Patient>, BackendError> {
        self.query_studies_cancellable(query, &QueryCancel::none(), on_progress)
    }

    fn query_studies_cancellable(
        &self,
        query: &StudyQuery,
        cancel: &QueryCancel,
        on_progress: &mut dyn FnMut(usize, usize, usize),
    ) -> Result<Vec<Patient>, BackendError> {
        debug!("FS query_studies_with_progress: root={:?}", self.root_path);
        self.with_db_connection(|conn| {
            let records = self.scan_and_sync(conn, cancel, &mut |p| {
                on_progress(p.processed, p.total, p.parsed);
            })?;
            debug!(
                "FS query_studies_with_progress: {} records after scan",
                records.len()
            );

            let filtered: Vec<InstanceRecord> = records
                .into_iter()
                .filter(|r| record_matches_query(r, query))
                .collect();
            debug!(
                "FS query_studies_with_progress: {} records after filter",
                filtered.len()
            );

            let mut patients = group_into_patients(filtered);
            info!(
                "FS query_studies_with_progress: {} patient(s) found",
                patients.len()
            );

            for patient in &mut patients {
                for study in &mut patient.studies {
                    study.series.clear();
                    study.load_state = LoadState::NotLoaded;
                }
            }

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
        // still yields two rows. `GROUP BY sop_instance_uid` collapses them to
        // the one instance they represent (mirroring `paths_for_series_in_root`,
        // which the retrieval path uses); the trailing `MIN(file_path)` is the
        // single aggregate that makes SQLite draw the bare columns from one
        // consistent row, and is otherwise unused.
        let root_path_str = normalize_path_sep(self.root_path.to_string_lossy().into_owned());
        let (root_exact, root_prefix) = root_scope_params(&root_path_str);
        self.with_db_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT sop_instance_uid, sop_class_uid, instance_number,
                        structure_set_label, structure_set_name, structure_set_date, structure_set_time,
                        rt_plan_label, rt_plan_name, rt_plan_description, rt_plan_date, rt_plan_time,
                        plan_intent, treatment_site,
                        content_date, content_time, dose_type, dose_comment, dose_summation_type,
                        image_position_patient, rows, columns, MIN(file_path)
                 FROM instances
                 WHERE study_instance_uid = ?1 AND series_instance_uid = ?2
                   AND (file_path = ?3 OR file_path LIKE ?4)
                 GROUP BY sop_instance_uid",
            ).map_err(|e| BackendError(e.to_string()))?;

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
        _study_instance_uid: &str,
        _series_instance_uid: &str,
        sop_instance_uid: &str,
        _sop_class_uid: &str,
    ) -> Result<PathBuf, BackendError> {
        debug!("FS get_instance: sop={sop_instance_uid}");
        // Scope the lookup to the active root: the shared cache DB may hold a
        // stale row for this SOP under a previous location (e.g. after the
        // dataset was moved), and an unscoped query could return that dead path.
        let root_path_str = normalize_path_sep(self.root_path.to_string_lossy().into_owned());
        self.with_db_connection(|conn| {
            let path_str = file_path_for_sop_in_root(conn, sop_instance_uid, &root_path_str)?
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

    /// The retrieval pool is the disk reader pool: `get_instance_objects` reads
    /// and parses files across the same worker count `get_series_objects` uses.
    fn retrieve_parallelism(&self) -> usize {
        fs_series_read_workers()
    }

    fn get_instance_objects(
        &self,
        items: &[RetrieveRef],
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
        let dest_name = dicom_object::open_file(file_path)
            .ok()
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

        let dest = self.root_path.join(&dest_name);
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
        let dest = self.root_path.join(&dest_name);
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
